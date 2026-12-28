//! Opening pickers and modals, and applying what they select.

use super::*;

impl App {
    pub fn open_history_picker(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let items: Vec<PickerEntry> = self
            .composer
            .history()
            .iter()
            .rev()
            .filter(|h| seen.insert((*h).clone()))
            .take(300)
            .map(|h| PickerEntry {
                id: h.clone(),
                label: h.replace('\n', " ⏎ "),
                description: String::new(),
                badge: None,
                current: false,
            })
            .collect();
        if items.is_empty() {
            self.toast("No prompt history yet", false);
            return;
        }
        let query = self.composer.text();
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: "Search prompt history".to_string(),
            kind: PickerKind::History,
            query: if query.contains('\n') {
                String::new()
            } else {
                query
            },
            items,
            selected: 0,
        }));
        self.completion = None;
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
        let selected = items.iter().position(|i| i.current).unwrap_or(0);
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: "Switch agent".to_string(),
            kind: PickerKind::Agent,
            query: String::new(),
            items,
            selected,
        }));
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
        let selected = items.iter().position(|i| i.current).unwrap_or(0);
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: "Select model".to_string(),
            kind: PickerKind::Model,
            query: String::new(),
            items,
            selected,
        }));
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
        let selected = items.iter().position(|i| i.current).unwrap_or(0);
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: "Select mode".to_string(),
            kind: PickerKind::Mode,
            query: String::new(),
            items,
            selected,
        }));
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
            self.set_config_bool(opt.id.clone(), next);
            self.toast(
                format!("{}: {}", opt.name, if next { "on" } else { "off" }),
                false,
            );
            return;
        }
        self.open_config_select_picker(&opt);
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
        let selected = items.iter().position(|i| i.current).unwrap_or(0);
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: opt.name.clone(),
            kind: PickerKind::ConfigSelect {
                config_id: opt.id.clone(),
            },
            query: String::new(),
            items,
            selected,
        }));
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
        let selected = items.iter().position(|i| i.current).unwrap_or(0);
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: "Select theme".to_string(),
            kind: PickerKind::Theme,
            query: String::new(),
            items,
            selected,
        }));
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
        self.modal = Some(ActiveModal::Picker(PickerModalState {
            title: "Authenticate".to_string(),
            kind: PickerKind::AuthMethod,
            query: String::new(),
            items,
            selected: 0,
        }));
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
            }));
            let tx = self.session_sender();
            let cwd = self.cwd.to_string_lossy().into_owned();
            tokio::spawn(async move {
                let mut all = Vec::new();
                let mut cursor: Option<String> = None;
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
                            tx.send(AppMsg::Error(format!(
                                "session/list failed: {}",
                                e.user_message()
                            )));
                            break;
                        }
                    }
                }
                all.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                tx.send(AppMsg::SessionsListed(all));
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
                additional_directories: Vec::new(),
                title: Some(r.title),
                updated_at: Some(r.updated_at),
            })
            .collect();
        self.modal = Some(ActiveModal::Sessions(SessionPickerState {
            query: String::new(),
            sessions,
            selected: 0,
            loading: false,
        }));
    }

    pub fn palette_items(&self) -> Vec<PaletteItem> {
        let mut items = vec![
            pal(
                "new",
                "New session",
                "Start a fresh conversation",
                Some("Ctrl+N"),
                "Session",
                PaletteAction::NewSession,
            ),
            pal(
                "sessions",
                "Sessions",
                "Browse and resume earlier sessions",
                Some("Ctrl+S"),
                "Session",
                PaletteAction::OpenSessions,
            ),
            pal(
                "fork",
                "Fork session",
                "Branch the current conversation",
                None,
                "Session",
                PaletteAction::ForkSession,
            ),
            pal(
                "undo",
                "Undo last turn",
                "Revert last turn and edit its prompt",
                None,
                "Session",
                PaletteAction::UndoTurn,
            ),
            pal(
                "rewind",
                "Rewind conversation",
                "Jump back to an earlier prompt to edit it",
                None,
                "Session",
                PaletteAction::OpenRewind,
            ),
            pal(
                "agent",
                "Switch agent",
                "Choose another ACP agent",
                Some("Ctrl+G"),
                "Agent",
                PaletteAction::OpenAgents,
            ),
            pal(
                "model",
                "Select model",
                "Change the model",
                Some("Ctrl+L"),
                "Agent",
                PaletteAction::OpenModels,
            ),
            pal(
                "mode",
                "Select mode",
                "Change the session mode",
                Some("Shift+Tab"),
                "Agent",
                PaletteAction::OpenModes,
            ),
            pal(
                "thinking",
                "Thinking level",
                "Change the reasoning effort",
                None,
                "Agent",
                PaletteAction::OpenThinking,
            ),
            pal(
                "config",
                "Session config",
                "All agent config options",
                None,
                "Agent",
                PaletteAction::OpenConfig,
            ),
            pal(
                "yolo",
                "Toggle auto-approve",
                "Grant tool permissions automatically",
                None,
                "Agent",
                PaletteAction::ToggleAutoApprove,
            ),
            pal(
                "login",
                "Login",
                "Authenticate with the agent",
                None,
                "Agent",
                PaletteAction::Login,
            ),
            pal(
                "logout",
                "Logout",
                "Sign out of the agent",
                None,
                "Agent",
                PaletteAction::Logout,
            ),
            pal(
                "reconnect",
                "Reconnect",
                "Restart the agent process",
                None,
                "Agent",
                PaletteAction::Reconnect,
            ),
            pal(
                "theme",
                "Theme",
                "Change the color theme",
                None,
                "View",
                PaletteAction::OpenThemes,
            ),
            pal(
                "sidebar",
                "Toggle sidebar",
                "Show or hide the session sidebar",
                Some("Ctrl+B"),
                "View",
                PaletteAction::ToggleSidebar,
            ),
            pal(
                "thoughts",
                "Toggle thinking",
                "Expand or collapse finished thoughts",
                Some("Ctrl+T"),
                "View",
                PaletteAction::ToggleThoughts,
            ),
            pal(
                "expand",
                "Toggle tool details",
                "Expand or collapse tool outputs",
                Some("Ctrl+O"),
                "View",
                PaletteAction::ToggleExpandTools,
            ),
            pal(
                "logs",
                "Protocol log",
                "Show raw ACP traffic",
                Some("F12"),
                "View",
                PaletteAction::OpenLogs,
            ),
            pal(
                "copy",
                "Copy last reply",
                "Copy to clipboard (OSC 52)",
                None,
                "Edit",
                PaletteAction::CopyLastReply,
            ),
            pal(
                "export",
                "Export Markdown",
                "Write the conversation to a file",
                None,
                "Edit",
                PaletteAction::ExportMarkdown,
            ),
            pal(
                "clear",
                "Clear timeline",
                "Clear the visible messages",
                None,
                "Edit",
                PaletteAction::ClearTimeline,
            ),
            pal(
                "help",
                "Keyboard shortcuts",
                "Show all keybindings",
                Some("F1"),
                "Help",
                PaletteAction::OpenHelp,
            ),
            pal(
                "quit",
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

    pub fn filtered_palette(query: &str, items: &[PaletteItem]) -> Vec<usize> {
        let keys: Vec<String> = items
            .iter()
            .map(|it| format!("{} {}", it.title, it.subtitle))
            .collect();
        rank_candidates(query, &keys)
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
            PaletteAction::OpenLogs => {
                self.modal = Some(ActiveModal::Logs(LogsModalState {
                    scroll: 0,
                    filter: String::new(),
                }))
            }
            PaletteAction::OpenHelp => {
                self.modal = Some(ActiveModal::Help(HelpModalState { scroll: 0 }))
            }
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
                    self.composer.set_text(&format!("/{name} "));
                } else {
                    self.composer.set_text(&format!("/{name}"));
                    self.submit();
                }
            }
        }
    }

    pub(super) fn apply_picker(&mut self, kind: PickerKind, id: String, label: String) {
        match kind {
            PickerKind::Agent => {
                if id != self.profile.id {
                    self.switch_agent(&id);
                }
            }
            PickerKind::Model => self.apply_model(&id),
            PickerKind::Mode => self.apply_mode(&id),
            PickerKind::ConfigSelect { config_id } => {
                let name = self
                    .config_options
                    .iter()
                    .find(|o| o.id == config_id)
                    .map(|o| o.name.clone())
                    .unwrap_or_else(|| config_id.clone());
                self.set_config_select(config_id, id);
                self.toast(format!("{name} → {label}"), false);
            }
            PickerKind::Theme => self.set_theme(&id),
            PickerKind::AuthMethod => self.start_auth(&id),
            PickerKind::History => {
                self.composer.set_text(&id);
                self.refresh_completion();
            }
        }
    }
}

pub(super) fn pal(
    id: &str,
    title: &str,
    subtitle: &str,
    shortcut: Option<&str>,
    category: &str,
    action: PaletteAction,
) -> PaletteItem {
    let _ = id;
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
