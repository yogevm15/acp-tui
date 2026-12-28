//! Keyboard handling while a modal is open.
//!
//! Each `on_*_key` function gets the state of the open modal and returns it to keep the modal open.
//! It returns `None` after closing it, possibly to open another one.

use super::interactions::edit_elicitation_field;
use super::*;
use crate::ui::cells;

/// Rows that PgUp and PgDn move in a list.
const PAGE: usize = 10;

impl App {
    pub(super) fn handle_modal_key(&mut self, key: KeyEvent) {
        if self.redirect_typing(key) {
            return;
        }
        if key.code == KeyCode::Esc && self.selection.is_some() {
            self.clear_selection();
            return;
        }
        if is_ctrl(&key)
            && key.code == KeyCode::Char('c')
            && let Some(text) = self.selected_text()
        {
            self.copy_to_clipboard(&text, "Copied to clipboard");
            self.clear_selection();
            return;
        }
        self.clear_selection();
        let Some(modal) = self.modal.take() else {
            return;
        };
        let open = match modal {
            ActiveModal::Permission(p) => {
                self.on_permission_key(p, key).map(ActiveModal::Permission)
            }
            ActiveModal::Elicitation(e) => self
                .on_elicitation_key(e, key)
                .map(ActiveModal::Elicitation),
            ActiveModal::Picker(p) if is_close_key(&key) => {
                if matches!(p.kind, PickerKind::AuthMethod) {
                    self.info("Authentication skipped. Use /login to authenticate later.");
                }
                None
            }
            _ if is_close_key(&key) => None,
            ActiveModal::CommandPalette(p) => {
                self.on_palette_key(p, key).map(ActiveModal::CommandPalette)
            }
            ActiveModal::Picker(p) => self.on_picker_key(p, key).map(ActiveModal::Picker),
            ActiveModal::Sessions(s) => self.on_sessions_key(s, key).map(ActiveModal::Sessions),
            ActiveModal::Rewind(r) => self.on_rewind_key(r, key).map(ActiveModal::Rewind),
            ActiveModal::Config(c) => self.on_config_key(c, key).map(ActiveModal::Config),
            ActiveModal::Logs(l) => on_logs_key(l, key).map(ActiveModal::Logs),
            ActiveModal::Help(h) => on_help_key(h, key).map(ActiveModal::Help),
        };
        if open.is_some() {
            self.modal = open;
        }
    }

    fn on_palette_key(
        &mut self,
        mut p: PaletteModalState,
        key: KeyEvent,
    ) -> Option<PaletteModalState> {
        let filtered = p.filtered_indices();
        match key.code {
            KeyCode::Char('p') if is_ctrl(&key) => return None,
            KeyCode::Enter => {
                if let Some(&idx) = filtered.get(p.selected) {
                    self.run_palette_action(p.items.swap_remove(idx).action);
                    return None;
                }
            }
            _ => edit_list_query(key, &mut p.query, &mut p.selected, filtered.len()),
        }
        Some(p)
    }

    fn on_picker_key(
        &mut self,
        mut p: PickerModalState,
        key: KeyEvent,
    ) -> Option<PickerModalState> {
        let filtered = p.filtered_indices();
        if key.code != KeyCode::Enter {
            edit_list_query(key, &mut p.query, &mut p.selected, filtered.len());
        } else if let Some(&idx) = filtered.get(p.selected) {
            let item = p.items.swap_remove(idx);
            self.apply_picker(p.kind, item.id, item.label);
            return None;
        }
        Some(p)
    }

    fn on_sessions_key(
        &mut self,
        mut s: SessionPickerState,
        key: KeyEvent,
    ) -> Option<SessionPickerState> {
        let filtered = s.filtered_indices();
        let selected = filtered.get(s.selected).map(|&idx| &s.sessions[idx]);
        let is_delete = is_ctrl(&key) && key.code == KeyCode::Char('d');

        if let Some(id) = s.confirm_delete.take() {
            if key.code == KeyCode::Char('y') && is_text_key(&key) {
                self.delete_session(&mut s, id);
            } else if is_delete {
                // The key repeats while it is held down, which must neither confirm nor cancel.
                s.confirm_delete = Some(id);
            }
            return Some(s);
        }
        if is_delete {
            if let Some(info) = selected {
                if self.session_id.as_ref() == Some(&info.session_id) {
                    self.toast("The open session cannot be deleted", true);
                } else {
                    s.confirm_delete = Some(info.session_id.clone());
                }
            }
        } else if key.code != KeyCode::Enter {
            edit_list_query(key, &mut s.query, &mut s.selected, filtered.len());
        } else if let Some(info) = selected {
            self.open_selected_session(info.clone());
            return None;
        }
        Some(s)
    }

