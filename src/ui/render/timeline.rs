//! The conversation timeline: messages, thoughts and tool cards.
//!
//! Every item is rendered once into `App::render_cache`, and a frame clones only the lines that are
//! on the screen, so a frame costs the same in a long session as in a short one.

use super::*;
use crate::app::{RenderCacheEntry, RenderKey};
use crate::ui::cells;
use std::ops::Range;

const COLLAPSED_OUTPUT_LINES: usize = 10;
const COLLAPSED_DIFF_LINES: usize = 16;
const COLLAPSED_BODY_LINES: usize = 6;
const COLLAPSED_THOUGHT_LINES: usize = 3;

/// Stands for the spinner in cached lines, which are drawn with its current frame.
const SPINNER_SLOT: &str = "\u{10fffd}";

struct RenderCtx<'a> {
    theme: &'a Theme,
    terminals: &'a HashMap<String, TerminalSnapshot>,
    cwd: &'a std::path::Path,
}

impl RenderCtx<'_> {
    fn rel(&self, p: &str) -> String {
        std::path::Path::new(p)
            .strip_prefix(self.cwd)
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_else(|_| p.to_string())
    }
}

/// The lines of an item, and whether there is more to see when it is expanded.
type RenderedItem = (Vec<Line<'static>>, bool);

fn hidden_lines_hint(hidden: usize, theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        format!("… +{hidden} lines (click or ctrl+o to expand)"),
        Style::default()
            .fg(theme.text_dim)
            .add_modifier(Modifier::ITALIC),
    ))
}

/// Keeps the first `max` lines unless the item is expanded.
fn collapse(
    mut lines: Vec<Line<'static>>,
    max: usize,
    expanded: bool,
    theme: &Theme,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    if lines.len() > max {
        *collapsible = true;
        if !expanded {
            let hidden = lines.len() - max;
            lines.truncate(max);
            lines.push(hidden_lines_hint(hidden, theme));
        }
    }
    lines
}

/// Appends the arrow that shows whether an item can be expanded or collapsed.
fn push_chevron(header: &mut Vec<Span<'static>>, expandable: bool, expanded: bool, t: &Theme) {
    if expandable {
        header.push(Span::styled(
            if expanded { " ▾" } else { " ▸" },
            Style::default().fg(t.text_dim),
        ));
    }
}

/// Indents the content that belongs to a header line.
fn attach_body(body: Vec<Line<'static>>, t: &Theme) -> Vec<Line<'static>> {
    prefix_lines(
        body,
        Span::styled("  ⎿ ", Style::default().fg(t.text_dim)),
        Span::raw("    "),
    )
}

// ============================================================================
// Timeline item renderers
// ============================================================================

fn render_item(
    item: &TimelineItem,
    width: usize,
    ctx: &RenderCtx,
    live_thought: bool,
    expanded: bool,
) -> RenderedItem {
    let t = ctx.theme;
    match item {
        TimelineItem::UserMessage {
            text,
            attachments,
            steered,
            ..
        } => (
            render_user_message(text, attachments, *steered, width, t),
            false,
        ),
        TimelineItem::AssistantMessage { text, .. } => {
            let md = render_markdown(&strip_ansi(text), width.saturating_sub(2), t);
            (
                prefix_lines(
                    md,
                    Span::styled("● ", Style::default().fg(t.assistant_bar)),
                    Span::raw("  "),
                ),
                false,
            )
        }
        TimelineItem::AssistantThought { text, .. } => {
            (render_thought(text, width, live_thought, expanded, t), true)
        }
        TimelineItem::ToolCall(card) => render_tool_card(card, width, ctx, expanded),
        TimelineItem::Notice {
            severity,
            title,
            description,
        } => (
            render_notice(severity, title, description.as_deref(), width, t),
            false,
        ),
        TimelineItem::Compaction {
            status,
            summary,
            error,
            ..
        } => render_compaction(status, summary, error.as_deref(), width, expanded, t),
        TimelineItem::SubagentMessage {
            subagent_title,
            text,
            to_subagent,
            ..
        } => {
            let title = one_line(subagent_title);
            let header = if *to_subagent {
                format!("↳ Task → {title}")
            } else {
                format!("↲ {title} → result")
            };
            let header = Span::styled(
                header,
                Style::default()
                    .fg(t.secondary)
                    .add_modifier(Modifier::BOLD),
            );
            render_collapsible_markdown(vec![header], text, false, width, expanded, t)
        }
        TimelineItem::SystemInfo { text, is_error } => {
            let (icon, color) = if *is_error {
                ("✗ ", t.error)
            } else {
                ("• ", t.text_muted)
            };
            let style = Style::default().fg(color);
            (
                plain_wrap(
                    text,
                    width,
                    style,
                    vec![Span::styled(icon, style)],
                    vec![Span::raw("  ")],
                ),
                false,
            )
        }
        TimelineItem::TurnSummary {
            duration_ms,
            gen_duration_ms,
            output_tokens,
            total_tokens,
            tps,
            tps_estimated,
        } => {
            let dur = fmt_turn_duration(Duration::from_millis(
                u64::try_from(*duration_ms).unwrap_or(u64::MAX),
            ));
            let gen_dur = if *gen_duration_ms < 1000 {
                format!("{gen_duration_ms}ms")
            } else {
                format!("{:.1}s", *gen_duration_ms as f64 / 1000.0)
            };
            let mut spans = vec![Span::styled(
                format!("✓ Done in {dur}"),
                Style::default().fg(t.text_dim),
            )];
            if let Some(rate) = tps {
                let prefix = if *tps_estimated { "~" } else { "" };
                spans.push(Span::styled(" · ", Style::default().fg(t.text_dim)));
                spans.push(Span::styled(
                    format!("{prefix}{rate:.1} tok/s"),
                    Style::default().fg(t.text_muted),
                ));
                if let Some(out) = output_tokens {
                    spans.push(Span::styled(
                        format!(" ({} out in {gen_dur})", fmt_tokens(*out)),
                        Style::default().fg(t.text_dim),
                    ));
                } else {
                    spans.push(Span::styled(
                        format!(" ({gen_dur} gen)"),
                        Style::default().fg(t.text_dim),
                    ));
                }
            } else if let Some(tot) = total_tokens {
                spans.push(Span::styled(
                    format!(" · {} tokens", fmt_tokens(*tot)),
                    Style::default().fg(t.text_dim),
                ));
            }
            (vec![Line::from(spans)], false)
        }
    }
}

fn render_user_message(
    text: &str,
    attachments: &[String],
    steered: bool,
    width: usize,
    t: &Theme,
) -> Vec<Line<'static>> {
    let bar = vec![Span::styled(
        "▌ ",
        Style::default().fg(t.user_bar).bg(t.surface),
    )];
    let wrap = |text: &str, style| {
        plain_wrap(
            text,
            width.saturating_sub(1),
            style,
            bar.clone(),
            bar.clone(),
        )
    };
    let mut lines = wrap(
        text,
        Style::default().fg(t.text).add_modifier(Modifier::BOLD),
    );
    if !attachments.is_empty() {
        lines.extend(wrap(
            &format!("📎 {}", attachments.join("  ")),
            Style::default().fg(t.accent),
        ));
    }
    if steered {
        lines.extend(wrap(
            "↳ sent into the running turn",
            Style::default()
                .fg(t.text_dim)
                .add_modifier(Modifier::ITALIC),
        ));
    }
    lines
        .into_iter()
        .map(|l| pad_bg(l, width, t.surface))
        .collect()
}

