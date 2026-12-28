//! Table layout.

use super::wrap::{spans_width, wrap, wrap_styled_spans};
use crate::ui::theme::Theme;
use pulldown_cmark::Alignment;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// Columns are never squeezed below this; a table that would need it is shown as a list.
const MIN_COLUMN: usize = 8;

type Cell = Vec<Span<'static>>;

/// A table whose first row is the header.
pub(super) struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    pub fn new(alignments: Vec<Alignment>) -> Self {
        Self {
            alignments,
            rows: Vec::new(),
        }
    }

    pub fn start_row(&mut self) {
        self.rows.push(Vec::new());
    }

    pub fn push_cell(&mut self, cell: Cell) {
        if let Some(row) = self.rows.last_mut() {
            row.push(cell);
        }
    }

    pub fn in_header(&self) -> bool {
        self.rows.len() <= 1
    }

    pub fn render(self, max_width: usize, theme: &Theme) -> Vec<Line<'static>> {
        match column_widths(&self.natural_widths(), max_width) {
            Some(widths) => self.render_grid(&widths, theme),
            None => self.render_list(max_width, theme),
        }
    }

    fn natural_widths(&self) -> Vec<usize> {
        (0..self.alignments.len())
            .map(|col| {
                let cells = self.rows.iter().filter_map(|row| row.get(col));
                cells.map(|c| spans_width(c)).max().unwrap_or(0).max(1)
            })
            .collect()
    }

    fn render_grid(self, widths: &[usize], theme: &Theme) -> Vec<Line<'static>> {
        let border = Style::default().fg(theme.border);
        let rule: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
        let rule = Line::from(Span::styled(format!("├{}┤", rule.join("┼")), border));

        let rows: Vec<Vec<Line>> = self
            .rows
            .into_iter()
            .map(|row| grid_row(row, widths, &self.alignments, border))
            .collect();
        // Without rules, rows of several lines would run into each other.
        let rule_every_row = rows.iter().skip(1).any(|row| row.len() > 1);
        let count = rows.len();
        let mut out = Vec::new();
        for (i, row) in rows.into_iter().enumerate() {
            out.extend(row);
            if i + 1 < count && (i == 0 || rule_every_row) {
                out.push(rule.clone());
            }
        }
        out
    }

    /// One `header: value` line per cell, with a blank line between rows.
    fn render_list(self, max_width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let mut rows = self.rows.into_iter();
        let header = rows.next().unwrap_or_default();
        if rows.len() == 0 {
            return header
                .into_iter()
                .flat_map(|cell| wrap_styled_spans(cell, max_width, vec![], vec![Span::raw("  ")]))
                .collect();
        }
        let mut out = Vec::new();
        for row in rows {
            if !out.is_empty() {
                out.push(Line::default());
            }
            for (name, value) in header.iter().zip(row) {
                let mut spans = name.clone();
                spans.push(Span::styled(": ", Style::default().fg(theme.text_dim)));
                spans.extend(value);
                out.extend(wrap_styled_spans(
                    spans,
                    max_width,
                    vec![],
                    vec![Span::raw("  ")],
                ));
            }
        }
        out
    }
}

pub(super) fn header_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.primary)
        .add_modifier(Modifier::BOLD)
}

/// Column widths that fit into `max_width`: columns get their natural width while it is below an
/// equal share of the space, and the others divide the rest. `None` if that is too narrow to read.
fn column_widths(natural: &[usize], max_width: usize) -> Option<Vec<usize>> {
    let mut space = max_width.checked_sub(natural.len() * 3 + 1)?;
    let mut widths = vec![0; natural.len()];
    let mut by_width: Vec<usize> = (0..natural.len()).collect();
    by_width.sort_by_key(|&col| natural[col]);
    for (i, &col) in by_width.iter().enumerate() {
        let share = space / (natural.len() - i);
        if natural[col] > share && share < MIN_COLUMN {
            return None;
        }
        widths[col] = natural[col].min(share);
        space -= widths[col];
    }
    Some(widths)
}