    fn delete_session(&mut self, s: &mut SessionPickerState, session_id: String) {
        if !self.caps().supports_delete_session() {
            self.store
                .remove_session_record(&self.profile.id, &session_id);
            s.remove(&session_id);
            self.toast("Removed from the local list", false);
            return;
        }
        let Some(client) = &self.client else {
            self.toast("Not connected", true);
            return;
        };
        let tx = self.msg_tx.clone();
        let agent_id = self.profile.id.clone();
        let response = client.delete_session(&session_id);
        tokio::spawn(async move {
            let _ = tx.send(match response.await {
                Ok(_) => AppMsg::SessionDeleted {
                    agent_id,
                    session_id,
                },
                Err(e) => AppMsg::Error(format!("Delete failed: {}", e.user_message())),
            });
        });
    }

    fn on_rewind_key(
        &mut self,
        mut r: RewindModalState,
        key: KeyEvent,
    ) -> Option<RewindModalState> {
        let filtered = r.filtered_indices();
        if key.code != KeyCode::Enter {
            edit_list_query(key, &mut r.query, &mut r.selected, filtered.len());
        } else if let Some(&idx) = filtered.get(r.selected) {
            self.rewind_to_turn(r.entries[idx].timeline_idx);
            return None;
        }
        Some(r)
    }

    fn on_config_key(
        &mut self,
        mut c: ConfigModalState,
        key: KeyEvent,
    ) -> Option<ConfigModalState> {
        if !matches!(key.code, KeyCode::Enter | KeyCode::Char(' ')) {
            move_in_list(key.code, &mut c.selected, self.config_options.len());
        } else if let Some(opt) = self.config_options.get(c.selected).cloned() {
            if !opt.is_boolean() {
                self.open_config_select_picker(&opt);
                return None;
            }
            let next = !opt.current_bool().unwrap_or(false);
            self.set_config_bool(opt.id, next);
        }
        Some(c)
    }

    fn on_permission_key(
        &mut self,
        mut p: PermissionModalState,
        key: KeyEvent,
    ) -> Option<PermissionModalState> {
        let options = &p.pending.request.options;
        let last = options.len().saturating_sub(1);
        let choice = match key.code {
            KeyCode::Char('c') if is_ctrl(&key) => {
                self.answer_permission(p.pending, RequestPermissionOutcome::Cancelled);
                if self.busy && !self.cancel_requested {
                    self.cancel_turn();
                }
                self.after_interaction();
                return None;
            }
            KeyCode::Esc => {
                // A permanent rule is more than this key promises, so "reject always" does not count.
                let reject = options.iter().find(|o| o.kind == "reject_once").cloned();
                self.respond_permission(p, reject);
                return None;
            }
            KeyCode::Enter => Some(p.selected),
            KeyCode::Char(c @ '1'..='9') if is_text_key(&key) => Some(c as usize - '1' as usize),
            KeyCode::Char('y') if is_text_key(&key) => {
                self.option_of_kind(options, &["allow_once"])
            }
            KeyCode::Char('a') if is_text_key(&key) => {
                self.option_of_kind(options, &["allow_always"])
            }
            KeyCode::Char('n') if is_text_key(&key) => {
                self.option_of_kind(options, &["reject_once", "reject_always"])
            }
            KeyCode::Up | KeyCode::Left | KeyCode::BackTab => {
                p.selected = p.selected.checked_sub(1).unwrap_or(last);
                None
            }
            KeyCode::Down | KeyCode::Right | KeyCode::Tab => {
                p.selected = if p.selected < last { p.selected + 1 } else { 0 };
                None
            }
            KeyCode::PageDown => {
                p.diff_scroll = p.diff_scroll.saturating_add(5);
                None
            }
            KeyCode::PageUp => {
                p.diff_scroll = p.diff_scroll.saturating_sub(5);
                None
            }
            _ => None,
        };
        match choice.and_then(|i| p.pending.request.options.get(i).cloned()) {
            Some(option) => {
                self.respond_permission(p, Some(option));
                None
            }
            None => Some(p),
        }
    }

    /// The first option of one of these kinds, in order of preference.
    fn option_of_kind(&mut self, options: &[PermissionOption], kinds: &[&str]) -> Option<usize> {
        let found = kinds
            .iter()
            .find_map(|kind| options.iter().position(|o| o.kind == *kind));
        if found.is_none() {
            let kind = kinds[0].replace('_', " ");
            self.toast(format!("The agent offers no \"{kind}\" option"), true);
        }
        found
    }

