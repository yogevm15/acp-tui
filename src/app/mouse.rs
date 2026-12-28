//! Mouse handling and text selection.

use super::*;
use crate::ui::render::timeline_lines;
use crate::ui::selectable::{copy_screen_text, copy_text};
use ratatui::layout::Position;

impl App {
    fn timeline_pos_from_mouse(&self, column: u16, row: u16) -> TimelinePos {
        let inner = self.timeline_hit.inner_rect;
        let (column, row) = clamp_to_rect(column, row, inner);
        TimelinePos {
            line: (self.timeline_hit.visible_start + (row - inner.y) as usize)
                .min(self.last_total_lines.saturating_sub(1)),
            col: (column - inner.x) as usize,
        }
    }

    /// The selection in the timeline as `(first, last)`.
    pub fn timeline_selection(&self) -> Option<(TimelinePos, TimelinePos)> {
        match self.selection {
            Some(SelectionState::Timeline { anchor, focus, .. }) if anchor != focus => {
                Some((anchor.min(focus), anchor.max(focus)))
            }
            _ => None,
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.mouse_drag = None;
    }

    pub fn selected_text(&self) -> Option<String> {
        let text = match self.selection.as_ref()? {
            SelectionState::Timeline { .. } => {
                let (first, last) = self.timeline_selection()?;
                let lines = timeline_lines(self, first.line..last.line + 1);
                let relative = |pos: TimelinePos| TimelinePos {
                    line: pos.line - first.line,
                    ..pos
                };
                copy_text(&lines, relative(first), relative(last))
            }
            SelectionState::Screen { anchor, focus, .. } if anchor == focus => return None,
            SelectionState::Screen {
                region,
                anchor,
                focus,
            } => copy_screen_text(&self.last_screen_buf, *region, *anchor, *focus),
        };
        (!text.is_empty()).then_some(text)
    }

    /// Clears a selection whose text is no longer `before`, as it was drawn in the last frame.
    pub fn clear_changed_selection(&mut self, before: Option<&str>) {
        if self.mouse_drag.is_none() && self.selected_text().as_deref() != before {
            self.clear_selection();
        }
    }

    pub fn handle_mouse(&mut self, ev: MouseEvent) {
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => self.on_mouse_down(ev.column, ev.row),
            MouseEventKind::Drag(MouseButton::Left) => self.on_mouse_drag(ev.column, ev.row),
            MouseEventKind::Up(MouseButton::Left) => self.on_mouse_up(ev.column, ev.row),
            MouseEventKind::ScrollUp => match self.modal.as_mut() {
                Some(ActiveModal::Logs(l)) => l.scroll = l.scroll.saturating_add(3),
                Some(ActiveModal::Permission(p)) => {
                    p.diff_scroll = p.diff_scroll.saturating_sub(3);
                }
                Some(ActiveModal::Help(h)) => h.scroll = h.scroll.saturating_sub(3),
                None => self.scroll_up(3),
                _ => {}
            },
            MouseEventKind::ScrollDown => match self.modal.as_mut() {
                Some(ActiveModal::Logs(l)) => l.scroll = l.scroll.saturating_sub(3),
                Some(ActiveModal::Permission(p)) => {
                    p.diff_scroll = p.diff_scroll.saturating_add(3);
                }
                Some(ActiveModal::Help(h)) => h.scroll = h.scroll.saturating_add(3),
                None => self.scroll_down(3),
                _ => {}
            },
            _ => return,
        }
        self.dirty = true;
    }

    fn on_mouse_down(&mut self, column: u16, row: u16) {
        self.clear_selection();
        let hit = &self.timeline_hit;
        let contains = |r: Rect| r.contains(Position::new(column, row));
        let region = if self.modal.is_some() {
            hit.modal_rect.filter(|&r| contains(r))
        } else if hit.completion_rect.is_some_and(contains)
            || hit.toast_rects.iter().copied().any(contains)
        {
            None
        } else if hit.jump_pill_rect.is_some_and(contains) {
            self.scroll_from_bottom = 0;
            None
        } else if contains(hit.activity_rect)
            && let Some(idx) = self.active_step_index()
        {
            let start = self.item_start_line(idx);
            // Following the end of the conversation shows the step anyway.
            let start = start.filter(|_| self.scroll_from_bottom == 0);
            self.scroll_from_bottom = 0;
            self.toggle_item_expanded(idx, start);
            None
        } else if contains(hit.view_rect) && self.last_total_lines > 0 {
            let line = hit.visible_start + row.saturating_sub(hit.inner_rect.y) as usize;
            let clicked_step = hit
                .spans
                .iter()
                .find(|s| s.expandable && (s.start_line..s.end_line).contains(&line))
                .map(|s| s.item_idx);
            let pos = self.timeline_pos_from_mouse(column, row);
            self.start_selection(
                (column, row),
                SelectionState::Timeline {
                    anchor: pos,
                    focus: pos,
                    clicked_step,
                },
            );
            None
        } else {
            [hit.sidebar_rect, hit.composer_rect]
                .into_iter()
                .flatten()
                .find(|&r| contains(r))
        };
        if let Some(region) = region {
            self.start_selection(
                (column, row),
                SelectionState::Screen {
                    region,
                    anchor: (column, row),
                    focus: (column, row),
                },
            );
        }
    }

