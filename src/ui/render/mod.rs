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
use crate::ui::markdown::{
    render_markdown, render_unified_diff, replay_output, strip_ansi, wrap_styled_spans,
};
use crate::ui::selectable::{decoration, selected_columns, selected_ranges, selected_rows};
use crate::ui::theme::Theme;
use composer::*;
use modals::*;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, Padding, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, StatefulWidget, Widget,
};
use selection::*;
use sidebar::*;
use std::collections::HashMap;
use std::time::Duration;
use text::*;
pub use timeline::timeline_lines;
use timeline::*;
use unicode_width::UnicodeWidthStr;

const SIDEBAR_WIDTH: u16 = 38;
const MAX_TOAST_LINES: usize = 4;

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
    let selected = app.selected_text();
    let last_hit = std::mem::take(&mut app.timeline_hit);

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
            // The input needs its rows even on very short terminals.
            Constraint::Min(if area.height < 9 { 0 } else { 3 }),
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
    draw_timeline(f, app, body, &last_hit, selected.as_deref());
    draw_queue(f, app, rows[2]);
    draw_activity(f, app, rows[3], show_sidebar);
    app.timeline_hit.activity_rect = rows[3].intersection(area);
    draw_composer(f, app, rows[4], &input);
    draw_footer(f, app, rows[5]);

    if app.completion.is_some() && app.modal.is_none() {
        app.timeline_hit.completion_rect = draw_completion(f, app, rows[4]);
    }
    if app.modal.is_some() {
        draw_modal(f, app, area);
    }
    // Without the toasts, as they must not end a selection that they cover: copying shows one.
    capture_screen(f, app);
    app.timeline_hit.toast_rects = draw_toasts(f, app, rows[1]);
    replace_control_characters(f.buffer_mut());

    app.clear_changed_selection(selected.as_deref());
    if let Some(SelectionState::Screen {
        region,
        anchor,
        focus,
    }) = &app.selection
        && anchor != focus
    {
        highlight_screen_selection(f.buffer_mut(), *region, *anchor, *focus, t.selection_bg);
    }
}

/// Keeps what was drawn so far as the source for selected text.
fn capture_screen(f: &mut Frame, app: &mut App) {
    replace_control_characters(f.buffer_mut());
    app.last_screen_buf.clone_from(f.buffer_mut());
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
    let agent = one_line(&app.agent_name());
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
                app.session_title.as_deref().unwrap_or("New session"),
                title_room.max(8),
            ),
            Style::default().fg(t.text_muted),
        ),
    ];
    let lw: usize = left.iter().map(|s| s.width()).sum();
    let avail = (area.width as usize).saturating_sub(lw + 1);
    let right = truncate_start_w(&right_text, avail);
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
                    truncate_w(&q.text.replace('\n', " ⏎ "), w.saturating_sub(24)),
                    Style::default().fg(t.text_muted),
                ),
            ])
        })
        .collect();
    if app.queued.len() > area.height as usize
        && let Some(last) = lines.last_mut()
    {
        last.spans.push(Span::styled(
            format!("  +{} more", app.queued.len() - area.height as usize),
            Style::default().fg(t.text_dim),
        ));
    }
    render(f, Paragraph::new(lines), area);
}