fn grid_row(
    row: Vec<Cell>,
    widths: &[usize],
    alignments: &[Alignment],
    border: Style,
) -> Vec<Line<'static>> {
    let mut row = row.into_iter();
    let mut cells: Vec<_> = widths
        .iter()
        .map(|&w| wrap(row.next().unwrap_or_default(), w, vec![], vec![]).into_iter())
        .collect();
    let height = cells.iter().map(ExactSizeIterator::len).max().unwrap_or(0);
    (0..height)
        .map(|_| {
            let mut spans = vec![Span::styled("│ ", border)];
            for (col, (cell, &width)) in cells.iter_mut().zip(widths).enumerate() {
                if col > 0 {
                    spans.push(Span::styled(" │ ", border));
                }
                let text = cell.next().unwrap_or_default().spans;
                let pad = width.saturating_sub(spans_width(&text));
                let left = match alignments[col] {
                    Alignment::Right => pad,
                    Alignment::Center => pad / 2,
                    Alignment::Left | Alignment::None => 0,
                };
                spans.push(Span::raw(" ".repeat(left)));
                spans.extend(text);
                spans.push(Span::raw(" ".repeat(pad - left)));
            }
            spans.push(Span::styled(" │", border));
            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::markdown::render_markdown;

    fn render(markdown: &str, width: usize) -> Vec<String> {
        render_markdown(markdown, width, &Theme::opencode_dark())
            .iter()
            .map(Line::to_string)
            .collect()
    }

    #[test]
    fn wide_columns_share_the_space_left_by_narrow_ones() {
        assert_eq!(column_widths(&[4, 100, 6], 60), Some(vec![4, 40, 6]));
        assert_eq!(column_widths(&[3, 5], 60), Some(vec![3, 5]));
        assert_eq!(column_widths(&[30; 8], 40), None);
    }

    #[test]
    fn long_cells_wrap_inside_their_column() {
        let lines = render(
            "|Flag|Description|\n|--|--|\n|-v|a long description that wraps|\n|-q|quiet|\n",
            28,
        );
        assert_eq!(
            lines,
            [
                "│ Flag │ Description       │",
                "├──────┼───────────────────┤",
                "│ -v   │ a long            │",
                "│      │ description that  │",
                "│      │ wraps             │",
                "├──────┼───────────────────┤",
                "│ -q   │ quiet             │",
            ]
        );
    }

    #[test]
    fn cjk_cells_keep_the_borders_straight() {
        let lines = render(
            "|名前|x|\n|--|--|\n|日本語のとても長いセルの内容です|y|\n",
            24,
        );
        assert!(lines.len() > 3);
        for line in &lines {
            assert_eq!(crate::ui::cells::width(line), 24, "{line}");
        }
        let text: String = lines.concat().replace(['│', ' ', 'y'], "");
        assert!(text.contains("日本語のとても長いセルの内容です"));
    }

    #[test]
    fn aligns_columns_and_keeps_inline_content() {
        let lines = render(
            "|n|c|t|\n|--:|:-:|--|\n|1|x|`a` <br>[l](http://u) Vec<T>|\n|100|abc||\n",
            60,
        );
        assert_eq!(lines[2], "│   1 │  x  │ `a`  l (http://u) Vec<T> │");
        assert_eq!(lines[3], "│ 100 │ abc │                          │");
    }

    #[test]
    fn too_many_columns_become_a_list() {
        let lines = render(
            "|a|b|c|d|\n|-|-|-|-|\n|first value|second value|third value|fourth|\n|1|2|3|4|\n",
            30,
        );
        assert_eq!(
            lines[..5],
            [
                "a: first value",
                "b: second value",
                "c: third value",
                "d: fourth",
                ""
            ]
        );
        assert_eq!(lines[5], "a: 1");
    }
}
