//! Formatting, truncation and wrapping helpers.

use super::*;
use crate::acp::types::Cost;
use crate::ui::cells::{graphemes, width};

pub fn fmt_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// How long a finished turn took; most quick ones need less than a second.
pub(super) fn fmt_turn_duration(d: Duration) -> String {
    if d.as_secs() == 0 {
        format!("{}ms", d.as_millis())
    } else {
        fmt_duration(d)
    }
}

pub(super) fn fmt_cost(cost: &Cost) -> String {
    if cost.currency == "USD" {
        format!("${:.2}", cost.amount)
    } else {
        one_line(&format!("{:.2} {}", cost.amount, cost.currency))
    }
}

pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{}k", n / 1000)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

pub(super) fn shorten_home(p: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let h = home.to_string_lossy();
        if let Some(rest) = p.strip_prefix(h.as_ref()) {
            return format!("~{rest}");
        }
    }
    p.to_string()
}

/// Untrusted text for a place with a single row.
/// Drops the first of the hints separated by " · " until the rest fits into `max` cells.
pub(super) fn fit_hints(mut hints: &str, max: usize) -> &str {
    while crate::ui::cells::width(hints) > max {
        hints = hints.split_once(" · ").map_or("", |(_, rest)| rest);
    }
    hints
}

pub(super) fn one_line(s: &str) -> String {
    strip_ansi(s).replace(['\n', '\t'], " ")
}

/// Makes control characters visible, for text the user has to judge before it is executed.
pub(super) fn show_controls(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            '\0'..='\x1f' => char::from_u32(0x2400 + c as u32).unwrap_or('�'),
            '\x7f'..='\u{9f}' => '�',
            _ => c,
        })
        .collect()
}

/// `s` on one line, cut at the end to fit into `max` cells.
pub fn truncate_w(s: &str, max: usize) -> String {
    let s = one_line(s);
    if width(&s) <= max {
        return s;
    }
    if max == 0 {
        return String::new();
    }
    let mut used = 0;
    let end = graphemes(&s).find_map(|(i, _, w)| {
        used += w;
        (used >= max).then_some(i)
    });
    format!("{}…", &s[..end.unwrap_or(s.len())])
}

/// Like [`truncate_w`], but cut at the start: the end of a path tells files apart.
pub(super) fn truncate_start_w(s: &str, max: usize) -> String {
    let s = one_line(s);
    if width(&s) <= max {
        return s;
    }
    if max == 0 {
        return String::new();
    }
    let mut used = 0;
    let start = graphemes(&s).rev().find_map(|(i, g, w)| {
        used += w;
        (used >= max).then_some(i + g.len())
    });
    format!("…{}", &s[start.unwrap_or(0)..])
}

pub(super) fn pad_bg(mut line: Line<'static>, width: usize, bg: Color) -> Line<'static> {
    let w = line.width();
    for span in line.spans.iter_mut() {
        if span.style.bg.is_none() {
            span.style = span.style.bg(bg);
        }
    }
    if w < width {
        line.spans.push(decoration(Span::styled(
            " ".repeat(width - w),
            Style::default().bg(bg),
        )));
    }
    line
}

/// Wraps untrusted text as it is, with `first` before its first row and `cont` before the others.
pub(super) fn plain_wrap(
    text: &str,
    width: usize,
    style: Style,
    first: Vec<Span<'static>>,
    cont: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let mut first = Some(first.into_iter().map(decoration).collect::<Vec<_>>());
    let cont: Vec<Span<'static>> = cont.into_iter().map(decoration).collect();
    strip_ansi(text)
        .split('\n')
        .flat_map(|raw| {
            wrap_styled_spans(
                vec![Span::styled(raw.to_string(), style)],
                width,
                first.take().unwrap_or_else(|| cont.clone()),
                cont.clone(),
            )
        })
        .collect()
}

pub(super) fn prefix_lines(
    lines: Vec<Line<'static>>,
    first: Span<'static>,
    cont: Span<'static>,
) -> Vec<Line<'static>> {
    let (first, cont) = (decoration(first), decoration(cont));
    lines
        .into_iter()
        .enumerate()
        .map(|(i, mut l)| {
            l.spans
                .insert(0, if i == 0 { first.clone() } else { cont.clone() });
            l
        })
        .collect()
}

pub(super) fn relative_time(ts: &str) -> String {
    let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) else {
        return ts.to_string();
    };
    let secs = (chrono::Utc::now() - dt.with_timezone(&chrono::Utc)).num_seconds();
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else if secs < 86_400 * 30 {
        format!("{}d ago", secs / 86_400)
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

pub(super) fn format_nonempty_json(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        serde_json::Value::Array(a) if a.is_empty() => None,
        serde_json::Value::Object(o) if o.is_empty() => None,
        other => serde_json::to_string_pretty(other).ok(),
    }
}

/// The inside of a text that is one fenced code block, as tool results often are.
pub(super) fn strip_fence(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") || !trimmed.ends_with("```") || trimmed.len() < 6 {
        return None;
    }
    let after_open = trimmed.find('\n')? + 1;
    let close = trimmed.rfind('\n')?;
    (close >= after_open).then(|| &trimmed[after_open..close])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_by_cluster_at_either_end() {
        assert_eq!(truncate_w("日本語", 6), "日本語");
        assert_eq!(truncate_w("日本語", 5), "日本…");
        assert_eq!(truncate_w("日本語", 4), "日…");
        assert_eq!(truncate_w("a❤️b", 3), "a…");
        assert_eq!(truncate_w("abc", 0), "");
        assert_eq!(truncate_w("a\x1b[31mb\tc\nd", 9), "ab  c d");
        assert_eq!(truncate_start_w("src/dir/file.rs", 12), "…dir/file.rs");
        assert_eq!(truncate_start_w("日本語", 5), "…本語");
        assert_eq!(truncate_start_w("abc", 1), "…");
    }

    #[test]
    fn formats_cost_and_turn_duration() {
        let cost = |currency: &str| {
            fmt_cost(&Cost {
                amount: 1.5,
                currency: currency.into(),
            })
        };
        assert_eq!(cost("USD"), "$1.50");
        assert_eq!(cost("EUR"), "1.50 EUR");
        assert_eq!(fmt_turn_duration(Duration::from_millis(250)), "250ms");
        assert_eq!(fmt_turn_duration(Duration::from_millis(61_500)), "1m 01s");
    }

    #[test]
    fn control_characters_can_be_made_visible() {
        assert_eq!(show_controls("rm x\r\x1b[2Kls\n\u{9b}"), "rm x␍␛[2Kls\n�");
    }
}
