//! Opening pickers and modals, and applying what they select.

use super::*;

/// Longest part of an old prompt that the history picker shows.
const HISTORY_LABEL_CHARS: usize = 300;

impl App {
    pub fn open_history_picker(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let items: Vec<PickerEntry> = self
            .composer
            .history()
            .iter()
            .rev()
            .filter(|h| seen.insert(h.as_str()))
            .take(300)
            .map(|h| PickerEntry {
                id: h.clone(),
                label: h
                    .chars()
                    .take(HISTORY_LABEL_CHARS)
                    .collect::<String>()
                    .replace('\n', " ⏎ "),
                description: String::new(),
                badge: None,
                current: false,
            })
            .collect();
        if items.is_empty() {
            self.toast("No prompt history yet", false);
            return;
        }
        self.open_picker("Search prompt history", PickerKind::History, items);
        let draft = self.composer.text();
        if !draft.contains('\n') {
            self.prefill_picker(&draft);
        }
        self.completion = None;
    }

    /// Opens a picker with the current entry selected.
    fn open_picker(&mut self, title: &str, kind: PickerKind, items: Vec<PickerEntry>) {
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: title.to_string(),
            kind,
            query: String::new(),
            selected: items.iter().position(|i| i.current).unwrap_or(0),
            items,
        }));
    }

    pub(super) fn prefill_picker(&mut self, query: &str) {
        if let Some(ActiveModal::Picker(p)) = self.modal.as_mut()
            && !query.trim().is_empty()
        {
            p.query = query.trim().to_string();
            p.selected = 0;
        }
    }

    pub fn open_agent_picker(&mut self) {
        let items = self
            .profiles
            .iter()
            .map(|p| PickerEntry {
                id: p.id.clone(),
                label: p.id.clone(),
                description: p.command_line_display(),
                badge: Some(if p.available { "ready" } else { "not found" }.to_string()),
                current: p.id == self.profile.id,
            })
            .collect::<Vec<_>>();
        self.open_picker("Switch agent", PickerKind::Agent, items);
    }

    pub fn open_model_picker(&mut self) {
        let cur = self.current_model_id();
        let items: Vec<PickerEntry> = self
            .model_entries()
            .into_iter()
            .map(|(id, name, desc)| PickerEntry {
                current: Some(&id) == cur.as_ref(),
                description: desc.unwrap_or_default(),
                label: name,
                id,
                badge: None,
            })
            .collect();
        if items.is_empty() {
            self.toast("This agent does not expose models", true);
            return;
        }
        self.open_picker("Select model", PickerKind::Model, items);
    }

    pub fn open_mode_picker(&mut self) {
        let cur = self.current_mode_id();
        let items: Vec<PickerEntry> = self
            .mode_entries()
            .into_iter()
            .map(|(id, name, desc)| PickerEntry {
                current: Some(&id) == cur.as_ref(),
                description: desc.unwrap_or_default(),
                label: name,
                id,
                badge: None,
            })
            .collect();
        if items.is_empty() {
            self.toast("This agent does not expose modes", true);
            return;
        }
        self.open_picker("Select mode", PickerKind::Mode, items);
    }

    pub fn open_thinking_picker(&mut self) {
        let Some(opt) = self.thinking_option().cloned() else {
            self.toast(
                "The current model has no thinking / reasoning setting",
                true,
            );
            return;
        };
        if opt.is_boolean() {
            let next = !opt.current_bool().unwrap_or(false);
            self.set_thinking(&opt, next);
            return;
        }
        self.open_config_select_picker(&opt);
    }

    pub(super) fn set_thinking(&mut self, opt: &SessionConfigOption, on: bool) {
        if self.set_config_bool(opt.id.clone(), on) {
            let value = if on { "on" } else { "off" };
            self.toast(format!("{} → {value}", opt.name), false);
        }
    }

    pub(super) fn open_config_select_picker(&mut self, opt: &SessionConfigOption) {
        let cur = opt.current_str();
        let items: Vec<PickerEntry> = opt
            .options
            .flatten()
            .into_iter()
            .map(|o| PickerEntry {
                current: o.value == cur,
                id: o.value,
                label: o.name,
                description: o.description.unwrap_or_default(),
                badge: o.group_name,
            })
            .collect();
        let kind = PickerKind::ConfigSelect {
            config_id: opt.id.clone(),
        };
        self.open_picker(&opt.name, kind, items);
    }

    pub fn open_theme_picker(&mut self) {
        let items = Theme::all()
            .into_iter()
            .map(|t| PickerEntry {
                current: t.id == self.theme.id,
                id: t.id.to_string(),
                label: t.name.to_string(),
                description: if t.is_light { "light" } else { "dark" }.to_string(),
                badge: None,
            })
            .collect::<Vec<_>>();
        self.open_picker("Select theme", PickerKind::Theme, items);
    }

    pub fn open_auth_picker(&mut self) {
        let methods = self
            .init
            .as_ref()
            .map(|i| i.auth_methods.clone())
            .unwrap_or_default();
        if methods.is_empty() {
            self.toast("The agent advertises no authentication methods", true);
            return;
        }
        let items = methods
            .into_iter()
            .map(|m| PickerEntry {
                badge: Some(if m.is_terminal() { "terminal" } else { "agent" }.to_string()),
                id: m.id,
                label: m.name,
                description: m.description.unwrap_or_default(),
                current: false,
            })
            .collect();
        self.open_picker("Authenticate", PickerKind::AuthMethod, items);
    }

    pub fn open_config_modal(&mut self) {
        if self.config_options.is_empty() {
            self.toast("This agent exposes no session config options", true);
            return;
        }
        self.modal = Some(ActiveModal::Config(ConfigModalState { selected: 0 }));
    }

    pub fn open_sessions_modal(&mut self) {
        let caps = self.caps();
        if caps.supports_list_sessions()
            && let Some(client) = self.client.clone()
        {
            self.modal = Some(ActiveModal::Sessions(SessionPickerState {
                query: String::new(),
                sessions: Vec::new(),
                selected: 0,
                loading: true,
                confirm_delete: None,
            }));
            let tx = self.msg_tx.clone();
            let instance = self.connect_generation;
            let cwd = self.cwd.to_string_lossy().into_owned();
            tokio::spawn(async move {
                let mut all = Vec::new();
                let mut cursor: Option<String> = None;
                let mut error = None;
                for _ in 0..10 {
                    match client.list_sessions(Some(&cwd), cursor.as_deref()).await {
                        Ok(r) => {
                            all.extend(r.sessions);
                            cursor = r.next_cursor;
                            if cursor.is_none() {
                                break;
                            }
                        }
                        Err(e) => {
                            error = Some(e);
                            break;
                        }
                    }
                }
                all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                let _ = tx.send(AppMsg::SessionsListed {
                    instance,
                    sessions: all,
                    error,
                });
            });
            return;
        }
        if !caps.load_session && !caps.supports_resume_session() {
            self.toast("This agent cannot load or resume sessions", true);
            return;
        }
        let sessions = self
            .store
            .load_session_records()
            .into_iter()
            .filter(|r| r.agent_id == self.profile.id && r.cwd == self.cwd.to_string_lossy())
            .map(|r| SessionInfo {
                session_id: r.session_id,
                cwd: r.cwd,
                title: Some(r.title),
                updated_at: Some(r.updated_at),
            })
            .collect();
        self.modal = Some(ActiveModal::Sessions(SessionPickerState {
            query: String::new(),
            sessions,
            selected: 0,
            loading: false,
            confirm_delete: None,
        }));
    }

    pub fn palette_items(&self) -> Vec<PaletteItem> {
        let mut items = vec![
            pal(
                "New session",
                "Start a fresh conversation",
                Some("Ctrl+N"),
                "Session",
                PaletteAction::NewSession,
            ),
            pal(
                "Sessions",
                "Browse and resume earlier sessions",
                Some("Ctrl+S"),
                "Session",
                PaletteAction::OpenSessions,
            ),
            pal(
                "Fork session",
                "Branch the current conversation",
                None,
                "Session",
                PaletteAction::ForkSession,
            ),
            pal(
                "Undo last turn",
                "Revert last turn and edit its prompt",
                None,
                "Session",
                PaletteAction::UndoTurn,
            ),
            pal(
                "Rewind conversation",
                "Jump back to an earlier prompt to edit it",
                None,
                "Session",
                PaletteAction::OpenRewind,
            ),
            pal(
                "Switch agent",
                "Choose another ACP agent",
                Some("Ctrl+G"),
                "Agent",
                PaletteAction::OpenAgents,
            ),
            pal(
                "Select model",
                "Change the model",
                Some("Ctrl+L"),
                "Agent",
                PaletteAction::OpenModels,
            ),
            pal(
                "Select mode",
                "Change the session mode",
                Some("Shift+Tab"),
                "Agent",
                PaletteAction::OpenModes,
            ),
            pal(
                "Thinking level",
                "Change the reasoning effort",
                None,
                "Agent",
                PaletteAction::OpenThinking,
            ),
            pal(
                "Session config",
                "All agent config options",
                None,
                "Agent",
                PaletteAction::OpenConfig,
            ),
            pal(
                "Toggle auto-approve",
                "Grant tool permissions automatically",
                None,
                "Agent",
                PaletteAction::ToggleAutoApprove,
            ),
            pal(
                "Login",
                "Authenticate with the agent",
                None,
                "Agent",
                PaletteAction::Login,
            ),
            pal(
                "Logout",
                "Sign out of the agent",
                None,
                "Agent",
                PaletteAction::Logout,
            ),
            pal(
                "Reconnect",
                "Restart the agent process",
                None,
                "Agent",
                PaletteAction::Reconnect,
            ),
            pal(
                "Theme",
                "Change the color theme",
                None,
                "View",
                PaletteAction::OpenThemes,
            ),
            pal(
                "Toggle sidebar",
                "Show or hide the session sidebar",
                Some("Ctrl+B"),
                "View",
                PaletteAction::ToggleSidebar,
            ),
            pal(
                "Toggle thinking",
                "Expand or collapse finished thoughts",
                Some("Ctrl+T"),
                "View",
                PaletteAction::ToggleThoughts,
            ),
            pal(
                "Toggle tool details",
                "Expand or collapse tool outputs",
                Some("Ctrl+O"),
                "View",
                PaletteAction::ToggleExpandTools,
            ),
            pal(
                "Protocol log",
                "Show raw ACP traffic",
                Some("F12"),
                "View",
                PaletteAction::OpenLogs,
            ),
            pal(
                "Copy last reply",
                "Copy to clipboard (OSC 52)",
                None,
                "Edit",
                PaletteAction::CopyLastReply,
            ),
            pal(
                "Export Markdown",
                "Write the conversation to a file",
                None,
                "Edit",
                PaletteAction::ExportMarkdown,
            ),
            pal(
                "Clear timeline",
                "Clear the visible messages",
                None,
                "Edit",
                PaletteAction::ClearTimeline,
            ),
            pal(
                "Keyboard shortcuts",
                "Show all keybindings",
                Some("F1"),
                "Help",
                PaletteAction::OpenHelp,
            ),
            pal(
                "Quit",
                "Exit ACP TUI",
                Some("Ctrl+D"),
                "App",
                PaletteAction::Quit,
            ),
        ];
        for c in &self.agent_commands {
            items.push(PaletteItem {
                title: format!("/{}", c.name),
                subtitle: c.description.clone(),
                shortcut: None,
                category: "Agent command".to_string(),
                action: PaletteAction::SlashPrompt(c.name.clone()),
            });
        }
        items
    }

    pub(super) fn open_palette(&mut self) {
        self.modal = Some(ActiveModal::CommandPalette(PaletteModalState {
            query: String::new(),
            items: self.palette_items(),
            selected: 0,
        }));
        self.completion = None;
    }

    pub(super) fn open_help(&mut self) {
        self.modal = Some(ActiveModal::Help(HelpModalState { scroll: 0 }));
    }

    pub(super) fn open_logs(&mut self) {
        self.modal = Some(ActiveModal::Logs(LogsModalState {
            scroll: 0,
            filter: String::new(),
        }));
    }

    pub(super) fn run_palette_action(&mut self, action: PaletteAction) {
        match action {
            PaletteAction::NewSession => self.open_session(SessionAction::New),
            PaletteAction::OpenSessions => self.open_sessions_modal(),
            PaletteAction::ForkSession => self.fork_session(),
            PaletteAction::UndoTurn => self.undo_last_turn(),
            PaletteAction::OpenRewind => self.open_rewind_modal(),
            PaletteAction::OpenAgents => self.open_agent_picker(),
            PaletteAction::OpenModels => self.open_model_picker(),
            PaletteAction::OpenModes => self.open_mode_picker(),
            PaletteAction::OpenThinking => self.open_thinking_picker(),
            PaletteAction::OpenConfig => self.open_config_modal(),
            PaletteAction::OpenThemes => self.open_theme_picker(),
            PaletteAction::OpenLogs => self.open_logs(),
            PaletteAction::OpenHelp => self.open_help(),
            PaletteAction::ToggleSidebar => self.toggle_sidebar(),
            PaletteAction::ToggleThoughts => self.toggle_thoughts(),
            PaletteAction::ToggleExpandTools => self.toggle_expand(),
            PaletteAction::ToggleAutoApprove => self.toggle_auto_approve(),
            PaletteAction::CopyLastReply => self.copy_last_reply(),
            PaletteAction::ExportMarkdown => self.export_markdown(),
            PaletteAction::ClearTimeline => self.clear_timeline(),
            PaletteAction::Login => self.open_auth_picker(),
            PaletteAction::Logout => self.logout(),
            PaletteAction::Reconnect => self.reconnect(),
            PaletteAction::Quit => self.should_quit = true,
            PaletteAction::SlashPrompt(name) => {
                let has_hint = self
                    .agent_commands
                    .iter()
                    .find(|c| c.name == name)
                    .is_some_and(|c| c.hint.is_some());
                if has_hint {
                    self.composer.replace_text(&format!("/{name} "));
                } else {
                    self.submit_prompt(format!("/{name}").into());
                }
            }
        }
    }

    pub(super) fn apply_picker(&mut self, kind: PickerKind, id: String, label: String) {
        match kind {
            PickerKind::Agent => self.switch_agent(&id),
            PickerKind::Model => self.apply_model(&id),
            PickerKind::Mode => self.apply_mode(&id),
            PickerKind::ConfigSelect { config_id } => {
                let name = self
                    .config_options
                    .iter()
                    .find(|o| o.id == config_id)
                    .map(|o| o.name.clone())
                    .unwrap_or_else(|| config_id.clone());
                if self.set_config_select(config_id, id) {
                    self.toast(format!("{name} → {label}"), false);
                }
            }
            PickerKind::Theme => self.set_theme(&id),
            PickerKind::AuthMethod => self.start_auth(&id),
            PickerKind::History => {
                self.composer.replace_text(&id);
                self.refresh_completion();
            }
        }
    }
}

