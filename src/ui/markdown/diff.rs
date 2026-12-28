//! Unified diffs with line numbers.

use super::strip_ansi;
use super::wrap::truncate;
use crate::ui::cells;
use crate::ui::selectable::{continuation, decoration};
use crate::ui::theme::Theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use similar::{Change, ChangeTag, TextDiff};
use std::ops::Range;
use std::time::Duration;

const DIFF_TIMEOUT: Duration = Duration::from_millis(50);

#[derive(Debug, Clone)]
pub struct DiffSummary {
    pub added: usize,
    pub removed: usize,
    pub total_lines: usize,
    pub lines: Vec<Line<'static>>,
}

/// Compute a rich unified diff with line numbers and red/green styling using `similar`.
///
/// Long lines are cut off in a preview, which is a diff with `max_display_lines`, and wrapped
/// otherwise. Diffs of large rewritten files are approximate, as the search for a minimal one is cut short.
pub fn render_unified_diff(
    old_text: Option<&str>,
    new_text: &str,
    max_width: usize,
    max_display_lines: Option<usize>,
    theme: &Theme,
) -> DiffSummary {
    let old = old_text.unwrap_or("");
    let diff = TextDiff::configure()
        .timeout(DIFF_TIMEOUT)
        .diff_lines(old, new_text);

    let mut added = 0;
    let mut removed = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }

    let line_count = diff.old_slices().len().max(diff.new_slices().len());
    let style = LineStyle {
        theme,
        max_width,
        wrap: max_display_lines.is_none(),
        number_w: line_count.to_string().len().max(4),
        show_cr: mixes_line_endings(old, new_text),
        show_missing_newline: !old.is_empty()
            && !new_text.is_empty()
            && old.ends_with('\n') != new_text.ends_with('\n'),
    };

    let limit = max_display_lines.unwrap_or(usize::MAX);
    let mut total_lines = 0;
    let mut lines = Vec::new();
    // Lines beyond the limit are only counted.
    let mut push = |rows: &dyn Fn() -> Vec<Line<'static>>| {
        total_lines += 1;
        if total_lines <= limit {
            lines.extend(rows());
        }
    };
    for group in diff.grouped_ops(3) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        push(&|| {
            let old = hunk_range(first.old_range().start..last.old_range().end);
            let new = hunk_range(first.new_range().start..last.new_range().end);
            vec![Line::from(Span::styled(
                format!("@@ -{old} +{new} @@"),
                Style::default().fg(theme.accent),
            ))]
        });
        for change in group.iter().flat_map(|op| diff.iter_changes(op)) {
            push(&|| style.change(&change));
            if style.show_missing_newline
                && change.tag() != ChangeTag::Equal
                && change.missing_newline()
            {
                push(&|| vec![style.missing_newline()]);
            }
        }
    }

    if total_lines > limit {
        lines.push(Line::from(Span::styled(
            format!(
                "     … +{} more diff lines (click or ctrl+o to expand)",
                total_lines - limit
            ),
            Style::default()
                .fg(theme.text_muted)
                .add_modifier(Modifier::ITALIC),
        )));
    }

    DiffSummary {
        added,
        removed,
        total_lines,
        lines,
    }
}

/// A range of lines as `start,length`. An empty range names the line before it.
fn hunk_range(range: Range<usize>) -> String {
    let start = if range.is_empty() {
        range.start
    } else {
        range.start + 1
    };
    format!("{start},{}", range.len())
}

/// Whether some lines of the two texts end with CRLF and others with LF.
fn mixes_line_endings(old: &str, new: &str) -> bool {
    let count = |pattern: &str| old.matches(pattern).count() + new.matches(pattern).count();
    let crlf = count("\r\n");
    crlf > 0 && crlf < count("\n")
}

struct LineStyle<'a> {
    theme: &'a Theme,
    max_width: usize,
    wrap: bool,
    /// Width of each of the two line number columns.
    number_w: usize,
    show_cr: bool,
    show_missing_newline: bool,
}

