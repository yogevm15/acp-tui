//! Keyboard and paste handling outside modals.

use super::*;

impl App {
    pub fn handle_paste(&mut self, text: String) {
        self.dirty = true;
        self.clear_selection();
        if self.pastes_into_composer() {
            self.composer.paste(&text);
            if self.modal.is_none() {
                self.last_typed_at = Some(Instant::now());
                self.refresh_completion();
            } else {
                self.note_redirected_typing();
            }
            return;
        }
        let line = single_line(&text);
        let (query, position) = match self.modal.as_mut() {
            Some(ActiveModal::CommandPalette(p)) => (&mut p.query, &mut p.selected),
            Some(ActiveModal::Picker(p)) => (&mut p.query, &mut p.selected),
            Some(ActiveModal::Sessions(s)) => {
                s.confirm_delete = None;
                (&mut s.query, &mut s.selected)
            }
            Some(ActiveModal::Rewind(r)) => (&mut r.query, &mut r.selected),
            Some(ActiveModal::Logs(l)) => (&mut l.filter, &mut l.scroll),
            Some(ActiveModal::Elicitation(e)) => {
                if let Some(f) = e.fields.get_mut(e.focused_field)
                    && let ElicitationFieldKind::Input { text, .. } = &mut f.kind
                {
                    text.push_str(&line);
                }
                return;
            }
            _ => return,
        };
        query.push_str(line.trim());
        *position = 0;
        self.last_typed_at = Some(Instant::now());
    }

    fn pastes_into_composer(&self) -> bool {
        match &self.modal {
            None | Some(ActiveModal::Permission(_)) => true,
            Some(ActiveModal::Elicitation(_)) => self.typing_guard_active(),
            Some(_) => false,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        self.dirty = true;
        let is_interaction = self.modal_is_interaction();
        if is_typing(&key) && !is_interaction {
            self.last_typed_at = Some(Instant::now());
        }
        if self.modal.is_some() {
            self.handle_modal_key(key);
            if self.modal.is_none() {
                if !is_interaction {
                    // A repeat of the key that closed this dialog must not answer a request.
                    self.last_typed_at = Some(Instant::now());
                }
                self.show_next_interaction();
            }
            return;
        }
        if !keeps_selection(&key) {
            self.clear_selection();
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
                } else if self.busy && !self.cancel_requested {
                    self.cancel_turn();
                } else if self.quit_armed_at.is_some() {
                    self.should_quit = true;
                } else {
                    self.quit_armed_at = Some(Instant::now());
                }
                return;
            }
            KeyCode::Char('d') if ctrl => {
                self.delete_forward_or_quit();
                return;
            }
            KeyCode::Esc => {
                if self.selection.is_some() {
                    self.clear_selection();
                    return;
                } else if self.completion.is_some() {
                    self.completion = None;
                } else if self.busy {
                    if !self.cancel_requested {
                        self.cancel_turn();
                    }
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
                self.open_palette();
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
                self.open_help();
                return;
            }
            KeyCode::F(12) => {
                self.open_logs();
                return;
            }
            KeyCode::Char('?') if is_text_key(&key) && self.composer.is_empty() => {
                self.open_help();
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

    /// Handles Ctrl+D. Holding it down to delete text must not quit once the input is empty, so
    /// repeated presses count as one deletion.
    fn delete_forward_or_quit(&mut self) {
        let deleting = self
            .ctrl_d_delete_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(500));
        if self.composer.is_empty() && !deleting {
            self.should_quit = true;
        } else {
            self.composer.delete_forward();
            self.ctrl_d_delete_at = Some(Instant::now());
        }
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
                    // Sending the message ends the typing.
                    self.last_typed_at = None;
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
                        self.composer.set_text(&last.text);
                        self.toast("Editing the queued message", false);
                    }
                } else {
                    self.composer.move_up_or_history();
                }
            }
            KeyCode::Down => self.composer.move_down_or_history(),
            KeyCode::Tab => {}
            KeyCode::Char(c) if is_text_key(&key) => self.composer.insert_char(c),
            _ => {}
        }
    }
}

/// Keys that copy or clear the selection or scroll the conversation. All others discard it, so that
/// Ctrl+C and Esc act on what the user did last.
fn keeps_selection(key: &KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc | KeyCode::PageUp | KeyCode::PageDown => true,
        KeyCode::Char('c') | KeyCode::Home | KeyCode::End => is_ctrl(key),
        KeyCode::Up | KeyCode::Down => key.modifiers.contains(KeyModifiers::SHIFT),
        _ => false,
    }
}

pub(super) fn is_ctrl(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
}

/// Whether a `KeyCode::Char` stands for its character rather than for a shortcut such as Alt+B or
/// Super+C.
pub(super) fn is_text_key(key: &KeyEvent) -> bool {
    let modifiers = key.modifiers.difference(KeyModifiers::SHIFT);
    // On Windows, AltGr is reported as Ctrl+Alt.
    modifiers.is_empty()
        || (cfg!(windows) && modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT)
}

/// Whether a key edits the text of an input.
pub(super) fn is_typing(key: &KeyEvent) -> bool {
    match key.code {
        KeyCode::Char(_) => is_text_key(key),
        KeyCode::Backspace | KeyCode::Delete => true,
        KeyCode::Enter => key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT),
        _ => false,
    }
}

/// Pasted text for an input that has one line. Terminals send newlines as `\r`.
fn single_line(text: &str) -> String {
    text.replace("\r\n", "\n")
        .trim_matches(['\r', '\n'])
        .replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn shortcuts_are_not_typed() {
        let mut app = test_app();
        for modifiers in [KeyModifiers::SUPER, KeyModifiers::ALT, KeyModifiers::META] {
            app.handle_key(KeyEvent::new(KeyCode::Char('x'), modifiers));
        }
        assert!(app.composer.is_empty());
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT));
        assert_eq!(app.composer.text(), "X");
    }

    #[test]
    fn holding_ctrl_d_to_delete_does_not_quit() {
        let mut app = test_app();
        app.composer.set_text("ab");
        app.composer.move_home();
        for _ in 0..5 {
            app.handle_key(ctrl('d'));
        }
        assert!(app.composer.is_empty() && !app.should_quit);
        app.ctrl_d_delete_at = Instant::now().checked_sub(Duration::from_secs(1));
        app.handle_key(ctrl('d'));
        assert!(app.should_quit);
    }

    #[test]
    fn ctrl_c_quits_when_the_agent_ignores_the_interruption() {
        let mut app = test_app();
        app.busy = true;
        app.handle_key(ctrl('c'));
        assert!(app.cancel_requested);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.toasts.len(), 1);
        app.handle_key(ctrl('c'));
        assert!(!app.should_quit);
        app.handle_key(ctrl('c'));
        assert!(app.should_quit);
    }

    #[test]
    fn single_line_input_accepts_pasted_newlines() {
        assert_eq!(single_line("token\r"), "token");
        assert_eq!(single_line("a\r\nb\nc"), "a b c");
    }
}
