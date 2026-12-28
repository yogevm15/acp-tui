//! Text selection highlighting.

use super::*;
use ratatui::buffer::Buffer;
use std::ops::RangeInclusive;

/// Highlights the text that a selection of `cols` copies from `line`.
pub(super) fn highlight_line_selection(
    line: &Line<'static>,
    cols: RangeInclusive<usize>,
    sel_bg: Color,
) -> Line<'static> {
    if line.width() == 0 {
        return Line::styled(" ", Style::default().bg(sel_bg));
    }
    let ranges = selected_ranges(line, cols);
    let spans = line.spans.iter().zip(ranges).flat_map(|(span, range)| {
        let text = span.content.as_ref();
        [
            (&text[..range.start], span.style),
            (&text[range.clone()], span.style.bg(sel_bg)),
            (&text[range.end..], span.style),
        ]
        .into_iter()
        .filter(|(part, _)| !part.is_empty())
        .map(|(part, style)| Span::styled(part.to_string(), style))
    });
    Line::from(spans.collect::<Vec<_>>()).style(line.style)
}

/// Highlights the cells between two screen positions `(column, row)`, line by line within `region`.
pub(super) fn highlight_screen_selection(
    buf: &mut Buffer,
    region: Rect,
    anchor: (u16, u16),
    focus: (u16, u16),
    sel_bg: Color,
) {
    for row in selected_rows(region.intersection(buf.area), anchor, focus) {
        buf.set_style(row, Style::default().bg(sel_bg));
    }
}
