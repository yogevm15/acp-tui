//! `session/update` notifications applied to the timeline, tools, plan and subagents.

use super::*;

impl App {
    /// Applies an update for the current session or for one of its subagents.
    pub(super) fn on_session_update(&mut self, n: SessionNotification) {
        if self.session_id.as_ref() == Some(&n.session_id) {
            self.apply_session_update(n);
        } else {
            self.route_foreign_update(n);
        }
    }

    /// Updates for sessions other than the current one: subagent children are summarized in the sidebar.
    pub(super) fn route_foreign_update(&mut self, n: SessionNotification) {
        let Some(sub) = self
            .subagents
            .iter_mut()
            .find(|s| s.session_id == n.session_id)
        else {
            return;
        };
        match n.update {
            SessionUpdate::ToolCall(t) => {
                sub.tool_count += 1;
                sub.activity = Some(t.title);
            }
            SessionUpdate::ToolCallUpdate(t) => {
                if let Some(title) = t.title {
                    sub.activity = Some(title);
                }
            }
            SessionUpdate::AgentThoughtChunk(_) => sub.activity = Some("thinking…".to_string()),
            SessionUpdate::AgentMessageChunk(_) => sub.activity = Some("writing…".to_string()),
            _ => {}
        }
    }

    pub fn apply_session_update(&mut self, n: SessionNotification) {
        match n.update {
            SessionUpdate::UserMessageChunk(c) => {
                if self.busy && !self.replaying {
                    return;
                }
                let text = c.content.as_display_text();
                if text.is_empty() {
                    return;
                }
                let replaying = self.replaying;
                let last = self.timeline.len().checked_sub(1);
                let mut appended = false;
                if let Some(idx) = last
                    && let TimelineItem::UserMessage { id, text: t, .. } = &mut self.timeline[idx]
                    && c.message_id.as_deref().map_or(replaying, |m| m == id)
                {
                    let named_session =
                        self.session_title.as_deref() == Some(&title_from_prompt(t));
                    t.push_str(&text);
                    if named_session {
                        self.session_title = Some(title_from_prompt(t));
                    }
                    appended = true;
                }
                if appended {
                    self.touch(last.unwrap_or(0));
                } else {
                    if self.session_title.is_none() {
                        self.session_title = Some(title_from_prompt(&text));
                    }
                    self.push_item(TimelineItem::UserMessage {
                        id: c
                            .message_id
                            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                        text,
                        attachments: Vec::new(),
                        timestamp: chrono::Local::now(),
                        steered: false,
                    });
                }
            }
            SessionUpdate::AgentMessageChunk(c) => {
                let text = c.content.as_display_text();
                if text.is_empty() {
                    return;
                }
                if self.busy && !self.replaying {
                    self.turn_gen.on_chunk(text.chars().count(), Instant::now());
                }
                let last = self.timeline.len().checked_sub(1);
                let mut appended = false;
                if let Some(idx) = last
                    && let TimelineItem::AssistantMessage { id, text: t, .. } =
                        &mut self.timeline[idx]
                    && (c.message_id.is_none() || id.is_none() || *id == c.message_id)
                {
                    t.push_str(&text);
                    appended = true;
                }
                if appended {
                    self.touch(last.unwrap_or(0));
                } else {
                    self.push_item(TimelineItem::AssistantMessage {
                        id: c.message_id,
                        text,
                        timestamp: chrono::Local::now(),
                    });
                }
            }
            SessionUpdate::AgentThoughtChunk(c) => {
                let text = c.content.as_display_text();
                if text.is_empty() {
                    return;
                }
                if self.busy && !self.replaying {
                    self.turn_gen.on_chunk(text.chars().count(), Instant::now());
                }
                let last = self.timeline.len().checked_sub(1);
                let mut appended = false;
                if let Some(idx) = last
                    && let TimelineItem::AssistantThought { id, text: t } = &mut self.timeline[idx]
                    && (c.message_id.is_none() || id.is_none() || *id == c.message_id)
                {
                    t.push_str(&text);
                    appended = true;
                }
                if appended {
                    self.touch(last.unwrap_or(0));
                } else {
                    self.push_item(TimelineItem::AssistantThought {
                        id: c.message_id,
                        text,
                    });
                }
            }
            SessionUpdate::ToolCall(ev) => {
                let existed = self.tool_index.contains_key(&ev.tool_call_id);
                if self.busy && !self.replaying {
                    let already_done = matches!(
                        ev.status.as_deref(),
                        Some("completed" | "failed" | "cancelled")
                    );
                    if !existed && already_done {
                        self.turn_gen.pause_at_last_chunk(Instant::now());
                    } else {
                        self.turn_gen.pause(Instant::now());
                    }
                }
                let idx = self.ensure_tool(&ev.tool_call_id);
                self.apply_tool_fields(
                    idx,
                    Some(ev.title),
                    ev.name,
                    ev.kind,
                    ev.status,
                    Some(ev.content),
                    Some(ev.locations),
                    ev.raw_input,
                    ev.raw_output,
                    ev.meta,
                );
            }
            SessionUpdate::ToolCallUpdate(ev) => {
                let idx = self.ensure_tool(&ev.tool_call_id);
                self.apply_tool_fields(
                    idx,
                    ev.title,
                    ev.name,
                    ev.kind,
                    ev.status,
                    ev.content,
                    ev.locations,
                    ev.raw_input,
                    ev.raw_output,
                    ev.meta,
                );
            }
            SessionUpdate::Plan(p) => {
                update_plan_entries(&mut self.plan, p.entries);
                self.plan_markdown = None;
            }
            SessionUpdate::PlanUpdate(p) => match p.plan {
                PlanUpdateContent::Items { entries, .. } => {
                    self.plan = entries;
                    self.plan_markdown = None;
                }
                PlanUpdateContent::Markdown { content, .. } => {
                    self.plan_markdown = Some(content);
                }
                PlanUpdateContent::File { uri, .. } => {
                    self.plan_markdown = Some(format!("Plan file: {uri}"));
                }
                PlanUpdateContent::Unknown => {}
            },
            SessionUpdate::PlanRemoved => {
                self.plan.clear();
                self.plan_markdown = None;
            }
            SessionUpdate::AvailableCommandsUpdate { available_commands } => {
                self.agent_commands = available_commands
                    .iter()
                    .map(SlashCommandDef::from_acp)
                    .collect();
                self.refresh_completion();
            }
            SessionUpdate::CurrentModeUpdate { current_mode_id } => {
                if let Some(m) = self.modes.as_mut() {
                    m.current_mode_id = current_mode_id.clone();
                }
                if let Some(opt) = self
                    .config_options
                    .iter_mut()
                    .find(|o| o.category.as_deref() == Some("mode") || o.id == "mode")
                {
                    opt.current_value = Value::String(current_mode_id.clone());
                }
            }
            SessionUpdate::ConfigOptionUpdate { config_options } => {
                if !config_options.is_empty() {
                    self.config_options = config_options;
                }
            }
            SessionUpdate::SessionInfoUpdate(info) => {
                if let Some(t) = info.title.filter(|t| !t.trim().is_empty()) {
                    self.session_title = Some(t.clone());
                    if let Some(sid) = self.session_id.clone() {
                        self.store.upsert_session_record(
                            &self.profile.id,
                            &sid,
                            &self.cwd.to_string_lossy(),
                            &t,
                        );
                    }
                }
            }
            SessionUpdate::UsageUpdate(u) => {
                self.usage.context_used = u.used;
                self.usage.context_size = u.size;
                if u.cost.is_some() {
                    self.usage.cost = u.cost;
                }
            }
            SessionUpdate::Notice(notice) => {
                if !self.replaying {
                    self.toast(notice.title.clone(), notice.severity == "error");
                }
                self.push_item(TimelineItem::Notice {
                    severity: notice.severity,
                    title: notice.title,
                    description: notice.description,
                });
            }
            SessionUpdate::CompactionUpdate(c) => {
                let summary_text = c.summary.as_ref().map(|blocks| {
                    blocks
                        .iter()
                        .map(ContentBlock::as_display_text)
                        .collect::<Vec<_>>()
                        .join("")
                });
                let found = self.timeline.iter().position(|item| {
                    matches!(item, TimelineItem::Compaction { compaction_id, .. } if *compaction_id == c.compaction_id)
                });
                if let Some(idx) = found {
                    if let TimelineItem::Compaction {
                        status,
                        summary,
                        error,
                        ..
                    } = &mut self.timeline[idx]
                    {
                        *status = c.status;
                        if let Some(s) = summary_text {
                            *summary = s;
                        }
                        if c.error.is_some() {
                            *error = c.error;
                        }
                    }
                    self.touch(idx);
                } else {
                    self.push_item(TimelineItem::Compaction {
                        compaction_id: c.compaction_id,
                        status: c.status,
                        summary: summary_text.unwrap_or_default(),
                        error: c.error,
                    });
                }
            }
            SessionUpdate::CompactionSummaryChunk {
                compaction_id,
                content,
            } => {
                let text = content.as_display_text();
                let found = self.timeline.iter().position(|item| {
                    matches!(item, TimelineItem::Compaction { compaction_id: cid, .. } if *cid == compaction_id)
                });
                if let Some(idx) = found {
                    if let TimelineItem::Compaction { summary, .. } = &mut self.timeline[idx] {
                        summary.push_str(&text);
                    }
                    self.touch(idx);
                } else {
                    self.push_item(TimelineItem::Compaction {
                        compaction_id,
                        status: "in_progress".to_string(),
                        summary: text,
                        error: None,
                    });
                }
            }
            SessionUpdate::SubagentUpdate(s) => {
                let (label, running) = s
                    .state
                    .as_ref()
                    .map(subagent_state_label)
                    .unwrap_or_else(|| ("running".to_string(), true));
                if let Some(existing) = self
                    .subagents
                    .iter_mut()
                    .find(|x| x.session_id == s.session_id)
                {
                    if let Some(t) = s.title {
                        existing.title = t;
                    }
                    if s.description.is_some() {
                        existing.description = s.description;
                    }
                    if s.state.is_some() {
                        existing.state_label = label;
                        existing.is_running = running;
                    }
                } else {
                    self.subagents.push(SubagentSummary {
                        session_id: s.session_id,
                        title: s.title.unwrap_or_else(|| "Subagent".to_string()),
                        description: s.description,
                        state_label: label,
                        is_running: running,
                        activity: None,
                        tool_count: 0,
                    });
                }
            }
            SessionUpdate::SessionMessage(m) => {
                let text = m
                    .content
                    .unwrap_or_default()
                    .iter()
                    .map(ContentBlock::as_display_text)
                    .collect::<Vec<_>>()
                    .join("");
                self.upsert_subagent_message(
                    m.message_id,
                    m.sender_session_id,
                    m.recipient_session_id,
                    text,
                    true,
                );
            }
            SessionUpdate::SessionMessageChunk(m) => {
                let text = m.content.as_display_text();
                self.upsert_subagent_message(
                    m.message_id,
                    m.sender_session_id,
                    m.recipient_session_id,
                    text,
                    false,
                );
            }
            SessionUpdate::Unknown => {}
        }
    }

