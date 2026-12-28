//! Frame layout and the chrome around the timeline.

mod composer;
mod modals;
mod selection;
mod sidebar;
mod text;
mod timeline;

use crate::acp::client::RpcDirection;
use crate::acp::terminal_mgr::TerminalSnapshot;
use crate::app::{App, short_id};
use crate::state::*;
use crate::ui::composer::WrappedInput;
use crate::ui::markdown::{render_markdown, render_unified_diff, strip_ansi, wrap_styled_spans};
use crate::ui::theme::Theme;
use composer::*;
use modals::*;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    StatefulWidget, Widget,
};
use selection::*;
use sidebar::*;
use std::collections::HashMap;
use std::time::Duration;
use text::*;
use timeline::*;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SIDEBAR_WIDTH: u16 = 38;

/// The sidebar is hidden on terminals with fewer columns.
pub const SIDEBAR_MIN_COLUMNS: u16 = 100;

/// Ratatui widgets such as `Paragraph` and `Clear` panic when `area` reaches outside the frame,
/// so every widget is drawn through these helpers.
fn render<W: Widget>(f: &mut Frame, widget: W, area: Rect) {
    let area = area.intersection(f.area());
    if !area.is_empty() {
        f.render_widget(widget, area);
    }
}

fn render_stateful<W: StatefulWidget>(f: &mut Frame, widget: W, area: Rect, state: &mut W::State) {
    let area = area.intersection(f.area());
    if !area.is_empty() {
        f.render_stateful_widget(widget, area, state);
    }
}

