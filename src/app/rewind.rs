//! Undo / rewind of conversation turns, including restoring edited files.

use super::*;

impl App {
    pub(super) fn current_turn_user_idx(&self) -> Option<usize> {
        self.timeline
            .iter()
            .rposition(|item| matches!(item, TimelineItem::UserMessage { .. }))
    }

    pub fn undo_last_turn(&mut self) {
        if self.busy || self.opening {
            self.toast(
                "Wait for the current turn to finish (Esc to interrupt)",
                true,
            );
            return;
        }
        let Some(user_idx) = self.current_turn_user_idx() else {
            self.toast("Nothing to undo", false);
            return;
        };
        self.rewind_to_turn(user_idx);
    }

    pub fn open_rewind_modal(&mut self) {
        if self.busy || self.opening {
            self.toast(
                "Wait for the current turn to finish (Esc to interrupt)",
                true,
            );
            return;
        }
        let user_indices: Vec<usize> = self
            .timeline
            .iter()
            .enumerate()
            .filter_map(|(i, item)| matches!(item, TimelineItem::UserMessage { .. }).then_some(i))
            .collect();
        if user_indices.is_empty() {
            self.toast("No messages to rewind to", false);
            return;
        }
        let total_turns = user_indices.len();
        let mut entries = Vec::with_capacity(total_turns);
        for (pos, &idx) in user_indices.iter().enumerate().rev() {
            let TimelineItem::UserMessage {
                text, timestamp, ..
            } = &self.timeline[idx]
            else {
                continue;
            };
            let mut affected_paths: std::collections::HashSet<&str> =
                std::collections::HashSet::new();
            for rec in &self.file_undo_log {
                if rec.turn_user_idx >= idx {
                    affected_paths.insert(rec.path.as_str());
                }
            }
            entries.push(RewindEntry {
                timeline_idx: idx,
                text: text.clone(),
                timestamp: *timestamp,
                files_affected: affected_paths.len(),
                turns_removed: total_turns - pos,
            });
        }
        self.modal = Some(ActiveModal::Rewind(RewindModalState {
            query: String::new(),
            entries,
            selected: 0,
        }));
        self.completion = None;
    }

    pub fn rewind_to_turn(&mut self, user_idx: usize) {
        if self.busy || self.opening {
            self.toast(
                "Wait for the current turn to finish (Esc to interrupt)",
                true,
            );
            return;
        }
        let Some(TimelineItem::UserMessage { text, .. }) = self.timeline.get(user_idx) else {
            return;
        };
        let restored_prompt = text.clone();
        let turns_removed = self.timeline[user_idx..]
            .iter()
            .filter(|i| matches!(i, TimelineItem::UserMessage { .. }))
            .count();

        let (reverted_files, failed_files) = self.revert_file_edits_from(user_idx);
        self.pending_tool_snapshots.clear();

        self.timeline.truncate(user_idx);
        self.item_revs.truncate(user_idx);
        self.item_expanded.truncate(user_idx);
        self.render_cache.truncate(user_idx);
        self.rebuild_derived_timeline_state();
        self.scroll_from_bottom = 0;
        self.clear_selection();
        self.last_turn_duration = None;
        self.last_turn_tps = None;
        self.turn_gen = TurnGenTracker::default();
        self.usage.last_turn_usage = None;
        self.plan.clear();
        self.plan_markdown = None;
        self.session_has_prompt = self
            .timeline
            .iter()
            .any(|i| matches!(i, TimelineItem::UserMessage { .. }));
        if !self.session_has_prompt {
            self.session_title = None;
        }

        self.composer.set_text(&restored_prompt);
        self.refresh_completion();

        if self.client.is_some() {
            let mut ov = SessionOverrides {
                mode: self.current_mode_id(),
                model: self.current_model_id(),
                config_selects: Vec::new(),
                config_bools: Vec::new(),
            };
            for opt in &self.config_options {
                if opt.is_boolean() {
                    if let Some(b) = opt.current_bool() {
                        ov.config_bools.push((opt.id.clone(), b));
                    }
                } else {
                    ov.config_selects.push((opt.id.clone(), opt.current_str()));
                }
            }
            self.pending_session_overrides = Some(ov);

            if !self.session_has_prompt {
                self.pending_rewind_context = None;
                self.open_session(SessionAction::RewindNew {
                    fallback_context: None,
                });
            } else {
                let fallback_ctx = build_rewind_context(&self.timeline);
                let fork_msg_id = self.timeline.iter().rev().find_map(|item| match item {
                    TimelineItem::AssistantMessage { id: Some(mid), .. } => Some(mid.clone()),
                    _ => None,
                });
                if let (true, Some(sid), Some(mid)) = (
                    self.caps().supports_fork_session(),
                    self.session_id.clone(),
                    fork_msg_id,
                ) {
                    self.open_session(SessionAction::RewindFork {
                        session_id: sid,
                        message_id: mid,
                        fallback_context: fallback_ctx,
                    });
                } else {
                    self.open_session(SessionAction::RewindNew {
                        fallback_context: fallback_ctx,
                    });
                }
            }
        }

        let turn_word = if turns_removed == 1 { "turn" } else { "turns" };
        let mut msg = format!("Undid {turns_removed} {turn_word}");
        if reverted_files > 0 {
            let file_word = if reverted_files == 1 { "file" } else { "files" };
            msg.push_str(&format!(" · restored {reverted_files} {file_word}"));
        }
        if failed_files > 0 {
            msg.push_str(&format!(" · {failed_files} could not be restored"));
        }
        self.toast(msg, failed_files > 0);
    }