    pub(super) fn upsert_subagent_message(
        &mut self,
        message_id: String,
        sender: Option<String>,
        recipient: Option<String>,
        text: String,
        replace: bool,
    ) {
        let found = self.timeline.iter().position(|item| {
            matches!(item, TimelineItem::SubagentMessage { message_id: mid, .. } if *mid == message_id)
        });
        if let Some(idx) = found {
            if let TimelineItem::SubagentMessage { text: t, .. } = &mut self.timeline[idx] {
                if replace {
                    *t = text;
                } else {
                    t.push_str(&text);
                }
            }
            self.touch(idx);
            return;
        }
        let to_subagent = sender.as_deref() == self.session_id.as_deref();
        let other = if to_subagent { recipient } else { sender };
        let title = other
            .as_ref()
            .and_then(|sid| self.subagents.iter().find(|s| s.session_id == *sid))
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "Subagent".to_string());
        self.push_item(TimelineItem::SubagentMessage {
            message_id,
            subagent_title: title,
            text,
            to_subagent,
        });
    }

    pub(super) fn ensure_tool(&mut self, id: &str) -> usize {
        if let Some(&i) = self.tool_index.get(id) {
            return i;
        }
        let card = ToolCallCard {
            tool_call_id: id.to_string(),
            title: String::new(),
            name: None,
            kind: "other".to_string(),
            status: "pending".to_string(),
            locations: Vec::new(),
            diffs: Vec::new(),
            text_outputs: Vec::new(),
            terminal_ids: Vec::new(),
            raw_input: None,
            raw_output: None,
            started_at: Instant::now(),
            duration_ms: None,
        };
        let idx = self.push_item(TimelineItem::ToolCall(card));
        self.tool_index.insert(id.to_string(), idx);
        idx
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_tool_fields(
        &mut self,
        idx: usize,
        title: Option<String>,
        name: Option<String>,
        kind: Option<String>,
        status: Option<String>,
        content: Option<Vec<ToolCallContent>>,
        locations: Option<Vec<ToolCallLocation>>,
        raw_input: Option<Value>,
        raw_output: Option<Value>,
        meta: Option<Value>,
    ) {
        let mut new_terminals: Vec<String> = Vec::new();
        let (command_hint, was_running) = {
            let TimelineItem::ToolCall(card) = &mut self.timeline[idx] else {
                return;
            };
            let was_running = card.is_running();
            if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
                card.title = t;
            }
            if name.is_some() {
                card.name = name;
            }
            if let Some(k) = kind {
                card.kind = k;
            }
            if let Some(s) = status {
                card.status = s;
                if !card.is_running() && card.duration_ms.is_none() {
                    card.duration_ms = Some(card.started_at.elapsed().as_millis());
                }
            }
            if let Some(locs) = locations {
                card.locations = locs;
            }
            if raw_input.is_some() {
                card.raw_input = raw_input;
            }
            if raw_output.is_some() {
                card.raw_output = raw_output;
            }
            if let Some(items) = content {
                card.diffs.clear();
                card.text_outputs.clear();
                card.terminal_ids.clear();
                for item in items {
                    match item {
                        ToolCallContent::Content { content } => {
                            let t = content.as_display_text();
                            if !t.trim().is_empty() {
                                card.text_outputs.push(t);
                            }
                        }
                        ToolCallContent::Diff {
                            path,
                            old_text,
                            new_text,
                        } => card.diffs.push(ToolDiffItem {
                            path,
                            old_text,
                            new_text,
                        }),
                        ToolCallContent::Terminal { terminal_id } => {
                            new_terminals.push(terminal_id.clone());
                            card.terminal_ids.push(terminal_id);
                        }
                        ToolCallContent::Unknown => {}
                    }
                }
            }
            if card.title.is_empty() {
                card.title = card
                    .raw_input
                    .as_ref()
                    .and_then(|r| r.get("command").and_then(|c| c.as_str()))
                    .map(String::from)
                    .or_else(|| card.name.clone())
                    .unwrap_or_else(|| "Tool call".to_string());
            }
            let cmd = card
                .raw_input
                .as_ref()
                .and_then(|r| r.get("command").and_then(|c| c.as_str()))
                .map(String::from)
                .unwrap_or_else(|| card.title.clone());
            (cmd, was_running)
        };
        self.track_file_edits(idx, was_running);

        for tid in new_terminals {
            self.terminal_owner.insert(tid, idx);
        }
        if let Some(m) = meta {
            self.apply_terminal_meta(idx, &m, &command_hint);
        }
        self.touch(idx);
    }

    /// Tells the undo log about the files a tool call is going to change or has changed.
    fn track_file_edits(&mut self, idx: usize, was_running: bool) {
        let TimelineItem::ToolCall(card) = &self.timeline[idx] else {
            return;
        };
        let resolve = |path: &str| normalize_fs_path(path, &self.cwd);
        let diffs: Vec<(PathBuf, &ToolDiffItem)> =
            card.diffs.iter().map(|d| (resolve(&d.path), d)).collect();
        let completed = card.status == "completed";
        match (card.is_running(), self.replaying) {
            (true, false) => {
                let mut paths: Vec<PathBuf> = diffs.into_iter().map(|(path, _)| path).collect();
                if matches!(card.kind.as_str(), "edit" | "delete" | "move") {
                    paths.extend(card.locations.iter().map(|l| resolve(&l.path)));
                }
                self.undo_log
                    .watch(&card.tool_call_id, card.kind == "move", paths);
            }
            (false, true) if completed && was_running => self.undo_log.note_replayed(&diffs),
            (false, false) if was_running => {
                self.undo_log
                    .finish_tool(&card.tool_call_id, completed, &diffs);
            }
            _ => {}
        }
    }

    /// Zed-style `_meta.terminal_info` / `terminal_output` / `terminal_exit` tool-call extensions.
    pub(super) fn apply_terminal_meta(&mut self, idx: usize, meta: &Value, command: &str) {
        let ensure = |terminals: &mut HashMap<String, TerminalSnapshot>, tid: &str| {
            terminals
                .entry(tid.to_string())
                .or_insert_with(|| TerminalSnapshot {
                    terminal_id: tid.to_string(),
                    command: command.to_string(),
                    cwd: String::new(),
                    output: String::new(),
                    truncated: false,
                    exit_status: None,
                });
        };
        let mut owned: Vec<String> = Vec::new();
        if let Some(info) = meta.get("terminal_info")
            && let Some(tid) = info.get("terminal_id").and_then(|t| t.as_str())
        {
            ensure(&mut self.terminals, tid);
            if let (Some(cwd), Some(t)) = (
                info.get("cwd").and_then(|c| c.as_str()),
                self.terminals.get_mut(tid),
            ) {
                t.cwd = cwd.to_string();
            }
            owned.push(tid.to_string());
        }
        for key in ["terminal_output", "terminal_output_delta"] {
            if let Some(out) = meta.get(key)
                && let Some(tid) = out.get("terminal_id").and_then(|t| t.as_str())
            {
                ensure(&mut self.terminals, tid);
                if let (Some(data), Some(t)) = (
                    out.get("data").and_then(|d| d.as_str()),
                    self.terminals.get_mut(tid),
                ) {
                    t.output.push_str(data);
                }
                owned.push(tid.to_string());
            }
        }
        if let Some(exit) = meta.get("terminal_exit")
            && let Some(tid) = exit.get("terminal_id").and_then(|t| t.as_str())
        {
            ensure(&mut self.terminals, tid);
            if let Some(t) = self.terminals.get_mut(tid) {
                t.exit_status = Some(TerminalExitStatus {
                    exit_code: exit
                        .get("exit_code")
                        .and_then(|c| c.as_i64())
                        .map(|c| c as i32),
                    signal: exit
                        .get("signal")
                        .and_then(|s| s.as_str())
                        .map(String::from),
                });
            }
            owned.push(tid.to_string());
        }
        for tid in owned {
            self.terminal_owner.insert(tid.clone(), idx);
            if let TimelineItem::ToolCall(card) = &mut self.timeline[idx]
                && !card.terminal_ids.contains(&tid)
            {
                card.terminal_ids.push(tid);
            }
        }
    }
}

