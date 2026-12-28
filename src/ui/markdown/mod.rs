//! Rendering of agent text: Markdown, code blocks, tables and diffs.

mod ansi;
mod diff;
mod highlight;
mod table;
mod wrap;

pub use ansi::{replay_output, strip_ansi};
pub use diff::render_unified_diff;
pub use highlight::highlight_code_block;
pub use wrap::wrap_styled_spans;

use crate::ui::cells;
use crate::ui::selectable::decoration;
use crate::ui::theme::Theme;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use table::Table;
use wrap::spans_width;

const QUOTE_BAR: &str = "▎ ";

/// Render Markdown text into styled, word-wrapped `ratatui::text::Line`s.
pub fn render_markdown(markdown: &str, max_width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let markdown = strip_ansi(markdown);
    let mut renderer = Renderer::new(max_width, theme);
    for event in Parser::new_ext(&markdown, options) {
        renderer.event(event);
    }
    renderer.lines
}

/// A block whose content is indented.
enum Container {
    Quote,
    Item {
        /// The bullet, number or checkbox, until the first line of the item is written.
        marker: Option<Vec<Span<'static>>>,
        marker_w: usize,
        /// Whether the item holds paragraphs, which are set apart by blank lines.
        loose: bool,
    },
}

struct Link {
    url: String,
    is_image: bool,
    /// Where the text of the link starts in `Renderer::inline`.
    start: usize,
}

struct Renderer<'a> {
    theme: &'a Theme,
    max_width: usize,
    lines: Vec<Line<'static>>,
    /// Whether the next block has to be set apart from what was written before it.
    needs_gap: bool,

    inline: Vec<Span<'static>>,
    modifiers: Vec<Modifier>,
    links: Vec<Link>,
    heading: Option<HeadingLevel>,

    containers: Vec<Container>,
    /// The next number of each open list, or `None` for bullets.
    lists: Vec<Option<u64>>,

    /// Text of the open code or HTML block.
    verbatim: Option<String>,
    code_lang: Option<String>,
    table: Option<Table>,
}