    fn start_selection(&mut self, origin: (u16, u16), selection: SelectionState) {
        self.selection = Some(selection);
        self.mouse_drag = Some(MouseDrag {
            origin,
            moved: false,
        });
    }

    fn on_mouse_drag(&mut self, column: u16, row: u16) {
        let Some(drag) = self.mouse_drag.as_mut() else {
            return;
        };
        drag.moved |= drag.origin != (column, row);
        if !drag.moved {
            return;
        }
        if matches!(self.selection, Some(SelectionState::Timeline { .. })) {
            self.scroll_towards(row);
        }
        self.extend_selection(column, row);
    }

    /// Scrolls when the mouse is dragged above or below the timeline.
    fn scroll_towards(&mut self, row: u16) {
        let inner = self.timeline_hit.inner_rect;
        if inner.is_empty() {
            return;
        }
        let above = inner.y.saturating_sub(row).min(3) as usize;
        let below = (row + 1).saturating_sub(inner.bottom()).min(3) as usize;
        self.scroll_up(above);
        self.scroll_down(below);
        self.timeline_hit.visible_start = self
            .last_total_lines
            .saturating_sub(self.last_timeline_height + self.scroll_from_bottom);
    }

    fn extend_selection(&mut self, column: u16, row: u16) {
        let pos = self.timeline_pos_from_mouse(column, row);
        match self.selection.as_mut() {
            Some(SelectionState::Timeline { focus, .. }) => *focus = pos,
            Some(SelectionState::Screen { region, focus, .. }) => {
                *focus = clamp_to_rect(column, row, *region);
            }
            None => {}
        }
    }

    fn on_mouse_up(&mut self, column: u16, row: u16) {
        let Some(drag) = self.mouse_drag.take() else {
            return;
        };
        // Compares screen cells, because the text may have moved below a mouse that did not.
        if !drag.moved && drag.origin == (column, row) {
            if let Some(SelectionState::Timeline {
                clicked_step: Some(idx),
                ..
            }) = self.selection.take()
            {
                let start = self.item_start_line(idx);
                self.toggle_item_expanded(idx, start);
            }
            return;
        }
        self.extend_selection(column, row);
        match self.selected_text() {
            Some(text) => self.copy_to_clipboard(&text, "Copied to clipboard"),
            None => self.selection = None,
        }
    }

    fn item_start_line(&self, idx: usize) -> Option<usize> {
        self.timeline_hit
            .spans
            .iter()
            .find(|s| s.item_idx == idx)
            .map(|s| s.start_line)
    }
}

