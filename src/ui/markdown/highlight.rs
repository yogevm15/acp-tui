//! Syntax-highlighted code blocks.

use super::strip_ansi;
use super::wrap::{truncate, wrap_styled_spans};
use crate::ui::cells;
use crate::ui::selectable::{decoration, decoration_line};
use crate::ui::theme::Theme;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::cell::RefCell;
use std::ops::Range;
use std::sync::OnceLock;
use syntect::highlighting::{
    HighlightIterator, HighlightState, Highlighter, Theme as SyntectTheme, ThemeSet,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// Longer lines (minified code, data) are shown without highlighting, which would be too slow.
const MAX_HIGHLIGHTED_LINE: usize = 2_000;
const CACHE_LIMIT: usize = 1024 * 1024;

fn syntax_set() -> &'static SyntaxSet {
    static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn syntect_theme(is_light: bool) -> &'static SyntectTheme {
    static THEME_SET: OnceLock<ThemeSet> = OnceLock::new();
    let key = if is_light {
        "InspiredGitHub"
    } else {
        "base16-ocean.dark"
    };
    &THEME_SET.get_or_init(ThemeSet::load_defaults).themes[key]
}

/// The syntax for the info string of a fence, such as `rust,ignore`.
fn find_syntax(info: &str) -> &'static SyntaxReference {
    let token = info
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | ':'))
        .next()
        .unwrap_or_default()
        .to_lowercase();
    // Languages that syntect does not bundle, mapped to the closest one it does.
    let token = match token.as_str() {
        "ts" | "tsx" | "typescript" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => "js",
        "jsonc" | "json5" | "jsonl" => "json",
        "toml" | "ini" | "conf" | "env" => "properties",
        "dockerfile" | "containerfile" | "shell" | "console" | "ksh" => "sh",
        "kotlin" | "kt" => "java",
        "vue" | "svelte" => "html",
        "scss" | "less" => "css",
        "golang" => "go",
        "csharp" => "cs",
        "python3" => "py",
        other => other,
    };
    let syntaxes = syntax_set();
    syntaxes
        .find_syntax_by_token(token)
        .unwrap_or_else(|| syntaxes.find_syntax_plain_text())
}

/// Highlight a code block into styled Ratatui lines.
pub fn highlight_code_block(
    code: &str,
    lang: Option<&str>,
    max_width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let info = strip_ansi(lang.unwrap_or_default());
    let border = Style::default().fg(theme.border);
    let dim = Style::default().fg(theme.text_dim);
    let rule_w = max_width.saturating_sub(4).max(12);
    let label = match info.trim() {
        "" => "text".to_string(),
        info => truncate(info, rule_w - 5),
    };

    let mut out = vec![decoration_line(Line::from(vec![
        Span::styled(format!("╭─ {label} "), dim),
        Span::styled("─".repeat(rule_w - 4 - cells::width(&label)), border),
    ]))];
    let code = strip_ansi(code);
    if code.is_empty() {
        out.push(Line::from(vec![
            decoration(Span::styled("│ ", border)),
            Span::styled("(empty)", dim),
        ]));
    }
    for spans in highlighted_lines(&code, find_syntax(&info), theme) {
        out.extend(wrap_styled_spans(
            spans,
            max_width,
            vec![decoration(Span::styled("│ ", border))],
            vec![Span::styled("│ ↪ ", dim)],
        ));
    }
    out.push(decoration_line(Line::from(Span::styled(
        format!("╰{}", "─".repeat(rule_w - 1)),
        border,
    ))));
    out
}

thread_local! {
    /// Highlighted blocks, least recently used first. A message is rendered again for every chunk
    /// that is streamed into it, and highlighting is by far the slowest part of that.
    static CACHE: RefCell<Vec<HighlightedCode>> = const { RefCell::new(Vec::new()) };
}

fn highlighted_lines(
    code: &str,
    syntax: &'static SyntaxReference,
    theme: &Theme,
) -> Vec<Vec<Span<'static>>> {
    let (complete, partial) = code.split_at(code.rfind('\n').map_or(0, |i| i + 1));
    let mut block = CACHE.with_borrow_mut(|cache| {
        cache
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                std::ptr::eq(b.syntax, syntax)
                    && b.is_light == theme.is_light
                    && complete.starts_with(&b.code)
            })
            .max_by_key(|(_, b)| b.code.len())
            .map(|(i, _)| i)
            .map(|i| cache.remove(i))
            .unwrap_or_else(|| HighlightedCode::new(syntax, theme.is_light))
    });
    block.extend_to(complete);

    let spans = |line: &str, pieces: &[Piece]| {
        pieces
            .iter()
            .map(|(color, range)| {
                Span::styled(
                    line[range.clone()].to_string(),
                    Style::default().fg(*color).bg(theme.code_bg),
                )
            })
            .collect::<Vec<_>>()
    };
    let mut lines: Vec<_> = complete
        .lines()
        .zip(&block.lines)
        .map(|(line, pieces)| spans(line, pieces))
        .collect();
    if !partial.is_empty() {
        lines.push(spans(partial, &block.state.clone().highlight(partial)));
    }

    CACHE.with_borrow_mut(|cache| {
        cache.push(block);
        let mut size: usize = cache.iter().map(HighlightedCode::size).sum();
        while size > CACHE_LIMIT {
            size -= cache.remove(0).size();
        }
    });
    lines
}

/// Part of a line with its colour.
type Piece = (Color, Range<usize>);