impl<'a> Renderer<'a> {
    fn new(max_width: usize, theme: &'a Theme) -> Self {
        Self {
            theme,
            max_width,
            lines: Vec::new(),
            needs_gap: false,
            inline: Vec::new(),
            modifiers: Vec::new(),
            links: Vec::new(),
            heading: None,
            containers: Vec::new(),
            lists: Vec::new(),
            verbatim: None,
            code_lang: None,
            table: None,
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) | Event::Html(t) => match &mut self.verbatim {
                Some(verbatim) => verbatim.push_str(&t),
                None => self.text(&t),
            },
            Event::InlineHtml(html) => self.inline_html(&html),
            Event::Code(c) => {
                let style = Style::default()
                    .fg(self.theme.accent)
                    .bg(self.theme.code_bg)
                    .add_modifier(Modifier::BOLD);
                self.inline.push(Span::styled(format!("`{c}`"), style));
            }
            Event::TaskListMarker(checked) => self.task_marker(checked),
            Event::SoftBreak => self.inline.push(Span::raw(" ")),
            Event::HardBreak => self.line_break(),
            Event::Rule => {
                self.start_block();
                let style = Style::default().fg(self.theme.border);
                self.push_block(|width| {
                    vec![Line::from(Span::styled("─".repeat(width.min(60)), style))]
                });
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                if let Some(Container::Item { loose, .. }) = self.containers.last_mut() {
                    *loose = true;
                }
                self.start_block();
            }
            Tag::Heading { level, .. } => {
                self.start_block();
                self.heading = Some(level);
            }
            Tag::BlockQuote(_) => {
                self.start_block();
                self.needs_gap = false;
                self.containers.push(Container::Quote);
            }
            Tag::CodeBlock(kind) => {
                self.verbatim = Some(String::new());
                self.code_lang = match kind {
                    CodeBlockKind::Fenced(info) => Some(info.into_string()),
                    CodeBlockKind::Indented => None,
                };
            }
            Tag::HtmlBlock => self.verbatim = Some(String::new()),
            Tag::List(first) => {
                if self.lists.is_empty() {
                    self.start_block();
                } else {
                    self.flush();
                }
                self.needs_gap = false;
                self.lists.push(first);
            }
            Tag::Item => self.start_item(),
            Tag::Table(alignments) => {
                self.start_block();
                self.table = Some(Table::new(alignments));
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.start_row();
                }
            }
            Tag::Strong => self.modifiers.push(Modifier::BOLD),
            Tag::Emphasis => self.modifiers.push(Modifier::ITALIC),
            Tag::Strikethrough => self.modifiers.push(Modifier::CROSSED_OUT),
            Tag::Link { dest_url, .. } => self.start_link(dest_url.into_string(), false),
            Tag::Image { dest_url, .. } => {
                self.dim("[image: ");
                self.start_link(dest_url.into_string(), true);
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = None;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.containers.pop();
            }
            TagEnd::CodeBlock => {
                let code = self.verbatim.take().unwrap_or_default();
                let lang = self.code_lang.take();
                let theme = self.theme;
                self.start_block();
                self.push_block(|width| highlight_code_block(&code, lang.as_deref(), width, theme));
            }
            TagEnd::HtmlBlock => self.html_block(),
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::Item => {
                self.flush();
                if let Some(Container::Item {
                    marker: Some(_), ..
                }) = self.containers.last()
                {
                    self.push_wrapped(Vec::new());
                }
                self.containers.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(table) = &mut self.table {
                    table.push_cell(cell);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    let theme = self.theme;
                    self.push_block(|width| table.render(width, theme));
                }
            }
            TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                self.modifiers.pop();
            }
            TagEnd::Link | TagEnd::Image => self.end_link(),
            _ => {}
        }
    }

    fn start_item(&mut self) {
        self.flush();
        let bullet = if self.lists.len() % 2 == 1 {
            "• "
        } else {
            "◦ "
        };
        let marker = match self.lists.last_mut() {
            Some(Some(n)) => {
                let marker = format!("{n}. ");
                *n += 1;
                marker
            }
            _ => bullet.to_string(),
        };
        self.containers.push(Container::Item {
            marker_w: cells::width(&marker),
            marker: Some(vec![Span::styled(
                marker,
                Style::default().fg(self.theme.primary),
            )]),
            loose: false,
        });
    }

    /// A checkbox takes the place of the bullet, but stands after a number.
    fn task_marker(&mut self, checked: bool) {
        let (mark, color) = if checked {
            ("[✓] ", self.theme.success)
        } else {
            ("[ ] ", self.theme.text_muted)
        };
        let numbered = matches!(self.lists.last(), Some(Some(_)));
        if let Some(Container::Item {
            marker: Some(marker),
            marker_w,
            ..
        }) = self.containers.last_mut()
        {
            if !numbered {
                marker.clear();
            }
            marker.push(Span::styled(mark, Style::default().fg(color)));
            *marker_w = spans_width(marker);
        }
    }

    fn start_link(&mut self, url: String, is_image: bool) {
        self.links.push(Link {
            url,
            is_image,
            start: self.inline.len(),
        });
    }

    fn end_link(&mut self) {
        let Some(Link {
            url,
            is_image,
            start,
        }) = self.links.pop()
        else {
            return;
        };
        if is_image {
            // The data of an embedded image is of no use to a reader.
            let shown = match url.starts_with("data:") {
                true => url.split([';', ',']).next().unwrap_or_default(),
                false => &url,
            };
            self.dim(&format!("] ({shown})"));
            return;
        }
        let text: String = self
            .inline
            .iter()
            .skip(start)
            .map(|s| s.content.as_ref())
            .collect();
        if !url.is_empty() && text != url && Some(text.as_str()) != url.strip_prefix("mailto:") {
            self.dim(&format!(" ({url})"));
        }
    }

    fn text(&mut self, text: &str) {
        self.inline
            .push(Span::styled(text.to_owned(), self.text_style()));
    }

    fn dim(&mut self, text: &str) {
        self.inline.push(Span::styled(
            text.to_owned(),
            Style::default().fg(self.theme.text_dim),
        ));
    }

    fn text_style(&self) -> Style {
        let quoted = self
            .containers
            .iter()
            .any(|c| matches!(c, Container::Quote));
        let mut style = if self.table.as_ref().is_some_and(Table::in_header) {
            table::header_style(self.theme)
        } else if let Some(level) = self.heading {
            Style::default()
                .fg(self.heading_color(level))
                .add_modifier(Modifier::BOLD)
        } else if quoted {
            Style::default().fg(self.theme.text_muted)
        } else {
            Style::default().fg(self.theme.text)
        };
        if quoted {
            style = style.add_modifier(Modifier::ITALIC);
        }
        for modifier in &self.modifiers {
            style = style.add_modifier(*modifier);
        }
        if self.links.iter().any(|l| !l.is_image) {
            style = style
                .fg(self.theme.accent)
                .add_modifier(Modifier::UNDERLINED);
        }
        style
    }

    fn heading_color(&self, level: HeadingLevel) -> Color {
        match level {
            HeadingLevel::H1 => self.theme.primary,
            HeadingLevel::H2 => self.theme.accent,
            _ => self.theme.secondary,
        }
    }

    /// Tags are shown as they are: what looks like one is often a generic type such as
    /// `Vec<String>`.
    fn inline_html(&mut self, html: &str) {
        if is_line_break(html) {
            self.line_break();
        } else if !html.starts_with("<!--") {
            self.text(html);
        }
    }

    fn html_block(&mut self) {
        let html = without_comments(&self.verbatim.take().unwrap_or_default());
        if html.trim().is_empty() {
            return;
        }
        self.start_block();
        for line in html.trim_end().lines() {
            self.text(line);
            self.flush();
        }
    }

    fn line_break(&mut self) {
        if self.table.is_some() {
            self.inline.push(Span::raw(" "));
        } else {
            self.flush();
        }
    }

    /// Prepares for a new block, set apart by a blank line except in the items of a tight list.
    fn start_block(&mut self) {
        self.flush();
        let tight = matches!(
            self.containers.last(),
            Some(Container::Item { loose: false, .. })
        );
        if self.needs_gap && !tight {
            let mut prefix = self.prefix(false);
            while prefix.pop_if(|s| s.content.trim().is_empty()).is_some() {}
            self.lines.push(Line::from(prefix));
            self.needs_gap = false;
        }
    }

    /// Writes the collected inline text.
    fn flush(&mut self) {
        if !self.inline.is_empty() {
            let spans = std::mem::take(&mut self.inline);
            self.push_wrapped(spans);
        }
    }

    fn push_wrapped(&mut self, spans: Vec<Span<'static>>) {
        let mut first = self.prefix(true);
        let mut cont = self.prefix(false);
        if let Some(level) = self.heading {
            let bar = match level {
                HeadingLevel::H1 => "▍ ",
                HeadingLevel::H2 => "▎ ",
                _ => "▏ ",
            };
            let style = Style::default()
                .fg(self.heading_color(level))
                .add_modifier(Modifier::BOLD);
            first.push(decoration(Span::styled(bar, style)));
            cont.push(Span::raw("  "));
        }
        self.lines
            .extend(wrap_styled_spans(spans, self.max_width, first, cont));
        self.needs_gap = true;
    }

    /// Writes lines rendered for the width that is left inside the open containers.
    fn push_block(&mut self, render: impl FnOnce(usize) -> Vec<Line<'static>>) {
        let mut first = Some(self.prefix(true));
        let cont = self.prefix(false);
        let width = self.max_width.saturating_sub(spans_width(&cont));
        for mut line in render(width) {
            let prefix = first.take().unwrap_or_else(|| cont.clone());
            line.spans.splice(0..0, prefix);
            self.lines.push(line);
        }
        self.needs_gap = true;
    }

    /// The indentation of a line. The first line of an item takes the item's marker with it.
    fn prefix(&mut self, first: bool) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        let mut used = 0;
        for container in &mut self.containers {
            let (span, width) = match container {
                Container::Item {
                    marker, marker_w, ..
                } => {
                    if first && let Some(marker) = marker.take() {
                        used += *marker_w;
                        spans.extend(marker);
                        continue;
                    }
                    (Span::raw(" ".repeat(*marker_w)), *marker_w)
                }
                Container::Quote => (
                    decoration(Span::styled(
                        QUOTE_BAR,
                        Style::default().fg(self.theme.accent),
                    )),
                    cells::width(QUOTE_BAR),
                ),
            };
            // Deep nesting must leave room for the text.
            if used + width <= self.max_width / 2 {
                used += width;
                spans.push(span);
            }
        }
        spans
    }
}

