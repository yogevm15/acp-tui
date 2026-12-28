//! Modal dialogs.

use super::*;

// ============================================================================
// Modals
// ============================================================================

pub(super) fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 3,
        width: w,
        height: h,
    }
}

pub(super) fn modal_block(title: &str, hint: &str, t: &Theme) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.border_focused))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(t.primary).add_modifier(Modifier::BOLD),
        ))
        .title_bottom(
            Line::from(Span::styled(
                format!(" {hint} "),
                Style::default().fg(t.text_dim),
            ))
            .right_aligned(),
        )
        .style(Style::default().bg(t.surface))
}

pub(super) fn query_line(query: &str, placeholder: &str, t: &Theme) -> Line<'static> {
    if query.is_empty() {
        Line::from(vec![
            Span::styled("› ", Style::default().fg(t.primary)),
            Span::styled(placeholder.to_string(), Style::default().fg(t.text_dim)),
        ])
    } else {
        Line::from(vec![
            Span::styled("› ", Style::default().fg(t.primary)),
            Span::styled(query.to_string(), Style::default().fg(t.text)),
            Span::styled("▏", Style::default().fg(t.primary)),
        ])
    }
}

pub(super) fn list_window(selected: usize, total: usize, height: usize) -> usize {
    if total <= height {
        0
    } else {
        selected.saturating_sub(height / 2).min(total - height)
    }
}