    fn on_elicitation_key(
        &mut self,
        mut e: ElicitationModalState,
        key: KeyEvent,
    ) -> Option<ElicitationModalState> {
        match key.code {
            KeyCode::Esc => {
                self.respond_elicitation(e, "decline", None);
                return None;
            }
            KeyCode::Char('c') if is_ctrl(&key) => {
                self.respond_elicitation(e, "cancel", None);
                return None;
            }
            KeyCode::Enter if e.is_url_mode => return self.open_link(e),
            KeyCode::Enter => return self.submit_form(e),
            KeyCode::Down if move_option_cursor(&mut e, true) => {}
            KeyCode::Up if move_option_cursor(&mut e, false) => {}
            KeyCode::Tab | KeyCode::Down => {
                e.focused_field = (e.focused_field + 1) % e.fields.len().max(1);
            }
            KeyCode::BackTab | KeyCode::Up => {
                e.focused_field = e
                    .focused_field
                    .checked_sub(1)
                    .unwrap_or(e.fields.len().saturating_sub(1));
            }
            _ => {
                if let Some(f) = e.fields.get_mut(e.focused_field) {
                    edit_elicitation_field(f, key);
                }
            }
        }
        Some(e)
    }
}

fn on_logs_key(mut l: LogsModalState, key: KeyEvent) -> Option<LogsModalState> {
    match key.code {
        KeyCode::F(12) => return None,
        KeyCode::Up => l.scroll = l.scroll.saturating_add(1),
        KeyCode::Down => l.scroll = l.scroll.saturating_sub(1),
        KeyCode::PageUp => l.scroll = l.scroll.saturating_add(15),
        KeyCode::PageDown => l.scroll = l.scroll.saturating_sub(15),
        KeyCode::Home => l.scroll = usize::MAX,
        KeyCode::End => l.scroll = 0,
        _ => {
            if edit_line(key, &mut l.filter) {
                l.scroll = 0;
            }
        }
    }
    Some(l)
}

fn on_help_key(mut h: HelpModalState, key: KeyEvent) -> Option<HelpModalState> {
    match key.code {
        KeyCode::F(1) => return None,
        KeyCode::Char('q' | '?') if is_text_key(&key) => return None,
        KeyCode::Up => h.scroll = h.scroll.saturating_sub(1),
        KeyCode::Down => h.scroll = h.scroll.saturating_add(1),
        KeyCode::PageUp => h.scroll = h.scroll.saturating_sub(10),
        KeyCode::PageDown => h.scroll = h.scroll.saturating_add(10),
        KeyCode::Home => h.scroll = 0,
        KeyCode::End => h.scroll = usize::MAX,
        _ => {}
    }
    Some(h)
}

fn is_close_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && is_ctrl(key))
}

/// Navigates a list with `len` rows. Returns whether the key was meant for that.
fn move_in_list(key: KeyCode, selected: &mut usize, len: usize) -> bool {
    let last = len.saturating_sub(1);
    *selected = match key {
        KeyCode::Up => selected.checked_sub(1).unwrap_or(last),
        KeyCode::Down if *selected < last => *selected + 1,
        KeyCode::Down => 0,
        KeyCode::PageUp => selected.saturating_sub(PAGE),
        KeyCode::PageDown => (*selected + PAGE).min(last),
        KeyCode::Home => 0,
        KeyCode::End => last,
        _ => return false,
    };
    true
}

/// Handles the keys of a filterable list: moving the selection and editing the query. `len` is the
/// number of rows that match the current query.
fn edit_list_query(key: KeyEvent, query: &mut String, selected: &mut usize, len: usize) {
    if !move_in_list(key.code, selected, len) && edit_line(key, query) {
        *selected = 0;
    }
}

/// Edits a one-line input that has its cursor at the end. Returns whether the key was meant for it.
pub(super) fn edit_line(key: KeyEvent, text: &mut String) -> bool {
    let word = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Char('w') if is_ctrl(&key) => delete_last_word(text),
        KeyCode::Backspace if word => delete_last_word(text),
        KeyCode::Char('u') if is_ctrl(&key) => text.clear(),
        KeyCode::Backspace => {
            let last = cells::graphemes(text).next_back().map(|(start, ..)| start);
            text.truncate(last.unwrap_or(0));
        }
        KeyCode::Char(c) if is_text_key(&key) => text.push(c),
        _ => return false,
    }
    true
}

fn delete_last_word(text: &mut String) {
    let rest = text
        .trim_end()
        .trim_end_matches(|c: char| !c.is_whitespace());
    text.truncate(rest.len());
}

