//! Keyboard handling while a modal is open.

use super::*;

impl App {
    pub(super) fn handle_modal_key(&mut self, key: KeyEvent) {
        let ctrl = is_ctrl(&key);
        if key.code == KeyCode::Esc && self.selection.is_some() {
            self.clear_selection();
            return;
        }
        if ctrl
            && key.code == KeyCode::Char('c')
            && let Some(text) = self.selected_text()
        {
            self.copy_to_clipboard(&text, "Copied to clipboard");
            self.clear_selection();
            return;
        }
        let Some(modal) = self.modal.take() else {
            return;
        };
        match modal {
            ActiveModal::CommandPalette {
                mut query,
                items,
                mut selected,
            } => {
                let filtered = Self::filtered_palette(&query, &items);
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Char('c') if ctrl => return,
                    KeyCode::Char('p') if ctrl => return,
                    KeyCode::Enter => {
                        if let Some(&idx) = filtered.get(selected) {
                            let action = items[idx].action.clone();
                            self.run_palette_action(action);
                        }
                        return;
                    }
                    KeyCode::Up => {
                        selected = selected
                            .checked_sub(1)
                            .unwrap_or(filtered.len().saturating_sub(1))
                    }
                    KeyCode::Down => selected = (selected + 1) % filtered.len().max(1),
                    KeyCode::Backspace => {
                        query.pop();
                        selected = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        query.push(c);
                        selected = 0;
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::CommandPalette {
                    query,
                    items,
                    selected,
                });
            }
            ActiveModal::Picker(mut p) => {
                let filtered = p.filtered_indices();
                match key.code {
                    KeyCode::Esc => {
                        if matches!(p.kind, PickerKind::AuthMethod) {
                            self.info("Authentication skipped. Use /login to authenticate later.");
                        }
                        return;
                    }
                    KeyCode::Char('c') if ctrl => return,
                    KeyCode::Enter => {
                        if let Some(&idx) = filtered.get(p.selected) {
                            let id = p.items[idx].id.clone();
                            let label = p.items[idx].label.clone();
                            self.apply_picker(p.kind, id, label);
                        }
                        return;
                    }
                    KeyCode::Up => {
                        p.selected = p
                            .selected
                            .checked_sub(1)
                            .unwrap_or(filtered.len().saturating_sub(1))
                    }
                    KeyCode::Down => p.selected = (p.selected + 1) % filtered.len().max(1),
                    KeyCode::Backspace => {
                        p.query.pop();
                        p.selected = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        p.query.push(c);
                        p.selected = 0;
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::Picker(p));
            }
            ActiveModal::Sessions(mut s) => {
                let filtered = s.filtered_indices();
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Char('c') if ctrl => return,
                    KeyCode::Enter => {
                        if let Some(&idx) = filtered.get(s.selected) {
                            let info = s.sessions[idx].clone();
                            self.open_selected_session(info);
                        }
                        return;
                    }
                    KeyCode::Char('d') if ctrl => {
                        if let Some(&idx) = filtered.get(s.selected) {
                            let id = s.sessions[idx].session_id.clone();
                            if self.caps().supports_delete_session() {
                                if let Some(client) = self.client.clone() {
                                    let tx = self.msg_tx.clone();
                                    let agent_id = self.profile.id.clone();
                                    let response = client.delete_session(&id);
                                    tokio::spawn(async move {
                                        let _ = tx.send(match response.await {
                                            Ok(_) => AppMsg::SessionDeleted {
                                                agent_id,
                                                session_id: id,
                                            },
                                            Err(e) => AppMsg::Error(format!(
                                                "Delete failed: {}",
                                                e.user_message()
                                            )),
                                        });
                                    });
                                }
                            } else {
                                self.store.remove_session_record(&self.profile.id, &id);
                                s.sessions.remove(idx);
                                s.selected = s.selected.min(s.sessions.len().saturating_sub(1));
                                self.toast("Removed from the local list", false);
                            }
                        }
                    }
                    KeyCode::Up => {
                        s.selected = s
                            .selected
                            .checked_sub(1)
                            .unwrap_or(filtered.len().saturating_sub(1))
                    }
                    KeyCode::Down => s.selected = (s.selected + 1) % filtered.len().max(1),
                    KeyCode::Backspace => {
                        s.query.pop();
                        s.selected = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        s.query.push(c);
                        s.selected = 0;
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::Sessions(s));
            }
            ActiveModal::Rewind(mut r) => {
                let filtered = r.filtered_indices();
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Char('c') if ctrl => return,
                    KeyCode::Enter => {
                        if let Some(&idx) = filtered.get(r.selected) {
                            let target_idx = r.entries[idx].timeline_idx;
                            self.rewind_to_turn(target_idx);
                        }
                        return;
                    }
                    KeyCode::Up => {
                        r.selected = r
                            .selected
                            .checked_sub(1)
                            .unwrap_or(filtered.len().saturating_sub(1));
                    }
                    KeyCode::Down => r.selected = (r.selected + 1) % filtered.len().max(1),
                    KeyCode::Backspace => {
                        r.query.pop();
                        r.selected = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        r.query.push(c);
                        r.selected = 0;
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::Rewind(r));
            }
            ActiveModal::Config(mut c) => {
                let n = self.config_options.len();
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Char('c') if ctrl => return,
                    KeyCode::Up => {
                        c.selected = c.selected.checked_sub(1).unwrap_or(n.saturating_sub(1))
                    }
                    KeyCode::Down => c.selected = (c.selected + 1) % n.max(1),
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        if let Some(opt) = self.config_options.get(c.selected).cloned() {
                            if opt.is_boolean() {
                                let next = !opt.current_bool().unwrap_or(false);
                                self.set_config_bool(opt.id, next);
                            } else {
                                self.open_config_select_picker(&opt);
                                return;
                            }
                        }
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::Config(c));
            }
            ActiveModal::Permission(mut p) => {
                let n = p.pending.request.options.len();
                match key.code {
                    KeyCode::Up | KeyCode::Left | KeyCode::BackTab => {
                        p.selected = p.selected.checked_sub(1).unwrap_or(n.saturating_sub(1))
                    }
                    KeyCode::Down | KeyCode::Right | KeyCode::Tab => {
                        p.selected = (p.selected + 1) % n.max(1)
                    }
                    KeyCode::PageDown => p.diff_scroll = p.diff_scroll.saturating_add(5),
                    KeyCode::PageUp => p.diff_scroll = p.diff_scroll.saturating_sub(5),
                    KeyCode::Enter => {
                        let id = p
                            .pending
                            .request
                            .options
                            .get(p.selected)
                            .map(|o| o.option_id.clone());
                        self.modal = Some(ActiveModal::Permission(p));
                        self.respond_permission(id);
                        return;
                    }
                    KeyCode::Char(d) if d.is_ascii_digit() && d != '0' => {
                        let i = (d as usize) - ('1' as usize);
                        if let Some(o) = p.pending.request.options.get(i) {
                            let id = Some(o.option_id.clone());
                            self.modal = Some(ActiveModal::Permission(p));
                            self.respond_permission(id);
                            return;
                        }
                    }
                    KeyCode::Esc => {
                        let reject = p
                            .pending
                            .request
                            .options
                            .iter()
                            .find(|o| o.kind == "reject_once")
                            .map(|o| o.option_id.clone());
                        self.modal = Some(ActiveModal::Permission(p));
                        self.respond_permission(reject);
                        return;
                    }
                    KeyCode::Char('c') if ctrl => {
                        self.modal = Some(ActiveModal::Permission(p));
                        self.cancel_turn();
                        return;
                    }
                    KeyCode::Char('o') if ctrl => self.toggle_expand(),
                    KeyCode::Char(c @ ('y' | 'a' | 'n')) if !ctrl => {
                        let kind = match c {
                            'y' => "allow_once",
                            'a' => "allow_always",
                            _ => "reject_once",
                        };
                        let id = p
                            .pending
                            .request
                            .options
                            .iter()
                            .find(|o| o.kind == kind)
                            .map(|o| o.option_id.clone());
                        if id.is_some() {
                            self.modal = Some(ActiveModal::Permission(p));
                            self.respond_permission(id);
                            return;
                        }
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::Permission(p));
            }
            ActiveModal::Elicitation(mut e) => {
                if e.is_url_mode {
                    match key.code {
                        KeyCode::Enter => {
                            if let Some(url) = e.pending.request.url.clone() {
                                let _ = open::that(url);
                            }
                            self.modal = Some(ActiveModal::Elicitation(e));
                            self.respond_elicitation("accept");
                        }
                        KeyCode::Esc => {
                            self.modal = Some(ActiveModal::Elicitation(e));
                            self.respond_elicitation("decline");
                        }
                        KeyCode::Char('c') if ctrl => {
                            self.modal = Some(ActiveModal::Elicitation(e));
                            self.respond_elicitation("cancel");
                        }
                        _ => self.modal = Some(ActiveModal::Elicitation(e)),
                    }
                    return;
                }
                let nfields = e.fields.len();
                match key.code {
                    KeyCode::Esc => {
                        self.modal = Some(ActiveModal::Elicitation(e));
                        self.respond_elicitation("decline");
                        return;
                    }
                    KeyCode::Char('c') if ctrl => {
                        self.modal = Some(ActiveModal::Elicitation(e));
                        self.respond_elicitation("cancel");
                        return;
                    }
                    KeyCode::Enter => {
                        self.modal = Some(ActiveModal::Elicitation(e));
                        self.respond_elicitation("accept");
                        return;
                    }
                    KeyCode::Tab | KeyCode::Down => {
                        let multi_handled = e.fields.get_mut(e.focused_field).is_some_and(|f| {
                            if let ElicitationFieldKind::MultiSelect {
                                options, cursor, ..
                            } = &mut f.kind
                                && key.code == KeyCode::Down
                                && *cursor + 1 < options.len()
                            {
                                *cursor += 1;
                                return true;
                            }
                            false
                        });
                        if !multi_handled {
                            e.focused_field = (e.focused_field + 1) % nfields.max(1);
                        }
                    }
                    KeyCode::BackTab | KeyCode::Up => {
                        let multi_handled = e.fields.get_mut(e.focused_field).is_some_and(|f| {
                            if let ElicitationFieldKind::MultiSelect { cursor, .. } = &mut f.kind
                                && key.code == KeyCode::Up
                                && *cursor > 0
                            {
                                *cursor -= 1;
                                return true;
                            }
                            false
                        });
                        if !multi_handled {
                            e.focused_field = e
                                .focused_field
                                .checked_sub(1)
                                .unwrap_or(nfields.saturating_sub(1));
                        }
                    }
                    _ => {
                        if let Some(f) = e.fields.get_mut(e.focused_field) {
                            edit_elicitation_field(f, key);
                        }
                    }
                }
                self.modal = Some(ActiveModal::Elicitation(e));
            }
            ActiveModal::Logs(mut l) => {
                match key.code {
                    KeyCode::Esc | KeyCode::F(12) => return,
                    KeyCode::Char('c') if ctrl => return,
                    KeyCode::Up => l.scroll = l.scroll.saturating_add(1),
                    KeyCode::Down => l.scroll = l.scroll.saturating_sub(1),
                    KeyCode::PageUp => l.scroll = l.scroll.saturating_add(15),
                    KeyCode::PageDown => l.scroll = l.scroll.saturating_sub(15),
                    KeyCode::End => l.scroll = 0,
                    KeyCode::Backspace => {
                        l.filter.pop();
                    }
                    KeyCode::Char(c) if !ctrl => l.filter.push(c),
                    _ => {}
                }
                self.modal = Some(ActiveModal::Logs(l));
            }
            ActiveModal::Help(mut h) => {
                match key.code {
                    KeyCode::Esc | KeyCode::F(1) | KeyCode::Char('q') | KeyCode::Char('?') => {
                        return;
                    }
                    KeyCode::Char('c') if ctrl => return,
                    KeyCode::Up => h.scroll = h.scroll.saturating_sub(1),
                    KeyCode::Down => h.scroll = h.scroll.saturating_add(1),
                    KeyCode::PageUp => h.scroll = h.scroll.saturating_sub(10),
                    KeyCode::PageDown => h.scroll = h.scroll.saturating_add(10),
                    _ => {}
                }
                self.modal = Some(ActiveModal::Help(h));
            }
        }
    }
}