pub(super) fn draw_modal(f: &mut Frame, app: &mut App, area: Rect) {
    let t = app.theme.clone();
    match app.modal.as_ref() {
        Some(ActiveModal::CommandPalette {
            query,
            items,
            selected,
        }) => {
            let r = centered(area, 80, 22);
            render(f, Clear, r);
            let block = modal_block("Commands", "↑↓ select · enter run · esc close", &t);
            let inner = block.inner(r);
            render(f, block, r);
            let filtered = App::filtered_palette(query, items);
            let mut lines = vec![query_line(query, "Search commands…", &t), Line::raw("")];
            let h = inner.height.saturating_sub(2) as usize;
            let start = list_window(*selected, filtered.len(), h);
            let iw = inner.width as usize;
            for (pos, &idx) in filtered.iter().enumerate().skip(start).take(h) {
                let it = &items[idx];
                let sel = pos == *selected;
                let bg = if sel { t.selection_bg } else { t.surface };
                let right = it.shortcut.clone().unwrap_or_else(|| it.category.clone());
                let left_w = iw.saturating_sub(right.width() + 2);
                let left_text = truncate_w(&format!(" {}  {}", it.title, it.subtitle), left_w);
                let title_len = it.title.width() + 1;
                let (title_part, sub_part) = if left_text.width() > title_len {
                    let split = left_text
                        .char_indices()
                        .nth(it.title.chars().count() + 1)
                        .map(|(i, _)| i)
                        .unwrap_or(left_text.len());
                    (
                        left_text[..split].to_string(),
                        left_text[split..].to_string(),
                    )
                } else {
                    (left_text.clone(), String::new())
                };
                let used = title_part.width() + sub_part.width();
                let line = Line::from(vec![
                    Span::styled(
                        title_part,
                        Style::default()
                            .fg(if sel { t.primary } else { t.text })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(sub_part, Style::default().fg(t.text_muted)),
                    Span::raw(" ".repeat(iw.saturating_sub(used + right.width() + 1))),
                    Span::styled(right, Style::default().fg(t.text_dim)),
                ]);
                lines.push(pad_bg(line, iw, bg));
            }
            render(f, Paragraph::new(lines), inner);
        }
        Some(ActiveModal::Picker(p)) => {
            let r = centered(area, 76, (p.items.len().min(24) as u16 + 6).clamp(8, 24));
            render(f, Clear, r);
            let block = modal_block(&p.title, "type to filter · enter select · esc close", &t);
            let inner = block.inner(r);
            render(f, block, r);
            let filtered = p.filtered_indices();
            let mut lines = vec![query_line(&p.query, "Filter…", &t), Line::raw("")];
            let h = inner.height.saturating_sub(2) as usize;
            let start = list_window(p.selected, filtered.len(), h);
            let iw = inner.width as usize;
            for (pos, &idx) in filtered.iter().enumerate().skip(start).take(h) {
                let it = &p.items[idx];
                let sel = pos == p.selected;
                let bg = if sel { t.selection_bg } else { t.surface };
                let marker = if it.current { "● " } else { "  " };
                let badge = it
                    .badge
                    .clone()
                    .map(|b| format!(" [{b}]"))
                    .unwrap_or_default();
                let label_w = if it.description.is_empty() {
                    iw.saturating_sub(4 + badge.width())
                } else {
                    iw / 2
                };
                let label = truncate_w(&it.label, label_w);
                let desc = truncate_w(
                    &it.description,
                    iw.saturating_sub(label.width() + badge.width() + 6),
                );
                let badge_color = if badge.contains("not found") {
                    t.error
                } else {
                    t.accent
                };
                let line = Line::from(vec![
                    Span::styled(format!(" {marker}"), Style::default().fg(t.success)),
                    Span::styled(
                        label,
                        Style::default()
                            .fg(if sel { t.primary } else { t.text })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(badge, Style::default().fg(badge_color)),
                    Span::styled(format!("  {desc}"), Style::default().fg(t.text_dim)),
                ]);
                lines.push(pad_bg(line, iw, bg));
            }
            if filtered.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No matches",
                    Style::default().fg(t.text_dim),
                )));
            }
            render(f, Paragraph::new(lines), inner);
        }
        Some(ActiveModal::Sessions(s)) => {
            let r = centered(area, 96, 26);
            render(f, Clear, r);
            let block = modal_block("Sessions", "enter open · ctrl+d delete · esc close", &t);
            let inner = block.inner(r);
            render(f, block, r);
            let filtered = s.filtered_indices();
            let mut lines = vec![query_line(&s.query, "Search sessions…", &t), Line::raw("")];
            let iw = inner.width as usize;
            if s.loading {
                lines.push(Line::from(Span::styled(
                    format!("  {} Loading sessions…", app.spinner()),
                    Style::default().fg(t.text_muted),
                )));
            } else if filtered.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No sessions found",
                    Style::default().fg(t.text_dim),
                )));
            }
            let h = (inner.height.saturating_sub(2) / 2) as usize;
            let start = list_window(s.selected, filtered.len(), h);
            for (pos, &idx) in filtered.iter().enumerate().skip(start).take(h) {
                let info = &s.sessions[idx];
                let sel = pos == s.selected;
                let bg = if sel { t.selection_bg } else { t.surface };
                let current = app.session_id.as_deref() == Some(info.session_id.as_str());
                let title = info
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| "Untitled session".to_string());
                let when = info
                    .updated_at
                    .as_deref()
                    .map(relative_time)
                    .unwrap_or_default();
                let l1 = Line::from(vec![
                    Span::styled(
                        if current { " ● " } else { "   " },
                        Style::default().fg(t.success),
                    ),
                    Span::styled(
                        truncate_w(
                            &title.replace('\n', " "),
                            iw.saturating_sub(when.width() + 6),
                        ),
                        Style::default()
                            .fg(if sel { t.primary } else { t.text })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("  {when}"), Style::default().fg(t.text_dim)),
                ]);
                let l2 = Line::from(Span::styled(
                    truncate_w(
                        &format!(
                            "   {} · {}",
                            short_id(&info.session_id),
                            shorten_home(&info.cwd)
                        ),
                        iw,
                    ),
                    Style::default().fg(t.text_dim),
                ));
                lines.push(pad_bg(l1, iw, bg));
                lines.push(pad_bg(l2, iw, bg));
            }
            render(f, Paragraph::new(lines), inner);
        }
        Some(ActiveModal::Rewind(r_state)) => {
            let r = centered(area, 92, 24);
            render(f, Clear, r);
            let block = modal_block(
                "Rewind to message",
                "type to filter · ↑↓ select · enter rewind & edit · esc close",
                &t,
            );
            let inner = block.inner(r);
            render(f, block, r);
            let filtered = r_state.filtered_indices();
            let mut lines = vec![
                query_line(&r_state.query, "Filter messages…", &t),
                Line::raw(""),
            ];
            let iw = inner.width as usize;
            if filtered.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No matching messages",
                    Style::default().fg(t.text_dim),
                )));
            }
            let h = (inner.height.saturating_sub(2) / 2) as usize;
            let start = list_window(r_state.selected, filtered.len(), h);
            for (pos, &idx) in filtered.iter().enumerate().skip(start).take(h) {
                let entry = &r_state.entries[idx];
                let sel = pos == r_state.selected;
                let bg = if sel { t.selection_bg } else { t.surface };
                let when = entry.timestamp.format("%H:%M").to_string();
                let turn_word = if entry.turns_removed == 1 {
                    "turn"
                } else {
                    "turns"
                };
                let meta = if entry.files_affected > 0 {
                    let file_word = if entry.files_affected == 1 {
                        "file"
                    } else {
                        "files"
                    };
                    format!(
                        "   {} · reverts {} {} · {} {}",
                        when, entry.turns_removed, turn_word, entry.files_affected, file_word
                    )
                } else {
                    format!(
                        "   {} · reverts {} {}",
                        when, entry.turns_removed, turn_word
                    )
                };
                let preview = entry.text.replace('\n', " ⏎ ");
                let l1 = Line::from(vec![
                    Span::styled(
                        if sel { " ❯ " } else { "   " },
                        Style::default().fg(t.primary),
                    ),
                    Span::styled(
                        truncate_w(&preview, iw.saturating_sub(4)),
                        Style::default()
                            .fg(if sel { t.primary } else { t.text })
                            .add_modifier(Modifier::BOLD),
                    ),
                ]);
                let l2 = Line::from(Span::styled(
                    truncate_w(&meta, iw),
                    Style::default().fg(t.text_dim),
                ));
                lines.push(pad_bg(l1, iw, bg));
                lines.push(pad_bg(l2, iw, bg));
            }
            render(f, Paragraph::new(lines), inner);
            app.timeline_hit.modal_rect = Some(inner.intersection(f.area()));
        }
        Some(ActiveModal::Config(c)) => {
            let n = app.config_options.len().min(26) as u16;
            let r = centered(area, 80, (n + 6).clamp(8, 26));
            render(f, Clear, r);
            let block = modal_block("Session config", "↑↓ select · enter change · esc close", &t);
            let inner = block.inner(r);
            render(f, block, r);
            let iw = inner.width as usize;
            let mut lines = Vec::new();
            for (i, opt) in app.config_options.iter().enumerate() {
                let sel = i == c.selected;
                let bg = if sel { t.selection_bg } else { t.surface };
                let value = opt.display_value();
                let name = truncate_w(&opt.name, iw.saturating_sub(value.width() + 4));
                let pad = iw.saturating_sub(name.width() + value.width() + 3);
                let line = Line::from(vec![
                    Span::styled(
                        format!(" {name}"),
                        Style::default()
                            .fg(if sel { t.primary } else { t.text })
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(value, Style::default().fg(t.accent)),
                ]);
                lines.push(pad_bg(line, iw, bg));
                if sel && let Some(d) = opt.description.as_ref().filter(|d| !d.is_empty()) {
                    lines.push(pad_bg(
                        Line::from(Span::styled(
                            format!("   {}", truncate_w(d, iw.saturating_sub(4))),
                            Style::default().fg(t.text_dim),
                        )),
                        iw,
                        bg,
                    ));
                }
            }
            render(f, Paragraph::new(lines), inner);
            app.timeline_hit.modal_rect = Some(inner.intersection(f.area()));
        }
        Some(ActiveModal::Permission(_)) => draw_permission(f, app, area),
        Some(ActiveModal::Elicitation(_)) => draw_elicitation(f, app, area),
        Some(ActiveModal::Logs(l)) => {
            let r = centered(
                area,
                area.width.saturating_sub(6),
                area.height.saturating_sub(4),
            );
            render(f, Clear, r);
            let block = modal_block(
                "ACP protocol log",
                "type to filter · ↑↓/pgup/pgdn scroll · esc close",
                &t,
            );
            let inner = block.inner(r);
            render(f, block, r);
            let iw = inner.width as usize;
            let filter = l.filter.to_lowercase();
            let entries: Vec<&crate::acp::client::RpcLogEntry> = app
                .rpc_logs
                .iter()
                .filter(|e| {
                    filter.is_empty()
                        || e.summary.to_lowercase().contains(&filter)
                        || e.payload.to_lowercase().contains(&filter)
                })
                .collect();
            let h = inner.height.saturating_sub(2) as usize;
            let total = entries.len();
            let end = total.saturating_sub(l.scroll.min(total.saturating_sub(h.min(total))));
            let start = end.saturating_sub(h);
            let mut lines = vec![
                query_line(
                    &l.filter,
                    &format!("Filter {} entries…", app.rpc_logs.len()),
                    &t,
                ),
                Line::raw(""),
            ];
            for e in &entries[start..end] {
                let (arrow, color) = match e.direction {
                    RpcDirection::Outgoing => ("→", t.primary),
                    RpcDirection::Incoming => ("←", t.success),
                    RpcDirection::Stderr => ("!", t.warning),
                };
                let head = format!("{} {arrow} {}  ", e.timestamp, e.summary);
                let payload = truncate_w(
                    &e.payload.replace('\n', " "),
                    iw.saturating_sub(head.width()),
                );
                lines.push(Line::from(vec![
                    Span::styled(format!("{} ", e.timestamp), Style::default().fg(t.text_dim)),
                    Span::styled(
                        format!("{arrow} "),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{}  ", e.summary), Style::default().fg(t.text)),
                    Span::styled(payload, Style::default().fg(t.text_dim)),
                ]));
            }
            render(f, Paragraph::new(lines), inner);
            app.timeline_hit.modal_rect = Some(inner.intersection(f.area()));
        }
        Some(ActiveModal::Help(_)) => draw_help(f, app, area),
        None => {}
    }
}