fn activity_verb(app: &App) -> String {
    for item in app.timeline.iter().rev() {
        match item {
            TimelineItem::ToolCall(c) if c.is_running() => {
                return truncate_w(&c.title, 50);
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
    } else if let Some(d) = app.last_turn_duration
        // The summary at the end of the timeline says the same.
        && (app.scroll_from_bottom > 0
            || !matches!(app.timeline.last(), Some(TimelineItem::TurnSummary { .. })))
    {
        let mut s = if app.last_turn_cancelled {
            format!("⊘ Interrupted after {}", fmt_turn_duration(d))
        } else {
            format!("✓ Done in {}", fmt_turn_duration(d))
        };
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
        let when = if app.busy {
            "after this turn"
        } else {
            match app.status {
                ConnectionStatus::Disconnected => "after reconnecting",
                ConnectionStatus::AuthRequired => "after login",
                _ => "when the session is ready",
            }
        };
        spans.push(Span::styled(
            format!(
                "  · {} queued, sent {when} (↑ on empty input edits)",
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
            format!(" {} ", one_line(&mode)),
            Style::default()
                .fg(t.bg)
                .bg(color)
                .add_modifier(Modifier::BOLD),
        ));
        left.push(Span::raw(" "));
    }
    if let Some(m) = app.current_model_label() {
        left.push(Span::styled(one_line(&m), Style::default().fg(t.text)));
    }
    if let Some(th) = app.thinking_option() {
        left.push(Span::styled(
            format!(" · {}", one_line(&th.display_value())),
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
            format!(" · {}", fmt_cost(c)),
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
    let bottom = area.y + area.height;
    let max_text_w = area.width as usize * 7 / 10;
    let mut rects = Vec::new();
    let mut y = area.y + 1;
    for toast in app.toasts.iter().rev().take(3) {
        let mut lines = plain_wrap(
            toast.text.trim(),
            max_text_w,
            Style::default().fg(t.text),
            vec![],
            vec![],
        );
        if lines.len() > MAX_TOAST_LINES {
            lines.truncate(MAX_TOAST_LINES);
            lines[MAX_TOAST_LINES - 1].push_span("…");
        }
        let text_w = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
        let w = (text_w + 4).min(area.width);
        let h = (lines.len() as u16 + 2).min(bottom.saturating_sub(y));
        if h < 3 {
            break;
        }
        let r = Rect {
            x: area.x + area.width.saturating_sub(w + 1),
            y,
            width: w,
            height: h,
        };
        let color = if toast.is_error { t.error } else { t.primary };
        rects.push(r.intersection(f.area()));
        render(f, Clear, r);
        render(
            f,
            Paragraph::new(lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(color))
                    .style(Style::default().bg(t.surface))
                    .padding(Padding::horizontal(1)),
            ),
            r,
        );
        y += h;
    }
    rects
}

/// The last defence against text that would move the cursor or run an escape sequence: ratatui
/// passes control characters on to the terminal.
fn replace_control_characters(buf: &mut Buffer) {
    for cell in &mut buf.content {
        if cell.symbol().chars().any(char::is_control) {
            let replacement = if cell.symbol() == "\t" { " " } else { "�" };
            cell.set_symbol(replacement);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::types::{Cost, PlanEntry};
    use crate::test_support::{screen, test_app};

    #[test]
    fn control_characters_never_reach_the_terminal() {
        let evil = "a\x1b[2Jb\x07c\td\re\u{9b}2Jf\x1b]0;pwn\x07g";
        let mut app = test_app();
        app.session_title = Some(evil.into());
        app.composer.set_text(evil);
        app.queued.push_back(evil.into());
        app.info(evil);
        app.error(evil);
        app.toast(evil, true);
        for row in screen(&mut app, 140, 40) {
            assert!(!row.chars().any(char::is_control), "{row:?}");
        }
    }

    #[test]
    fn queue_counts_hidden_messages_and_says_what_it_waits_for() {
        let mut app = test_app();
        app.queued
            .extend((0..5).map(|i| format!("queued-{i}").into()));
        app.busy = true;
        let text = screen(&mut app, 140, 30).join("\n");
        assert!(text.contains("queued-2") && !text.contains("queued-3"));
        assert!(text.contains("+2 more"));
        assert!(text.contains("5 queued, sent after this turn"));

        app.busy = false;
        app.status = ConnectionStatus::Disconnected;
        let text = screen(&mut app, 140, 30).join("\n");
        assert!(text.contains("5 queued, sent after reconnecting"));
    }

    #[test]
    fn activity_line_tells_how_the_last_turn_ended() {
        let mut app = test_app();
        app.status = ConnectionStatus::Connected;
        app.last_turn_duration = Some(Duration::from_millis(320));
        assert!(
            screen(&mut app, 100, 20)
                .join("\n")
                .contains("✓ Done in 320ms")
        );
        app.last_turn_cancelled = true;
        let text = screen(&mut app, 100, 20).join("\n");
        assert!(text.contains("⊘ Interrupted after 320ms") && !text.contains("Done"));
    }

    #[test]
    fn cost_shows_its_currency_everywhere() {
        let mut app = test_app();
        app.usage.cost = Some(Cost {
            amount: 1.5,
            currency: "EUR".into(),
        });
        let text = screen(&mut app, 120, 30).join("\n");
        assert_eq!(text.matches("1.50 EUR").count(), 2);
        assert!(!text.contains('$'));
    }

    #[test]
    fn the_input_is_visible_on_short_terminals() {
        let mut app = test_app();
        app.composer.set_text("hello");
        for height in 6..12 {
            let shown = screen(&mut app, 80, height).join("\n");
            assert!(shown.contains("› hello"), "at height {height}:\n{shown}");
        }
    }

    #[test]
    fn dialogs_do_not_cover_toasts() {
        let mut app = test_app();
        app.handle_key(crate::test_support::ctrl('p'));
        app.toast("\"Age\" must be a whole number", true);
        let shown = screen(&mut app, 80, 24).join("\n");
        assert!(shown.contains("must be a whole number"), "{shown}");
    }

    #[test]
    fn hints_lose_whole_parts_on_narrow_terminals() {
        let mut app = test_app();
        // The border below the input is the last but one row.
        let hint = |app: &mut App, width| screen(app, width, 20)[18].clone();
        assert!(hint(&mut app, 60).contains(" enter send · shift+enter newline "));
        assert!(hint(&mut app, 32).contains("─ shift+enter newline ╯"));
        assert!(!hint(&mut app, 16).contains("newline"));
    }

    #[test]
    fn toasts_wrap_instead_of_hiding_the_cause() {
        let mut app = test_app();
        let error = format!("Export failed: {} permission denied", "/some/dir".repeat(9));
        app.toast(error, true);
        app.toast("second", false);
        let rows = screen(&mut app, 120, 30);
        assert!(rows.iter().any(|r| r.contains("permission denied")));
        let [first, second] = app.timeline_hit.toast_rects[..] else {
            panic!("both toasts are visible");
        };
        assert_eq!(first.y + first.height, second.y);
        assert!(second.height > 3);
    }

    #[test]
    fn long_plan_leaves_room_for_other_sections_and_paths_keep_the_file_name() {
        let mut app = test_app();
        app.plan = (0..30)
            .map(|i| PlanEntry {
                content: format!("todo-{i}."),
                status: match i {
                    0..12 => "completed",
                    12 => "in_progress",
                    _ => "pending",
                }
                .into(),
            })
            .collect();
        let path = "src/some/very/long/directory/name/of/things/file.rs";
        app.session_id = Some("s".into());
        app.replaying = true;
        app.apply_session_update(
            serde_json::from_value(serde_json::json!({
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "tool_call", "toolCallId": "t", "title": "Edit", "status": "completed",
                    "content": [{ "type": "diff", "path": path, "oldText": "a\n", "newText": "b\nc\nd\n" }],
                },
            }))
            .unwrap(),
        );
        let text = screen(&mut app, 120, 30).join("\n");
        assert!(text.contains("todo-12.") && text.contains("todo-13."));
        assert!(text.contains(" more"), "{text}");
        assert!(text.contains("MODIFIED FILES"));
        assert!(text.contains("things/file.rs +3 -1"), "{text}");

        let all = screen(&mut app, 120, 60).join("\n");
        assert!(all.contains("todo-0.") && all.contains("todo-29."));
    }
}
