//! Text selection highlighting and screen text capture.

use super::*;

pub(super) fn highlight_line_selection(
    line: Line<'static>,
    col_start: usize,
    col_end_inclusive: usize,
    full_line_to_end: bool,
    sel_bg: Color,
) -> Line<'static> {
    if col_start > col_end_inclusive {
        return line;
    }
    let plain_len_trimmed = line_plain_text(&line).trim_end().width();
    let effective_end = if full_line_to_end {
        plain_len_trimmed.saturating_sub(1)
    } else {
        col_end_inclusive
    };
    if full_line_to_end && plain_len_trimmed == 0 && col_start == 0 {
        return Line::from(Span::styled(" ", Style::default().bg(sel_bg)));
    }
    if col_start > effective_end {
        return line;
    }

    let mut out_spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len());
    let mut cur_w = 0usize;
    let mut prev_sel = false;

    for span in line.spans {
        let base_style = span.style;
        let mut buf = String::new();
        let mut buf_sel: Option<bool> = None;

        for ch in span.content.chars() {
            let cw = ch.width().unwrap_or(0);
            let selected = if cw == 0 {
                prev_sel
            } else {
                cur_w <= effective_end && cur_w + cw > col_start
            };
            prev_sel = selected;
            if buf_sel.is_some_and(|s| s != selected) {
                let st = if buf_sel == Some(true) {
                    base_style.bg(sel_bg)
                } else {
                    base_style
                };
                out_spans.push(Span::styled(std::mem::take(&mut buf), st));
            }
            buf_sel = Some(selected);
            buf.push(ch);
            cur_w += cw;
        }

        if !buf.is_empty() {
            let st = if buf_sel == Some(true) {
                base_style.bg(sel_bg)
            } else {
                base_style
            };
            out_spans.push(Span::styled(buf, st));
        }
    }

    Line::from(out_spans).style(line.style)
}

pub(super) fn capture_screen_text(buf: &ratatui::buffer::Buffer, out: &mut ScreenTextBuffer) {
    let w = buf.area.width;
    let h = buf.area.height;
    out.width = w;
    out.height = h;
    let total = w as usize * h as usize;
    out.cells.clear();
    out.cells.reserve(total);
    for y in buf.area.y..buf.area.y.saturating_add(h) {
        for x in buf.area.x..buf.area.x.saturating_add(w) {
            let cell = &buf[(x, y)];
            if cell.skip {
                out.cells.push(None);
            } else {
                out.cells.push(Some(cell.symbol().to_string()));
            }
        }
    }
}

pub(super) fn highlight_screen_selection(
    buf: &mut ratatui::buffer::Buffer,
    region: Rect,
    anchor: (u16, u16),
    focus: (u16, u16),
    sel_bg: Color,
) {
    let region = region.intersection(buf.area);
    if region.is_empty() {
        return;
    }
    let a = (anchor.1, anchor.0);
    let b = (focus.1, focus.0);
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let r_left = region.x;
    let r_right = region.x.saturating_add(region.width).saturating_sub(1);
    let r_top = region.y;
    let r_bottom = region.y.saturating_add(region.height).saturating_sub(1);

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
            continue;
        }
        for x in x0..=x1 {
            buf[(x, y)].set_bg(sel_bg);
        }
    }
}
