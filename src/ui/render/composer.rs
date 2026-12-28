//! The prompt composer and its completion popup.

use super::*;

pub(super) fn draw_composer(f: &mut Frame, app: &mut App, area: Rect, input: &WrappedInput) {
    let t = &app.theme;
    let mode_id = app.current_mode_id().unwrap_or_default();
    let mode_color = t.mode_color(&mode_id);
    let border_color = if app.modal.is_some() {
        t.border
    } else {
        mode_color
    };
    let mut title = Vec::new();
    if let Some(m) = app.current_mode_label() {
        title.push(Span::styled(
            format!(" {m} "),
            Style::default().fg(mode_color).add_modifier(Modifier::BOLD),
        ));
    }
    if app.auto_approve {
        title.push(Span::styled(
            " ⚠ auto-approve ",
            Style::default().fg(t.warning),
        ));
    }
    let hint = if app.busy {
        "enter: steer/queue · esc: interrupt"
    } else {
        "enter send · shift+enter newline"
    };
    let hint = match fit_hints(hint, area.width.saturating_sub(4) as usize) {
        "" => String::new(),
        hint => format!(" {hint} "),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .title(Line::from(title))
        .title_bottom(
            Line::from(Span::styled(hint, Style::default().fg(t.text_dim))).right_aligned(),
        )
        .style(Style::default().bg(t.bg));
    let inner = block.inner(area);
    render(f, block, area);

    let height = inner.height as usize;
    let (cursor_row, cursor_col) = input.cursor;
    let scroll = cursor_row.saturating_sub(height.saturating_sub(1));
    let prompt_style = Style::default().fg(mode_color).add_modifier(Modifier::BOLD);
    let text_area = Rect {
        x: inner.x + 2,
        width: inner.width.saturating_sub(2),
        ..inner
    };
    app.timeline_hit.composer_rect = Some(text_area.intersection(f.area()));
    render(
        f,
        Paragraph::new(Span::styled("›", prompt_style)),
        Rect {
            width: 2,
            height: inner.height.min(1),
            ..inner
        },
    );

    if app.composer.is_empty() {
        let placeholder = match app.status {
            ConnectionStatus::Connected if !app.opening => {
                if app.busy {
                    "Type to steer or queue a message…"
                } else {
                    "Ask anything…  / for commands · @ to attach files"
                }
            }
            ConnectionStatus::AuthRequired => "Authentication required — type /login",
            ConnectionStatus::Disconnected => "Agent disconnected — ctrl+p → Reconnect",
            _ => "Connecting… you can already type",
        };
        render(
            f,
            Paragraph::new(Span::styled(placeholder, Style::default().fg(t.text_dim))),
            text_area,
        );
    } else {
        let is_single_slash = matches!(
            app.composer.lines.as_slice(),
            [line] if line.trim_start().starts_with('/')
        );
        let text_style = if is_single_slash {
            Style::default().fg(t.accent)
        } else {
            Style::default().fg(t.text)
        };
        let pill_style = Style::default()
            .fg(t.accent)
            .bg(t.selection_bg)
            .add_modifier(Modifier::BOLD);
        let visible: Vec<Line<'static>> = input
            .rows
            .iter()
            .skip(scroll)
            .take(height)
            .map(|row| {
                app.composer
                    .row_segments(row)
                    .into_iter()
                    .map(|seg| {
                        Span::styled(seg.text, if seg.is_pill { pill_style } else { text_style })
                    })
                    .collect()
            })
            .collect();
        render(f, Paragraph::new(visible), text_area);
    }
    if app.modal.is_none() {
        let cy = cursor_row.saturating_sub(scroll) as u16;
        f.set_cursor_position((
            text_area.x + (cursor_col as u16).min(text_area.width.saturating_sub(1)),
            text_area.y + cy.min(text_area.height.saturating_sub(1)),
        ));
    }
}

pub(super) fn draw_completion(f: &mut Frame, app: &App, composer_area: Rect) -> Option<Rect> {
    let popup = app.completion.as_ref()?;
    let t = &app.theme;
    let max_items = (composer_area.y as usize).saturating_sub(2).min(10);
    if max_items == 0 {
        return None;
    }
    let n = popup.candidates.len().min(max_items);
    let h = n as u16 + 2;
    let w = composer_area.width.saturating_sub(4).min(100);
    let area = Rect {
        x: composer_area.x + 2,
        y: composer_area.y - h,
        width: w,
        height: h,
    };
    let start = popup.selected.saturating_sub(max_items - 1);
    let title = match popup.kind {
        CompletionPopupKind::SlashCommand => "commands".to_string(),
        CompletionPopupKind::FileMention => "files".to_string(),
        CompletionPopupKind::CommandArg => app
            .composer
            .active_command_arg()
            .map(|(cmd, _)| format!("/{cmd}"))
            .unwrap_or_else(|| "values".to_string()),
    };
    let counter = format!(
        " {title} · {}/{} ",
        popup.selected + 1,
        popup.candidates.len()
    );
    let hint = match popup.kind {
        CompletionPopupKind::CommandArg => " ↑↓ choose · enter apply · tab complete · esc close ",
        CompletionPopupKind::FileMention => " ↑↓ choose · tab/enter attach · esc close ",
        CompletionPopupKind::SlashCommand => " ↑↓ choose · enter run · tab complete · esc close ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.border_focused))
        .title(Span::styled(counter, Style::default().fg(t.text_muted)))
        .title_bottom(
            Line::from(Span::styled(hint, Style::default().fg(t.text_dim))).right_aligned(),
        )
        .style(Style::default().bg(t.surface));
    let inner = block.inner(area);
    render(f, Clear, area);
    render(f, block, area);
    let iw = inner.width as usize;
    let label_col = popup
        .candidates
        .iter()
        .map(|c| c.label.width())
        .max()
        .unwrap_or(10)
        .clamp(10, (iw * 3 / 5).max(10));
    let lines: Vec<Line<'static>> = popup
        .candidates
        .iter()
        .enumerate()
        .skip(start)
        .take(max_items)
        .map(|(i, c)| {
            let selected = i == popup.selected;
            let bg = if selected { t.selection_bg } else { t.surface };
            let tag = c.tag.clone().unwrap_or_default();
            let tag_color = match tag.as_str() {
                "current" => t.success,
                "agent" => t.accent,
                "tui" => t.secondary,
                "not found" => t.error,
                _ => t.text_dim,
            };
            let label = truncate_w(&c.label, label_col);
            let pad = label_col.saturating_sub(label.width());
            let detail_w = iw.saturating_sub(label_col + tag.width() + 5);
            let detail = truncate_w(&c.detail, detail_w);
            let fill = detail_w.saturating_sub(detail.width());
            let line = Line::from(vec![
                Span::styled(
                    if selected { "›" } else { " " },
                    Style::default().fg(t.primary),
                ),
                Span::styled(
                    format!("{label}{}", " ".repeat(pad)),
                    Style::default()
                        .fg(if selected { t.primary } else { t.text })
                        .add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    format!("  {detail}{}", " ".repeat(fill)),
                    Style::default().fg(t.text_dim),
                ),
                Span::styled(format!(" {tag}"), Style::default().fg(tag_color)),
            ]);
            pad_bg(line, iw, bg)
        })
        .collect();
    render(f, Paragraph::new(lines), inner);
    Some(area.intersection(f.area()))
}
