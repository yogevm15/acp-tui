//! Undo / rewind of conversation turns, including restoring edited files.

use super::*;
use undo_log::Reverted;

impl App {
    /// Why turns cannot be undone right now.
    fn rewind_obstacle(&self) -> Option<&'static str> {
        if self.busy || self.opening {
            Some("Wait for the current turn to finish (Esc to interrupt)")
        } else if self.status != ConnectionStatus::Connected {
            Some("Not connected — the agent could not forget the undone turns")
        } else if !self.timeline_complete {
            Some("Cannot undo — the agent remembers messages that are not shown here")
        } else {
            None
        }
    }

    fn can_rewind(&mut self) -> bool {
        match self.rewind_obstacle() {
            Some(reason) => {
                self.toast(reason, true);
                false
            }
            None => true,
        }
    }

    pub fn undo_last_turn(&mut self) {
        if !self.can_rewind() {
            return;
        }
        match self.timeline.iter().rposition(starts_turn) {
            Some(user_idx) => self.rewind_to_turn(user_idx),
            None => self.toast("Nothing to undo", false),
        }
    }

    pub fn open_rewind_modal(&mut self) {
        if !self.can_rewind() {
            return;
        }
        let mut entries: Vec<RewindEntry> = Vec::new();
        for (idx, item) in self.timeline.iter().enumerate().rev() {
            if let TimelineItem::UserMessage {
                text,
                timestamp,
                steered: false,
                ..
            } = item
            {
                entries.push(RewindEntry {
                    timeline_idx: idx,
                    text: text.clone(),
                    timestamp: *timestamp,
                    files_affected: self.undo_log.files_changed_since(self.item_turns[idx]),
                    turns_removed: entries.len() + 1,
                });
            }
        }
        if entries.is_empty() {
            self.toast("No messages to rewind to", false);
            return;
        }
        self.modal = Some(ActiveModal::Rewind(RewindModalState {
            query: String::new(),
            entries,
            selected: 0,
        }));
        self.completion = None;
    }

    pub fn rewind_to_turn(&mut self, user_idx: usize) {
        if !self.can_rewind() || !self.timeline.get(user_idx).is_some_and(starts_turn) {
            return;
        }
        let undone = &self.timeline[user_idx..];
        let turns_removed = undone.iter().filter(|item| starts_turn(item)).count();
        let prompt = turn_prompt(undone);

        let reverted = self.undo_log.revert_since(self.item_turns[user_idx]);
        self.truncate_timeline(user_idx);
        self.composer.replace_text(&prompt);
        self.refresh_completion();
        self.report_rewind(turns_removed, &reverted);
        if self.client.is_some() {
            self.rewind_agent();
        }
    }

    fn truncate_timeline(&mut self, len: usize) {
        self.timeline.truncate(len);
        self.item_turns.truncate(len);
        self.item_revs.truncate(len);
        self.item_expanded.truncate(len);
        self.render_cache.truncate(len);
        self.tool_index.retain(|_, idx| *idx < len);
        self.scroll_from_bottom = 0;
        self.clear_selection();
        self.last_turn_duration = None;
        self.last_turn_tps = None;
        self.turn_gen = TurnGenTracker::default();
        self.usage.last_turn_usage = None;
        self.usage.context_used = 0;
        self.plan.clear();
        self.plan_markdown = None;
        self.session_has_prompt = self.timeline.iter().any(starts_turn);
        if !self.session_has_prompt {
            self.session_title = None;
        }
    }

    fn report_rewind(&mut self, turns: usize, reverted: &Reverted) {
        let count = |n: usize, noun: &str| format!("{n} {noun}{}", if n == 1 { "" } else { "s" });
        let mut summary = format!("Undid {}", count(turns, "turn"));
        if reverted.restored > 0 {
            summary.push_str(&format!(" · restored {}", count(reverted.restored, "file")));
        }
        if !reverted.kept.is_empty() {
            summary.push_str(&format!(" · {} not restored", reverted.kept.len()));
            let names: Vec<String> = reverted
                .kept
                .iter()
                .map(|path| self.rel_path(&path.to_string_lossy()))
                .collect();
            self.error(format!(
                "Not restored, because the file was changed after the agent's edit or its \
                 original content is not known:\n{}",
                names.join("\n")
            ));
        }
        self.toast(summary, !reverted.kept.is_empty());
    }

    /// Moves the agent to a session that ends where the timeline ends now.
    fn rewind_agent(&mut self) {
        self.pending_session_overrides = Some(self.current_settings());
        self.pending_rewind_context = None;
        let fallback_context = build_rewind_context(&self.timeline);
        // An older id would silently drop the messages after it.
        let last_message_id = self.timeline.iter().rev().find_map(|item| match item {
            TimelineItem::AssistantMessage { id, .. } => Some(id.clone()),
            // The agent did not reply to the last message.
            TimelineItem::UserMessage { .. } => Some(None),
            _ => None,
        });
        let action = match (last_message_id.flatten(), self.session_id.clone()) {
            (Some(message_id), Some(session_id)) if self.caps().supports_fork_at_message() => {
                SessionAction::RewindFork {
                    session_id,
                    message_id,
                    fallback_context,
                }
            }
            _ => SessionAction::RewindNew { fallback_context },
        };
        self.open_session(action);
    }

    fn current_settings(&self) -> SessionOverrides {
        let mut settings = SessionOverrides {
            mode: self.current_mode_id(),
            model: self.current_model_id(),
            ..Default::default()
        };
        for opt in &self.config_options {
            if !opt.is_boolean() {
                settings
                    .config_selects
                    .push((opt.id.clone(), opt.current_str()));
            } else if let Some(value) = opt.current_bool() {
                settings.config_bools.push((opt.id.clone(), value));
            }
        }
        settings
    }
}

