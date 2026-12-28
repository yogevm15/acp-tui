//! Markdown export and clipboard copy.

use super::*;

impl App {
    pub fn export_markdown(&mut self) {
        let mut out = String::new();
        out.push_str(&format!(
            "# {}\n\n_Agent: {} · Session: {}_\n\n",
            self.session_title.as_deref().unwrap_or("ACP session"),
            self.agent_display_name(),
            self.session_id.as_deref().unwrap_or("-")
        ));
        for item in &self.timeline {
            match item {
                TimelineItem::UserMessage {
                    text, timestamp, ..
                } => {
                    out.push_str(&format!(
                        "## User · {}\n\n{text}\n\n",
                        timestamp.format("%H:%M")
                    ));
                }
                TimelineItem::AssistantMessage {
                    text, timestamp, ..
                } => {
                    out.push_str(&format!(
                        "## Assistant · {}\n\n{text}\n\n",
                        timestamp.format("%H:%M")
                    ));
                }
                TimelineItem::AssistantThought { text, .. } => {
                    out.push_str(&format!(
                        "<details><summary>Thinking</summary>\n\n{text}\n\n</details>\n\n"
                    ));
                }
                TimelineItem::ToolCall(card) => {
                    out.push_str(&format!(
                        "- **{}** `{}` — {}\n",
                        card.kind_badge(),
                        card.title,
                        card.status
                    ));
                }
                TimelineItem::Notice { title, .. } => out.push_str(&format!("> {title}\n\n")),
                TimelineItem::SystemInfo { text, .. } => out.push_str(&format!("> {text}\n\n")),
                _ => {}
            }
        }
        let name = format!(
            "acp-session-{}.md",
            self.session_id
                .as_deref()
                .map(short_id)
                .unwrap_or_else(|| "export".to_string())
        );
        let path = self.cwd.join(&name);
        match std::fs::write(&path, out) {
            Ok(()) => self.toast(format!("Exported to {name}"), false),
            Err(e) => self.toast(format!("Export failed: {e}"), true),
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

#[cfg(not(test))]
pub(super) fn spawn_system_clipboard_copy(text: String) {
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