fn render_thought(
    text: &str,
    width: usize,
    live: bool,
    expanded: bool,
    t: &Theme,
) -> Vec<Line<'static>> {
    let header_style = Style::default()
        .fg(t.thought_bar)
        .add_modifier(Modifier::ITALIC);
    let body_style = Style::default()
        .fg(t.text_dim)
        .add_modifier(Modifier::ITALIC);
    let hint = |text: String| Span::styled(text, Style::default().fg(t.text_dim));
    let text = text.trim();

    if !live && !expanded {
        let first = text
            .split(['\n', '.'])
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        return vec![Line::from(vec![
            Span::styled("✻ Thought  ", header_style),
            Span::styled(truncate_w(first, width.saturating_sub(32)), body_style),
            hint("  click · ctrl+t ▸".into()),
        ])];
    }

    let mut body = if text.is_empty() {
        Vec::new()
    } else {
        let bar = vec![Span::styled("│ ", Style::default().fg(t.thought_bar))];
        plain_wrap(text, width, body_style, bar.clone(), bar)
    };
    let header = if live {
        let hint_text = if expanded {
            "  click to collapse ▾".to_string()
        } else {
            let hidden = body.len().saturating_sub(COLLAPSED_THOUGHT_LINES);
            body.drain(..hidden);
            if hidden > 0 {
                format!("  +{hidden} lines · click to expand ▸")
            } else {
                "  click to expand ▸".to_string()
            }
        };
        vec![
            Span::styled(SPINNER_SLOT, header_style),
            Span::styled(" Thinking…", header_style),
            hint(hint_text),
        ]
    } else {
        vec![
            Span::styled("✻ Thinking", header_style),
            hint("  click · ctrl+t ▾".into()),
        ]
    };
    let mut lines = vec![Line::from(header)];
    lines.extend(body);
    lines
}

fn render_notice(
    severity: &str,
    title: &str,
    description: Option<&str>,
    width: usize,
    t: &Theme,
) -> Vec<Line<'static>> {
    let (icon, color) = match severity {
        "error" => ("✗ ", t.error),
        "warning" => ("⚠ ", t.warning),
        _ => ("ℹ ", t.accent),
    };
    let indent = || vec![Span::raw("  ")];
    let mut lines = plain_wrap(
        title,
        width,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
        vec![Span::styled(icon, Style::default().fg(color))],
        indent(),
    );
    if let Some(d) = description.filter(|d| !d.trim().is_empty()) {
        lines.extend(plain_wrap(
            d,
            width,
            Style::default().fg(t.text_muted),
            indent(),
            indent(),
        ));
    }
    lines
}

fn render_compaction(
    status: &str,
    summary: &str,
    error: Option<&str>,
    width: usize,
    expanded: bool,
    t: &Theme,
) -> RenderedItem {
    let icon = match status {
        "completed" => "✓",
        "failed" => "✗",
        "cancelled" => "⊘",
        _ => SPINNER_SLOT,
    };
    let header = vec![
        Span::styled(icon, Style::default().fg(t.secondary)),
        Span::styled(
            " Context compaction",
            Style::default()
                .fg(t.secondary)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" · {}", one_line(status)),
            Style::default().fg(t.text_dim),
        ),
    ];
    let running = status == "in_progress";
    let (mut lines, expandable) =
        render_collapsible_markdown(header, summary, running, width, expanded, t);
    if let Some(e) = error {
        lines.extend(plain_wrap(
            e,
            width,
            Style::default().fg(t.error),
            vec![Span::styled("  ⎿ ", Style::default().fg(t.error))],
            vec![Span::raw("    ")],
        ));
    }
    (lines, expandable)
}

