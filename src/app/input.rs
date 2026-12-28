//! Keyboard and paste handling outside modals.

use super::*;

impl App {
    pub fn handle_paste(&mut self, text: String) {
        self.dirty = true;
        match self.modal.as_mut() {
            None => {
                self.composer.paste(&text);
                self.refresh_completion();
            }
            Some(ActiveModal::CommandPalette {
                query, selected, ..
            }) => {
                query.push_str(text.trim());
                *selected = 0;
            }
            Some(ActiveModal::Picker(p)) => {
                p.query.push_str(text.trim());
                p.selected = 0;
            }
            Some(ActiveModal::Sessions(s)) => {
                s.query.push_str(text.trim());
                s.selected = 0;
            }
            Some(ActiveModal::Rewind(r)) => {
                r.query.push_str(text.trim());
                r.selected = 0;
            }
            Some(ActiveModal::Elicitation(e)) => {
                if let Some(f) = e.fields.get_mut(e.focused_field)
                    && matches!(
                        f.kind,
                        ElicitationFieldKind::Text | ElicitationFieldKind::Number { .. }
                    )
                {
                    f.text_val.push_str(&text);
                }
            }
            _ => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        self.dirty = true;
        if self.modal.is_some() {
            self.handle_modal_key(key);
            if self.modal.is_none() && matches!(self.selection, Some(SelectionState::Screen { .. }))
            {
                self.clear_selection();
            }
            return;
        }

        let ctrl = is_ctrl(&key);
        // Global shortcuts
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if let Some(text) = self.selected_text() {
                    self.copy_to_clipboard(&text, "Copied to clipboard");
                    self.clear_selection();
                } else if self.completion.is_some() {
                    self.completion = None;
                } else if !self.composer.is_empty() {
                    self.composer.clear();
                } else if self.busy {
                    self.cancel_turn();
                } else if self.quit_armed_at.is_some() {
                    self.should_quit = true;
                } else {
                    self.quit_armed_at = Some(Instant::now());
                }
                return;
            }
            KeyCode::Char('d') if ctrl => {
                if self.composer.is_empty() {
                    self.should_quit = true;
                } else {
                    self.composer.delete_forward();
                }
                return;
            }
            KeyCode::Esc => {
                if self.selection.is_some() {
                    self.clear_selection();
                    return;
                } else if self.completion.is_some() {
                    self.completion = None;
                } else if self.busy {
                    self.cancel_turn();
                } else if self.scroll_from_bottom > 0 {
                    self.scroll_from_bottom = 0;
                } else if !self.composer.is_empty() {
                    if self
                        .esc_armed_at
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(1200))
                    {
                        self.esc_armed_at = None;
                        self.composer.clear();
                        self.toast("Input cleared (ctrl+z to undo)", false);
                    } else {
                        self.esc_armed_at = Some(Instant::now());
                        self.toast("Press Esc again to clear the input", false);
                    }
                }
                return;
            }
            KeyCode::Char('r') if ctrl => {
                self.open_history_picker();
                return;
            }
            KeyCode::Char('p') if ctrl => {
                self.completion = None;
                let items = self.palette_items();
                self.modal = Some(ActiveModal::CommandPalette {
                    query: String::new(),
                    items,
                    selected: 0,
                });
                return;
            }
            KeyCode::Char('n') if ctrl => {
                self.open_session(SessionAction::New);
                return;
            }
            KeyCode::Char('s') if ctrl => {
                self.open_sessions_modal();
                return;
            }
            KeyCode::Char('l') if ctrl => {
                self.open_model_picker();
                return;
            }
            KeyCode::Char('g') if ctrl => {
                self.open_agent_picker();
                return;
            }
            KeyCode::Char('b') if ctrl => {
                self.toggle_sidebar();
                return;
            }
            KeyCode::Char('t') if ctrl => {
                self.toggle_thoughts();
                return;
            }
            KeyCode::Char('o') if ctrl => {
                self.toggle_expand();
                return;
            }
            KeyCode::BackTab => {
                self.cycle_mode();
                return;
            }
            KeyCode::F(1) => {
                self.modal = Some(ActiveModal::Help(HelpModalState { scroll: 0 }));
                return;
            }
            KeyCode::F(12) => {
                self.modal = Some(ActiveModal::Logs(LogsModalState {
                    scroll: 0,
                    filter: String::new(),
                }));
                return;
            }
            KeyCode::Char('?') if self.composer.is_empty() => {
                self.modal = Some(ActiveModal::Help(HelpModalState { scroll: 0 }));
                return;
            }
            KeyCode::PageUp => {
                self.scroll_up(self.last_timeline_height.max(2) / 2);
                return;
            }
            KeyCode::PageDown => {
                self.scroll_down(self.last_timeline_height.max(2) / 2);
                return;
            }
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.scroll_up(1);
                return;
            }
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.scroll_down(1);
                return;
            }
            KeyCode::Home if ctrl => {
                self.scroll_from_bottom = usize::MAX / 2;
                self.scroll_up(0);
                return;
            }
            KeyCode::End if ctrl => {
                self.scroll_from_bottom = 0;
                return;
            }
            _ => {}
        }

        // Completion popup navigation
        if self.completion.is_some() {
            match key.code {
                KeyCode::Up => {
                    if let Some(c) = self.completion.as_mut() {
                        c.selected = c
                            .selected
                            .checked_sub(1)
                            .unwrap_or(c.candidates.len().saturating_sub(1));
                    }
                    return;
                }
                KeyCode::Down => {
                    if let Some(c) = self.completion.as_mut() {
                        c.selected = (c.selected + 1) % c.candidates.len().max(1);
                    }
                    return;
                }
                KeyCode::Tab => {
                    self.accept_completion(false);
                    return;
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    self.accept_completion(true);
                    return;
                }
                _ => {}
            }
        }

        self.handle_composer_key(key);
        self.refresh_completion();
    }

    pub(super) fn handle_composer_key(&mut self, key: KeyEvent) {
        let ctrl = is_ctrl(&key);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Enter => {
                if shift || alt {
                    self.composer.insert_newline();
                } else if !self.composer.try_backslash_newline() {
                    self.submit();
                }
            }
            KeyCode::Char('j') if ctrl => self.composer.insert_newline(),
            KeyCode::Char('a') if ctrl => self.composer.move_home(),
            KeyCode::Char('e') if ctrl => self.composer.move_end(),
            KeyCode::Char('u') if ctrl => self.composer.kill_to_line_start(),
            KeyCode::Char('k') if ctrl => self.composer.kill_to_line_end(),
            KeyCode::Char('w') if ctrl => self.composer.delete_word_back(),
            KeyCode::Char('b') if alt => self.composer.move_word_left(),
            KeyCode::Char('f') if alt => self.composer.move_word_right(),
            KeyCode::Char('d') if alt => self.composer.delete_word_forward(),
            KeyCode::Char('z') if ctrl => self.composer.undo(),
            KeyCode::Backspace if ctrl || alt => self.composer.delete_word_back(),
            KeyCode::Backspace => self.composer.backspace(),
            KeyCode::Delete => self.composer.delete_forward(),
            KeyCode::Left if ctrl || alt => self.composer.move_word_left(),
            KeyCode::Right if ctrl || alt => self.composer.move_word_right(),
            KeyCode::Left => self.composer.move_left(),
            KeyCode::Right => self.composer.move_right(),
            KeyCode::Home => self.composer.move_home(),
            KeyCode::End => self.composer.move_end(),
            KeyCode::Up => {
                if self.composer.is_empty() && !self.queued.is_empty() {
                    if let Some(last) = self.queued.pop_back() {
                        self.composer.set_text(&last);
                        self.toast("Editing the queued message", false);
                    }
                } else {
                    self.composer.move_up_or_history();
                }
            }
            KeyCode::Down => self.composer.move_down_or_history(),
            KeyCode::Tab => {}
            KeyCode::Char(c) if !ctrl && !alt => self.composer.insert_char(c),
            _ => {}
        }
    }
}

pub(super) fn is_ctrl(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
}
