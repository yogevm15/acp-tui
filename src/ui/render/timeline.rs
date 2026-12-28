//! The conversation timeline: messages, thoughts and tool cards.

use super::*;

pub(super) const COLLAPSED_OUTPUT_LINES: usize = 10;

pub(super) const COLLAPSED_DIFF_LINES: usize = 16;

pub(super) struct RenderCtx<'a> {
    pub(super) theme: &'a Theme,
    pub(super) terminals: &'a HashMap<String, TerminalSnapshot>,
    pub(super) spinner: &'static str,
    pub(super) cwd: &'a std::path::Path,
}

impl RenderCtx<'_> {
    pub(super) fn rel(&self, p: &str) -> String {
        std::path::Path::new(p)
            .strip_prefix(self.cwd)
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_else(|_| p.to_string())
    }
}

pub(super) fn collapse(
    lines: Vec<Line<'static>>,
    max: usize,
    expand: bool,
    keep_tail: bool,
    theme: &Theme,
    collapsible: &mut bool,
) -> Vec<Line<'static>> {
    if lines.len() > max {
        *collapsible = true;
    }
    if expand || lines.len() <= max {
        return lines;
    }
    let hidden = lines.len() - max;
    let hint = Line::from(Span::styled(
        format!("… +{hidden} lines (click or ctrl+o to expand)"),
        Style::default()
            .fg(theme.text_dim)
            .add_modifier(Modifier::ITALIC),
    ));
    if keep_tail {
        let mut out = vec![hint];
        out.extend(lines.into_iter().skip(hidden));
        out
    } else {
        let mut out: Vec<Line<'static>> = lines.into_iter().take(max).collect();
        out.push(hint);
        out
    }
}

// ============================================================================
// Timeline item renderers
// ============================================================================

