//! Markdown export and clipboard copy.

use super::*;
use crate::ui::markdown::strip_ansi;

impl App {
    pub fn export_markdown(&mut self) {
        let name = export_file_name(self.session_id.as_deref());
        match std::fs::write(self.cwd.join(&name), self.conversation_markdown()) {
            Ok(()) => self.toast(format!("Exported to {name}"), false),
            Err(e) => self.toast(format!("Export failed: {e}"), true),
        }
    }

    fn conversation_markdown(&self) -> String {
        let mut sections = vec![
            format!(
                "# {}",
                self.session_title.as_deref().unwrap_or("ACP session")
            ),
            format!(
                "_Agent: {} · Session: {}_",
                self.agent_display_name(),
                self.session_id.as_deref().unwrap_or("-")
            ),
        ];
        for item in &self.timeline {
            match item {
                TimelineItem::UserMessage {
                    text,
                    attachments,
                    timestamp,
                    ..
                } => {
                    sections.push(format!("## User · {}", timestamp.format("%H:%M")));
                    sections.push(text.clone());
                    if !attachments.is_empty() {
                        sections.push(format!("Attached: {}", attachments.join(", ")));
                    }
                }
                TimelineItem::AssistantMessage {
                    text, timestamp, ..
                } => {
                    sections.push(format!("## Assistant · {}", timestamp.format("%H:%M")));
                    sections.push(text.clone());
                }
                TimelineItem::AssistantThought { text, .. } => {
                    sections.push(details("Thinking", text));
                }
                TimelineItem::ToolCall(card) => self.export_tool_call(card, &mut sections),
                TimelineItem::Notice {
                    title, description, ..
                } => {
                    sections.push(quote(title));
                    sections.extend(description.as_deref().map(quote));
                }
                TimelineItem::Compaction { status, .. } => {
                    sections.push(quote(&format!("Context compaction: {status}")));
                }
                TimelineItem::SubagentMessage {
                    subagent_title,
                    text,
                    to_subagent,
                    ..
                } => {
                    let direction = if *to_subagent { "to" } else { "from" };
                    sections.push(format!("**Message {direction} {subagent_title}**"));
                    sections.push(quote(text));
                }
                TimelineItem::SystemInfo { text, .. } => sections.push(quote(text)),
                TimelineItem::TurnSummary { .. } => {}
            }
        }
        if !self.plan.is_empty() {
            sections.push("## Plan".to_string());
            let entries: Vec<String> = self
                .plan
                .iter()
                .map(|e| {
                    let mark = if e.status == "completed" { "x" } else { " " };
                    format!("- [{mark}] {}", e.content)
                })
                .collect();
            sections.push(entries.join("\n"));
        }
        // Escape sequences from the agent would take effect again when the file is printed.
        strip_ansi(&sections.join("\n\n"))
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .chain(['\n'])
            .collect()
    }

    fn export_tool_call(&self, card: &ToolCallCard, sections: &mut Vec<String>) {
        sections.push(format!(
            "- **{}** {} — {}",
            card.kind_badge(),
            code_span(&card.title),
            card.status
        ));
        for d in &card.diffs {
            let path = self.rel_path(&d.path);
            let diff =
                similar::TextDiff::from_lines(d.old_text.as_deref().unwrap_or(""), &d.new_text)
                    .unified_diff()
                    .header(&path, &path)
                    .to_string();
            sections.push(details("Diff", &code_block("diff", &diff)));
        }
        for terminal in card
            .terminal_ids
            .iter()
            .filter_map(|id| self.terminals.get(id))
        {
            let output = format!("$ {}\n{}", terminal.command, terminal.output);
            sections.push(details("Command", &code_block("", &output)));
        }
        for output in &card.text_outputs {
            sections.push(details("Output", output));
        }
    }

    pub fn copy_to_clipboard(&mut self, text: &str, toast_msg: &str) {
        self.pending_osc52 = Some(base64::engine::general_purpose::STANDARD.encode(text));
        #[cfg(not(test))]
        spawn_system_clipboard_copy(text.to_string());
        self.toast(toast_msg, false);
        self.dirty = true;
    }

    pub fn copy_last_reply(&mut self) {
        let last = self.timeline.iter().rev().find_map(|item| match item {
            TimelineItem::AssistantMessage { text, .. } => Some(text.clone()),
            _ => None,
        });
        match last {
            Some(t) => self.copy_to_clipboard(&t, "Copied the last reply to the clipboard"),
            None => self.toast("No reply to copy", true),
        }
    }
}