/// Moves between the options of a focused multi-select. Returns false where the focus should leave
/// it.
fn move_option_cursor(e: &mut ElicitationModalState, down: bool) -> bool {
    let Some(ElicitationField {
        kind: ElicitationFieldKind::MultiSelect {
            options, cursor, ..
        },
        ..
    }) = e.fields.get_mut(e.focused_field)
    else {
        return false;
    };
    let next = if down {
        *cursor + 1
    } else {
        cursor.wrapping_sub(1)
    };
    let inside = next < options.len();
    if inside {
        *cursor = next;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn list_keys_move_and_edit() {
        let (mut query, mut selected) = (String::new(), 0);
        let mut press = |k: KeyEvent| {
            edit_list_query(k, &mut query, &mut selected, 25);
            (query.clone(), selected)
        };
        assert_eq!(press(key(KeyCode::Up)).1, 24);
        assert_eq!(press(key(KeyCode::Down)).1, 0);
        assert_eq!(press(key(KeyCode::PageDown)).1, 10);
        assert_eq!(press(key(KeyCode::End)).1, 24);
        assert_eq!(press(key(KeyCode::PageUp)).1, 14);
        assert_eq!(
            press(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)),
            (String::new(), 14)
        );
        assert_eq!(press(key(KeyCode::Char('a'))), ("a".into(), 0));
        for c in " b❤️ ".chars() {
            press(key(KeyCode::Char(c)));
        }
        press(key(KeyCode::Backspace));
        assert_eq!(press(key(KeyCode::Backspace)).0, "a b");
        assert_eq!(press(ctrl('w')).0, "a ");
        assert_eq!(press(ctrl('w')).0, "");
        press(key(KeyCode::Char('x')));
        assert_eq!(press(ctrl('u')).0, "");
    }

    fn session(id: &str, title: &str) -> SessionInfo {
        serde_json::from_value(serde_json::json!({ "sessionId": id, "cwd": "/w", "title": title }))
            .unwrap()
    }

    fn sessions(app: &App) -> &SessionPickerState {
        match &app.modal {
            Some(ActiveModal::Sessions(s)) => s,
            other => panic!("no session list: {other:?}"),
        }
    }

    #[test]
    fn deleting_a_session_needs_confirmation() {
        let mut app = test_app();
        app.session_id = Some("open".into());
        app.modal = Some(ActiveModal::Sessions(SessionPickerState {
            query: "apple".into(),
            sessions: vec![
                session("1", "pear"),
                session("2", "apple"),
                session("3", "red apple"),
                session("open", "green apple"),
            ],
            selected: 1,
            loading: false,
            confirm_delete: None,
        }));
        app.handle_key(ctrl('d'));
        // Holding the key down does not confirm.
        app.handle_key(ctrl('d'));
        assert_eq!(sessions(&app).sessions.len(), 4);
        assert!(screen(&mut app, 100, 30).concat().contains("y delete"));
        app.handle_key(key(KeyCode::Down));
        assert!(sessions(&app).confirm_delete.is_none());

        app.handle_key(ctrl('d'));
        app.handle_key(key(KeyCode::Char('y')));
        let left: Vec<&str> = sessions(&app)
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect();
        assert_eq!(left, ["1", "2", "open"]);
        assert_eq!(sessions(&app).query, "apple");

        app.handle_key(key(KeyCode::End));
        app.handle_key(ctrl('d'));
        assert!(sessions(&app).confirm_delete.is_none());
        assert_eq!(
            app.toasts.last().unwrap().text,
            "The open session cannot be deleted"
        );
    }

    #[test]
    fn pasting_a_query_withdraws_the_deletion() {
        let mut app = test_app();
        app.modal = Some(ActiveModal::Sessions(SessionPickerState {
            query: String::new(),
            sessions: vec![session("1", "pear"), session("2", "apple")],
            selected: 0,
            loading: false,
            confirm_delete: None,
        }));
        app.handle_key(ctrl('d'));
        assert!(sessions(&app).confirm_delete.is_some());
        app.handle_paste("app".into());
        app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(sessions(&app).sessions.len(), 2);
        assert_eq!(sessions(&app).query, "appy");
    }

    #[test]
    fn the_selection_stays_inside_a_filtered_list_after_a_deletion() {
        let mut s = SessionPickerState {
            query: "apple".into(),
            sessions: vec![
                session("1", "pear"),
                session("2", "apple"),
                session("3", "red apple"),
            ],
            selected: 1,
            loading: false,
            confirm_delete: None,
        };
        s.remove("3");
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn scrolling_back_works_right_after_the_end() {
        let mut app = test_app();
        app.handle_key(key(KeyCode::F(12)));
        for _ in 0..5 {
            app.handle_key(key(KeyCode::PageUp));
            screen(&mut app, 100, 30);
        }
        let Some(ActiveModal::Logs(l)) = &app.modal else {
            panic!("no log");
        };
        assert_eq!(l.scroll, 0);

        app.handle_paste("session/new\n".into());
        let Some(ActiveModal::Logs(l)) = &app.modal else {
            panic!("no log");
        };
        assert_eq!(l.filter, "session/new");
    }
}
