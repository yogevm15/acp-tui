//! The session sidebar.

use super::*;

pub(super) fn section(title: &str, t: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        title.to_uppercase(),
        Style::default().fg(t.text_dim).add_modifier(Modifier::BOLD),
    ))
}

pub(super) fn kv(k: &str, v: String, w: usize, t: &Theme, vcolor: Color) -> Line<'static> {
    let label = format!("{k:<9}");
    Line::from(vec![
        Span::styled(label, Style::default().fg(t.text_muted)),
        Span::styled(
            truncate_w(&v, w.saturating_sub(9)),
            Style::default().fg(vcolor),
        ),
    ])
}

pub(super) fn draw_sidebar(f: &mut Frame, app: &mut App, area: Rect) {
    let t = &app.theme;
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(t.border))
        .style(Style::default().bg(t.panel));
    let inner = block.inner(area).inner(Margin {
        horizontal: 1,
        vertical: 1,
    });
    render(f, block, area);
    app.timeline_hit.sidebar_rect = Some(inner.intersection(f.area()));
    let w = inner.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    lines.push(section("Session", t));
    let title = app
        .session_title
        .clone()
        .unwrap_or_else(|| "New session".to_string());
    lines.extend(
        plain_wrap(
            &title,
            w,
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
            vec![],
            vec![],
        )
        .into_iter()
        .take(2),
    );
    if let Some(sid) = &app.session_id {
        lines.push(Line::from(Span::styled(
            short_id(sid),
            Style::default().fg(t.text_dim),
        )));
    }
    lines.push(Line::raw(""));

    lines.push(section("Agent", t));
    lines.push(kv("agent", app.profile.id.clone(), w, t, t.text));
    if let Some(m) = app.current_model_label() {
        lines.push(kv("model", m, w, t, t.text));
    }
    if let Some(mode) = app.current_mode_label() {
        let color = t.mode_color(&app.current_mode_id().unwrap_or_default());
        lines.push(kv("mode", mode, w, t, color));
    }
    if let Some(th) = app.thinking_option() {
        lines.push(kv("thinking", th.display_value(), w, t, t.text));
    }
    for opt in &app.config_options {
        let skip = ["mode", "model"].contains(&opt.category.as_deref().unwrap_or(&opt.id))
            || app.thinking_option().is_some_and(|th| th.id == opt.id)
            || opt.id == "mode"
            || opt.id == "model";
        if !skip {
            lines.push(kv(
                &truncate_w(&opt.name.to_lowercase(), 8),
                opt.display_value(),
                w,
                t,
                t.text_muted,
            ));
        }
    }
    if app.auto_approve {
        lines.push(Line::from(Span::styled(
            "⚠ auto-approve on",
            Style::default().fg(t.warning),
        )));
    }
    lines.push(Line::raw(""));

    let u = &app.usage;
    if u.context_size > 0 || u.cost.is_some() || u.cumulative_tokens > 0 {
        lines.push(section("Context", t));
        if u.context_size > 0 {
            let pct = (u.context_used as f64 / u.context_size as f64).clamp(0.0, 1.0);
            let bar_w = w.saturating_sub(6).max(6);
            let filled = (pct * bar_w as f64).round() as usize;
            let color = if pct > 0.85 {
                t.error
            } else if pct > 0.6 {
                t.warning
            } else {
                t.success
            };
            lines.push(Line::from(vec![
                Span::styled("█".repeat(filled), Style::default().fg(color)),
                Span::styled("░".repeat(bar_w - filled), Style::default().fg(t.border)),
                Span::styled(
                    format!(" {:>3.0}%", pct * 100.0),
                    Style::default().fg(t.text_muted),
                ),
            ]));
            lines.push(Line::from(Span::styled(
                format!(
                    "{} / {} tokens",
                    fmt_tokens(u.context_used),
                    fmt_tokens(u.context_size)
                ),
                Style::default().fg(t.text_dim),
            )));
        } else if u.context_used > 0 {
            lines.push(Line::from(Span::styled(
                format!("{} tokens in context", fmt_tokens(u.context_used)),
                Style::default().fg(t.text_dim),
            )));
        }
        if let Some(last) = &u.last_turn_usage {
            lines.push(Line::from(Span::styled(
                format!(
                    "last turn ↑{} ↓{}",
                    fmt_tokens(last.input_tokens),
                    fmt_tokens(last.output_tokens)
                ),
                Style::default().fg(t.text_dim),
            )));
        }
        if let Some(c) = &u.cost {
            lines.push(Line::from(Span::styled(
                format!("cost {:.2} {}", c.amount, c.currency),
                Style::default().fg(t.text_muted),
            )));
        }
        lines.push(Line::raw(""));
    }

    if !app.plan.is_empty() {
        let done = app.plan.iter().filter(|e| e.status == "completed").count();
        lines.push(section(&format!("Todo {done}/{}", app.plan.len()), t));
        for e in &app.plan {
            let (icon, style) = match e.status.as_str() {
                "completed" => (
                    "☑ ",
                    Style::default()
                        .fg(t.text_dim)
                        .add_modifier(Modifier::CROSSED_OUT),
                ),
                "in_progress" => (
                    "◐ ",
                    Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
                ),
                _ => ("☐ ", Style::default().fg(t.text)),
            };
            lines.extend(plain_wrap(
                &e.content,
                w,
                style,
                vec![Span::styled(
                    icon,
                    style.remove_modifier(Modifier::CROSSED_OUT),
                )],
                vec![Span::raw("  ")],
            ));
        }
        lines.push(Line::raw(""));
    } else if let Some(md) = &app.plan_markdown {
        lines.push(section("Plan", t));
        lines.extend(render_markdown(md, w, t).into_iter().take(12));
        lines.push(Line::raw(""));
    }

    if !app.subagents.is_empty() {
        lines.push(section("Subagents", t));
        for s in &app.subagents {
            let icon = if s.is_running { app.spinner() } else { "✓" };
            let color = if s.is_running { t.warning } else { t.success };
            lines.push(Line::from(vec![
                Span::styled(format!("{icon} "), Style::default().fg(color)),
                Span::styled(
                    truncate_w(&s.title, w.saturating_sub(2)),
                    Style::default().fg(t.text),
                ),
            ]));
            let detail = s
                .activity
                .clone()
                .filter(|_| s.is_running)
                .unwrap_or_else(|| s.state_label.clone());
            lines.push(Line::from(Span::styled(
                format!("  {}", truncate_w(&detail, w.saturating_sub(2))),
                Style::default().fg(t.text_dim),
            )));
        }
        lines.push(Line::raw(""));
    }

    let files = app.modified_files();
    if !files.is_empty() {
        lines.push(section("Modified files", t));
        for file in files {
            let stats = format!(" +{} -{}", file.added, file.removed);
            let name_w = w.saturating_sub(stats.width());
            lines.push(Line::from(vec![
                Span::styled(truncate_w(&file.path, name_w), Style::default().fg(t.text)),
                Span::styled(
                    format!(" +{}", file.added),
                    Style::default().fg(t.diff_add_fg),
                ),
                Span::styled(
                    format!(" -{}", file.removed),
                    Style::default().fg(t.diff_del_fg),
                ),
            ]));
        }
        lines.push(Line::raw(""));
    }

    let running_terms = app
        .terminals
        .values()
        .filter(|s| s.exit_status.is_none())
        .count();
    if running_terms > 0 {
        lines.push(section("Terminals", t));
        lines.push(Line::from(Span::styled(
            format!("{} {running_terms} running", app.spinner()),
            Style::default().fg(t.warning),
        )));
    }

    render(f, Paragraph::new(lines), inner);
}