fn export_file_name(session_id: Option<&str>) -> String {
    let id = match session_id {
        Some(id) => id
            .chars()
            .take(100)
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect(),
        None => chrono::Local::now().format("%Y%m%d-%H%M%S").to_string(),
    };
    format!("acp-session-{id}.md")
}

fn quote(text: &str) -> String {
    let lines: Vec<String> = text.trim().lines().map(|l| format!("> {l}")).collect();
    lines.join("\n")
}

fn details(summary: &str, body: &str) -> String {
    format!("<details><summary>{summary}</summary>\n\n{body}\n\n</details>")
}

fn longest_backtick_run(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

fn code_span(text: &str) -> String {
    let ticks = "`".repeat(longest_backtick_run(text) + 1);
    let text = text.replace('\n', " ");
    if ticks.len() == 1 {
        format!("`{text}`")
    } else {
        format!("{ticks} {text} {ticks}")
    }
}

fn code_block(lang: &str, code: &str) -> String {
    let ticks = "`".repeat((longest_backtick_run(code) + 1).max(3));
    format!("{ticks}{lang}\n{}\n{ticks}", code.trim_end())
}

#[cfg(not(test))]
fn spawn_system_clipboard_copy(text: String) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    std::thread::spawn(move || {
        let run_pipe = |cmd: &str, args: &[&str]| -> bool {
            let Ok(mut child) = Command::new(cmd)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return false;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            child.wait().is_ok_and(|s| s.success())
        };

        if std::env::var_os("TMUX").is_some() && !run_pipe("tmux", &["load-buffer", "-w", "-"]) {
            let _ = run_pipe("tmux", &["load-buffer", "-"]);
        }

        #[cfg(target_os = "macos")]
        let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
        #[cfg(target_os = "windows")]
        let candidates: &[(&str, &[&str])] = &[("clip", &[])];
        #[cfg(all(unix, not(target_os = "macos")))]
        let candidates: Vec<(&str, &[&str])> = {
            let mut v: Vec<(&str, &[&str])> = Vec::new();
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                v.push(("wl-copy", &[]));
            }
            if std::env::var_os("DISPLAY").is_some() {
                v.push(("xclip", &["-selection", "clipboard"]));
                v.push(("xsel", &["--clipboard", "--input"]));
            }
            if std::env::var_os("WSL_DISTRO_NAME").is_some()
                || std::env::var_os("WSL_INTEROP").is_some()
            {
                v.push(("clip.exe", &[]));
            }
            v
        };

        for (cmd, args) in candidates {
            if run_pipe(cmd, args) {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ToolDiffItem;
    use crate::test_support::*;

    #[test]
    fn file_names_differ_between_sessions() {
        assert_eq!(
            export_file_name(Some("session-1735360000/a")),
            "acp-session-session-1735360000_a.md"
        );
        assert_ne!(
            export_file_name(Some("session-1735360000")),
            export_file_name(Some("session-1735360999"))
        );
    }

    #[test]
    fn exports_details_without_escape_sequences() {
        let mut app = test_app();
        app.push_item(TimelineItem::ToolCall(ToolCallCard {
            tool_call_id: "t".into(),
            title: "Edit `a`\nnow".into(),
            name: None,
            kind: "edit".into(),
            status: "completed".into(),
            locations: Vec::new(),
            diffs: vec![ToolDiffItem {
                path: "a.md".into(),
                old_text: Some("```\n".into()),
                new_text: "````\n".into(),
            }],
            text_outputs: vec!["\x1b[31mdone\x07".into()],
            terminal_ids: Vec::new(),
            raw_input: None,
            raw_output: None,
            started_at: Instant::now(),
            duration_ms: None,
        }));
        app.push_item(TimelineItem::Notice {
            severity: "info".into(),
            title: "Title".into(),
            description: Some("two\nlines".into()),
        });
        let markdown = app.conversation_markdown();
        assert!(!markdown.contains(['\x1b', '\x07']));
        for part in [
            "- **EDIT** `` Edit `a` now `` — completed\n\n<details>",
            "`````diff\n--- a.md\n+++ a.md\n@@ -1 +1 @@\n-```\n+````\n`````\n",
            "\n\ndone\n\n</details>\n\n> Title\n\n> two\n> lines\n",
        ] {
            assert!(markdown.contains(part), "{part:?} is not in {markdown}");
        }
    }
}