pub(super) const HELP_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "Composer",
        &[
            (
                "enter",
                "Send the message (steer or queue while the agent works)",
            ),
            (
                "shift+enter · alt+enter · ctrl+j",
                "New line (or end the line with \\)",
            ),
            ("↑ / ↓", "Prompt history · edit the last queued message"),
            ("ctrl+a / ctrl+e", "Start / end of the line"),
            ("ctrl+← / ctrl+→ · alt+b / alt+f", "Previous / next word"),
            (
                "ctrl+w · alt+d · ctrl+u · ctrl+k",
                "Delete word back · word forward · to line start · to line end",
            ),
            ("ctrl+z", "Undo"),
            ("ctrl+r", "Search prompt history"),
            (
                "/",
                "Slash commands (agent + TUI); /model, /mode, /thinking, /agent, /theme complete values",
            ),
            ("@path", "Attach a file (@file:10-20 for a line range)"),
        ],
    ),
    (
        "Agent",
        &[
            (
                "esc",
                "Interrupt the running turn (esc esc clears the input)",
            ),
            ("shift+tab", "Cycle the session mode"),
            ("ctrl+l", "Select the model"),
            ("ctrl+g", "Switch the ACP agent"),
            ("ctrl+n", "New session"),
            ("ctrl+s", "Browse and resume sessions"),
            (
                "/undo · /rewind",
                "Undo last turn or rewind to an earlier message to edit it",
            ),
        ],
    ),
    (
        "View",
        &[
            ("ctrl+p", "Command palette"),
            ("click step", "Expand / collapse a tool or thinking step"),
            ("ctrl+o", "Expand / collapse all tool outputs"),
            ("ctrl+t", "Expand / collapse all thinking"),
            ("ctrl+b", "Toggle the sidebar"),
            ("pgup / pgdn · shift+↑↓ · wheel", "Scroll the conversation"),
            ("ctrl+home / ctrl+end", "Jump to the top / bottom"),
            ("F12", "ACP protocol log"),
        ],
    ),
    (
        "Permissions",
        &[
            ("1-9 · enter", "Pick an option"),
            ("y · a · n", "Allow once · always allow · reject"),
            ("esc", "Reject once"),
            ("/yolo", "Toggle auto-approve"),
        ],
    ),
    (
        "App",
        &[
            ("ctrl+c", "Clear input · interrupt · press twice to quit"),
            ("ctrl+d", "Quit (empty input)"),
        ],
    ),
];