fn pal(
    title: &str,
    subtitle: &str,
    shortcut: Option<&str>,
    category: &str,
    action: PaletteAction,
) -> PaletteItem {
    PaletteItem {
        title: title.to_string(),
        subtitle: subtitle.to_string(),
        shortcut: shortcut.map(String::from),
        category: category.to_string(),
        action,
    }
}

/// The entry whose id or name equals `query` (case-insensitive), or the only entry that contains it.
pub(super) fn exact_match(
    entries: &[(String, String, Option<String>)],
    query: &str,
) -> Option<String> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if let Some((id, _, _)) = entries
        .iter()
        .find(|(id, name, _)| id.eq_ignore_ascii_case(q) || name.eq_ignore_ascii_case(q))
    {
        return Some(id.clone());
    }
    let ql = q.to_lowercase();
    let mut hits = entries.iter().filter(|(id, name, _)| {
        id.to_lowercase().contains(&ql) || name.to_lowercase().contains(&ql)
    });
    match (hits.next(), hits.next()) {
        (Some((id, _, _)), None) => Some(id.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn history_search_keeps_the_newest_first() {
        let mut app = test_app();
        for prompt in ["fix a", "other", "please fix\nthe login"] {
            app.composer.record_history(prompt);
        }
        app.composer.set_text("draft");
        app.handle_key(ctrl('r'));
        app.handle_key(ctrl('u'));
        type_text(&mut app, "FIX");
        let Some(ActiveModal::Picker(p)) = &app.modal else {
            panic!("no picker");
        };
        let found: Vec<&str> = p
            .filtered_indices()
            .into_iter()
            .map(|i| p.items[i].label.as_str())
            .collect();
        assert_eq!(found, ["please fix ⏎ the login", "fix a"]);

        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.composer.text(), "please fix\nthe login");
        app.handle_key(ctrl('z'));
        assert_eq!(app.composer.text(), "draft");
    }

    #[test]
    fn agent_commands_from_the_palette_keep_the_draft() {
        let mut app = test_app();
        for (name, hint) in [("compact", None), ("review", Some("branch".to_string()))] {
            app.agent_commands.push(SlashCommandDef {
                name: name.into(),
                description: String::new(),
                hint,
                is_builtin_ui: false,
            });
        }
        app.composer.set_text("draft");
        app.run_palette_action(PaletteAction::SlashPrompt("compact".into()));
        assert_eq!(app.queued, [Prompt::from("/compact")]);
        assert_eq!(app.composer.text(), "draft");

        app.run_palette_action(PaletteAction::SlashPrompt("review".into()));
        assert_eq!(app.composer.text(), "/review ");
        app.handle_key(ctrl('z'));
        assert_eq!(app.composer.text(), "draft");
    }
}
