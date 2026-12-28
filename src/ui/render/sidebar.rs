//! The session sidebar.

use super::*;
use crate::acp::types::PlanEntry;

/// The plan keeps at least this many rows, even if other sections do not fit then.
const MIN_PLAN_ROWS: usize = 6;

fn section(title: &str, t: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        title.to_uppercase(),
        Style::default().fg(t.text_dim).add_modifier(Modifier::BOLD),
    ))
}

fn kv(k: &str, v: String, w: usize, t: &Theme, vcolor: Color) -> Line<'static> {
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
    let height = inner.height as usize;

    let mut lines = session_section(app, w);
    lines.extend(agent_section(app, w));
    lines.extend(context_section(app, w));
    let mut rest = subagents_section(app, w);
    rest.extend(terminals_section(app));
    rest.extend(files_section(app, w));
    let plan_rows = height.saturating_sub(lines.len() + rest.len());
    lines.extend(plan_section(app, w, plan_rows.max(MIN_PLAN_ROWS)));
    lines.extend(rest);
    while lines.last().is_some_and(|l| l.spans.is_empty()) {
        lines.pop();
    }
    if lines.len() > height && height > 0 {
        let hidden = lines.len() - height + 1;
        lines.truncate(height - 1);
        lines.push(more_line(hidden, "more rows", t));
    }
    render(f, Paragraph::new(lines), inner);
}

fn more_line(hidden: usize, what: &str, t: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        format!("… +{hidden} {what}"),
        Style::default().fg(t.text_dim),
    ))
}

fn session_section(app: &App, w: usize) -> Vec<Line<'static>> {
    let t = &app.theme;
    let mut lines = vec![section("Session", t)];
    lines.extend(
        plain_wrap(
            app.session_title.as_deref().unwrap_or("New session"),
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
    lines.push(Line::default());
    lines
}

fn agent_section(app: &App, w: usize) -> Vec<Line<'static>> {
    let t = &app.theme;
    let mut lines = vec![section("Agent", t)];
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
    lines.push(Line::default());
    lines
}

fn context_section(app: &App, w: usize) -> Vec<Line<'static>> {
    let t = &app.theme;
    let u = &app.usage;
    if u.context_size == 0 && u.cost.is_none() && u.cumulative_tokens == 0 {
        return Vec::new();
    }
    let mut lines = vec![section("Context", t)];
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
            format!("cost {}", fmt_cost(c)),
            Style::default().fg(t.text_muted),
        )));
    }
    lines.push(Line::default());
    lines
}

/// The plan in at most `rows` rows, if it can be shortened to that.
fn plan_section(app: &App, w: usize, rows: usize) -> Vec<Line<'static>> {
    let t = &app.theme;
    let mut lines = Vec::new();
    if !app.plan.is_empty() {
        let done = app.plan.iter().filter(|e| e.status == "completed").count();
        lines.push(section(&format!("Todo {done}/{}", app.plan.len()), t));
        // The heading and the blank line at the end need a row each.
        lines.extend(plan_entries(&app.plan, w, rows.saturating_sub(2), t));
    } else if let Some(md) = &app.plan_markdown {
        lines.push(section("Plan", t));
        lines.extend(render_markdown(&strip_ansi(md), w, t).into_iter().take(12));
    } else {
        return lines;
    }
    lines.push(Line::default());
    lines
}

/// All entries, or those around the current one if they need more than `rows` rows.
fn plan_entries(plan: &[PlanEntry], w: usize, rows: usize, t: &Theme) -> Vec<Line<'static>> {
    let entries: Vec<Vec<Line<'static>>> = plan.iter().map(|e| plan_entry(e, w, t)).collect();
    if entries.iter().map(Vec::len).sum::<usize>() <= rows {
        return entries.concat();
    }
    let current = plan
        .iter()
        .position(|e| e.status == "in_progress")
        .or_else(|| plan.iter().position(|e| e.status != "completed"))
        .unwrap_or(plan.len() - 1);
    // One row is for the number of hidden entries.
    let mut free = rows.saturating_sub(1);
    let mut fits = |entry: &&Vec<Line>| {
        let ok = entry.len() <= free;
        if ok {
            free -= entry.len();
        }
        ok
    };
    // What comes next matters more than what is done.
    let from_current = entries[current..].iter().take_while(&mut fits).count();
    let before = entries[..current]
        .iter()
        .rev()
        .take_while(&mut fits)
        .count();
    let shown = current - before..current + from_current.max(1);
    let hidden = entries.len() - shown.len();
    let mut lines = entries[shown].concat();
    lines.push(more_line(hidden, "more", t));
    lines
}

fn plan_entry(e: &PlanEntry, w: usize, t: &Theme) -> Vec<Line<'static>> {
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
    plain_wrap(
        &e.content,
        w,
        style,
        vec![Span::styled(
            icon,
            style.remove_modifier(Modifier::CROSSED_OUT),
        )],
        vec![Span::raw("  ")],
    )
}

fn subagents_section(app: &App, w: usize) -> Vec<Line<'static>> {
    let t = &app.theme;
    if app.subagents.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![section("Subagents", t)];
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
    lines.push(Line::default());
    lines
}

fn files_section(app: &App, w: usize) -> Vec<Line<'static>> {
    let t = &app.theme;
    let files = app.modified_files();
    if files.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![section("Modified files", t)];
    for file in files {
        let added = format!(" +{}", file.added);
        let removed = format!(" -{}", file.removed);
        let name_w = w.saturating_sub(added.len() + removed.len());
        lines.push(Line::from(vec![
            Span::styled(
                truncate_start_w(&file.path, name_w),
                Style::default().fg(t.text),
            ),
            Span::styled(added, Style::default().fg(t.diff_add_fg)),
            Span::styled(removed, Style::default().fg(t.diff_del_fg)),
        ]));
    }
    lines.push(Line::default());
    lines
}

fn terminals_section(app: &App) -> Vec<Line<'static>> {
    let t = &app.theme;
    let running = app
        .terminals
        .values()
        .filter(|s| s.exit_status.is_none())
        .count();
    if running == 0 {
        return Vec::new();
    }
    vec![
        section("Terminals", t),
        Line::from(Span::styled(
            format!("{} {running} running", app.spinner()),
            Style::default().fg(t.warning),
        )),
        Line::default(),
    ]
}