/// The prompt that began the first turn of `items`, with the messages sent into that turn.
fn turn_prompt(items: &[TimelineItem]) -> String {
    let texts: Vec<&str> = items
        .iter()
        .enumerate()
        .take_while(|(i, item)| *i == 0 || !starts_turn(item))
        .filter_map(|(_, item)| match item {
            TimelineItem::UserMessage { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n\n")
}

fn build_rewind_context(timeline: &[TimelineItem]) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::client::AcpEvent;
    use crate::acp::fs_handler::{FileContent, FileWriteRecord, handle_write_text_file};
    use crate::test_support::*;
    use serde_json::json;
    use std::path::Path;
    use tempfile::TempDir;

    /// A connected app that works in an empty directory.
    fn app_in_temp_dir() -> (App, TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        app.cwd = dir.path().to_path_buf();
        app.status = ConnectionStatus::Connected;
        app.session_id = Some("s".into());
        (app, dir)
    }

    fn say(app: &mut App, text: &str, steered: bool) {
        app.push_item(TimelineItem::UserMessage {
            id: text.into(),
            text: text.into(),
            attachments: Vec::new(),
            timestamp: chrono::Local::now(),
            steered,
        });
        app.session_has_prompt = true;
    }

    fn tool(app: &mut App, update: Value) {
        let mut update = update;
        update["sessionUpdate"] = "tool_call_update".into();
        update["toolCallId"] = "t".into();
        app.apply_session_update(SessionNotification {
            session_id: "s".into(),
            update: serde_json::from_value(update).unwrap(),
        });
    }

    fn diff(old: Option<&str>, new: &str) -> Value {
        json!([{ "type": "diff", "path": "a.txt", "oldText": old, "newText": new }])
    }

    fn agent_writes(app: &mut App, path: &Path, content: &str) {
        let before = FileContent::read(path);
        std::fs::write(path, content).unwrap();
        app.handle_acp(AcpEvent::FileWritten(FileWriteRecord {
            path: path.to_path_buf(),
            before,
            new_text: content.into(),
        }));
    }

    fn last_toast(app: &App) -> &str {
        &app.toasts.last().unwrap().text
    }

    fn last_error(app: &App) -> &str {
        match app.timeline.last() {
            Some(TimelineItem::SystemInfo { text, .. }) => text,
            _ => "",
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_cleared_timeline_cannot_be_undone() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "v0").unwrap();
        say(&mut app, "one", false);
        agent_writes(&mut app, &file, "v1");
        app.try_local_command("/clear");
        say(&mut app, "two", false);
        app.undo_last_turn();
        assert_eq!(read(&file), "v1");
        assert_eq!(app.timeline.len(), 1);
        assert!(last_toast(&app).starts_with("Cannot undo"));
        app.open_rewind_modal();
        assert!(app.modal.is_none());
        assert_eq!(app.modified_files().len(), 1);

        app.reset_session_state(true);
        assert!(app.timeline_complete);
        assert!(app.modified_files().is_empty());
    }

    #[test]
    fn a_session_resumed_without_history_cannot_be_undone() {
        let (mut app, _dir) = app_in_temp_dir();
        let resumed = || SessionOpened {
            kind: session::OpenedKind::Resumed,
            session_id: "s".into(),
            ..Default::default()
        };
        say(&mut app, "one", false);
        app.on_session_opened(resumed());
        assert!(app.timeline_complete, "a reconnect keeps the timeline");

        app.reset_session_state(true);
        app.on_session_opened(resumed());
        say(&mut app, "two", false);
        app.undo_last_turn();
        assert!(last_toast(&app).starts_with("Cannot undo"));
    }

    #[test]
    fn undo_needs_a_connection() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        say(&mut app, "one", false);
        agent_writes(&mut app, &file, "v1");
        app.status = ConnectionStatus::Disconnected;
        app.undo_last_turn();
        assert_eq!(read(&file), "v1");
        assert_eq!(app.timeline.len(), 1);
        assert!(last_toast(&app).starts_with("Not connected"));
    }

    #[test]
    fn files_changed_by_the_user_are_kept_and_named() {
        let (mut app, dir) = app_in_temp_dir();
        let edited = dir.path().join("edited.txt");
        let created = dir.path().join("created.txt");
        let other = dir.path().join("other.txt");
        std::fs::write(&edited, "v0").unwrap();
        say(&mut app, "one", false);
        agent_writes(&mut app, &edited, "v1");
        say(&mut app, "two", false);
        agent_writes(&mut app, &edited, "v2");
        agent_writes(&mut app, &created, "agent");
        agent_writes(&mut app, &other, "agent");
        std::fs::write(&edited, "v2 and mine").unwrap();
        std::fs::write(&created, "agent and mine").unwrap();
        app.rewind_to_turn(0);
        assert_eq!(read(&edited), "v2 and mine");
        assert_eq!(read(&created), "agent and mine");
        assert!(!other.exists());
        assert_eq!(
            last_toast(&app),
            "Undid 2 turns · restored 1 file · 2 not restored"
        );
        assert!(last_error(&app).ends_with("known:\ncreated.txt\nedited.txt"));
    }

    #[test]
    fn a_rejected_edit_is_not_undone() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "v0").unwrap();
        say(&mut app, "one", false);
        tool(
            &mut app,
            json!({ "kind": "edit", "status": "pending", "content": diff(Some("v0"), "v1") }),
        );
        assert!(app.modified_files().is_empty());
        tool(&mut app, json!({ "status": "failed" }));
        assert!(app.modified_files().is_empty());
        std::fs::write(&file, "mine").unwrap();
        app.undo_last_turn();
        assert_eq!(read(&file), "mine");
        assert_eq!(last_toast(&app), "Undid 1 turn");
    }

    #[test]
    fn edits_of_the_user_during_a_permission_request_survive() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "v0").unwrap();
        say(&mut app, "one", false);
        app.busy = true;
        let (responder, _rx) = tokio::sync::oneshot::channel();
        app.on_permission_request(PendingPermission {
            request: serde_json::from_value(json!({
                "sessionId": "s",
                "toolCall": { "toolCallId": "t", "kind": "edit", "content": diff(Some("v0"), "v1") },
                "options": [],
            }))
            .unwrap(),
            responder,
        });
        std::fs::write(&file, "mine").unwrap();
        app.end_turn("cancelled");
        app.undo_last_turn();
        assert_eq!(read(&file), "mine");
        assert_eq!(last_toast(&app), "Undid 1 turn");
    }

    #[test]
    fn an_interrupted_edit_can_be_undone() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "v0").unwrap();
        say(&mut app, "one", false);
        tool(
            &mut app,
            json!({ "kind": "edit", "status": "in_progress", "locations": [{ "path": "a.txt" }] }),
        );
        std::fs::write(&file, "v1").unwrap();
        app.end_turn("cancelled");
        app.undo_last_turn();
        assert_eq!(read(&file), "v0");
    }

    #[test]
    fn deleted_files_come_back() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"caf\xe9").unwrap();
        say(&mut app, "one", false);
        tool(
            &mut app,
            json!({ "kind": "delete", "status": "pending", "locations": [{ "path": "a.txt" }] }),
        );
        std::fs::remove_file(&file).unwrap();
        tool(&mut app, json!({ "status": "completed" }));
        app.open_rewind_modal();
        let Some(ActiveModal::Rewind(modal)) = &app.modal else {
            panic!("no rewind modal");
        };
        assert_eq!(modal.entries[0].files_affected, 1);
        app.undo_last_turn();
        assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9");
        assert_eq!(last_toast(&app), "Undid 1 turn · restored 1 file");
    }

    #[test]
    fn a_finished_edit_without_old_text_does_not_prove_a_new_file() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "overwritten").unwrap();
        say(&mut app, "one", false);
        tool(
            &mut app,
            json!({ "status": "completed", "content": diff(None, "overwritten") }),
        );
        app.undo_last_turn();
        assert_eq!(read(&file), "overwritten");
        assert_eq!(last_toast(&app), "Undid 1 turn · 1 not restored");
    }

    #[test]
    fn an_edit_seen_too_late_is_undone_through_its_diff() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "head\nnew\ntail\n").unwrap();
        say(&mut app, "one", false);
        let content = diff(Some("old\n"), "new\n");
        tool(
            &mut app,
            json!({ "kind": "edit", "status": "pending", "content": content }),
        );
        tool(
            &mut app,
            json!({ "status": "completed", "content": content }),
        );
        app.undo_last_turn();
        assert_eq!(read(&file), "head\nold\ntail\n");
        assert_eq!(last_toast(&app), "Undid 1 turn · restored 1 file");
    }

    #[test]
    fn a_resent_deletion_is_restored_without_a_complaint() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "a\nb\n").unwrap();
        say(&mut app, "one", false);
        let content = diff(Some("b\n"), "");
        tool(&mut app, json!({ "status": "pending", "content": content }));
        std::fs::write(&file, "a\n").unwrap();
        for _ in 0..2 {
            tool(
                &mut app,
                json!({ "status": "completed", "content": content }),
            );
        }
        assert_eq!(app.modified_files()[0].removed, 1);
        app.undo_last_turn();
        assert_eq!(read(&file), "a\nb\n");
        assert_eq!(last_toast(&app), "Undid 1 turn · restored 1 file");
    }

    #[tokio::test]
    async fn a_write_that_is_also_a_tool_call_counts_once() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"\xe9\na\n").unwrap();
        say(&mut app, "one", false);
        let request = serde_json::from_value(
            json!({ "sessionId": "s", "path": "a.txt", "content": "\u{e9}\nb\n" }),
        )
        .unwrap();
        // The file is already written when the pending tool call is handled.
        let (_, record) = handle_write_text_file(request, dir.path()).await.unwrap();
        let content = diff(Some("a\n"), "b\n");
        tool(
            &mut app,
            json!({ "kind": "edit", "status": "pending", "content": content }),
        );
        app.handle_acp(AcpEvent::FileWritten(record));
        tool(&mut app, json!({ "status": "completed" }));
        let files = app.modified_files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.txt");
        assert_eq!((files[0].added, files[0].removed), (2, 2));
        app.undo_last_turn();
        assert_eq!(std::fs::read(&file).unwrap(), b"\xe9\na\n");
    }

    #[test]
    fn replayed_edits_are_listed_but_never_undone() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "precious").unwrap();
        app.replaying = true;
        say(&mut app, "one", false);
        tool(
            &mut app,
            json!({ "kind": "edit", "status": "completed", "content": diff(None, "precious") }),
        );
        app.replaying = false;
        assert_eq!(app.modified_files()[0].added, 1);
        app.undo_last_turn();
        assert_eq!(read(&file), "precious");
        assert_eq!(last_toast(&app), "Undid 1 turn · 1 not restored");
        assert!(app.modified_files().is_empty());
    }

    #[test]
    fn messages_sent_into_a_turn_are_undone_with_it() {
        let (mut app, dir) = app_in_temp_dir();
        let file = dir.path().join("a.txt");
        say(&mut app, "one", false);
        agent_writes(&mut app, &file, "v1");
        say(&mut app, "use tabs", true);
        app.open_rewind_modal();
        let Some(ActiveModal::Rewind(modal)) = &app.modal else {
            panic!("no rewind modal");
        };
        assert_eq!(modal.entries.len(), 1);
        app.usage.context_used = 77;
        app.undo_last_turn();
        assert!(app.timeline.is_empty() && !file.exists());
        assert_eq!(app.composer.text(), "one\n\nuse tabs");
        assert_eq!(app.usage.context_used, 0);
    }

    #[test]
    fn only_a_message_fork_extension_enables_forking_at_a_message() {
        let caps = |fork: Value| -> AgentCapabilities {
            serde_json::from_value(json!({ "sessionCapabilities": { "fork": fork } })).unwrap()
        };
        assert!(!caps(json!({})).supports_fork_at_message());
        let extended = json!({ "_meta": { "jetbrains": { "air": { "fork": { "version": 1 } } } } });
        assert!(caps(extended).supports_fork_at_message());
    }

    #[tokio::test]
    async fn a_rewind_that_was_cut_off_is_repeated_after_reconnecting() {
        let (mut app, _dir) = app_in_temp_dir();
        app.profile.command = "/nonexistent".into();
        say(&mut app, "one", false);
        app.pending_action = Some(SessionAction::RewindNew {
            fallback_context: Some("one".into()),
        });
        app.pending_session_overrides = Some(SessionOverrides::default());
        app.on_disconnected("gone");
        app.reconnect();
        assert!(matches!(
            &app.pending_action,
            Some(SessionAction::RewindNew { fallback_context: Some(c) }) if c == "one"
        ));
        assert!(app.timeline.iter().any(starts_turn));
        assert!(app.pending_session_overrides.is_some());
    }

    #[test]
    fn an_empty_rewound_session_is_not_listed() {
        let (mut app, _dir) = app_in_temp_dir();
        let data = tempfile::tempdir().unwrap();
        app.store = AppStateStore::at(data.path().to_path_buf());
        app.on_session_opened(SessionOpened {
            kind: session::OpenedKind::Rewound,
            session_id: "s2".into(),
            ..Default::default()
        });
        assert!(app.store.load_session_records().is_empty());
        say(&mut app, "one", false);
        app.on_session_opened(SessionOpened {
            kind: session::OpenedKind::Rewound,
            session_id: "s3".into(),
            ..Default::default()
        });
        assert_eq!(app.store.load_session_records()[0].session_id, "s3");
    }
}