/// A header line with a Markdown body that shows only its beginning at first.
fn render_collapsible_markdown(
    mut header: Vec<Span<'static>>,
    text: &str,
    mut collapsible: bool,
    width: usize,
    expanded: bool,
    t: &Theme,
) -> RenderedItem {
    let body = collapse(
        render_markdown(&strip_ansi(text), width.saturating_sub(4), t),
        COLLAPSED_BODY_LINES,
        expanded,
        t,
        &mut collapsible,
    );
    let expandable = collapsible || expanded;
    push_chevron(&mut header, expandable, expanded, t);
    let mut lines = vec![Line::from(header)];
    lines.extend(attach_body(body, t));
    (lines, expandable)
}

// ============================================================================
// Tool cards
// ============================================================================

fn tool_status_icon(card: &ToolCallCard, t: &Theme) -> Span<'static> {
    let (icon, color) = match card.status.as_str() {
        "completed" => ("✓", t.success),
        "failed" => ("✗", t.error),
        "cancelled" => ("⊘", t.text_dim),
        "in_progress" => (SPINNER_SLOT, t.warning),
        _ => ("○", t.text_muted),
    };
    Span::styled(icon, Style::default().fg(color))
}

pub(super) fn kind_color(kind: &str, t: &Theme) -> Color {
    match kind {
        "edit" | "delete" | "move" => t.warning,
        "execute" => t.secondary,
        "read" | "search" => t.accent,
        "fetch" => t.primary,
        "think" => t.thought_bar,
        _ => t.text_muted,
    }
}

/// The text a tool returned. Lists, search results and command output must keep their line breaks
/// and symbols, so only what is likely to be prose is rendered as Markdown.
pub(super) fn render_tool_text(
    text: &str,
    kind: &str,
    width: usize,
    color: Color,
    t: &Theme,
) -> Vec<Line<'static>> {
    let text = replay_output(text);
    let plain =
        matches!(kind, "read" | "search" | "execute" | "delete" | "move") && !text.contains("```");
    match strip_fence(&text).or(plain.then_some(text.as_str())) {
        Some(verbatim) => plain_wrap(
            verbatim.trim_end(),
            width,
            Style::default().fg(color),
            vec![],
            vec![],
        ),
        None => render_markdown(&text, width, t),
    }
}

fn render_tool_card(
    card: &ToolCallCard,
    width: usize,
    ctx: &RenderCtx,
    expanded: bool,
) -> RenderedItem {
    let t = ctx.theme;
    let body_w = width.saturating_sub(4);
    let mut collapsible = card.is_running();

    let mut body = diff_lines(card, body_w, ctx, expanded, &mut collapsible);
    body.extend(terminal_lines(
        card,
        body_w,
        ctx,
        expanded,
        &mut collapsible,
    ));
    body.extend(text_output_lines(
        card,
        body_w,
        ctx,
        expanded,
        &mut collapsible,
    ));
    if body.is_empty() {
        body = location_lines(card, body_w, ctx, expanded, &mut collapsible);
        body.extend(raw_lines(card, body_w, expanded, t, &mut collapsible));
    }

    let expandable = collapsible || expanded;
    let mut lines = vec![tool_header(card, width, ctx, expandable, expanded)];
    lines.extend(attach_body(body, t));
    (lines, expandable)
}

fn tool_header(
    card: &ToolCallCard,
    width: usize,
    ctx: &RenderCtx,
    expandable: bool,
    expanded: bool,
) -> Line<'static> {
    let t = ctx.theme;
    let badge = card.kind_badge();
    // Replayed tools are updated within a moment, which says nothing about their duration.
    let dur = match card.duration_ms.filter(|&ms| ms >= 10) {
        Some(ms) if ms >= 1000 => format!(" · {:.1}s", ms as f64 / 1000.0),
        Some(ms) => format!(" · {ms}ms"),
        None => String::new(),
    };
    // Icon, two spaces and the arrow.
    let title_w = width.saturating_sub(5 + badge.len() + cells::width(&dur));
    let title = card.title.replace(&format!("{}/", ctx.cwd.display()), "");
    let mut header = vec![
        tool_status_icon(card, t),
        Span::raw(" "),
        Span::styled(
            badge,
            Style::default()
                .fg(kind_color(&card.kind, t))
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(truncate_w(&title, title_w), Style::default().fg(t.text)),
    ];
    if !dur.is_empty() {
        header.push(Span::styled(dur, Style::default().fg(t.text_dim)));
    }
    push_chevron(&mut header, expandable, expanded, t);
    Line::from(header)
}