// ============================================================================
// Top-level layout
// ============================================================================

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let last_width = app.timeline_hit.activity_rect.width;
    if last_width != 0 && last_width != area.width {
        app.keep_timeline_position();
    }
    app.timeline_hit.view_rect = Rect::default();
    app.timeline_hit.inner_rect = Rect::default();
    app.timeline_hit.sidebar_rect = None;
    app.timeline_hit.composer_rect = None;
    app.timeline_hit.modal_rect = None;
    app.timeline_hit.activity_rect = Rect::default();
    app.timeline_hit.jump_pill_rect = None;
    app.timeline_hit.completion_rect = None;
    app.timeline_hit.toast_rects.clear();
    app.timeline_hit.spans.clear();

    let t = app.theme.clone();
    render(
        f,
        Block::default().style(Style::default().bg(t.bg).fg(t.text)),
        area,
    );

    let composer_inner_w = area.width.saturating_sub(4).max(10) as usize;
    let input = app.composer.wrap(composer_inner_w);
    let comp_h = (input.rows.len().clamp(1, 10) as u16) + 2;

    let queue_h = app.queued.len().min(3) as u16;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(queue_h),
            Constraint::Length(1),
            Constraint::Length(comp_h),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(f, app, rows[0]);

    let show_sidebar = app.show_sidebar && area.width >= SIDEBAR_MIN_COLUMNS;
    let body = if show_sidebar {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(40), Constraint::Length(SIDEBAR_WIDTH)])
            .split(rows[1]);
        draw_sidebar(f, app, cols[1]);
        cols[0]
    } else {
        rows[1]
    };
    draw_timeline(f, app, body);
    draw_queue(f, app, rows[2]);
    draw_activity(f, app, rows[3], show_sidebar);
    app.timeline_hit.activity_rect = rows[3].intersection(area);
    draw_composer(f, app, rows[4], &input);
    draw_footer(f, app, rows[5]);

    if app.completion.is_some() && app.modal.is_none() {
        app.timeline_hit.completion_rect = draw_completion(f, app, rows[4]);
    }
    app.timeline_hit.toast_rects = draw_toasts(f, app, rows[1]);
    if app.modal.is_some() {
        draw_modal(f, app, area);
    }

    capture_screen_text(f.buffer_mut(), &mut app.last_screen_buf);
    if let Some(SelectionState::Screen {
        region,
        anchor,
        focus,
        moved,
    }) = &app.selection
        && (*moved || anchor != focus)
    {
        highlight_screen_selection(f.buffer_mut(), *region, *anchor, *focus, t.selection_bg);
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let t = &app.theme;
    let (dot, dot_color) = match app.status {
        ConnectionStatus::Connected if !app.opening => ("●", t.success),
        ConnectionStatus::Connecting => (app.spinner(), t.warning),
        ConnectionStatus::Connected => (app.spinner(), t.warning),
        ConnectionStatus::AuthRequired => ("●", t.warning),
        ConnectionStatus::Disconnected => ("●", t.error),
    };
    let right_text = format!("{} ", shorten_home(&app.cwd.to_string_lossy()));
    let agent = app.agent_name();
    let title_room = (area.width as usize)
        .saturating_sub(7 + 3 + agent.width() + 2 + right_text.width().min(40) + 2);
    let left = vec![
        Span::styled(
            " ◆ ACP ",
            Style::default()
                .fg(t.bg)
                .bg(t.primary)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {dot} "), Style::default().fg(dot_color)),
        Span::styled(
            agent,
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default()),
        Span::styled(
            truncate_w(
                &app.session_title
                    .clone()
                    .unwrap_or_else(|| "New session".to_string()),
                title_room.max(8),
            ),
            Style::default().fg(t.text_muted),
        ),
    ];
    let lw: usize = left.iter().map(|s| s.width()).sum();
    let avail = (area.width as usize).saturating_sub(lw + 1);
    let right = truncate_w(&right_text, avail);
    let mut spans = left;
    let pad = (area.width as usize).saturating_sub(lw + right.width());
    spans.push(Span::raw(" ".repeat(pad)));
    spans.push(Span::styled(right, Style::default().fg(t.text_dim)));
    render(
        f,
        Paragraph::new(Line::from(spans)).style(Style::default().bg(t.panel)),
        area,
    );
}

fn draw_queue(f: &mut Frame, app: &App, area: Rect) {
    if area.height == 0 {
        return;
    }
    let t = &app.theme;
    let w = area.width as usize;
    let mut lines: Vec<Line<'static>> = app
        .queued
        .iter()
        .take(area.height as usize)
        .map(|q| {
            Line::from(vec![
                Span::styled("  ⏳ ", Style::default().fg(t.accent)),
                Span::styled(
                    truncate_w(&q.replace('\n', " ⏎ "), w.saturating_sub(24)),
                    Style::default().fg(t.text_muted),
                ),
            ])
        })
        .collect();
    if app.queued.len() > area.height as usize
        && let Some(last) = lines.last_mut()
    {
        last.spans.push(Span::styled(
            format!("  +{} more", app.queued.len() - area.height as usize + 1),
            Style::default().fg(t.text_dim),
        ));
    }
    render(f, Paragraph::new(lines), area);
}

fn activity_verb(app: &App) -> String {
    for item in app.timeline.iter().rev() {
        match item {
            TimelineItem::ToolCall(c) if c.is_running() => {
                return truncate_w(&c.title.replace('\n', " "), 50);
            }
            TimelineItem::AssistantThought { .. } => return "Thinking".to_string(),
            TimelineItem::AssistantMessage { .. } => return "Writing".to_string(),
            TimelineItem::UserMessage { .. } => return "Working".to_string(),
            _ => {}
        }
    }
    "Working".to_string()
}

fn draw_activity(f: &mut Frame, app: &App, area: Rect, sidebar_visible: bool) {
    let t = &app.theme;
    let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    if app.quit_armed_at.is_some() {
        spans.push(Span::styled(
            "Press Ctrl+C again to exit",
            Style::default().fg(t.warning),
        ));
    } else if app.busy {
        let elapsed = app.turn_started.map(|s| s.elapsed()).unwrap_or_default();
        spans.push(Span::styled(
            format!("{} ", app.spinner()),
            Style::default().fg(t.primary),
        ));
        spans.push(Span::styled(
            format!("{}…", activity_verb(app)),
            Style::default().fg(t.primary).add_modifier(Modifier::BOLD),
        ));
        let hint = if app.cancel_requested {
            "interrupting (ctrl+c twice to quit)"
        } else {
            "esc to interrupt"
        };
        spans.push(Span::styled(
            format!("  {} · {hint}", fmt_duration(elapsed)),
            Style::default().fg(t.text_dim),
        ));
    } else if app.status == ConnectionStatus::Connecting {
        spans.push(Span::styled(
            format!("{} Starting {}…", app.spinner(), app.profile.id),
            Style::default().fg(t.text_muted),
        ));
    } else if app.opening {
        spans.push(Span::styled(
            format!("{} Opening session…", app.spinner()),
            Style::default().fg(t.text_muted),
        ));
    } else if app.status == ConnectionStatus::AuthRequired {
        spans.push(Span::styled(
            "Authentication required — type /login",
            Style::default().fg(t.warning),
        ));
    } else if app.status == ConnectionStatus::Disconnected {
        spans.push(Span::styled(
            "Disconnected — ctrl+p → Reconnect",
            Style::default().fg(t.error),
        ));
    } else if let Some(d) = app.last_turn_duration {
        let mut s = format!("✓ Done in {}", fmt_duration(d));
        if let Some((tps, est)) = app.last_turn_tps {
            let prefix = if est { "~" } else { "" };
            s.push_str(&format!(" · {prefix}{tps:.1} tok/s"));
        }
        if let Some(u) = &app.usage.last_turn_usage {
            s.push_str(&format!(" · {} tokens", fmt_tokens(u.total_tokens)));
        }
        spans.push(Span::styled(s, Style::default().fg(t.text_dim)));
    }
    if !app.queued.is_empty() {
        spans.push(Span::styled(
            format!(
                "  · {} queued, sent after this turn (↑ on empty input edits)",
                app.queued.len()
            ),
            Style::default().fg(t.accent),
        ));
    }
    if !sidebar_visible && !app.plan.is_empty() {
        let done = app.plan.iter().filter(|e| e.status == "completed").count();
        let current = app
            .plan
            .iter()
            .find(|e| e.status == "in_progress")
            .map(|e| format!(" · {}", truncate_w(&e.content, 30)))
            .unwrap_or_default();
        spans.push(Span::styled(
            format!("  ☑ {done}/{}{current}", app.plan.len()),
            Style::default().fg(t.text_muted),
        ));
    }
    render(f, Paragraph::new(Line::from(spans)), area);
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let t = &app.theme;
    let mut left: Vec<Span<'static>> = vec![Span::raw(" ")];
    if let Some(mode) = app.current_mode_label() {
        let color = t.mode_color(&app.current_mode_id().unwrap_or_default());
        left.push(Span::styled(
            format!(" {mode} "),
            Style::default()
                .fg(t.bg)
                .bg(color)
                .add_modifier(Modifier::BOLD),
        ));
        left.push(Span::raw(" "));
    }
    if let Some(m) = app.current_model_label() {
        left.push(Span::styled(m, Style::default().fg(t.text)));
    }
    if let Some(th) = app.thinking_option() {
        left.push(Span::styled(
            format!(" · {}", th.display_value()),
            Style::default().fg(t.text_muted),
        ));
    }
    let u = &app.usage;
    if u.context_size > 0 {
        let pct = u.context_used as f64 / u.context_size as f64 * 100.0;
        left.push(Span::styled(
            format!(" · ctx {pct:.0}%"),
            Style::default().fg(t.text_muted),
        ));
    }
    if let Some(c) = &u.cost {
        left.push(Span::styled(
            format!(" · ${:.2}", c.amount),
            Style::default().fg(t.text_muted),
        ));
    }
    let right = "ctrl+p commands · ctrl+s sessions · ctrl+g agents · ? help ";
    let lw: usize = left.iter().map(|s| s.width()).sum();
    let avail = (area.width as usize).saturating_sub(lw + 1);
    let right = if right.width() <= avail {
        right.to_string()
    } else {
        "? help ".to_string()
    };
    let pad = (area.width as usize).saturating_sub(lw + right.width());
    left.push(Span::raw(" ".repeat(pad)));
    left.push(Span::styled(right, Style::default().fg(t.text_dim)));
    render(
        f,
        Paragraph::new(Line::from(left)).style(Style::default().bg(t.panel)),
        area,
    );
}

fn draw_toasts(f: &mut Frame, app: &App, area: Rect) -> Vec<Rect> {
    let t = &app.theme;
    let mut rects = Vec::new();
    let mut y = area.y + 1;
    for toast in app.toasts.iter().rev().take(3) {
        let text = truncate_w(&toast.text, 60);
        let w = (text.width() as u16 + 4).min(area.width);
        let r = Rect {
            x: area.x + area.width.saturating_sub(w + 1),
            y,
            width: w,
            height: 3,
        };
        if r.y + r.height > area.y + area.height {
            break;
        }
        let color = if toast.is_error { t.error } else { t.primary };
        rects.push(r.intersection(f.area()));
        render(f, Clear, r);
        render(
            f,
            Paragraph::new(Span::styled(text, Style::default().fg(t.text))).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(color))
                    .style(Style::default().bg(t.surface)),
            ),
            r,
        );
        y += 3;
    }
    rects
}