fn is_line_break(html: &str) -> bool {
    html.strip_prefix('<')
        .and_then(|h| h.strip_suffix('>'))
        .is_some_and(|h| h.trim_end_matches([' ', '/']).eq_ignore_ascii_case("br"))
}

fn without_comments(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some((before, comment)) = rest.split_once("<!--")
        && let Some((_, after)) = comment.split_once("-->")
    {
        out.push_str(before);
        rest = after;
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(markdown: &str, width: usize) -> Vec<String> {
        render_markdown(markdown, width, &Theme::opencode_dark())
            .iter()
            .map(|l| l.to_string().trim_end().to_string())
            .collect()
    }

    #[test]
    fn html_and_generics_are_shown() {
        assert_eq!(
            render("Use Vec<String> and **Option<T>**", 60),
            ["Use Vec<String> and Option<T>"]
        );
        assert_eq!(render("a<br>b<BR />c", 60), ["a", "b", "c"]);
        assert_eq!(
            render("Before\n\n<details>\n  The answer\n</details>\n\nAfter", 60),
            [
                "Before",
                "",
                "<details>",
                "  The answer",
                "</details>",
                "",
                "After"
            ]
        );
        assert_eq!(
            render("a <!-- hidden -->b\n\n<!-- hidden\n\n -->\n\nc", 60),
            ["a b", "", "c"]
        );
    }

    #[test]
    fn blocks_are_one_blank_line_apart() {
        assert_eq!(
            render(
                "para\n\n# H\n\ntext\n\n> q1\n>\n> q2\n\nafter\n\n- a\n- b\n\n---\nend",
                10
            ),
            [
                "para",
                "",
                "▍ H",
                "",
                "text",
                "",
                "▎ q1",
                "▎",
                "▎ q2",
                "",
                "after",
                "",
                "• a",
                "• b",
                "",
                "──────────",
                "",
                "end"
            ]
        );
    }

    #[test]
    fn only_loose_lists_are_spread_out() {
        assert_eq!(
            render("- a\n  1. b\n  2. c\n     > q\n- d", 40),
            ["• a", "  1. b", "  2. c", "     ▎ q", "• d"]
        );
        assert_eq!(
            render("- a\n\n  more\n\n- b", 40),
            ["• a", "", "  more", "", "• b"]
        );
    }

    #[test]
    fn item_text_lines_up_with_the_marker() {
        assert_eq!(
            render("9. nine\\\n   hard\n10. ten\\\n    hard", 40),
            ["9. nine", "   hard", "10. ten", "    hard"]
        );
        assert_eq!(
            render("- [x] some wrapped task\n- [ ] b", 16),
            ["[✓] some wrapped", "    task", "[ ] b"]
        );
        assert_eq!(render("1. [ ] a\n2.\n3. c", 16), ["1. [ ] a", "2.", "3. c"]);
    }

    #[test]
    fn code_tables_and_rules_keep_their_indentation() {
        let lines = render("1. one\n   ```sh\n   ls\n   ```\n2. two", 40);
        assert_eq!(lines[0], "1. one");
        assert!(lines[1].starts_with("   ╭─ sh ─"));
        assert_eq!(lines[2], "   │ ls");
        assert!(lines[3].starts_with("   ╰─"));
        assert_eq!(lines[4], "2. two");

        for markdown in ["> ```\n> x\n> ```", "> |a|\n> |-|\n> |b|", "> ---"] {
            for line in render(markdown, 40) {
                assert!(line.starts_with("▎ "), "{line}");
            }
        }
    }

    #[test]
    fn deep_nesting_leaves_room_for_text() {
        let lines = render(&format!("{}some text", "> ".repeat(100)), 40);
        assert_eq!(lines.len(), 1);
        assert!(cells::width(&lines[0]) <= 40);
    }

    #[test]
    fn links_show_their_target_once() {
        assert_eq!(render("<https://x.io/a>", 60), ["https://x.io/a"]);
        assert_eq!(render("<a@b.co>", 60), ["a@b.co"]);
        assert_eq!(render("[x](https://x.io)", 60), ["x (https://x.io)"]);
        assert_eq!(
            render("![alt](http://i.png) ![](data:image/png;base64,AAAA)", 60),
            ["[image: alt] (http://i.png) [image: ] (data:image/png)"]
        );
    }

    #[test]
    fn an_unclosed_fence_is_a_code_block() {
        let lines = render("```rust\nfn x() {", 40);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "│ fn x() {");
    }

    #[test]
    fn control_characters_never_reach_the_output() {
        let markdown = "a\x1b[2J\x07 &#27;[31m `\x1b]0;pwn\x07`\n\n```&#27;[x\n\x1b[2J\n```\n\n\
                        |\x08&#7;|\n|-|\n|&#x9b;2J|\n\n[l](http://&#27;[2J)";
        for line in render(markdown, 60) {
            assert!(!line.contains(char::is_control), "{line:?}");
        }
    }

    #[test]
    fn nested_emphasis_keeps_the_outer_style() {
        let lines = render_markdown("**a **b** c**", 60, &Theme::opencode_dark());
        for span in &lines[0].spans {
            assert!(span.style.add_modifier.contains(Modifier::BOLD), "{span:?}");
        }
    }
}