/// Complete lines of code, highlighted, with the state needed to continue after them.
struct HighlightedCode {
    syntax: &'static SyntaxReference,
    is_light: bool,
    code: String,
    lines: Vec<Vec<Piece>>,
    state: LineHighlighter,
}

impl HighlightedCode {
    fn new(syntax: &'static SyntaxReference, is_light: bool) -> Self {
        let theme = syntect_theme(is_light);
        Self {
            syntax,
            is_light,
            code: String::new(),
            lines: Vec::new(),
            state: LineHighlighter {
                theme,
                parse: ParseState::new(syntax),
                highlight: HighlightState::new(&Highlighter::new(theme), ScopeStack::new()),
            },
        }
    }

    /// Highlights the lines that `code` has beyond the ones already here.
    fn extend_to(&mut self, code: &str) {
        let added = &code[self.code.len()..];
        for line in added.split_inclusive('\n') {
            self.lines.push(self.state.highlight(line));
        }
        self.code.push_str(added);
    }

    /// Approximate memory cost, with a flat amount for the state.
    fn size(&self) -> usize {
        self.code.len() + 1024
    }
}

#[derive(Clone)]
struct LineHighlighter {
    theme: &'static SyntectTheme,
    parse: ParseState,
    highlight: HighlightState,
}

impl LineHighlighter {
    /// The coloured pieces of the next line, without its newline.
    fn highlight(&mut self, line: &str) -> Vec<Piece> {
        let highlighter = Highlighter::new(self.theme);
        let visible = line.trim_end_matches('\n').len();
        let ops = if line.len() <= MAX_HIGHLIGHTED_LINE {
            self.parse.parse_line(line, syntax_set()).ok()
        } else {
            None
        };
        let Some(ops) = ops else {
            return vec![(color(highlighter.get_default()), 0..visible)];
        };
        let mut start = 0;
        HighlightIterator::new(&mut self.highlight, &ops, line, &highlighter)
            .map(|(style, text)| {
                let range = start..(start + text.len()).min(visible);
                start += text.len();
                (color(style), range)
            })
            .filter(|(_, range)| !range.is_empty())
            .collect()
    }
}

fn color(style: syntect::highlighting::Style) -> Color {
    let c = style.foreground;
    Color::Rgb(c.r, c.g, c.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(code: &str, lang: &str) -> Vec<Line<'static>> {
        highlight_code_block(code, Some(lang), 60, &Theme::opencode_dark())
    }

    fn color_of(lines: &[Line<'_>], text: &str) -> Option<Color> {
        lines
            .iter()
            .flat_map(|l| &l.spans)
            .find(|s| s.content.contains(text))
            .and_then(|s| s.style.fg)
    }

    #[test]
    fn a_line_comment_ends_with_its_line() {
        for (code, lang) in [
            ("# note\nreturn 1\n", "python"),
            ("// note\nreturn 1;\n", "c"),
        ] {
            let lines = render(code, lang);
            assert_ne!(
                color_of(&lines, "note"),
                color_of(&lines, "return"),
                "{lang}"
            );
        }
    }

    #[test]
    fn recognises_common_fence_languages() {
        let plain = syntax_set().find_syntax_plain_text();
        for info in [
            "ts",
            "tsx",
            "TypeScript",
            "jsonc",
            "toml",
            "ini",
            "dockerfile",
            "shell",
            "kotlin",
            "vue",
            "scss",
            "golang",
            "csharp",
            "python3",
            "rust,ignore",
            "js {1,3}",
        ] {
            assert_ne!(find_syntax(info).name, plain.name, "{info}");
        }
        assert_eq!(find_syntax("nonsense").name, plain.name);
    }

    #[test]
    fn streaming_gives_the_same_result_as_rendering_at_once() {
        let code = "/* open\n still */ fn main() {\n\tlet s = \"a\n b\"; // 日本\n\n}\n";
        let mut streamed = Vec::new();
        for (end, _) in code.char_indices().skip(1) {
            streamed.push(render(&code[..end], "rust"));
        }
        for (rendered, (end, _)) in streamed.iter().zip(code.char_indices().skip(1)) {
            CACHE.with_borrow_mut(Vec::clear);
            assert_eq!(rendered, &render(&code[..end], "rust"), "{end}");
        }
    }

    #[test]
    fn the_cache_reuses_blocks_and_stays_bounded() {
        render("let a = 1;\n", "rust");
        render("let a = 1;\nlet b", "rust");
        render("let a = 1;\nlet b = 2;\n", "rust");
        assert_eq!(CACHE.with_borrow(Vec::len), 1);

        let big = "x".repeat(CACHE_LIMIT / 4);
        for i in 0..4 {
            highlighted_lines(
                &format!("{i}{big}\n"),
                find_syntax(""),
                &Theme::opencode_dark(),
            );
        }
        let size: usize = CACHE.with_borrow(|c| c.iter().map(HighlightedCode::size).sum());
        assert!(size <= CACHE_LIMIT);
    }

    #[test]
    fn borders_have_equal_width_and_long_labels_are_cut() {
        for lang in [
            "rust",
            "日本語",
            "a very long info string that does not fit",
        ] {
            let lines = highlight_code_block("x\n", Some(lang), 24, &Theme::opencode_dark());
            assert_eq!(lines[0].width(), lines.last().unwrap().width(), "{lang}");
        }
    }

    #[test]
    fn blank_lines_are_kept() {
        assert_eq!(render("a\n\nb\n", "text").len(), 5);
    }
}