fn diff_lines(
    card: &ToolCallCard,
    width: usize,
    ctx: &RenderCtx,
    expanded: bool,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    let t = ctx.theme;
    let mut lines = Vec::new();
    for d in &card.diffs {
        let limit = (!expanded).then_some(COLLAPSED_DIFF_LINES);
        let summary = render_unified_diff(d.old_text.as_deref(), &d.new_text, width, limit, t);
        *collapsible |= summary.total_lines > COLLAPSED_DIFF_LINES;
        let label = if d.old_text.is_none() {
            "created"
        } else {
            "edited"
        };
        let stats = format!("  {label} +{} -{}", summary.added, summary.removed);
        lines.push(Line::from(vec![
            Span::styled(
                truncate_start_w(&ctx.rel(&d.path), width.saturating_sub(stats.len())),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {label} "), Style::default().fg(t.text_dim)),
            Span::styled(
                format!("+{}", summary.added),
                Style::default().fg(t.diff_add_fg),
            ),
            Span::raw(" "),
            Span::styled(
                format!("-{}", summary.removed),
                Style::default().fg(t.diff_del_fg),
            ),
        ]));
        lines.extend(summary.lines);
    }
    lines
}

fn terminal_lines(
    card: &ToolCallCard,
    width: usize,
    ctx: &RenderCtx,
    expanded: bool,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    let t = ctx.theme;
    let mut lines = Vec::new();
    for term in card
        .terminal_ids
        .iter()
        .filter_map(|id| ctx.terminals.get(id))
    {
        if !term.command.is_empty() && term.command.trim() != card.title.trim() {
            lines.push(Line::from(vec![
                Span::styled("$ ", Style::default().fg(t.secondary)),
                Span::styled(
                    truncate_w(&term.command, width.saturating_sub(2)),
                    Style::default().fg(t.text_muted),
                ),
            ]));
        }
        if term.truncated {
            lines.push(Line::from(Span::styled(
                "… earlier output truncated",
                Style::default()
                    .fg(t.text_dim)
                    .add_modifier(Modifier::ITALIC),
            )));
        }
        let output = terminal_output_lines(&term.output, width, expanded, t, collapsible);
        if output.is_empty() && term.exit_status.is_none() {
            let style = Style::default().fg(t.text_dim);
            lines.push(Line::from(vec![
                Span::styled(SPINNER_SLOT, style),
                Span::styled(" running…", style),
            ]));
        }
        lines.extend(output);
        if let Some(exit) = &term.exit_status {
            let ok = exit.exit_code == Some(0);
            if ok && card.is_failed() {
                continue;
            }
            let label = match (&exit.exit_code, &exit.signal) {
                (Some(c), _) => format!("exit {c}"),
                (None, Some(s)) => format!("killed by {}", one_line(s)),
                _ => "exited".to_string(),
            };
            lines.push(Line::from(Span::styled(
                label,
                Style::default().fg(if ok { t.success } else { t.error }),
            )));
        }
    }
    lines
}

/// The output of a command, or only its end unless the card is expanded.
fn terminal_output_lines(
    output: &str,
    width: usize,
    expanded: bool,
    t: &Theme,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    let output = output.trim_end();
    // The output can be megabytes long, so what stays hidden is only counted.
    let start = if expanded {
        0
    } else {
        output
            .rmatch_indices('\n')
            .nth(COLLAPSED_OUTPUT_LINES - 1)
            .map_or(0, |(i, _)| i + 1)
    };
    let text = replay_output(&output[start..]);
    if text.trim().is_empty() && start == 0 {
        return Vec::new();
    }
    let style = Style::default().fg(t.text_muted);
    let mut lines = plain_wrap(text.trim_end(), width, style, vec![], vec![]);
    if !expanded {
        let overflow = lines.len().saturating_sub(COLLAPSED_OUTPUT_LINES);
        lines.drain(..overflow);
        let hidden = output[..start].matches('\n').count() + overflow;
        if hidden > 0 {
            *collapsible = true;
            lines.insert(0, hidden_lines_hint(hidden, t));
        }
    }
    lines
}

/// Text results, without those that repeat the output of a terminal shown by the card.
fn text_output_lines(
    card: &ToolCallCard,
    width: usize,
    ctx: &RenderCtx,
    expanded: bool,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    let t = ctx.theme;
    let mut texts: Vec<&str> = card.text_outputs.iter().map(String::as_str).collect();
    if !texts.is_empty() {
        for id in &card.terminal_ids {
            if let Some(term) = ctx.terminals.get(id) {
                let output = replay_output(&term.output);
                texts.retain(|text| {
                    let text = replay_output(text);
                    !output.contains(strip_fence(&text).unwrap_or(&text).trim())
                });
            }
        }
    }
    if texts.is_empty() {
        return Vec::new();
    }

    // Files that were read are rarely worth the space.
    if card.kind == "read" && !card.is_failed() {
        *collapsible = true;
        if !expanded {
            let n: usize = texts
                .iter()
                .flat_map(|text| text.lines())
                .filter(|l| !l.trim_start().starts_with("```"))
                .count();
            return vec![Line::from(Span::styled(
                format!("Read {n} lines (click or ctrl+o to show)"),
                Style::default().fg(t.text_muted),
            ))];
        }
    }
    let color = if card.is_failed() {
        t.error
    } else {
        t.text_muted
    };
    texts
        .into_iter()
        .flat_map(|text| {
            let lines = render_tool_text(text, &card.kind, width, color, t);
            collapse(lines, COLLAPSED_OUTPUT_LINES, expanded, t, collapsible)
        })
        .collect()
}

/// Locations of reads and searches that have no other output.
fn location_lines(
    card: &ToolCallCard,
    width: usize,
    ctx: &RenderCtx,
    expanded: bool,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    // A meaningful title usually names the locations already.
    let has_title = card.title.len() >= 3;
    *collapsible |= has_title && !card.locations.is_empty() || card.locations.len() > 3;
    let limit = match (expanded, has_title) {
        (true, _) => card.locations.len(),
        (false, true) => 0,
        (false, false) => 3,
    };
    card.locations
        .iter()
        .take(limit)
        .map(|loc| {
            let path = ctx.rel(&loc.path);
            let place = match loc.line {
                Some(l) if l > 0 => format!("{path}:{l}"),
                _ => path,
            };
            Line::from(Span::styled(
                truncate_start_w(&place, width),
                Style::default().fg(ctx.theme.text_muted),
            ))
        })
        .collect()
}

/// Raw input and output of a card without other content: the output of a failed call is always
/// shown, everything else when the card is expanded.
fn raw_lines(
    card: &ToolCallCard,
    width: usize,
    expanded: bool,
    t: &Theme,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    let wrap =
        |text: String, color| plain_wrap(&text, width, Style::default().fg(color), vec![], vec![]);
    let mut input = card.raw_input.as_ref().and_then(format_nonempty_json);
    let mut output = card.raw_output.as_ref().and_then(format_nonempty_json);
    let mut lines = Vec::new();
    if card.is_failed()
        && let Some(out) = output.take()
    {
        lines = collapse(
            wrap(out, t.error),
            COLLAPSED_BODY_LINES,
            expanded,
            t,
            collapsible,
        );
    }
    *collapsible |= input.is_some() || output.is_some();
    if expanded {
        lines.extend(
            input
                .take()
                .into_iter()
                .flat_map(|text| wrap(text, t.text_dim)),
        );
        lines.extend(output.into_iter().flat_map(|text| wrap(text, t.text_muted)));
    }
    lines
}

pub(super) fn welcome_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let t = &app.theme;
    let mut lines = vec![Line::raw("")];
    let logo = ["  ▄▀█ █▀▀ █▀█   ▀█▀ █ █ █", "  █▀█ █▄▄ █▀▀    █  █▄█ █"];
    for l in logo {
        lines.push(Line::from(Span::styled(
            l.to_string(),
            Style::default().fg(t.primary).add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::raw(""));
    let status = match app.status {
        ConnectionStatus::Connecting => format!("{} connecting…", app.spinner()),
        ConnectionStatus::Connected if app.opening => format!("{} opening session…", app.spinner()),
        ConnectionStatus::Connected => "● connected".to_string(),
        ConnectionStatus::AuthRequired => "● authentication required (/login)".to_string(),
        ConnectionStatus::Disconnected => "● disconnected".to_string(),
    };
    let status_color = match app.status {
        ConnectionStatus::Connected if !app.opening => t.success,
        ConnectionStatus::Disconnected => t.error,
        ConnectionStatus::AuthRequired => t.warning,
        _ => t.text_muted,
    };
    lines.push(Line::from(vec![
        Span::styled("  Agent    ", Style::default().fg(t.text_dim)),
        Span::styled(
            one_line(&app.agent_display_name()),
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {status}"), Style::default().fg(status_color)),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  Command  ", Style::default().fg(t.text_dim)),
        Span::styled(
            truncate_w(
                &app.profile.command_line_display(),
                width.saturating_sub(12),
            ),
            Style::default().fg(t.text_muted),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  Folder   ", Style::default().fg(t.text_dim)),
        Span::styled(
            truncate_start_w(
                &shorten_home(&app.cwd.to_string_lossy()),
                width.saturating_sub(12),
            ),
            Style::default().fg(t.text_muted),
        ),
    ]));
    let others: Vec<String> = app
        .profiles
        .iter()
        .filter(|p| p.id != app.profile.id)
        .map(|p| p.id.clone())
        .collect();
    lines.push(Line::from(vec![
        Span::styled("  Agents   ", Style::default().fg(t.text_dim)),
        Span::styled(
            truncate_w(
                &format!(
                    "{}{}",
                    shorten_home(&app.acp_json_path.to_string_lossy()),
                    if others.is_empty() {
                        String::new()
                    } else {
                        format!("  (also: {})", others.join(", "))
                    }
                ),
                width.saturating_sub(12),
            ),
            Style::default().fg(t.text_muted),
        ),
    ]));
    lines.push(Line::raw(""));
    let tips: [(&str, &str); 8] = [
        ("enter", "send · shift+enter or \\ for a new line"),
        (
            "/",
            "commands · /model, /mode, /agent complete their values",
        ),
        ("@", "attach a file (fuzzy search)"),
        ("shift+tab", "cycle the session mode"),
        ("ctrl+p", "command palette"),
        ("ctrl+r", "search prompt history"),
        ("ctrl+s / ctrl+g", "sessions / switch agent"),
        ("esc", "interrupt the agent · ? for all shortcuts"),
    ];
    for (k, v) in tips {
        lines.push(Line::from(vec![
            Span::styled(format!("  {k:<16}"), Style::default().fg(t.accent)),
            Span::styled(
                truncate_w(v, width.saturating_sub(18)),
                Style::default().fg(t.text_muted),
            ),
        ]));
    }
    lines
}

// ============================================================================
// Layout and drawing
// ============================================================================

/// Renders the items that changed since the last frame and returns where each item is.
fn layout_timeline(app: &mut App, width: u16) -> Vec<TimelineHitSpan> {
    let mut cache = std::mem::take(&mut app.render_cache);
    let ctx = RenderCtx {
        theme: &app.theme,
        terminals: &app.terminals,
        cwd: &app.cwd,
    };
    let last_idx = app.timeline.len().saturating_sub(1);
    let mut spans = Vec::with_capacity(app.timeline.len());
    let mut next_line = 0;
    for (idx, (item, slot)) in app.timeline.iter().zip(&mut cache).enumerate() {
        let key = RenderKey {
            rev: app.item_revs[idx],
            width,
            epoch: app.render_epoch,
            expanded: app.is_item_expanded(idx),
            live_thought: app.busy
                && idx == last_idx
                && matches!(item, TimelineItem::AssistantThought { .. }),
        };
        let entry = match slot {
            Some(entry) if entry.key == key => entry,
            _ => {
                let (lines, expandable) =
                    render_item(item, width as usize, &ctx, key.live_thought, key.expanded);
                slot.insert(RenderCacheEntry {
                    key,
                    lines,
                    expandable,
                })
            }
        };
        // A blank line separates the items.
        let gap = next_line > 0 && !entry.lines.is_empty();
        let start_line = next_line + usize::from(gap);
        next_line = start_line + entry.lines.len();
        spans.push(TimelineHitSpan {
            start_line,
            end_line: next_line,
            item_idx: idx,
            expandable: entry.expandable || app.item_expanded[idx].is_some(),
        });
    }
    app.render_cache = cache;
    spans
}

/// Copies of the given lines of the timeline as it was laid out last.
pub fn timeline_lines(app: &App, range: Range<usize>) -> Vec<Line<'static>> {
    if app.timeline.is_empty() {
        let width = app.timeline_hit.inner_rect.width as usize;
        let lines = welcome_lines(app, width).into_iter();
        return lines.skip(range.start).take(range.len()).collect();
    }
    let spans = &app.timeline_hit.spans;
    let first = spans.partition_point(|s| s.end_line <= range.start);
    let mut out = Vec::with_capacity(range.len());
    for span in spans[first..]
        .iter()
        .take_while(|s| s.start_line < range.end)
    {
        let Some(Some(entry)) = app.render_cache.get(span.item_idx) else {
            break;
        };
        // The blank line before the item.
        out.resize(span.start_line.saturating_sub(range.start), Line::default());
        let from = range.start.saturating_sub(span.start_line);
        let to = range.end.min(span.end_line) - span.start_line;
        out.extend(entry.lines[from..to].iter().map(|line| {
            let mut line = line.clone();
            for span in &mut line.spans {
                if span.content == SPINNER_SLOT {
                    // Selected text must not change with every frame.
                    *span = decoration(Span::styled(app.spinner(), span.style));
                }
            }
            line
        }));
    }
    out
}

/// The line that belongs on the top row so that the reader keeps their place although content
/// changed its size, or `None` if the view follows the end of the timeline.
fn anchored_top(app: &mut App, last: &TimelineHitMap, height: usize) -> Option<usize> {
    let spans = &app.timeline_hit.spans;
    if let Some(anchor) = app.pending_timeline_anchor.take()
        && let Some(span) = spans.get(anchor.item_idx)
    {
        let top = match anchor.old_item_start.checked_sub(anchor.old_start) {
            Some(offset) => span.start_line.saturating_sub(offset),
            None => span.start_line,
        };
        // Expanding an item should reveal as much of it as possible.
        return Some(if anchor.expanding {
            top.max(span.end_line.saturating_sub(height).min(span.start_line))
        } else {
            top
        });
    }
    if app.scroll_from_bottom == 0 {
        return None;
    }
    let old_top = app
        .last_total_lines
        .saturating_sub(app.last_timeline_height + app.scroll_from_bottom);
    let old = last
        .spans
        .get(last.spans.partition_point(|s| s.end_line <= old_top))?;
    let new = spans.get(old.item_idx)?;
    let Some(mut offset) = old_top.checked_sub(old.start_line) else {
        return Some(new.start_line.saturating_sub(old.start_line - old_top));
    };
    let new_len = new.end_line - new.start_line;
    if last.inner_rect.width != app.timeline_hit.inner_rect.width {
        // Every line was wrapped again, so only the relative position still means something.
        offset = offset * new_len / (old.end_line - old.start_line);
    }
    Some(new.start_line + offset.min(new_len.saturating_sub(1)))
}

/// `last` and `selected` are the layout and the selected text of the last frame.
pub(super) fn draw_timeline(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    last: &TimelineHitMap,
    selected: Option<&str>,
) {
    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 0,
    });
    let text_area = Rect {
        width: inner.width.saturating_sub(1).max(10),
        ..inner
    };
    let height = inner.height as usize;
    app.timeline_hit.inner_rect = text_area.intersection(f.area());
    app.timeline_hit.spans = layout_timeline(app, text_area.width);
    let total = match app.timeline_hit.spans.last() {
        Some(span) => span.end_line,
        // Cut off at the end if it does not fit.
        None => welcome_lines(app, text_area.width as usize)
            .len()
            .min(height),
    };

    let max_scroll = total.saturating_sub(height);
    if let Some(top) = anchored_top(app, last, height) {
        app.scroll_from_bottom = total.saturating_sub(height + top);
    }
    app.scroll_from_bottom = app.scroll_from_bottom.min(max_scroll);
    app.last_total_lines = total;
    app.last_timeline_height = height;
    let start = max_scroll - app.scroll_from_bottom;
    app.timeline_hit.visible_start = start;

    app.clear_changed_selection(selected);
    let mut lines = timeline_lines(app, start..(start + height).min(total));
    if let Some((from, to)) = app.timeline_selection() {
        for (i, line) in (start..).zip(&mut lines) {
            if let Some(cols) = selected_columns(i, from, to) {
                *line = highlight_line_selection(line, cols, app.theme.selection_bg);
            }
        }
    }
    render(f, Paragraph::new(lines), text_area);

    let has_scrollbar = total > height;
    app.timeline_hit.view_rect = Rect {
        width: area.width.saturating_sub(u16::from(has_scrollbar)),
        ..area
    }
    .intersection(f.area());
    if has_scrollbar {
        draw_scrollbar(f, app, area, start, max_scroll);
    }
    if app.scroll_from_bottom > 0 {
        draw_jump_pill(f, app, area);
    }
}

fn draw_scrollbar(f: &mut Frame, app: &App, area: Rect, start: usize, max_scroll: usize) {
    let mut state = ScrollbarState::new(max_scroll).position(start);
    render_stateful(
        f,
        Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some(" "))
            .thumb_style(Style::default().fg(app.theme.border)),
        area,
        &mut state,
    );
}

