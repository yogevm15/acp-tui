//! Word wrapping of styled text.

use super::strip_ansi;
use crate::ui::cells;
use crate::ui::selectable::{continuation, decoration};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::ops::Range;

/// Closing punctuation that must not start a line of East Asian text.
const NO_LINE_START: &str = "、。，．！？：；）」』】》〉";

pub(super) fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| cells::width(&s.content)).sum()
}

/// Cuts `s` to `max` cells, marking the cut with an ellipsis.
pub(super) fn truncate(s: &str, max: usize) -> String {
    let mut used = 0;
    let mut fits = 0;
    for (i, g, w) in cells::graphemes(s) {
        used += w;
        if used > max {
            return format!("{}…", &s[..fits]);
        }
        if used < max {
            fits = i + g.len();
        }
    }
    s.to_string()
}

/// Word-wrap styled spans to `max_width`, applying `first_prefix` to line 0 and `cont_prefix` to
/// wrapped lines. Always returns at least one line. Control characters never reach the output.
pub fn wrap_styled_spans(
    spans: Vec<Span<'static>>,
    max_width: usize,
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    wrap(spans, max_width.max(12), first_prefix, cont_prefix)
}

/// `wrap_styled_spans` without its minimum width.
pub(super) fn wrap(
    mut spans: Vec<Span<'static>>,
    width: usize,
    first_prefix: Vec<Span<'static>>,
    cont_prefix: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    for span in &mut spans {
        if span.content.contains(char::is_control) {
            span.content = strip_ansi(&span.content).replace('\n', " ").into();
        }
    }
    let cont_prefix: Vec<_> = cont_prefix.into_iter().map(decoration).collect();
    let mut cur_w = spans_width(&first_prefix);
    let mut cur = Line::from(first_prefix);
    if cur_w + spans_width(&spans) <= width {
        cur.spans.extend(spans);
        return vec![cur];
    }
    let cont_w = spans_width(&cont_prefix);
    let mut lines = Vec::new();
    let mut has_word = false;
    let mut dropped_space = false;
    let next_line = |after_space| continuation(Line::from(cont_prefix.clone()), after_space);

    for token in tokenize(&spans) {
        if cur_w + token.width > width {
            if token.blank {
                // Spaces at a line break are dropped; the next word starts a new line, unless
                // there are only spaces before it.
                if has_word {
                    cur_w = cur_w.max(width);
                }
                dropped_space = true;
                continue;
            }
            if has_word {
                lines.push(std::mem::replace(&mut cur, next_line(dropped_space)));
                cur_w = cont_w;
            }
        }
        dropped_space = false;
        has_word |= !token.blank;
        if cur_w + token.width <= width {
            for (span, range) in token.pieces {
                push_text(&mut cur.spans, &span.content[range], span.style);
            }
            cur_w += token.width;
            continue;
        }
        // A word longer than a line, like a URL, is broken wherever the line ends.
        for (span, range) in token.pieces {
            for (_, g, w) in cells::graphemes(&span.content[range]) {
                if cur_w + w > width && cur_w > cont_w {
                    lines.push(std::mem::replace(&mut cur, next_line(false)));
                    cur_w = cont_w;
                }
                push_text(&mut cur.spans, g, span.style);
                cur_w += w;
            }
        }
    }
    lines.push(cur);
    lines
}

fn push_text(line: &mut Vec<Span<'static>>, text: &str, style: Style) {
    match line.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(text),
        _ => line.push(Span::styled(text.to_owned(), style)),
    }
}

/// A run of spaces, or a word that must not be broken. A word may span several styles, as in
/// "**bold**," where the comma belongs to the word.
struct Token<'a> {
    blank: bool,
    width: usize,
    pieces: Vec<(&'a Span<'static>, Range<usize>)>,
}

fn tokenize<'a>(spans: &'a [Span<'static>]) -> Vec<Token<'a>> {
    let mut tokens: Vec<Token<'a>> = Vec::new();
    let mut prev: Option<(&str, usize)> = None;
    for span in spans {
        for (i, g, w) in cells::graphemes(&span.content) {
            let end = i + g.len();
            match tokens.last_mut() {
                Some(token) if prev.is_some_and(|prev| !can_break(prev, (g, w))) => {
                    token.width += w;
                    match token.pieces.last_mut() {
                        Some((_, range)) if i > 0 => range.end = end,
                        _ => token.pieces.push((span, i..end)),
                    }
                }
                _ => tokens.push(Token {
                    blank: g == " ",
                    width: w,
                    pieces: vec![(span, i..end)],
                }),
            }
            prev = Some((g, w));
        }
    }
    tokens
}

/// Whether a line may end between two neighbouring graphemes, given with their widths.
fn can_break((prev, prev_w): (&str, usize), (next, next_w): (&str, usize)) -> bool {
    match (prev == " ", next == " ") {
        (false, false) => prev_w == 2 && next_w == 2 && !NO_LINE_START.contains(next),
        (prev_blank, next_blank) => prev_blank != next_blank,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn wrapped(spans: Vec<Span<'static>>, width: usize) -> Vec<String> {
        wrap(spans, width, vec![], vec![Span::raw("> ")])
            .iter()
            .map(Line::to_string)
            .collect()
    }

    #[test]
    fn an_empty_line_stays_a_line() {
        for spans in [vec![], vec![Span::raw("")]] {
            assert_eq!(wrap_styled_spans(spans, 20, vec![], vec![]).len(), 1);
        }
    }

    #[test]
    fn a_word_in_several_styles_is_not_split() {
        let bold = Style::default().fg(Color::Red);
        let spans = vec![
            Span::raw("one two "),
            Span::styled("bold", bold),
            Span::raw(", end"),
        ];
        assert_eq!(wrapped(spans, 12), ["one two ", "> bold, end"]);
    }

    #[test]
    fn long_words_fill_lines_without_leaving_blank_ones() {
        assert_eq!(
            wrapped(vec![Span::raw("  abcdefghij")], 6),
            ["  abcd", "> efgh", "> ij"]
        );
        assert_eq!(
            wrapped(vec![Span::raw("ab          ")], 6),
            ["ab"],
            "trailing spaces do not wrap"
        );
        assert_eq!(
            wrapped(vec![Span::raw("          ab cd")], 6),
            ["ab cd"],
            "indentation that does not fit is dropped"
        );
    }

    #[test]
    fn east_asian_text_breaks_between_characters_but_not_before_punctuation() {
        assert_eq!(
            wrapped(vec![Span::raw("ab 日本語。終")], 9),
            ["ab 日本", "> 語。終"]
        );
    }

    #[test]
    fn control_characters_never_reach_the_output() {
        let spans = vec![Span::raw("a\x1b[2J\x07b\nc\td")];
        assert_eq!(wrapped(spans, 40), ["ab c   d"]);
    }

    #[test]
    fn truncates_by_cells() {
        assert_eq!(truncate("abcd", 4), "abcd");
        assert_eq!(truncate("abcde", 4), "abc…");
        assert_eq!(truncate("日本語", 5), "日本…");
        assert_eq!(truncate("日本語", 4), "日…");
    }
}
