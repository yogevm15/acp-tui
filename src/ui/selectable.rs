//! Which parts of rendered lines are text that a selection copies.
//!
//! Besides text, lines contain decorations such as bars, bullets and indentation, and many line
//! breaks exist only because the text was wrapped. Both facts are stored in the lines themselves, by
//! *removing* modifiers that nothing ever adds. The marks are therefore invisible, and they survive
//! caching, prefixing and restyling.

use crate::state::TimelinePos;
use crate::ui::cells::{self, graphemes};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::ops::{Range, RangeInclusive};

const NOT_TEXT: Modifier = Modifier::HIDDEN;
const CONTINUES: Modifier = Modifier::SLOW_BLINK;
const CONTINUES_AFTER_SPACE: Modifier = Modifier::RAPID_BLINK;

/// Marks a span that is not part of the text.
pub fn decoration(mut span: Span<'static>) -> Span<'static> {
    span.style = span.style.remove_modifier(NOT_TEXT);
    span
}

/// Marks a whole line that is not part of the text, unlike an empty line of the text.
pub fn decoration_line(mut line: Line<'static>) -> Line<'static> {
    line.style = line.style.remove_modifier(NOT_TEXT);
    line
}

/// Marks a line that continues the previous one, from which wrapping removed a space or nothing.
pub fn continuation(mut line: Line<'static>, after_space: bool) -> Line<'static> {
    line.style = line.style.remove_modifier(if after_space {
        CONTINUES_AFTER_SPACE
    } else {
        CONTINUES
    });
    line
}

fn is_marked(style: Style, mark: Modifier) -> bool {
    style.sub_modifier.contains(mark)
}

/// For each span of `line`, the byte range of its text within the columns `cols`.
pub fn selected_ranges(line: &Line<'_>, cols: RangeInclusive<usize>) -> Vec<Range<usize>> {
    let mut col = 0;
    line.spans
        .iter()
        .map(|span| {
            let is_text = !is_marked(line.style, NOT_TEXT) && !is_marked(span.style, NOT_TEXT);
            let mut range = 0..0;
            for (i, grapheme, width) in graphemes(&span.content) {
                if is_text && col <= *cols.end() && col + width.max(1) > *cols.start() {
                    if range.is_empty() {
                        range.start = i;
                    }
                    range.end = i + grapheme.len();
                }
                col += width;
            }
            range
        })
        .collect()
}

/// The columns of line `line` in a selection from `start` to `end`, both inclusive.
pub fn selected_columns(
    line: usize,
    start: TimelinePos,
    end: TimelinePos,
) -> Option<RangeInclusive<usize>> {
    (start.line..=end.line).contains(&line).then(|| {
        let first = if line == start.line { start.col } else { 0 };
        let last = if line == end.line {
            end.col
        } else {
            usize::MAX
        };
        first..=last
    })
}

/// The text from `start` to `end`, both inclusive, as it was before wrapping and decorating.
pub fn copy_text(lines: &[Line<'_>], start: TimelinePos, end: TimelinePos) -> String {
    let mut out = String::new();
    let mut is_first = true;
    for (i, line) in lines.iter().enumerate().skip(start.line) {
        let Some(cols) = selected_columns(i, start, end) else {
            break;
        };
        if is_marked(line.style, NOT_TEXT) {
            continue;
        }
        if is_marked(line.style, CONTINUES_AFTER_SPACE) && !is_first {
            out.push(' ');
        } else if !is_marked(line.style, CONTINUES) && !is_first {
            trim_trailing_spaces(&mut out);
            out.push('\n');
        }
        is_first = false;
        for (span, range) in line.spans.iter().zip(selected_ranges(line, cols)) {
            out.push_str(&span.content[range]);
        }
    }
    without_blank_end(out)
}

/// The part of each row that a selection between two screen positions `(column, row)` covers. All
/// rows but the first and the last are covered over the full width of `region`.
pub fn selected_rows(
    region: Rect,
    anchor: (u16, u16),
    focus: (u16, u16),
) -> impl Iterator<Item = Rect> {
    let by_row = |(x, y): (u16, u16)| (y, x);
    let (first, last) = if by_row(anchor) <= by_row(focus) {
        (anchor, focus)
    } else {
        (focus, anchor)
    };
    region.rows().filter_map(move |row| {
        // The screen may have become narrower since the selection was made.
        let left = if row.y == first.1 {
            first.0.min(row.right())
        } else {
            row.x
        };
        let right = if row.y == last.1 {
            row.right().min(last.0 + 1)
        } else {
            row.right()
        };
        let selected = Rect {
            x: left,
            width: right.saturating_sub(left),
            ..row
        };
        (first.1..=last.1).contains(&row.y).then_some(selected)
    })
}

/// The text on the screen between two positions `(column, row)`, line by line within `region`.
pub fn copy_screen_text(
    buf: &Buffer,
    region: Rect,
    anchor: (u16, u16),
    focus: (u16, u16),
) -> String {
    let region = region.intersection(buf.area);
    let rows = selected_rows(region, anchor, focus).map(|row| {
        let mut text = String::new();
        // Starts at the edge to tell the second cell of a wide character from a space.
        let mut x = region.x;
        while x < row.right() {
            let symbol = buf[(x, row.y)].symbol();
            let width = (cells::width(symbol) as u16).max(1);
            if x + width > row.x {
                text.push_str(symbol);
            }
            x += width;
        }
        trim_trailing_spaces(&mut text);
        text
    });
    without_blank_end(rows.collect::<Vec<_>>().join("\n"))
}

fn without_blank_end(mut text: String) -> String {
    trim_trailing_spaces(&mut text);
    if text.trim().is_empty() {
        text.clear();
    }
    text
}

fn trim_trailing_spaces(s: &mut String) {
    s.truncate(s.trim_end_matches(' ').len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::markdown::render_markdown;
    use crate::ui::theme::Theme;

    fn copy_all(markdown: &str, width: usize) -> String {
        let lines = render_markdown(markdown, width, &Theme::opencode_dark());
        let start = TimelinePos { line: 0, col: 0 };
        let end = TimelinePos {
            line: lines.len() - 1,
            col: usize::MAX,
        };
        copy_text(&lines, start, end)
    }

    #[test]
    fn wrapped_text_is_copied_as_one_line() {
        let words = "word ".repeat(40);
        assert_eq!(copy_all(&words, 30), words.trim_end());
        let url = format!("https://example.com/{}", "x".repeat(80));
        assert_eq!(
            copy_all(&format!("see {url} now"), 30),
            format!("see {url} now")
        );
        assert_eq!(
            copy_all("- first item that wraps\n- second", 14),
            "• first item that wraps\n• second"
        );
    }

    #[test]
    fn code_is_copied_without_its_frame() {
        let code = format!("if x:\n\n    call({})", "a, ".repeat(20) + "b");
        assert_eq!(copy_all(&format!("```py\n{code}\n```"), 40), code);
    }

    #[test]
    fn wide_clusters_do_not_shift_the_selection() {
        let line = Line::raw("❤️❤️❤️❤️ abcdef");
        let at = |col| TimelinePos { line: 0, col };
        assert_eq!(copy_text(&[line], at(9), at(11)), "abc");
    }
}