fn draw_jump_pill(f: &mut Frame, app: &mut App, area: Rect) {
    // While a turn runs, Esc interrupts it.
    let jump = if app.busy { "ctrl+end" } else { "esc" };
    let label = format!(" ↓ {} more lines · {jump} to jump ", app.scroll_from_bottom);
    let w = label.width() as u16;
    let r = Rect {
        x: area.x + area.width.saturating_sub(w + 2),
        y: area.y + area.height.saturating_sub(1),
        width: w.min(area.width),
        height: 1,
    };
    app.timeline_hit.jump_pill_rect = Some(r.intersection(f.area()));
    render(
        f,
        Paragraph::new(Span::styled(
            label,
            Style::default().fg(app.theme.bg).bg(app.theme.accent),
        )),
        r,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::client::{AcpEvent, PendingPermission};
    use crate::acp::terminal_mgr::TerminalSnapshot;
    use crate::test_support::{ctrl, screen, test_app};
    use std::time::Instant;

    fn card(id: &str, kind: &str, status: &str) -> ToolCallCard {
        ToolCallCard {
            tool_call_id: id.into(),
            title: format!("tool-{id}"),
            name: None,
            kind: kind.into(),
            status: status.into(),
            locations: Vec::new(),
            diffs: Vec::new(),
            text_outputs: Vec::new(),
            terminal_ids: Vec::new(),
            raw_input: None,
            raw_output: None,
            started_at: Instant::now(),
            duration_ms: None,
        }
    }

    fn terminal(output: &str) -> TerminalSnapshot {
        TerminalSnapshot {
            terminal_id: "T".into(),
            command: String::new(),
            cwd: String::new(),
            output: output.into(),
            truncated: false,
            exit_status: None,
        }
    }

    fn card_screen(card: ToolCallCard, term: Option<TerminalSnapshot>) -> String {
        let mut app = test_app();
        app.push_item(TimelineItem::ToolCall(card));
        app.terminals.extend(term.map(|t| ("T".to_string(), t)));
        screen(&mut app, 90, 40).join("\n")
    }

    /// Paragraphs that wrap when the window gets narrow, with an expandable card after each.
    fn long_session() -> App {
        let mut app = test_app();
        for i in 0..40 {
            app.info(format!("paragraph-{i} {}", "some words ".repeat(12)));
            let mut card = card(&i.to_string(), "execute", "completed");
            card.text_outputs = vec!["output line\n".repeat(30)];
            app.push_item(TimelineItem::ToolCall(card));
        }
        app
    }

    /// The first row of the timeline, without the frame around it.
    fn top_row(app: &mut App, width: u16) -> String {
        let row = &screen(app, width, 24)[1];
        row.trim_end_matches(|c: char| !c.is_alphanumeric())
            .to_string()
    }

    /// Scrolls until the given text is on the top row.
    fn scroll_to(app: &mut App, width: u16, text: &str) {
        for _ in 0..5000 {
            if top_row(app, width).contains(text) {
                return;
            }
            app.scroll_up(1);
        }
        panic!("{text} not found");
    }

    #[test]
    fn unchanged_items_are_not_rendered_again() {
        let mut app = test_app();
        let mut running = card("1", "execute", "in_progress");
        running.terminal_ids = vec!["T".into()];
        app.terminals.insert("T".into(), terminal("one\ntwo"));
        app.push_item(TimelineItem::ToolCall(running));
        let first = screen(&mut app, 90, 20).join("\n");
        let cached = |app: &App| app.render_cache[0].as_ref().unwrap().lines.as_ptr();
        let before = cached(&app);

        app.spinner_frame += 1;
        let second = screen(&mut app, 90, 20).join("\n");
        assert_eq!(cached(&app), before);
        assert_ne!(first, second, "the spinner turns");
        assert!(second.contains(&format!("{} BASH", app.spinner())));

        app.terminals
            .insert("T".into(), terminal("one\ntwo\nthree"));
        app.touch(0);
        assert!(screen(&mut app, 90, 20).join("\n").contains("three"));
    }

    #[test]
    fn every_card_with_a_terminal_shows_its_new_output() {
        let mut app = test_app();
        for id in ["1", "2"] {
            let mut running = card(id, "execute", "in_progress");
            running.terminal_ids = vec!["T".into()];
            app.push_item(TimelineItem::ToolCall(running));
        }
        for output in ["one", "one\ntwo"] {
            app.handle_acp(AcpEvent::TerminalUpdated(terminal(output)));
            let text = screen(&mut app, 90, 20).join("\n");
            let last = output.lines().last().unwrap();
            assert_eq!(text.matches(last).count(), 2, "{text}");
        }
    }

    #[test]
    fn timeline_lines_match_the_screen() {
        let mut app = long_session();
        app.scroll_from_bottom = 17;
        let rows = screen(&mut app, 90, 24);
        let start = app.timeline_hit.visible_start;
        let height = app.last_timeline_height;
        let text = timeline_lines(&app, start..start + height);
        assert_eq!(text.len(), height);
        for (row, line) in rows[1..].iter().zip(&text) {
            assert!(
                row.contains(line.to_string().trim_end()),
                "{row:?} != {line:?}"
            );
        }
        let all = timeline_lines(&app, 0..app.last_total_lines);
        assert_eq!(all[start..start + height], text);
    }

    #[test]
    fn scrolled_view_stays_on_the_same_text() {
        let mut app = long_session();
        let live = app.push_item(TimelineItem::AssistantThought {
            id: None,
            text: "thinking\n".repeat(8),
        });
        app.busy = true;
        scroll_to(&mut app, 90, "paragraph-20 ");

        // The live thought collapses and the reply streams in below.
        app.push_item(TimelineItem::AssistantMessage {
            id: None,
            text: "reply\n\n".repeat(9),
            timestamp: chrono::Local::now(),
        });
        assert!(top_row(&mut app, 90).contains("paragraph-20 "));
        // Everything above and below expands and collapses.
        for _ in 0..2 {
            app.handle_key(ctrl('o'));
            assert!(top_row(&mut app, 90).contains("paragraph-20 "));
        }
        app.handle_key(ctrl('t'));
        assert!(top_row(&mut app, 90).contains("paragraph-20 "));
        assert!(app.is_item_expanded(live));
        for width in [60, 95, 40, 90] {
            assert!(top_row(&mut app, width).contains("paragraph-20 "));
        }
    }

    #[test]
    fn view_at_the_end_follows_new_content() {
        let mut app = long_session();
        screen(&mut app, 90, 24);
        app.info("the newest line");
        assert!(
            screen(&mut app, 90, 24)
                .join("\n")
                .contains("the newest line")
        );
        assert_eq!(app.scroll_from_bottom, 0);
    }

    #[test]
    fn running_command_shows_the_end_of_its_output() {
        let output: String = (0..500)
            .map(|i| format!("\x1b[32mline-{i}.\x1b[0m\n"))
            .collect();
        let mut c = card("1", "execute", "in_progress");
        c.terminal_ids = vec!["T".into()];
        let text = card_screen(c, Some(terminal(&output)));
        assert!(text.contains("+490 lines"), "{text}");
        assert!(text.contains("line-490.") && text.contains("line-499."));
        assert!(!text.contains("line-489."));
    }

    #[test]
    fn plain_tool_output_keeps_lines_and_symbols() {
        let output = "src/a.rs:1: Vec<String>\nsrc/b.rs:2: *foo* __init__\n    indented";
        let mut c = card("1", "search", "completed");
        c.text_outputs = vec![output.into()];
        let text = card_screen(c, None);
        for line in output.lines() {
            assert!(text.contains(line), "{line:?} missing in {text}");
        }
        let mut c = card("1", "fetch", "completed");
        c.text_outputs = vec!["Some **bold** prose".into()];
        assert!(card_screen(c, None).contains("Some bold prose"));
    }

    #[test]
    fn text_is_hidden_only_if_a_terminal_shows_it() {
        let with_text = |text: &str, term| {
            let mut c = card("1", "execute", "completed");
            c.terminal_ids = vec!["T".into()];
            c.text_outputs = vec![text.into()];
            card_screen(c, term)
        };
        assert!(with_text("the only output", None).contains("the only output"));
        let term = || Some(terminal("\x1b[1mbuilt\x1b[0m ok\n"));
        assert!(with_text("exit status 3", term()).contains("exit status 3"));
        let text = with_text("```\nbuilt ok\n```", term());
        assert_eq!(text.matches("built ok").count(), 1);
    }

    #[test]
    fn long_attachment_lists_and_errors_are_wrapped() {
        let mut app = test_app();
        app.push_item(TimelineItem::UserMessage {
            id: "u".into(),
            text: "look".into(),
            attachments: (0..12).map(|i| format!("directory/file-{i}.rs")).collect(),
            timestamp: chrono::Local::now(),
            steered: false,
        });
        app.push_item(TimelineItem::Compaction {
            compaction_id: "c".into(),
            status: "failed".into(),
            summary: String::new(),
            error: Some(format!("{} the cause", "because ".repeat(15))),
        });
        let text = screen(&mut app, 90, 30).join("\n");
        assert!(text.contains("file-11.rs") && text.contains("the cause"));
    }

    #[test]
    fn permission_shows_the_whole_command_and_is_rendered_once() {
        let mut app = test_app();
        app.push_item(TimelineItem::ToolCall(card("1", "execute", "pending")));
        app.tool_index.insert("1".into(), 0);
        let request = serde_json::json!({
            "sessionId": "s",
            "toolCall": {
                "toolCallId": "1",
                "title": "rm x\r\u{1b}[2Kls",
                "rawInput": {"command": "rm x\r\u{1b}[2Kls"}
            },
            "options": [{"optionId": "a", "name": "Allow", "kind": "allow_once"}]
        });
        let (responder, _answer) = tokio::sync::oneshot::channel();
        app.modal = Some(ActiveModal::Permission(PermissionModalState {
            pending: PendingPermission {
                request: serde_json::from_value(request).unwrap(),
                responder,
            },
            selected: 0,
            diff_scroll: 0,
            detail: None,
        }));
        let text = screen(&mut app, 90, 30).join("\n");
        assert_eq!(text.matches("rm x␍␛[2Kls").count(), 2, "{text}");

        let rendered = |app: &App| match &app.modal {
            Some(ActiveModal::Permission(p)) => p.detail.as_ref().unwrap().lines.as_ptr(),
            _ => panic!("permission modal is open"),
        };
        let before = rendered(&app);
        screen(&mut app, 90, 30);
        assert_eq!(rendered(&app), before);
        if let TimelineItem::ToolCall(c) = &mut app.timeline[0] {
            c.diffs = vec![ToolDiffItem {
                path: "a.rs".into(),
                old_text: None,
                new_text: "fresh-content".into(),
            }];
        }
        app.touch(0);
        assert!(
            screen(&mut app, 90, 30)
                .join("\n")
                .contains("fresh-content")
        );
    }
}
