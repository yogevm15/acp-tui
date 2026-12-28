//! Mouse handling and text selection.

use super::*;

impl App {
    pub(super) fn effective_timeline_start(&self) -> usize {
        self.last_total_lines
            .saturating_sub(self.last_timeline_height + self.scroll_from_bottom)
    }

    pub(super) fn timeline_pos_from_mouse(&self, column: u16, row: u16) -> TimelinePos {
        let inner = self.timeline_hit.inner_rect;
        let max_line = self.last_total_lines.saturating_sub(1);
        let eff_start = self.effective_timeline_start();
        let row_offset = if inner.height == 0 {
            0
        } else {
            let max_y = inner.y.saturating_add(inner.height).saturating_sub(1);
            row.clamp(inner.y, max_y).saturating_sub(inner.y) as usize
        };
        let line = eff_start.saturating_add(row_offset).min(max_line);
        let col = column.saturating_sub(inner.x).min(inner.width) as usize;
        TimelinePos { line, col }
    }

    pub fn clear_selection(&mut self) {
        if self.selection.take().is_some() {
            self.dirty = true;
        }
        self.selection_dragging = false;
    }

    fn timeline_selection(&self, anchor: TimelinePos, focus: TimelinePos) -> String {
        let first = anchor.line.min(focus.line);
        let last = anchor.line.max(focus.line);
        let lines = crate::ui::render::timeline_text(self, first..last + 1);
        let relative = |pos: TimelinePos| TimelinePos {
            line: pos.line - first,
            ..pos
        };
        extract_timeline_selection(&lines, relative(anchor), relative(focus))
    }

    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection.as_ref()?;
        let text = match sel {
            SelectionState::Timeline { anchor, focus, .. } => {
                if anchor == focus {
                    return None;
                }
                self.timeline_selection(*anchor, *focus)
            }
            SelectionState::Screen {
                region,
                anchor,
                focus,
                moved,
            } => {
                if !(*moved || anchor != focus) || anchor == focus {
                    return None;
                }
                extract_screen_selection(&self.last_screen_buf, *region, *anchor, *focus)
            }
        };
        (!text.is_empty()).then_some(text)
    }

    pub fn handle_mouse(&mut self, ev: MouseEvent) {
        let contains = |r: Rect| {
            ev.column >= r.x
                && ev.column < r.x.saturating_add(r.width)
                && ev.row >= r.y
                && ev.row < r.y.saturating_add(r.height)
        };
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.clear_selection();
                if self.modal.is_some() {
                    if let Some(region) = self.timeline_hit.modal_rect
                        && contains(region)
                    {
                        self.selection = Some(SelectionState::Screen {
                            region,
                            anchor: (ev.column, ev.row),
                            focus: (ev.column, ev.row),
                            moved: false,
                        });
                        self.selection_dragging = true;
                    }
                    return;
                }
                if self.timeline_hit.completion_rect.is_some_and(contains)
                    || self.timeline_hit.toast_rects.iter().copied().any(contains)
                {
                    return;
                }
                if self.timeline_hit.jump_pill_rect.is_some_and(contains) {
                    self.scroll_from_bottom = 0;
                    self.dirty = true;
                    return;
                }
                if contains(self.timeline_hit.activity_rect)
                    && let Some(idx) = self.active_step_index()
                {
                    if self.scroll_from_bottom > 0 {
                        self.scroll_from_bottom = 0;
                        self.toggle_item_expanded(idx, None);
                    } else {
                        let start = self
                            .timeline_hit
                            .spans
                            .iter()
                            .find(|s| s.item_idx == idx)
                            .map(|s| s.start_line);
                        self.toggle_item_expanded(idx, start);
                    }
                    return;
                }
                if contains(self.timeline_hit.view_rect) && self.last_total_lines > 0 {
                    let pos = self.timeline_pos_from_mouse(ev.column, ev.row);
                    let pending_toggle = self
                        .timeline_hit
                        .spans
                        .iter()
                        .find(|s| pos.line >= s.start_line && pos.line < s.end_line)
                        .filter(|s| s.expandable)
                        .map(|s| (s.item_idx, Some(s.start_line)));
                    self.selection = Some(SelectionState::Timeline {
                        anchor: pos,
                        focus: pos,
                        moved: false,
                        pending_toggle,
                    });
                    self.selection_dragging = true;
                    return;
                }
                if let Some(region) = self
                    .timeline_hit
                    .sidebar_rect
                    .filter(|&r| contains(r))
                    .or_else(|| self.timeline_hit.composer_rect.filter(|&r| contains(r)))
                {
                    self.selection = Some(SelectionState::Screen {
                        region,
                        anchor: (ev.column, ev.row),
                        focus: (ev.column, ev.row),
                        moved: false,
                    });
                    self.selection_dragging = true;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if !self.selection_dragging {
                    return;
                }
                let inner = self.timeline_hit.inner_rect;
                match self.selection.as_ref() {
                    Some(SelectionState::Timeline { .. }) => {
                        if inner.height > 0 {
                            if ev.row < inner.y {
                                self.scroll_up((inner.y - ev.row).min(3) as usize);
                            } else {
                                let bottom = inner.y.saturating_add(inner.height);
                                if ev.row >= bottom {
                                    self.scroll_down(
                                        (ev.row - bottom.saturating_sub(1)).min(3) as usize
                                    );
                                }
                            }
                        }
                        let pos = self.timeline_pos_from_mouse(ev.column, ev.row);
                        if let Some(SelectionState::Timeline {
                            anchor,
                            focus,
                            moved,
                            pending_toggle,
                        }) = self.selection.as_mut()
                        {
                            if pos != *anchor {
                                *moved = true;
                                *pending_toggle = None;
                            }
                            *focus = pos;
                            self.dirty = true;
                        }
                    }
                    Some(SelectionState::Screen { region, .. }) => {
                        let region = *region;
                        let clamped = clamp_to_rect(ev.column, ev.row, region);
                        if let Some(SelectionState::Screen {
                            anchor,
                            focus,
                            moved,
                            ..
                        }) = self.selection.as_mut()
                        {
                            if clamped != *anchor {
                                *moved = true;
                            }
                            *focus = clamped;
                            self.dirty = true;
                        }
                    }
                    None => {}
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if !self.selection_dragging {
                    return;
                }
                self.selection_dragging = false;
                self.dirty = true;

                let computed_timeline_focus = (self.last_total_lines > 0)
                    .then(|| self.timeline_pos_from_mouse(ev.column, ev.row));
                let mut toggle_target: Option<(usize, Option<usize>)> = None;
                let mut copied_text: Option<String> = None;
                let mut clear = false;

                match self.selection.as_mut() {
                    Some(SelectionState::Timeline {
                        anchor,
                        focus,
                        moved,
                        pending_toggle,
                    }) => {
                        if let Some(pos) = computed_timeline_focus {
                            *focus = pos;
                        }
                        let end_pos = *focus;
                        let start_pos = *anchor;
                        let was_moved = *moved;
                        let pending = *pending_toggle;
                        *pending_toggle = None;

                        if start_pos != end_pos {
                            let text = self.timeline_selection(start_pos, end_pos);
                            if !text.is_empty() {
                                copied_text = Some(text);
                            } else {
                                clear = true;
                            }
                        } else {
                            clear = true;
                            if !was_moved {
                                toggle_target = pending;
                            }
                        }
                    }
                    Some(SelectionState::Screen {
                        region,
                        anchor,
                        focus,
                        moved,
                    }) => {
                        let end_pos = clamp_to_rect(ev.column, ev.row, *region);
                        *focus = end_pos;
                        if (*moved || *anchor != end_pos) && *anchor != end_pos {
                            let text = extract_screen_selection(
                                &self.last_screen_buf,
                                *region,
                                *anchor,
                                end_pos,
                            );
                            if !text.is_empty() {
                                copied_text = Some(text);
                            } else {
                                clear = true;
                            }
                        } else {
                            clear = true;
                        }
                    }
                    None => {}
                }

                if clear {
                    self.selection = None;
                }
                if let Some(text) = copied_text {
                    self.copy_to_clipboard(&text, "Copied to clipboard");
                } else if let Some((item_idx, start_line)) = toggle_target {
                    self.toggle_item_expanded(item_idx, start_line);
                }
            }
            MouseEventKind::ScrollUp => {
                self.dirty = true;
                match self.modal.as_mut() {
                    Some(ActiveModal::Logs(l)) => l.scroll = l.scroll.saturating_add(3),
                    Some(ActiveModal::Permission(p)) => {
                        p.diff_scroll = p.diff_scroll.saturating_sub(3)
                    }
                    Some(ActiveModal::Help(h)) => h.scroll = h.scroll.saturating_sub(3),
                    None => self.scroll_up(3),
                    _ => {}
                }
            }
            MouseEventKind::ScrollDown => {
                self.dirty = true;
                match self.modal.as_mut() {
                    Some(ActiveModal::Logs(l)) => l.scroll = l.scroll.saturating_sub(3),
                    Some(ActiveModal::Permission(p)) => {
                        p.diff_scroll = p.diff_scroll.saturating_add(3)
                    }
                    Some(ActiveModal::Help(h)) => h.scroll = h.scroll.saturating_add(3),
                    None => self.scroll_down(3),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

pub(super) fn clamp_to_rect(x: u16, y: u16, r: Rect) -> (u16, u16) {
    if r.is_empty() {
        return (x, y);
    }
    let cx = x.clamp(r.x, r.x.saturating_add(r.width).saturating_sub(1));
    let cy = y.clamp(r.y, r.y.saturating_add(r.height).saturating_sub(1));
    (cx, cy)
}

pub(super) fn extract_timeline_selection(
    lines: &[String],
    anchor: TimelinePos,
    focus: TimelinePos,
) -> String {
    if lines.is_empty() || anchor == focus {
        return String::new();
    }
    let (start, end) = if anchor <= focus {
        (anchor, focus)
    } else {
        (focus, anchor)
    };
    let last_idx = lines.len().saturating_sub(1);
    let s_line = start.line.min(last_idx);
    let e_line = end.line.min(last_idx);
    let mut out_lines = Vec::with_capacity(e_line - s_line + 1);
    for line_idx in s_line..=e_line {
        let text = &lines[line_idx];
        let col_start = if line_idx == s_line { start.col } else { 0 };
        let col_end = if line_idx == e_line {
            end.col
        } else {
            usize::MAX
        };
        if col_start > col_end {
            out_lines.push(String::new());
            continue;
        }
        let mut line_out = String::new();
        let mut cur_w = 0usize;
        let mut prev_sel = false;
        for ch in text.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            let selected = if cw == 0 {
                prev_sel
            } else {
                cur_w <= col_end && cur_w + cw > col_start
            };
            prev_sel = selected;
            if selected {
                line_out.push(ch);
            }
            cur_w += cw;
        }
        out_lines.push(line_out.trim_end().to_string());
    }
    let joined = out_lines.join("\n");
    if joined.trim().is_empty() {
        String::new()
    } else {
        joined
    }
}

pub(super) fn extract_screen_selection(
    buf: &ScreenTextBuffer,
    region: Rect,
    anchor: (u16, u16),
    focus: (u16, u16),
) -> String {
    if buf.width == 0 || buf.height == 0 || region.is_empty() || anchor == focus {
        return String::new();
    }
    let a = (anchor.1, anchor.0);
    let b = (focus.1, focus.0);
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let r_left = region.x;
    let r_right = region
        .x
        .saturating_add(region.width)
        .saturating_sub(1)
        .min(buf.width.saturating_sub(1));
    let r_top = region.y;
    let r_bottom = region
        .y
        .saturating_add(region.height)
        .saturating_sub(1)
        .min(buf.height.saturating_sub(1));

    let mut out_lines = Vec::new();
    for y in start.0.max(r_top)..=end.0.min(r_bottom) {
        let x0 = if y == start.0 {
            start.1.max(r_left)
        } else {
            r_left
        };
        let x1 = if y == end.0 {
            end.1.min(r_right)
        } else {
            r_right
        };
        if x0 > x1 {
            out_lines.push(String::new());
            continue;
        }
        let mut row_s = String::new();
        for x in x0..=x1 {
            let idx = y as usize * buf.width as usize + x as usize;
            if let Some(Some(sym)) = buf.cells.get(idx) {
                row_s.push_str(sym);
            }
        }
        out_lines.push(row_s.trim_end().to_string());
    }
    let joined = out_lines.join("\n");
    if joined.trim().is_empty() {
        String::new()
    } else {
        joined
    }
}