pub(super) fn render_item(
    item: &TimelineItem,
    width: usize,
    ctx: &RenderCtx,
    live: bool,
    expanded: bool,
) -> (Vec<Line<'static>>, bool) {
    let t = ctx.theme;
    match item {
        TimelineItem::UserMessage {
            text,
            attachments,
            steered,
            ..
        } => {
            let bar = Span::styled("▌ ", Style::default().fg(t.user_bar).bg(t.surface));
            let mut lines = plain_wrap(
                text,
                width.saturating_sub(1),
                Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                vec![bar.clone()],
                vec![bar.clone()],
            );
            if !attachments.is_empty() {
                lines.push(Line::from(vec![
                    bar.clone(),
                    Span::styled(
                        format!("📎 {}", attachments.join("  ")),
                        Style::default().fg(t.accent),
                    ),
                ]));
            }
            if *steered {
                lines.push(Line::from(vec![
                    bar.clone(),
                    Span::styled(
                        "↳ sent into the running turn",
                        Style::default()
                            .fg(t.text_dim)
                            .add_modifier(Modifier::ITALIC),
                    ),
                ]));
            }
            (
                lines
                    .into_iter()
                    .map(|l| pad_bg(l, width, t.surface))
                    .collect(),
                false,
            )
        }
        TimelineItem::AssistantMessage { text, .. } => {
            let md = render_markdown(text, width.saturating_sub(2), t);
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
            let header_style = Style::default()
                .fg(t.thought_bar)
                .add_modifier(Modifier::ITALIC);
            let body_style = Style::default()
                .fg(t.text_dim)
                .add_modifier(Modifier::ITALIC);
            let hint_style = Style::default().fg(t.text_dim);
            let bar = || vec![Span::styled("│ ", Style::default().fg(t.thought_bar))];
            let trimmed = text.trim();
            if live {
                let body = if trimmed.is_empty() {
                    Vec::new()
                } else {
                    plain_wrap(trimmed, width, body_style, bar(), bar())
                };
                if expanded {
                    let mut out = vec![Line::from(vec![
                        Span::styled(format!("{} Thinking…", ctx.spinner), header_style),
                        Span::styled("  click to collapse ▾", hint_style),
                    ])];
                    out.extend(body);
                    return (out, true);
                }
                let hidden = body.len().saturating_sub(3);
                let hint = if hidden > 0 {
                    format!("  +{hidden} lines · click to expand ▸")
                } else {
                    "  click to expand ▸".to_string()
                };
                let mut out = vec![Line::from(vec![
                    Span::styled(format!("{} Thinking…", ctx.spinner), header_style),
                    Span::styled(hint, hint_style),
                ])];
                out.extend(body.into_iter().skip(hidden));
                return (out, true);
            }
            if expanded {
                let mut out = vec![Line::from(vec![
                    Span::styled("✻ Thinking", header_style),
                    Span::styled("  click · ctrl+t ▾", hint_style),
                ])];
                if !trimmed.is_empty() {
                    out.extend(plain_wrap(trimmed, width, body_style, bar(), bar()));
                }
                return (out, true);
            }
            let first = text
                .split(['\n', '.'])
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            (
                vec![Line::from(vec![
                    Span::styled("✻ Thought  ", header_style),
                    Span::styled(truncate_w(first, width.saturating_sub(32)), body_style),
                    Span::styled("  click · ctrl+t ▸", hint_style),
                ])],
                true,
            )
        }
        TimelineItem::ToolCall(card) => render_tool_card(card, width, ctx, expanded),
        TimelineItem::Notice {
            severity,
            title,
            description,
        } => {
            let (icon, color) = match severity.as_str() {
                "error" => ("✗", t.error),
                "warning" => ("⚠", t.warning),
                _ => ("ℹ", t.accent),
            };
            let mut lines = plain_wrap(
                title,
                width,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
                vec![Span::styled(format!("{icon} "), Style::default().fg(color))],
                vec![Span::raw("  ")],
            );
            if let Some(d) = description.as_ref().filter(|d| !d.trim().is_empty()) {
                lines.extend(plain_wrap(
                    d,
                    width,
                    Style::default().fg(t.text_muted),
                    vec![Span::raw("  ")],
                    vec![Span::raw("  ")],
                ));
            }
            (lines, false)
        }
        TimelineItem::Compaction {
            status,
            summary,
            error,
            ..
        } => {
            let icon = match status.as_str() {
                "completed" => "✓",
                "failed" => "✗",
                "cancelled" => "⊘",
                _ => ctx.spinner,
            };
            let mut collapsible = status == "in_progress";
            let mut body_lines = Vec::new();
            if !summary.trim().is_empty() {
                let md = render_markdown(summary, width.saturating_sub(4), t);
                body_lines = collapse(
                    prefix_lines(
                        md,
                        Span::styled("  ⎿ ", Style::default().fg(t.text_dim)),
                        Span::raw("    "),
                    ),
                    6,
                    expanded,
                    false,
                    t,
                    &mut collapsible,
                );
            }
            let expandable = collapsible || expanded;
            let mut header_spans = vec![
                Span::styled(format!("{icon} "), Style::default().fg(t.secondary)),
                Span::styled(
                    "Context compaction",
                    Style::default()
                        .fg(t.secondary)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" · {status}"), Style::default().fg(t.text_dim)),
            ];
            if expandable {
                header_spans.push(Span::styled(
                    if expanded { " ▾" } else { " ▸" },
                    Style::default().fg(t.text_dim),
                ));
            }
            let mut lines = vec![Line::from(header_spans)];
            lines.extend(body_lines);
            if let Some(e) = error {
                lines.push(Line::from(Span::styled(
                    format!("  ⎿ {e}"),
                    Style::default().fg(t.error),
                )));
            }
            (lines, expandable)
        }
        TimelineItem::SubagentMessage {
            subagent_title,
            text,
            to_subagent,
            ..
        } => {
            let mut collapsible = false;
            let md = render_markdown(text, width.saturating_sub(4), t);
            let body_lines = collapse(
                prefix_lines(
                    md,
                    Span::styled("  ⎿ ", Style::default().fg(t.text_dim)),
                    Span::raw("    "),
                ),
                6,
                expanded,
                false,
                t,
                &mut collapsible,
            );
            let expandable = collapsible || expanded;
            let header = if *to_subagent {
                format!("↳ Task → {subagent_title}")
            } else {
                format!("↲ {subagent_title} → result")
            };
            let mut header_spans = vec![Span::styled(
                header,
                Style::default()
                    .fg(t.secondary)
                    .add_modifier(Modifier::BOLD),
            )];
            if expandable {
                header_spans.push(Span::styled(
                    if expanded { " ▾" } else { " ▸" },
                    Style::default().fg(t.text_dim),
                ));
            }
            let mut lines = vec![Line::from(header_spans)];
            lines.extend(body_lines);
            (lines, expandable)
        }
        TimelineItem::SystemInfo { text, is_error } => {
            let (icon, color) = if *is_error {
                ("✗ ", t.error)
            } else {
                ("• ", t.text_muted)
            };
            (
                plain_wrap(
                    text,
                    width,
                    Style::default().fg(color),
                    vec![Span::styled(icon, Style::default().fg(color))],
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
            let dur = if *duration_ms < 1000 {
                format!("{duration_ms}ms")
            } else {
                fmt_duration(Duration::from_millis(
                    (*duration_ms).min(u64::MAX as u128) as u64
                ))
            };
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

pub(super) fn tool_status_icon(card: &ToolCallCard, ctx: &RenderCtx) -> Span<'static> {
    let t = ctx.theme;
    match card.status.as_str() {
        "completed" => Span::styled("✓", Style::default().fg(t.success)),
        "failed" => Span::styled("✗", Style::default().fg(t.error)),
        "cancelled" => Span::styled("⊘", Style::default().fg(t.text_dim)),
        "in_progress" => Span::styled(ctx.spinner, Style::default().fg(t.warning)),
        _ => Span::styled("○", Style::default().fg(t.text_muted)),
    }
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

pub(super) fn render_tool_card(
    card: &ToolCallCard,
    width: usize,
    ctx: &RenderCtx,
    expanded: bool,
) -> (Vec<Line<'static>>, bool) {
    let t = ctx.theme;
    let body_w = width.saturating_sub(4);
    let mut body: Vec<Line<'static>> = Vec::new();
    let mut collapsible = card.is_running();

    // Diffs
    for d in &card.diffs {
        let summary = render_unified_diff(
            d.old_text.as_deref(),
            &d.new_text,
            body_w,
            if expanded {
                None
            } else {
                Some(COLLAPSED_DIFF_LINES)
            },
            t,
        );
        if summary.total_lines > COLLAPSED_DIFF_LINES {
            collapsible = true;
        }
        let label = if d.old_text.is_none() {
            "created"
        } else {
            "edited"
        };
        body.push(Line::from(vec![
            Span::styled(
                ctx.rel(&d.path),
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
        body.extend(summary.lines);
    }

    // Terminals
    for tid in &card.terminal_ids {
        let Some(term) = ctx.terminals.get(tid) else {
            continue;
        };
        if !term.command.is_empty() && term.command.trim() != card.title.trim() {
            body.push(Line::from(vec![
                Span::styled("$ ", Style::default().fg(t.secondary)),
                Span::styled(
                    truncate_w(&term.command, body_w.saturating_sub(2)),
                    Style::default().fg(t.text_muted),
                ),
            ]));
        }
        if term.truncated {
            body.push(Line::from(Span::styled(
                "… earlier output truncated",
                Style::default()
                    .fg(t.text_dim)
                    .add_modifier(Modifier::ITALIC),
            )));
        }
        let output = strip_ansi(&term.output);
        let out_lines: Vec<Line<'static>> = output
            .trim_end()
            .lines()
            .flat_map(|l| {
                wrap_styled_spans(
                    vec![Span::styled(
                        l.to_string(),
                        Style::default().fg(t.text_muted),
                    )],
                    body_w,
                    vec![],
                    vec![],
                )
            })
            .collect();
        if out_lines.is_empty() && term.exit_status.is_none() {
            body.push(Line::from(Span::styled(
                format!("{} running…", ctx.spinner),
                Style::default().fg(t.text_dim),
            )));
        }
        body.extend(collapse(
            out_lines,
            COLLAPSED_OUTPUT_LINES,
            expanded,
            true,
            t,
            &mut collapsible,
        ));
        if let Some(exit) = &term.exit_status {
            let ok = exit.exit_code == Some(0);
            if ok && card.is_failed() {
                continue;
            }
            let label = match (&exit.exit_code, &exit.signal) {
                (Some(c), _) => format!("exit {c}"),
                (None, Some(s)) => format!("killed by {s}"),
                _ => "exited".to_string(),
            };
            body.push(Line::from(Span::styled(
                label,
                Style::default().fg(if ok { t.success } else { t.error }),
            )));
        }
    }

    // Text content. File reads collapse to a line count unless expanded.
    if card.kind == "read" && !card.is_failed() && !card.text_outputs.is_empty() {
        collapsible = true;
        if !expanded {
            let n: usize = card
                .text_outputs
                .iter()
                .map(|o| {
                    o.lines()
                        .filter(|l| !l.trim_start().starts_with("```"))
                        .count()
                })
                .sum();
            body.push(Line::from(Span::styled(
                format!("Read {n} lines (click or ctrl+o to show)"),
                Style::default().fg(t.text_muted),
            )));
        } else {
            for text in &card.text_outputs {
                let rendered = match strip_fence(text) {
                    Some(inner) => plain_wrap(
                        inner.trim_end(),
                        body_w,
                        Style::default().fg(t.text_muted),
                        vec![],
                        vec![],
                    ),
                    None => render_markdown(text, body_w, t),
                };
                body.extend(rendered);
            }
        }
    } else if card.terminal_ids.is_empty() || card.text_outputs.iter().any(|o| o.contains("```")) {
        for text in &card.text_outputs {
            let rendered = match strip_fence(text) {
                Some(inner) => plain_wrap(
                    inner.trim_end(),
                    body_w,
                    Style::default().fg(if card.is_failed() {
                        t.error
                    } else {
                        t.text_muted
                    }),
                    vec![],
                    vec![],
                ),
                None => render_markdown(text, body_w, t),
            };
            body.extend(collapse(
                rendered,
                COLLAPSED_OUTPUT_LINES,
                expanded,
                false,
                t,
                &mut collapsible,
            ));
        }
    }

    let has_primary_body = !body.is_empty();

    // Locations for reads/searches without other output
    if !has_primary_body && !card.locations.is_empty() {
        if card.title.len() >= 3 || card.locations.len() > 3 {
            collapsible = true;
        }
        if card.title.len() < 3 || expanded {
            let limit = if expanded { card.locations.len() } else { 3 };
            for loc in card.locations.iter().take(limit) {
                let s = match loc.line {
                    Some(l) if l > 0 => format!("{}:{l}", ctx.rel(&loc.path)),
                    _ => ctx.rel(&loc.path),
                };
                body.push(Line::from(Span::styled(
                    s,
                    Style::default().fg(t.text_muted),
                )));
            }
        }
    }

    // Raw output for failures, raw input/output when expanded and no primary output exists
    if !has_primary_body {
        let raw_in = card.raw_input.as_ref().and_then(format_nonempty_json);
        let raw_out = card.raw_output.as_ref().and_then(format_nonempty_json);
        if card.is_failed()
            && let Some(s) = raw_out
        {
            let wrapped = plain_wrap(&s, body_w, Style::default().fg(t.error), vec![], vec![]);
            body.extend(collapse(wrapped, 6, expanded, false, t, &mut collapsible));
            if raw_in.is_some() {
                collapsible = true;
                if expanded && let Some(inp) = raw_in {
                    body.extend(plain_wrap(
                        &inp,
                        body_w,
                        Style::default().fg(t.text_dim),
                        vec![],
                        vec![],
                    ));
                }
            }
        } else {
            if raw_in.is_some() || raw_out.is_some() {
                collapsible = true;
            }
            if expanded {
                if let Some(inp) = raw_in {
                    body.extend(plain_wrap(
                        &inp,
                        body_w,
                        Style::default().fg(t.text_dim),
                        vec![],
                        vec![],
                    ));
                }
                if let Some(out) = raw_out {
                    body.extend(plain_wrap(
                        &out,
                        body_w,
                        Style::default().fg(t.text_muted),
                        vec![],
                        vec![],
                    ));
                }
            }
        }
    }

    let badge_color = kind_color(&card.kind, t);
    let mut header = vec![
        tool_status_icon(card, ctx),
        Span::raw(" "),
        Span::styled(
            card.kind_badge().to_string(),
            Style::default()
                .fg(badge_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];
    let title = card
        .title
        .replace('\n', " ")
        .replace(&format!("{}/", ctx.cwd.display()), "");
    let dur = card
        .duration_ms
        .map(|ms| {
            if ms >= 1000 {
                format!(" · {:.1}s", ms as f64 / 1000.0)
            } else {
                format!(" · {ms}ms")
            }
        })
        .unwrap_or_default();
    let expandable = collapsible || expanded;
    let chevron = if expandable {
        if expanded { " ▾" } else { " ▸" }
    } else {
        ""
    };
    let used = 3 + card.kind_badge().len() + dur.len() + chevron.width();
    header.push(Span::styled(
        truncate_w(&title, width.saturating_sub(used)),
        Style::default().fg(t.text),
    ));
    if !dur.is_empty() {
        header.push(Span::styled(dur, Style::default().fg(t.text_dim)));
    }
    if !chevron.is_empty() {
        header.push(Span::styled(chevron, Style::default().fg(t.text_dim)));
    }

    let mut lines = vec![Line::from(header)];
    lines.extend(prefix_lines(
        body,
        Span::styled("  ⎿ ", Style::default().fg(t.text_dim)),
        Span::raw("    "),
    ));
    (lines, expandable)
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
            app.agent_display_name(),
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
            shorten_home(&app.cwd.to_string_lossy()),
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
            Span::styled(v.to_string(), Style::default().fg(t.text_muted)),
        ]));
    }
    lines
}

pub(super) fn build_timeline(
    app: &mut App,
    width: u16,
) -> (Vec<Line<'static>>, Vec<TimelineHitSpan>) {
    if app.timeline.is_empty() {
        return (welcome_lines(app, width as usize), Vec::new());
    }
    let item_expands: Vec<bool> = (0..app.timeline.len())
        .map(|i| app.is_item_expanded(i))
        .collect();
    let spinner = app.spinner();
    let ctx = RenderCtx {
        theme: &app.theme,
        terminals: &app.terminals,
        spinner,
        cwd: &app.cwd,
    };
    let epoch = app.render_epoch;
    let w = width as usize;
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut spans: Vec<TimelineHitSpan> = Vec::with_capacity(app.timeline.len());
    for (idx, item) in app.timeline.iter().enumerate() {
        let is_last = idx + 1 == app.timeline.len();
        let live_thought =
            app.busy && is_last && matches!(item, TimelineItem::AssistantThought { .. });
        let live = live_thought
            || match item {
                TimelineItem::ToolCall(c) => c.is_running(),
                TimelineItem::Compaction { status, .. } => status == "in_progress",
                _ => false,
            };
        let expanded = item_expands.get(idx).copied().unwrap_or(false);
        let has_override = app.item_expanded.get(idx).copied().flatten().is_some();
        let rev = app.item_revs.get(idx).copied().unwrap_or(0);
        let cached = app
            .render_cache
            .get(idx)
            .and_then(Option::as_ref)
            .filter(|(r, cw, e, exp, _, _)| {
                !live && *r == rev && *cw == width && *e == epoch && *exp == expanded
            })
            .map(|(_, _, _, _, lines, expandable)| (lines.clone(), *expandable));
        let (lines, rendered_expandable) = match cached {
            Some(hit) => hit,
            None => {
                let (l, exp_flag) = render_item(item, w, &ctx, live_thought, expanded);
                if !live && let Some(slot) = app.render_cache.get_mut(idx) {
                    *slot = Some((rev, width, epoch, expanded, l.clone(), exp_flag));
                }
                (l, exp_flag)
            }
        };
        if idx > 0 {
            out.push(Line::raw(""));
        }
        let start_line = out.len();
        out.extend(lines);
        let end_line = out.len();
        spans.push(TimelineHitSpan {
            start_line,
            end_line,
            item_idx: idx,
            expandable: rendered_expandable || has_override,
        });
    }
    (out, spans)
}

pub(super) fn draw_timeline(f: &mut Frame, app: &mut App, area: Rect) {
    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 0,
    });
    let content_w = inner.width.saturating_sub(1).max(10);
    let (lines, spans) = build_timeline(app, content_w);
    let total = lines.len();
    let height = inner.height as usize;
    let max_scroll = total.saturating_sub(height);

    if let Some(anchor) = app.pending_timeline_anchor.take() {
        if let Some(span) = spans.iter().find(|s| s.item_idx == anchor.item_idx) {
            let mut desired_start = match anchor.old_item_start.checked_sub(anchor.old_start) {
                Some(offset) => span.start_line.saturating_sub(offset),
                // The item began above the view: keep the same line of it at the top if it still
                // has that many.
                None => {
                    let line = span.start_line + anchor.old_start - anchor.old_item_start;
                    if line < span.end_line {
                        line
                    } else {
                        span.start_line
                    }
                }
            };
            if anchor.expanding && span.end_line > desired_start.saturating_add(height) {
                desired_start =
                    desired_start.max(span.end_line.saturating_sub(height).min(span.start_line));
            }
            app.scroll_from_bottom = total
                .saturating_sub(height.saturating_add(desired_start))
                .min(max_scroll);
        } else {
            app.scroll_from_bottom = app.scroll_from_bottom.min(max_scroll);
        }
    } else {
        if app.scroll_from_bottom > 0 && total > app.last_total_lines {
            app.scroll_from_bottom += total - app.last_total_lines;
        }
        app.scroll_from_bottom = app.scroll_from_bottom.min(max_scroll);
    }
    app.last_total_lines = total;
    app.last_timeline_height = height;
    app.last_timeline_lines = lines.iter().map(line_plain_text).collect();

    let start = total.saturating_sub(height + app.scroll_from_bottom);
    let end = (start + height).min(total);
    let timeline_sel = match &app.selection {
        Some(SelectionState::Timeline {
            anchor,
            focus,
            moved,
            ..
        }) if *moved || anchor != focus => Some(if anchor <= focus {
            (*anchor, *focus)
        } else {
            (*focus, *anchor)
        }),
        _ => None,
    };
    let sel_bg = app.theme.selection_bg;
    let visible: Vec<Line<'static>> = lines[start..end]
        .iter()
        .enumerate()
        .map(|(offset, line)| {
            let l = line.clone();
            if let Some((s, e)) = timeline_sel {
                let line_idx = start + offset;
                if line_idx >= s.line && line_idx <= e.line {
                    let col_start = if line_idx == s.line { s.col } else { 0 };
                    let full_to_end = line_idx < e.line;
                    let col_end = if full_to_end { usize::MAX } else { e.col };
                    return highlight_line_selection(l, col_start, col_end, full_to_end, sel_bg);
                }
            }
            l
        })
        .collect();
    let inner_rect = Rect {
        width: content_w,
        ..inner
    }
    .intersection(f.area());
    render(
        f,
        Paragraph::new(visible),
        Rect {
            width: content_w,
            ..inner
        },
    );

    let has_scrollbar = total > height;
    app.timeline_hit.view_rect = Rect {
        width: area.width.saturating_sub(u16::from(has_scrollbar)),
        ..area
    }
    .intersection(f.area());
    app.timeline_hit.inner_rect = inner_rect;
    app.timeline_hit.visible_start = start;
    app.timeline_hit.spans = spans;

    if has_scrollbar {
        let mut state =
            ScrollbarState::new(max_scroll).position(max_scroll - app.scroll_from_bottom);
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
    if app.scroll_from_bottom > 0 {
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
}