pub(super) fn subagent_state_label(state: &Value) -> (String, bool) {
    let s = state
        .get("state")
        .and_then(|s| s.as_str())
        .unwrap_or("unknown");
    match s {
        "running" => ("running".to_string(), true),
        "idle" => {
            let reason = state
                .get("stopReason")
                .and_then(|r| r.as_str())
                .unwrap_or("end_turn");
            let label = match reason {
                "end_turn" => "done",
                "cancelled" => "cancelled",
                "error" => "failed",
                other => other,
            };
            (label.to_string(), false)
        }
        "requires_action" => ("needs input".to_string(), true),
        other => (other.to_string(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use serde_json::json;

    #[test]
    fn a_replayed_session_is_named_after_its_whole_first_message() {
        let mut app = test_app();
        app.replaying = true;
        for (kind, text) in [
            ("user_message_chunk", "Fix the "),
            ("user_message_chunk", "parser"),
            ("agent_message_chunk", "Done"),
            ("user_message_chunk", "Thanks"),
        ] {
            app.apply_session_update(SessionNotification {
                session_id: "s".into(),
                update: SessionUpdate::from_value(json!({
                    "sessionUpdate": kind,
                    "content": { "type": "text", "text": text },
                })),
            });
        }
        assert_eq!(app.timeline.len(), 3);
        assert_eq!(app.session_title.as_deref(), Some("Fix the parser"));
    }
}