impl LineStyle<'_> {
    fn change(&self, change: &Change<&str>) -> Vec<Line<'static>> {
        let theme = self.theme;
        let (sign, style) = match change.tag() {
            ChangeTag::Delete => (
                "-",
                Style::default().fg(theme.diff_del_fg).bg(theme.diff_del_bg),
            ),
            ChangeTag::Insert => (
                "+",
                Style::default().fg(theme.diff_add_fg).bg(theme.diff_add_bg),
            ),
            ChangeTag::Equal => (" ", Style::default().fg(theme.text_muted)),
        };
        let number = |index: Option<usize>| index.map(|i| (i + 1).to_string()).unwrap_or_default();
        let value = change.value();
        let mut text = strip_ansi(value.trim_end_matches(['\r', '\n']));
        if self.show_cr && change.tag() != ChangeTag::Equal && value.ends_with("\r\n") {
            text.push('␍');
        }
        let text_w = self.max_width.saturating_sub(2 * self.number_w + 6).max(16);
        let rows = if self.wrap {
            cells::split(&text, text_w)
        } else {
            vec![truncate(&text, text_w)]
        };
        let first = self.gutter(&number(change.old_index()), &number(change.new_index()));
        let gutters = std::iter::once(first).chain(std::iter::repeat_with(|| self.gutter("", "")));
        rows.into_iter()
            .zip(gutters)
            .enumerate()
            .map(|(i, (row, gutter))| {
                let sign = Span::styled(format!(" {sign} "), style);
                let row = Span::styled(row, style);
                if i == 0 {
                    Line::from(vec![gutter, sign, row])
                } else {
                    continuation(Line::from(vec![gutter, decoration(sign), row]), false)
                }
            })
            .collect()
    }

    fn missing_newline(&self) -> Line<'static> {
        Line::from(vec![
            self.gutter("", ""),
            Span::styled(
                " \\ No newline at end of file",
                Style::default().fg(self.theme.text_dim),
            ),
        ])
    }

    fn gutter(&self, old: &str, new: &str) -> Span<'static> {
        let w = self.number_w;
        decoration(Span::styled(
            format!("{old:>w$} {new:>w$} │"),
            Style::default().fg(self.theme.text_dim),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TimelinePos;
    use crate::ui::selectable::copy_text;
    use std::time::Instant;

    fn render(old: Option<&str>, new: &str) -> Vec<String> {
        render_unified_diff(old, new, 60, None, &Theme::opencode_dark())
            .lines
            .iter()
            .map(Line::to_string)
            .collect()
    }

    #[test]
    fn long_lines_wrap_unless_the_diff_is_a_preview() {
        let line = "0123456789".repeat(6);
        let full = render(None, &line);
        assert_eq!(full.len(), 3);
        assert!(full[1].ends_with("012345") && full[2].starts_with("          │ + 6789"));
        let full = render_unified_diff(None, &line, 60, None, &Theme::opencode_dark());
        let start = TimelinePos { line: 1, col: 0 };
        let end = TimelinePos {
            line: 2,
            col: usize::MAX,
        };
        assert_eq!(copy_text(&full.lines, start, end), format!(" + {line}"));
        let preview = render_unified_diff(None, &line, 60, Some(5), &Theme::opencode_dark());
        assert_eq!(preview.lines.len(), 2);
        assert!(preview.lines[1].to_string().ends_with('…'));
    }

    #[test]
    fn a_new_file_starts_at_line_zero() {
        assert_eq!(render(None, "a"), ["@@ -0,0 +1,1 @@", "        1 │ + a"]);
    }

    #[test]
    fn shows_changes_of_line_endings_only() {
        assert_eq!(
            render(Some("a"), "a\n")[1..],
            [
                "   1      │ - a",
                "          │ \\ No newline at end of file",
                "        1 │ + a",
            ]
        );
        assert_eq!(
            render(Some("a\r\n"), "a\n")[1..],
            ["   1      │ - a␍", "        1 │ + a"]
        );
        assert_eq!(
            render(Some("a\r\n"), "b\r\n")[1..],
            ["   1      │ - a", "        1 │ + b"],
            "a uniform CRLF file has nothing to point out"
        );
    }

    #[test]
    fn the_gutter_fits_the_largest_line_number() {
        let old = "x\n".repeat(9_999);
        let lines = render(Some(&old), &format!("{old}new\n"));
        let bars: Vec<_> = lines[1..].iter().map(|l| l.find('│')).collect();
        assert_eq!(bars, [Some(12); 4]);
    }

    #[test]
    fn control_characters_in_files_are_not_shown() {
        assert_eq!(render(None, "\ta\x1b[2Jb\x07\n")[1], "        1 │ +     ab");
    }

    #[test]
    fn hidden_lines_are_counted() {
        let t = Theme::opencode_dark();
        let d = render_unified_diff(None, &"x\n".repeat(20), 60, Some(5), &t);
        assert_eq!((d.added, d.total_lines, d.lines.len()), (20, 21, 6));
        assert!(d.lines[5].to_string().contains("+16 more diff lines"));
    }

    #[test]
    fn a_large_rewrite_does_not_block() {
        let text = |tag: &str| {
            (0..20_000)
                .map(|i| format!("{tag}{i}\n"))
                .collect::<String>()
        };
        let started = Instant::now();
        let t = Theme::opencode_dark();
        let d = render_unified_diff(Some(&text("old")), &text("new"), 60, Some(5), &t);
        assert_eq!((d.added, d.removed), (20_000, 20_000));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