pub(super) fn help_key_col() -> usize {
    HELP_GROUPS
        .iter()
        .flat_map(|(_, items)| items.iter().map(|(k, _)| k.width()))
        .max()
        .unwrap_or(0)
        + 2
}

pub(super) fn help_ideal_width(key_col: usize) -> u16 {
    let max_line_w = HELP_GROUPS
        .iter()
        .flat_map(|(_, items)| items.iter().map(|(_, v)| 3 + key_col + v.width()))
        .max()
        .unwrap_or(0);
    // Reserve space for borders, right breathing room, and an optional scrollbar.
    (max_line_w + 4).min(u16::MAX as usize) as u16
}

pub(super) fn help_lines(content_w: usize, key_col: usize, t: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let key_style = Style::default().fg(t.accent);
    let desc_style = Style::default().fg(t.text_muted);
    let two_col = content_w >= 3 + key_col + 16;

    for (g, items) in HELP_GROUPS {
        lines.push(Line::from(Span::styled(
            format!(" {g}"),
            Style::default().fg(t.primary).add_modifier(Modifier::BOLD),
        )));
        for (k, v) in *items {
            if two_col {
                let pad = key_col.saturating_sub(k.width());
                let first = vec![Span::styled(
                    format!("   {k}{}", " ".repeat(pad)),
                    key_style,
                )];
                let cont = vec![Span::raw(" ".repeat(3 + key_col))];
                lines.extend(wrap_styled_spans(
                    vec![Span::styled((*v).to_string(), desc_style)],
                    content_w,
                    first,
                    cont,
                ));
            } else {
                lines.extend(wrap_styled_spans(
                    vec![Span::styled((*k).to_string(), key_style)],
                    content_w,
                    vec![Span::raw("   ")],
                    vec![Span::raw("   ")],
                ));
                lines.extend(wrap_styled_spans(
                    vec![Span::styled((*v).to_string(), desc_style)],
                    content_w,
                    vec![Span::raw("     ")],
                    vec![Span::raw("     ")],
                ));
            }
        }
        lines.push(Line::raw(""));
    }
    if matches!(lines.last(), Some(l) if l.width() == 0) {
        lines.pop();
    }
    lines
}