fn clamp_to_rect(x: u16, y: u16, r: Rect) -> (u16, u16) {
    (
        x.clamp(r.x, r.right().saturating_sub(1).max(r.x)),
        y.clamp(r.y, r.bottom().saturating_sub(1).max(r.y)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    fn mouse(app: &mut App, kind: fn(MouseButton) -> MouseEventKind, (column, row): (u16, u16)) {
        app.handle_mouse(MouseEvent {
            kind: kind(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }

    fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
        mouse(app, MouseEventKind::Down, from);
        mouse(app, MouseEventKind::Drag, to);
        mouse(app, MouseEventKind::Up, to);
    }

    /// The text copied since the last call.
    fn copied(app: &mut App) -> Option<String> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(app.pending_osc52.take()?)
            .unwrap();
        Some(String::from_utf8(bytes).unwrap())
    }

    fn draw(app: &mut App) -> Vec<String> {
        screen(app, 80, 30)
    }

    /// The position of `text`, for lines with only narrow characters before it.
    fn find(rows: &[String], text: &str) -> (u16, u16) {
        let row = rows.iter().position(|r| r.contains(text)).unwrap();
        let col = rows[row][..rows[row].find(text).unwrap()].chars().count();
        (col as u16, row as u16)
    }

    fn message(text: &str) -> TimelineItem {
        TimelineItem::AssistantMessage {
            id: None,
            text: text.into(),
            timestamp: chrono::Local::now(),
        }
    }

    fn thought(text: &str) -> TimelineItem {
        TimelineItem::AssistantThought {
            id: None,
            text: text.into(),
        }
    }

    #[test]
    fn a_click_expands_the_step_although_output_scrolls_it_away() {
        let mut app = test_app();
        app.push_item(message(&"filler\n\n".repeat(20)));
        app.push_item(thought("First.\nSecond."));
        let at = find(&draw(&mut app), "First");
        mouse(&mut app, MouseEventKind::Down, at);
        app.push_item(message("more\n\noutput"));
        draw(&mut app);
        mouse(&mut app, MouseEventKind::Up, at);
        assert_eq!(copied(&mut app), None);
        assert!(app.is_item_expanded(1) && app.selection.is_none());
        assert!(draw(&mut app).join("\n").contains("Second."));
    }

    #[test]
    fn a_click_below_the_conversation_does_nothing() {
        let mut app = test_app();
        app.push_item(thought("First.\nSecond."));
        let (col, row) = find(&draw(&mut app), "First");
        let below = (col, row + 5);
        mouse(&mut app, MouseEventKind::Down, below);
        mouse(&mut app, MouseEventKind::Up, below);
        assert!(!app.is_item_expanded(0));
    }

    #[test]
    fn the_selection_ends_when_its_text_changes_or_the_user_types() {
        let mut app = test_app();
        app.push_item(thought("First.\nSecond."));
        app.push_item(message("ALPHA beta"));
        let select_alpha = |app: &mut App| {
            let (col, row) = find(&draw(app), "ALPHA");
            drag(app, (col, row), (col + 4, row));
            assert_eq!(copied(app).as_deref(), Some("ALPHA"));
            draw(app);
            assert!(app.selection.is_some());
        };

        select_alpha(&mut app);
        app.toggle_item_expanded(0, None);
        draw(&mut app);
        assert!(app.selection.is_none(), "the lines moved");

        select_alpha(&mut app);
        app.push_item(message("more"));
        draw(&mut app);
        assert!(app.selection.is_some(), "the lines did not move");
        type_text(&mut app, "draft");
        app.handle_key(ctrl('c'));
        assert_eq!(copied(&mut app), None);
        assert!(app.composer.is_empty());
    }

    #[test]
    fn the_spinner_does_not_end_a_selection() {
        let mut app = test_app();
        app.busy = true;
        app.push_item(thought("First."));
        let (col, row) = find(&draw(&mut app), "Thinking…");
        drag(&mut app, (col - 2, row), (col + 8, row));
        assert_eq!(copied(&mut app).as_deref(), Some(" Thinking…"));
        draw(&mut app);
        app.tick();
        draw(&mut app);
        assert!(app.selection.is_some());
    }

    #[test]
    fn wide_characters_are_copied_from_the_screen_without_gaps() {
        let mut app = test_app();
        type_text(&mut app, "xy 你好世界");
        let (col, row) = find(&draw(&mut app), "xy");
        drag(&mut app, (col, row), (col + 10, row));
        assert_eq!(copied(&mut app).as_deref(), Some("xy 你好世界"));
    }

    #[test]
    fn a_selection_in_the_sidebar_survives_its_toast_and_ends_when_the_window_shrinks() {
        let mut app = test_app();
        let (col, row) = find(&screen(&mut app, 140, 30), "SESSION");
        assert!(col > 100, "in the sidebar");
        drag(&mut app, (col + 4, row), (col + 10, row + 3));
        let text = copied(&mut app).unwrap();
        let shown = screen(&mut app, 140, 30).join("\n");
        assert!(shown.contains("Copied to clipboard"));
        screen(&mut app, 140, 30);
        assert_eq!(app.selected_text(), Some(text));

        draw(&mut app);
        assert!(app.selection.is_none());
    }

    #[test]
    fn esc_answers_a_request_that_arrives_while_text_is_selected() {
        let mut app = test_app();
        type_text(&mut app, "draft");
        let (col, row) = find(&draw(&mut app), "draft");
        drag(&mut app, (col, row), (col + 4, row));
        assert!(app.selection.is_some());
        let (responder, mut response) = tokio::sync::oneshot::channel();
        app.on_permission_request(PendingPermission {
            request: serde_json::from_value(serde_json::json!({
                "sessionId": "s1", "toolCall": {"toolCallId": "t"}, "options": []
            }))
            .unwrap(),
            responder,
        });
        app.handle_key(key(KeyCode::Esc));
        assert!(response.try_recv().is_ok());
    }
}