    pub(super) fn revert_file_edits_from(&mut self, user_idx: usize) -> (usize, usize) {
        let split_at = self
            .file_undo_log
            .partition_point(|r| r.turn_user_idx < user_idx);
        let to_revert: Vec<FileEditRecord> = self.file_undo_log.drain(split_at..).collect();
        let mut restored_paths: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut failed_paths: std::collections::HashSet<String> = std::collections::HashSet::new();

        for rec in to_revert.into_iter().rev() {
            let path = std::path::PathBuf::from(&rec.path);
            let ok = match rec.restore {
                FileRestoreContent::Exact(Some(old_content)) => {
                    if let Some(parent) = path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    std::fs::write(&path, old_content).is_ok()
                }
                FileRestoreContent::Exact(None) => {
                    if path.exists() {
                        std::fs::remove_file(&path).is_ok()
                    } else {
                        true
                    }
                }
                FileRestoreContent::ReverseDiff { old_text, new_text } => {
                    if let Ok(cur) = std::fs::read_to_string(&path) {
                        match old_text {
                            Some(old) => {
                                if cur == new_text {
                                    std::fs::write(&path, old).is_ok()
                                } else if !new_text.is_empty()
                                    && cur.matches(&new_text).count() == 1
                                {
                                    let patched = cur.replacen(&new_text, &old, 1);
                                    std::fs::write(&path, patched).is_ok()
                                } else {
                                    false
                                }
                            }
                            None => {
                                if cur == new_text {
                                    std::fs::remove_file(&path).is_ok()
                                } else {
                                    false
                                }
                            }
                        }
                    } else {
                        false
                    }
                }
            };
            if ok {
                restored_paths.insert(rec.path);
            } else {
                failed_paths.insert(rec.path);
            }
        }
        (restored_paths.len(), failed_paths.len())
    }

    pub(super) fn rebuild_derived_timeline_state(&mut self) {
        self.tool_index.clear();
        self.terminal_owner.clear();
        self.file_changes.clear();
        for (idx, item) in self.timeline.iter().enumerate() {
            if let TimelineItem::ToolCall(card) = item {
                self.tool_index.insert(card.tool_call_id.clone(), idx);
                for tid in &card.terminal_ids {
                    self.terminal_owner.insert(tid.clone(), idx);
                }
                for d in &card.diffs {
                    let stats = count_diff(d.old_text.as_deref(), &d.new_text);
                    self.file_changes
                        .entry(d.path.clone())
                        .or_default()
                        .insert(card.tool_call_id.clone(), stats);
                }
            }
        }
        for rec in &self.file_undo_log {
            if let Some((key, stats)) = &rec.fs_stats {
                self.file_changes
                    .entry(rec.path.clone())
                    .or_default()
                    .insert(key.clone(), *stats);
            }
        }
    }
}

pub(super) fn build_rewind_context(timeline: &[TimelineItem]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for item in timeline {
        match item {
            TimelineItem::UserMessage { text, .. } => {
                parts.push(format!("User: {text}"));
            }
            TimelineItem::AssistantMessage { text, .. } => {
                parts.push(format!("Assistant: {text}"));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("\n\n");
    const MAX_CHARS: usize = 24_000;
    let body = if joined.chars().count() > MAX_CHARS {
        let skipped = joined.chars().count() - MAX_CHARS;
        let tail: String = joined.chars().skip(skipped).collect();
        format!("…\n{tail}")
    } else {
        joined
    };
    Some(format!(
        "<conversation_history_before_rewind>\n{body}\n</conversation_history_before_rewind>"
    ))
}