pub(super) fn draw_help(f: &mut Frame, app: &mut App, area: Rect) {
    let t = app.theme.clone();
    let Some(ActiveModal::Help(h)) = app.modal.as_mut() else {
        return;
    };

    let key_col = help_key_col();
    let ideal_w = help_ideal_width(key_col);
    let max_h = if area.height > 6 {
        area.height - 4
    } else {
        area.height
    };

    let probe = centered(area, ideal_w, max_h);
    let inner_w = probe.width.saturating_sub(2) as usize;
    let max_inner_h = probe.height.saturating_sub(2) as usize;

    let mut lines = help_lines(inner_w.saturating_sub(1), key_col, &t);
    if lines.len() > max_inner_h && inner_w > 1 {
        lines = help_lines(inner_w.saturating_sub(2), key_col, &t);
    }

    let content_h = (lines.len().min(u16::MAX as usize - 2) as u16).saturating_add(2);
    let r = centered(area, ideal_w, content_h.min(max_h));
    let total = lines.len();
    let ih = r.height.saturating_sub(2) as usize;
    let hint = if total > ih {
        "↑↓ scroll · esc close"
    } else {
        "esc close"
    };
    let block = modal_block("Keyboard shortcuts", hint, &t);
    let inner = block.inner(r);
    render(f, Clear, r);
    render(f, block, r);

    let max_scroll = total.saturating_sub(ih);
    h.scroll = h.scroll.min(max_scroll);

    let visible: Vec<Line<'static>> = lines.into_iter().skip(h.scroll).take(ih).collect();
    let text_area = if total > ih && inner.width > 1 {
        Rect {
            width: inner.width - 1,
            ..inner
        }
    } else {
        inner
    };
    render(f, Paragraph::new(visible), text_area);
    app.timeline_hit.modal_rect = Some(text_area.intersection(f.area()));

    if total > ih && inner.width > 0 && inner.height > 0 {
        let mut state = ScrollbarState::new(max_scroll).position(h.scroll);
        render_stateful(
            f,
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some(" "))
                .thumb_style(Style::default().fg(t.border)),
            inner,
            &mut state,
        );
    }
}

pub(super) fn draw_permission(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(ActiveModal::Permission(p)) = app.modal.as_ref() else {
        return;
    };
    let t = &app.theme;
    let req = &p.pending.request;
    let tc = &req.tool_call;
    let card = app
        .tool_index
        .get(&tc.tool_call_id)
        .and_then(|&i| app.timeline.get(i))
        .and_then(|item| match item {
            TimelineItem::ToolCall(c) => Some(c),
            _ => None,
        });
    let w = area.width.saturating_sub(8).min(110);
    let iw = w.saturating_sub(4) as usize;

    let mut body: Vec<Line<'static>> = Vec::new();
    let kind = tc
        .kind
        .clone()
        .or_else(|| card.map(|c| c.kind.clone()))
        .unwrap_or_else(|| "other".to_string());
    let title = tc
        .title
        .clone()
        .or_else(|| card.map(|c| c.title.clone()))
        .unwrap_or_else(|| "Tool call".to_string());
    body.push(Line::from(vec![
        Span::styled(
            format!("{} ", kind.to_uppercase()),
            Style::default()
                .fg(kind_color(&kind, t))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            truncate_w(&title.replace('\n', " "), iw.saturating_sub(10)),
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
    ]));
    body.push(Line::raw(""));

    let raw_input = tc
        .raw_input
        .as_ref()
        .or_else(|| card.and_then(|c| c.raw_input.as_ref()));
    let mut detail: Vec<Line<'static>> = Vec::new();
    if let Some(cmd) = raw_input
        .and_then(|r| r.get("command"))
        .and_then(|c| c.as_str())
    {
        detail.extend(plain_wrap(
            cmd,
            iw,
            Style::default().fg(t.text).bg(t.code_bg),
            vec![Span::styled("$ ", Style::default().fg(t.secondary))],
            vec![Span::raw("  ")],
        ));
    }
    if let Some(c) = card {
        for d in &c.diffs {
            let s = render_unified_diff(d.old_text.as_deref(), &d.new_text, iw, None, t);
            detail.push(Line::from(vec![
                Span::styled(
                    app.rel_path(&d.path),
                    Style::default().fg(t.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  +{}", s.added),
                    Style::default().fg(t.diff_add_fg),
                ),
                Span::styled(
                    format!(" -{}", s.removed),
                    Style::default().fg(t.diff_del_fg),
                ),
            ]));
            detail.extend(s.lines);
        }
        if detail.is_empty() {
            for text in &c.text_outputs {
                detail.extend(render_markdown(text, iw, t));
            }
        }
    }
    if detail.is_empty()
        && let Some(raw) = raw_input
    {
        let s = serde_json::to_string_pretty(raw).unwrap_or_default();
        detail.extend(plain_wrap(
            &s,
            iw,
            Style::default().fg(t.text_muted),
            vec![],
            vec![],
        ));
    }

    let max_detail = (area.height as usize)
        .saturating_sub(req.options.len() + 12)
        .max(4);
    let scroll = p.diff_scroll.min(detail.len().saturating_sub(max_detail));
    let more = detail.len().saturating_sub(scroll + max_detail);
    body.extend(detail.into_iter().skip(scroll).take(max_detail));
    if more > 0 {
        body.push(Line::from(Span::styled(
            format!("… +{more} lines (pgdn to scroll)"),
            Style::default()
                .fg(t.text_dim)
                .add_modifier(Modifier::ITALIC),
        )));
    }
    body.push(Line::raw(""));
    body.push(Line::from(Span::styled(
        "Allow this action?",
        Style::default().fg(t.text).add_modifier(Modifier::BOLD),
    )));
    for (i, o) in req.options.iter().enumerate() {
        let sel = i == p.selected;
        let (icon, color) = if o.kind.starts_with("allow") {
            ("✓", t.success)
        } else {
            ("✗", t.error)
        };
        let suffix = match o.kind.as_str() {
            "allow_always" | "reject_always" => " (always)",
            _ => "",
        };
        let line = Line::from(vec![
            Span::styled(
                if sel { " ❯ " } else { "   " },
                Style::default().fg(t.primary),
            ),
            Span::styled(format!("{}. ", i + 1), Style::default().fg(t.text_dim)),
            Span::styled(format!("{icon} "), Style::default().fg(color)),
            Span::styled(
                o.name.clone(),
                Style::default()
                    .fg(if sel { t.primary } else { t.text })
                    .add_modifier(if sel {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
            Span::styled(suffix, Style::default().fg(t.text_dim)),
        ]);
        body.push(if sel {
            pad_bg(line, iw, t.selection_bg)
        } else {
            line
        });
    }

    let h = (body.len().min(u16::MAX as usize - 2) as u16 + 2).min(area.height.saturating_sub(2));
    let r = centered(area, w, h);
    render(f, Clear, r);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.warning))
        .title(Span::styled(
            " ⚠ Permission required ",
            Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
        ))
        .title_bottom(
            Line::from(Span::styled(
                " ↑↓ select · enter confirm · 1-9 pick · esc reject ",
                Style::default().fg(t.text_dim),
            ))
            .right_aligned(),
        )
        .style(Style::default().bg(t.surface));
    let inner = block.inner(r).inner(Margin {
        horizontal: 1,
        vertical: 0,
    });
    render(f, block, r);
    render(f, Paragraph::new(body), inner);
    app.timeline_hit.modal_rect = Some(inner.intersection(f.area()));
}

pub(super) fn draw_elicitation(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(ActiveModal::Elicitation(e)) = app.modal.as_ref() else {
        return;
    };
    let t = &app.theme;
    let w = area.width.saturating_sub(8).min(90);
    let iw = w.saturating_sub(4) as usize;
    let mut body: Vec<Line<'static>> = plain_wrap(
        &e.pending.request.message,
        iw,
        Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        vec![],
        vec![],
    );
    body.push(Line::raw(""));
    let mut cursor: Option<(u16, u16)> = None;
    if e.is_url_mode {
        let url = e.pending.request.url.clone().unwrap_or_default();
        body.extend(plain_wrap(
            &url,
            iw,
            Style::default()
                .fg(t.accent)
                .add_modifier(Modifier::UNDERLINED),
            vec![],
            vec![],
        ));
        body.push(Line::raw(""));
        body.push(Line::from(Span::styled(
            "Enter opens the link in your browser · Esc declines",
            Style::default().fg(t.text_muted),
        )));
    } else {
        for (i, field) in e.fields.iter().enumerate() {
            let focused = i == e.focused_field;
            let label_style = Style::default()
                .fg(if focused { t.primary } else { t.text })
                .add_modifier(Modifier::BOLD);
            body.push(Line::from(vec![
                Span::styled(
                    if focused { "❯ " } else { "  " },
                    Style::default().fg(t.primary),
                ),
                Span::styled(field.label.clone(), label_style),
                Span::styled(
                    if field.required { " *" } else { "" },
                    Style::default().fg(t.error),
                ),
            ]));
            if let Some(d) = &field.description {
                body.extend(plain_wrap(
                    d,
                    iw,
                    Style::default().fg(t.text_dim),
                    vec![Span::raw("  ")],
                    vec![Span::raw("  ")],
                ));
            }
            match &field.kind {
                ElicitationFieldKind::Text | ElicitationFieldKind::Number { .. } => {
                    let val = truncate_w(&field.text_val, iw.saturating_sub(6));
                    if focused {
                        cursor = Some((body.len() as u16, 4 + val.width() as u16));
                    }
                    body.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(
                            format!(" {val:<width$}", width = iw.saturating_sub(4)),
                            Style::default().fg(t.text).bg(if focused {
                                t.selection_bg
                            } else {
                                t.code_bg
                            }),
                        ),
                    ]));
                }
                ElicitationFieldKind::Boolean => {
                    body.push(Line::from(Span::styled(
                        format!(
                            "  [{}] {}",
                            if field.bool_val { "x" } else { " " },
                            if field.bool_val { "yes" } else { "no" }
                        ),
                        Style::default().fg(t.text),
                    )));
                }
                ElicitationFieldKind::SingleSelect { options } => {
                    let label = options
                        .get(field.select_idx)
                        .map(|(_, l)| l.clone())
                        .unwrap_or_default();
                    body.push(Line::from(vec![
                        Span::styled("  ◀ ", Style::default().fg(t.text_dim)),
                        Span::styled(
                            label,
                            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" ▶  ({}/{})", field.select_idx + 1, options.len()),
                            Style::default().fg(t.text_dim),
                        ),
                    ]));
                }
                ElicitationFieldKind::MultiSelect {
                    options,
                    checked,
                    cursor: c,
                } => {
                    for (oi, ((_, label), on)) in options.iter().zip(checked).enumerate() {
                        let here = focused && oi == *c;
                        body.push(Line::from(Span::styled(
                            format!(
                                "  {}[{}] {label}",
                                if here { "›" } else { " " },
                                if *on { "x" } else { " " }
                            ),
                            Style::default().fg(if here { t.primary } else { t.text }),
                        )));
                    }
                }
            }
            body.push(Line::raw(""));
        }
    }
    let h = (body.len().min(u16::MAX as usize - 2) as u16 + 2).min(area.height.saturating_sub(2));
    let r = centered(area, w, h);
    render(f, Clear, r);
    let block = modal_block(
        "Agent needs input",
        if e.is_url_mode {
            "enter open · esc decline"
        } else {
            "tab/↑↓ field · ←→/space change · enter submit · esc decline"
        },
        t,
    );
    let inner = block.inner(r).inner(Margin {
        horizontal: 1,
        vertical: 0,
    });
    render(f, block, r);
    render(f, Paragraph::new(body), inner);
    app.timeline_hit.modal_rect = Some(inner.intersection(f.area()));
    if let Some((row, col)) = cursor
        && row < inner.height
    {
        f.set_cursor_position((
            inner.x + col.min(inner.width.saturating_sub(1)),
            inner.y + row,
        ));
    }
}
