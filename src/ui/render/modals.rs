//! Modal dialogs.
//!
//! Each `draw_*` function draws one dialog and returns the area of its content.

use super::*;
use crate::acp::client::RpcLogEntry;
use crate::acp::types::{PermissionOption, RequestPermissionRequest, ToolCallContent};
use crate::ui::cells;

pub(super) fn draw_modal(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(mut modal) = app.modal.take() else {
        return;
    };
    let content = match &mut modal {
        ActiveModal::CommandPalette(p) => draw_palette(f, app, p, area),
        ActiveModal::Picker(p) => draw_picker(f, app, p, area),
        ActiveModal::Sessions(s) => draw_sessions(f, app, s, area),
        ActiveModal::Rewind(r) => draw_rewind(f, app, r, area),
        ActiveModal::Config(c) => draw_config(f, app, c, area),
        ActiveModal::Permission(p) => draw_permission(f, app, p, area),
        ActiveModal::Elicitation(e) => draw_elicitation(f, app, e, area),
        ActiveModal::Logs(l) => draw_logs(f, app, l, area),
        ActiveModal::Help(h) => draw_help(f, app, h, area),
    };
    let is_request = matches!(
        modal,
        ActiveModal::Permission(_) | ActiveModal::Elicitation(_)
    );
    if app.interaction_is_waiting() && !is_request {
        draw_waiting_banner(f, app, area);
    }
    app.modal = Some(modal);
    app.timeline_hit.modal_rect = Some(content.intersection(f.area()));
}

/// Tells that a request of the agent is hidden behind another dialog. `centered` never covers the
/// last row.
fn draw_waiting_banner(f: &mut Frame, app: &App, area: Rect) {
    let t = &app.theme;
    let row = Rect {
        y: area.y + area.height.saturating_sub(1),
        height: 1,
        ..area
    };
    render(f, Clear, row);
    render(
        f,
        Paragraph::new(" ⚠ The agent waits for your answer · close this dialog to see its request")
            .style(Style::default().fg(t.bg).bg(t.warning)),
        row,
    );
}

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

/// Draws the frame of a dialog and returns the area inside it.
fn draw_modal_block(f: &mut Frame, title: &str, hint: &str, area: Rect, t: &Theme) -> Rect {
    let block = dialog_block(title, hint, area.width, t.border_focused, t.primary, t);
    draw_block(f, block, area)
}

fn dialog_block(
    title: &str,
    hint: &str,
    width: u16,
    border: Color,
    title_fg: Color,
    t: &Theme,
) -> Block<'static> {
    // The hint has a space on each side of it, between the corners.
    let hint = match fit_hints(hint, width.saturating_sub(4) as usize) {
        "" => String::new(),
        hint => format!(" {hint} "),
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border))
        .title(Span::styled(
            format!(" {title} "),
            Style::default().fg(title_fg).add_modifier(Modifier::BOLD),
        ))
        .title_bottom(
            Line::from(Span::styled(hint, Style::default().fg(t.text_dim))).right_aligned(),
        )
        .style(Style::default().bg(t.surface))
}

/// Draws the frame of a dialog over whatever is there and returns the area inside it.
fn draw_block(f: &mut Frame, block: Block, area: Rect) -> Rect {
    let inner = block.inner(area);
    render(f, Clear, area);
    render(f, block, area);
    inner
}

/// The end of `s` that fits into `max` cells, for inputs that have their cursor at the end.
fn tail_w(s: &str, max: usize) -> String {
    if cells::width(s) <= max {
        return s.to_string();
    }
    let mut room = max.saturating_sub(1);
    let mut start = s.len();
    for (i, _, w) in cells::graphemes(s).rev() {
        if w > room {
            break;
        }
        room -= w;
        start = i;
    }
    format!("…{}", &s[start..])
}

fn query_line(query: &str, placeholder: &str, width: usize, t: &Theme) -> Line<'static> {
    let prompt = Span::styled("› ", Style::default().fg(t.primary));
    if query.is_empty() {
        let placeholder = Span::styled(placeholder.to_string(), Style::default().fg(t.text_dim));
        return Line::from(vec![prompt, placeholder]);
    }
    Line::from(vec![
        prompt,
        Span::styled(
            tail_w(query, width.saturating_sub(3)),
            Style::default().fg(t.text),
        ),
        Span::styled("▏", Style::default().fg(t.primary)),
    ])
}

/// First row to show so that `selected` is visible.
pub(super) fn list_window(selected: usize, total: usize, height: usize) -> usize {
    if total <= height {
        0
    } else {
        selected.saturating_sub(height / 2).min(total - height)
    }
}

fn row_bg(selected: bool, t: &Theme) -> Color {
    if selected { t.selection_bg } else { t.surface }
}

fn name_style(selected: bool, t: &Theme) -> Style {
    Style::default()
        .fg(if selected { t.primary } else { t.text })
        .add_modifier(Modifier::BOLD)
}

fn dim_line(text: impl Into<String>, t: &Theme) -> Line<'static> {
    Line::from(Span::styled(text.into(), Style::default().fg(t.text_dim)))
}

/// A filterable list below its query.
struct FilterList<'a> {
    query: &'a str,
    placeholder: &'a str,
    empty: &'a str,
    len: usize,
    selected: usize,
    row_height: usize,
}

/// `row` renders the entry at a position; its second argument tells whether it is selected.
fn draw_filter_list(
    f: &mut Frame,
    inner: Rect,
    t: &Theme,
    list: FilterList,
    row: impl Fn(usize, bool) -> Vec<Line<'static>>,
) {
    let width = inner.width as usize;
    let mut lines = vec![
        query_line(list.query, list.placeholder, width, t),
        Line::raw(""),
    ];
    if list.len == 0 {
        lines.push(dim_line(format!("  {}", list.empty), t));
    }
    let shown = inner.height.saturating_sub(2) as usize / list.row_height;
    let start = list_window(list.selected, list.len, shown);
    for pos in start..list.len.min(start + shown) {
        let selected = pos == list.selected;
        let row = row(pos, selected).into_iter();
        lines.extend(row.map(|l| pad_bg(l, width, row_bg(selected, t))));
    }
    render(f, Paragraph::new(lines), inner);
}

fn draw_palette(f: &mut Frame, app: &App, p: &PaletteModalState, area: Rect) -> Rect {
    let t = &app.theme;
    let inner = draw_modal_block(
        f,
        "Commands",
        "↑↓ select · enter run · esc close",
        centered(area, 80, 22),
        t,
    );
    let width = inner.width as usize;
    let filtered = p.filtered_indices();
    let list = FilterList {
        query: &p.query,
        placeholder: "Search commands…",
        empty: "No matches",
        len: filtered.len(),
        selected: p.selected,
        row_height: 1,
    };
    draw_filter_list(f, inner, t, list, |pos, selected| {
        let it = &p.items[filtered[pos]];
        let right = it.shortcut.as_ref().unwrap_or(&it.category).clone();
        let left_w = width.saturating_sub(cells::width(&right) + 2);
        let title = truncate_w(&format!(" {}", it.title), left_w);
        let subtitle = truncate_w(
            &format!("  {}", it.subtitle),
            left_w.saturating_sub(cells::width(&title)),
        );
        let used = cells::width(&title) + cells::width(&subtitle) + cells::width(&right) + 1;
        vec![Line::from(vec![
            Span::styled(title, name_style(selected, t)),
            Span::styled(subtitle, Style::default().fg(t.text_muted)),
            Span::raw(" ".repeat(width.saturating_sub(used))),
            Span::styled(right, Style::default().fg(t.text_dim)),
        ])]
    });
    inner
}

fn draw_picker(f: &mut Frame, app: &App, p: &PickerModalState, area: Rect) -> Rect {
    let t = &app.theme;
    let height = (p.items.len().min(24) as u16 + 6).clamp(8, 24);
    let inner = draw_modal_block(
        f,
        &p.title,
        "type to filter · enter select · esc close",
        centered(area, 76, height),
        t,
    );
    let width = inner.width as usize;
    let filtered = p.filtered_indices();
    let list = FilterList {
        query: &p.query,
        placeholder: "Filter…",
        empty: "No matches",
        len: filtered.len(),
        selected: p.selected,
        row_height: 1,
    };
    draw_filter_list(f, inner, t, list, |pos, selected| {
        let it = &p.items[filtered[pos]];
        let badge = it
            .badge
            .as_ref()
            .map(|b| format!(" [{b}]"))
            .unwrap_or_default();
        let badge_w = cells::width(&badge);
        let badge_color = if badge.contains("not found") {
            t.error
        } else {
            t.accent
        };
        let label_w = if it.description.is_empty() {
            width.saturating_sub(4 + badge_w)
        } else {
            width / 2
        };
        let label = truncate_w(&it.label, label_w);
        let desc = truncate_w(
            &it.description,
            width.saturating_sub(cells::width(&label) + badge_w + 6),
        );
        vec![Line::from(vec![
            Span::styled(
                if it.current { " ● " } else { "   " },
                Style::default().fg(t.success),
            ),
            Span::styled(label, name_style(selected, t)),
            Span::styled(badge, Style::default().fg(badge_color)),
            Span::styled(format!("  {desc}"), Style::default().fg(t.text_dim)),
        ])]
    });
    inner
}

fn draw_sessions(f: &mut Frame, app: &App, s: &SessionPickerState, area: Rect) -> Rect {
    let t = &app.theme;
    let inner = draw_modal_block(
        f,
        "Sessions",
        "enter open · ctrl+d delete · esc close",
        centered(area, 96, 26),
        t,
    );
    let width = inner.width as usize;
    let filtered = s.filtered_indices();
    let loading = format!("{} Loading sessions…", app.spinner());
    let list = FilterList {
        query: &s.query,
        placeholder: "Search sessions…",
        empty: if s.loading {
            &loading
        } else {
            "No sessions found"
        },
        len: filtered.len(),
        selected: s.selected,
        row_height: 2,
    };
    draw_filter_list(f, inner, t, list, |pos, selected| {
        let info = &s.sessions[filtered[pos]];
        let current = app.session_id.as_ref() == Some(&info.session_id);
        let title = info
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("Untitled session");
        let when = info
            .updated_at
            .as_deref()
            .map(relative_time)
            .unwrap_or_default();
        let name = Line::from(vec![
            Span::styled(
                if current { " ● " } else { "   " },
                Style::default().fg(t.success),
            ),
            Span::styled(
                truncate_w(
                    &title.replace('\n', " "),
                    width.saturating_sub(cells::width(&when) + 6),
                ),
                name_style(selected, t),
            ),
            Span::styled(format!("  {when}"), Style::default().fg(t.text_dim)),
        ]);
        let detail = if s.confirm_delete.as_ref() == Some(&info.session_id) {
            Line::from(Span::styled(
                "   Delete this session?  y delete · any other key keeps it",
                Style::default().fg(t.warning).add_modifier(Modifier::BOLD),
            ))
        } else {
            let place = format!(
                "   {} · {}",
                short_id(&info.session_id),
                shorten_home(&info.cwd)
            );
            dim_line(truncate_w(&place, width), t)
        };
        vec![name, detail]
    });
    inner
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn draw_rewind(f: &mut Frame, app: &App, r: &RewindModalState, area: Rect) -> Rect {
    let t = &app.theme;
    let inner = draw_modal_block(
        f,
        "Rewind to message",
        "type to filter · ↑↓ select · enter rewind & edit · esc close",
        centered(area, 92, 24),
        t,
    );
    let width = inner.width as usize;
    let filtered = r.filtered_indices();
    let list = FilterList {
        query: &r.query,
        placeholder: "Filter messages…",
        empty: "No matching messages",
        len: filtered.len(),
        selected: r.selected,
        row_height: 2,
    };
    draw_filter_list(f, inner, t, list, |pos, selected| {
        let entry = &r.entries[filtered[pos]];
        let mut meta = format!(
            "   {} · reverts {}",
            entry.timestamp.format("%H:%M"),
            count(entry.turns_removed, "turn")
        );
        if entry.files_affected > 0 {
            meta.push_str(&format!(" · {}", count(entry.files_affected, "file")));
        }
        let preview = entry.text.replace('\n', " ⏎ ");
        vec![
            Line::from(vec![
                Span::styled(
                    if selected { " ❯ " } else { "   " },
                    Style::default().fg(t.primary),
                ),
                Span::styled(
                    truncate_w(&preview, width.saturating_sub(4)),
                    name_style(selected, t),
                ),
            ]),
            dim_line(truncate_w(&meta, width), t),
        ]
    });
    inner
}

fn draw_config(f: &mut Frame, app: &App, c: &ConfigModalState, area: Rect) -> Rect {
    let t = &app.theme;
    let options = &app.config_options;
    let height = (options.len().min(26) as u16 + 6).clamp(8, 26);
    let inner = draw_modal_block(
        f,
        "Session config",
        "↑↓ select · enter change · esc close",
        centered(area, 80, height),
        t,
    );
    let width = inner.width as usize;

    let description = options
        .get(c.selected)
        .and_then(|o| o.description.as_deref())
        .filter(|d| !d.is_empty());
    let shown = (inner.height as usize).saturating_sub(usize::from(description.is_some()));
    let start = list_window(c.selected, options.len(), shown);
    let mut lines = Vec::new();
    for (i, opt) in options.iter().enumerate().skip(start).take(shown) {
        let selected = i == c.selected;
        let bg = row_bg(selected, t);
        let value = opt.display_value();
        let value_w = cells::width(&value);
        let name = truncate_w(&opt.name, width.saturating_sub(value_w + 4));
        let pad = width.saturating_sub(cells::width(&name) + value_w + 3);
        let line = Line::from(vec![
            Span::styled(format!(" {name}"), name_style(selected, t)),
            Span::raw(" ".repeat(pad)),
            Span::styled(value, Style::default().fg(t.accent)),
        ]);
        lines.push(pad_bg(line, width, bg));
        if selected && let Some(d) = description {
            let d = truncate_w(d, width.saturating_sub(4));
            lines.push(pad_bg(dim_line(format!("   {d}"), t), width, bg));
        }
    }
    render(f, Paragraph::new(lines), inner);
    inner
}

fn draw_logs(f: &mut Frame, app: &App, l: &mut LogsModalState, area: Rect) -> Rect {
    let t = &app.theme;
    let outer = centered(
        area,
        area.width.saturating_sub(6),
        area.height.saturating_sub(4),
    );
    let inner = draw_modal_block(
        f,
        "ACP protocol log",
        "type to filter · ↑↓/pgup/pgdn scroll · esc close",
        outer,
        t,
    );
    let width = inner.width as usize;
    let filter = l.filter.to_lowercase();
    let matches = |text: &str| text.to_lowercase().contains(&filter);
    let entries: Vec<&RpcLogEntry> = app
        .rpc_logs
        .iter()
        .filter(|e| filter.is_empty() || matches(&e.summary) || matches(&e.payload))
        .collect();

    let shown = inner.height.saturating_sub(2) as usize;
    l.scroll = l.scroll.min(entries.len().saturating_sub(shown));
    let end = entries.len() - l.scroll;
    let start = end.saturating_sub(shown);
    let placeholder = format!("Filter {} entries…", app.rpc_logs.len());
    let mut lines = vec![query_line(&l.filter, &placeholder, width, t), Line::raw("")];
    lines.extend(entries[start..end].iter().map(|e| log_line(e, width, t)));
    render(f, Paragraph::new(lines), inner);
    inner
}

fn log_line(e: &RpcLogEntry, width: usize, t: &Theme) -> Line<'static> {
    let (arrow, color) = match e.direction {
        RpcDirection::Outgoing => ("→", t.primary),
        RpcDirection::Incoming => ("←", t.success),
        RpcDirection::Stderr => ("!", t.warning),
    };
    let time = format!("{} ", e.timestamp);
    let summary = format!("{}  ", e.summary);
    let head_w = cells::width(&time) + 2 + cells::width(&summary);
    let payload = truncate_w(&e.payload.replace('\n', " "), width.saturating_sub(head_w));
    Line::from(vec![
        Span::styled(time, Style::default().fg(t.text_dim)),
        Span::styled(
            format!("{arrow} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(summary, Style::default().fg(t.text)),
        Span::styled(payload, Style::default().fg(t.text_dim)),
    ])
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
            (
                "@path",
                "Attach a file (@file:10-20 for lines, @\"my file\" for spaces)",
            ),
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
            ("ctrl+s", "Browse, resume and delete sessions"),
            (
                "/undo · /rewind",
                "Undo the last turn or go back to an earlier message, and restore the files edited since",
            ),
        ],
    ),
    (
        "View",
        &[
            ("ctrl+p", "Command palette"),
            ("click step", "Expand / collapse a tool or thinking step"),
            ("drag", "Select and copy text"),
            ("ctrl+o", "Expand / collapse all tool outputs"),
            ("ctrl+t", "Expand / collapse all thinking"),
            ("ctrl+b", "Toggle the sidebar"),
            ("pgup / pgdn · shift+↑↓ · wheel", "Scroll the conversation"),
            ("ctrl+home / ctrl+end", "Jump to the top / bottom"),
            ("F12", "ACP protocol log"),
            ("F1 · ?", "This help (? only with an empty input)"),
        ],
    ),
    (
        "Permissions",
        &[
            ("1-9 · enter", "Pick an option"),
            ("y · a · n", "Allow once · always allow · reject"),
            ("esc", "Reject once"),
            ("pgup / pgdn · wheel", "Scroll the details"),
            ("/yolo", "Toggle auto-approve"),
        ],
    ),
    (
        "App",
        &[
            (
                "ctrl+c",
                "Copy the selection · clear input · interrupt · press twice to quit",
            ),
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

fn draw_help(f: &mut Frame, app: &App, h: &mut HelpModalState, area: Rect) -> Rect {
    let t = &app.theme;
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

    let mut lines = help_lines(inner_w.saturating_sub(1), key_col, t);
    if lines.len() > max_inner_h && inner_w > 1 {
        lines = help_lines(inner_w.saturating_sub(2), key_col, t);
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
    let inner = draw_modal_block(f, "Keyboard shortcuts", hint, r, t);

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
    text_area
}

/// Hint for a request that appeared while the user was typing and does not accept answers yet.
const TYPING_HINT: &str = "keys go to the input until you pause typing";

/// Draws the frame of a request from the agent and returns the area for its content.
fn draw_request_block(f: &mut Frame, block: Block, area: Rect) -> Rect {
    draw_block(f, block, area).inner(Margin {
        horizontal: 1,
        vertical: 0,
    })
}

/// Height of a dialog with `rows` rows of content.
fn dialog_height(rows: usize) -> u16 {
    (rows.min(u16::MAX as usize - 2) as u16) + 2
}

fn draw_permission(f: &mut Frame, app: &App, p: &mut PermissionModalState, area: Rect) -> Rect {
    let t = &app.theme;
    let w = area.width.saturating_sub(8).min(110);
    let iw = w.saturating_sub(4) as usize;
    update_permission_detail(app, p, iw);
    let options = &p.pending.request.options;
    let Some(PermissionDetail { header, lines, .. }) = &p.detail else {
        return Rect::default();
    };

    // The options and the header come first. The details can scroll and get the remaining rows,
    // which are those inside the borders without the two that `centered` leaves free.
    let rows = area.height.saturating_sub(4) as usize;
    let options_shown = options.len().min(rows.saturating_sub(1).max(1));
    let rest = rows.saturating_sub(options_shown + 1);
    let spacious = rest >= lines.len().min(4) + 3;
    let detail_shown = if spacious { rest - 3 } else { rest }.min(lines.len());
    p.diff_scroll = p.diff_scroll.min(lines.len() - detail_shown);

    let hidden_detail = (detail_shown < lines.len()).then(|| {
        let (first, total) = (p.diff_scroll + 1, lines.len());
        match detail_shown {
            0 => format!(" {total} lines hidden "),
            1 => format!(" line {first} of {total} · pgup/pgdn "),
            n => format!(" {first}-{} of {total} lines · pgup/pgdn ", first + n - 1),
        }
    });
    let mut body = vec![header.clone()];
    if spacious && !lines.is_empty() {
        body.push(Line::raw(""));
    }
    body.extend(lines.iter().skip(p.diff_scroll).take(detail_shown).cloned());
    if spacious {
        body.push(Line::raw(""));
        body.push(Line::from(Span::styled(
            "Allow this action?",
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        )));
    }
    let start = list_window(p.selected, options.len(), options_shown);
    for (i, o) in options.iter().enumerate().skip(start).take(options_shown) {
        body.push(permission_option(i, o, i == p.selected, iw, t));
    }

    let mut title = "⚠ Permission required".to_string();
    let from = &p.pending.request.session_id;
    if let Some(subagent) = app.subagents.iter().find(|s| s.session_id == *from) {
        title.push_str(&format!(" · {}", truncate_w(&subagent.title, 30)));
    }
    match app.permission_queue.len() {
        0 => {}
        n => title.push_str(&format!(" · {n} more waiting")),
    }
    let hint = if app.typing_guard_active() {
        TYPING_HINT
    } else {
        "↑↓ select · enter confirm · 1-9 pick · esc reject"
    };
    let mut block = dialog_block(&title, hint, w, t.warning, t.warning, t);
    let title_w = cells::width(&title) + 4;
    let room = (w as usize).saturating_sub(title_w);
    if let Some(text) = hidden_detail.filter(|text| cells::width(text) <= room) {
        let text = Span::styled(text, Style::default().fg(t.warning));
        block = block.title(Line::from(text).right_aligned());
    }
    let inner = draw_request_block(f, block, centered(area, w, dialog_height(body.len())));
    render(f, Paragraph::new(body), inner);
    inner
}

fn permission_option(
    i: usize,
    option: &PermissionOption,
    selected: bool,
    width: usize,
    t: &Theme,
) -> Line<'static> {
    let (icon, color) = if option.kind.starts_with("allow") {
        ("✓", t.success)
    } else {
        ("✗", t.error)
    };
    let named = option.name.to_lowercase().contains("always");
    let suffix = if option.kind.ends_with("_always") && !named {
        " (always)"
    } else {
        ""
    };
    let name_style = if selected {
        name_style(true, t)
    } else {
        Style::default().fg(t.text)
    };
    let line = Line::from(vec![
        Span::styled(
            if selected { " ❯ " } else { "   " },
            Style::default().fg(t.primary),
        ),
        Span::styled(format!("{}. ", i + 1), Style::default().fg(t.text_dim)),
        Span::styled(format!("{icon} "), Style::default().fg(color)),
        Span::styled(option.name.clone(), name_style),
        Span::styled(suffix, Style::default().fg(t.text_dim)),
    ]);
    pad_bg(line, width, row_bg(selected, t))
}

/// Renders what a permission request is about, unless that was done for an earlier frame.
fn update_permission_detail(app: &App, p: &mut PermissionModalState, width: usize) {
    let req = &p.pending.request;
    let card = own_tool_index(app, req);
    let key = PermissionDetailKey {
        card_rev: card.and_then(|i| app.item_revs.get(i)).copied(),
        width,
        epoch: app.render_epoch,
    };
    if p.detail.as_ref().is_none_or(|d| d.key != key) {
        let (header, lines) = permission_text(app, req, width);
        p.detail = Some(PermissionDetail { key, header, lines });
    }
}

/// The timeline item of the tool call that a request is about. Tool calls of a subagent are not in
/// the timeline, and could have the id of one that is.
fn own_tool_index(app: &App, req: &RequestPermissionRequest) -> Option<usize> {
    let own_session = app.session_id.as_ref() == Some(&req.session_id);
    let index = app.tool_index.get(&req.tool_call.tool_call_id);
    index.filter(|_| own_session).copied()
}

/// What a permission request is about: a header line and the details below it.
fn permission_text(
    app: &App,
    req: &RequestPermissionRequest,
    width: usize,
) -> (Line<'static>, Vec<Line<'static>>) {
    let t = &app.theme;
    let tc = &req.tool_call;
    let card = own_tool_index(app, req).and_then(|i| match app.timeline.get(i) {
        Some(TimelineItem::ToolCall(c)) => Some(c),
        _ => None,
    });
    let kind = tc
        .kind
        .as_deref()
        .or(card.map(|c| c.kind.as_str()))
        .unwrap_or("other");
    let title = tc
        .title
        .as_deref()
        .or(card.map(|c| c.title.as_str()))
        .unwrap_or("Tool call")
        .trim();
    let raw_input = tc
        .raw_input
        .as_ref()
        .or(card.and_then(|c| c.raw_input.as_ref()));
    let command = raw_input.and_then(|r| r.get("command")?.as_str());
    let (diffs, texts) = match (&tc.content, card) {
        (Some(content), _) if !content.is_empty() => split_content(content),
        (_, Some(card)) => (card.diffs.clone(), card.text_outputs.clone()),
        _ => Default::default(),
    };

    let label = format!("{} ", kind.to_uppercase());
    let one_line = show_controls(title).replace('\n', " ");
    let shown_title = truncate_w(&one_line, width.saturating_sub(cells::width(&label)));
    let title_style = Style::default().fg(t.text).add_modifier(Modifier::BOLD);

    let mut detail: Vec<Line<'static>> = Vec::new();
    if let Some(command) = command {
        detail.extend(plain_wrap(
            &show_controls(command),
            width,
            Style::default().fg(t.text).bg(t.code_bg),
            vec![Span::styled("$ ", Style::default().fg(t.secondary))],
            vec![Span::raw("  ")],
        ));
    }
    for d in &diffs {
        let s = render_unified_diff(d.old_text.as_deref(), &d.new_text, width, None, t);
        detail.push(Line::from(vec![
            Span::styled(app.rel_path(&d.path), title_style),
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
        detail.extend(
            texts
                .iter()
                .flat_map(|text| render_markdown(text, width, t)),
        );
    }
    if detail.is_empty()
        && let Some(input) = raw_input.and_then(format_nonempty_json)
    {
        let style = Style::default().fg(t.text_muted);
        detail.extend(plain_wrap(&input, width, style, vec![], vec![]));
    }
    // Everything that is about to be approved must be readable.
    if shown_title != one_line && command.map(str::trim) != Some(title) {
        let full_title = plain_wrap(&show_controls(title), width, title_style, vec![], vec![]);
        detail.splice(0..0, full_title);
    }

    let header = Line::from(vec![
        Span::styled(
            label,
            Style::default()
                .fg(kind_color(kind, t))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(shown_title, title_style),
    ]);
    (header, detail)
}

fn split_content(content: &[ToolCallContent]) -> (Vec<ToolDiffItem>, Vec<String>) {
    let mut diffs = Vec::new();
    let mut texts = Vec::new();
    for item in content {
        match item {
            ToolCallContent::Diff {
                path,
                old_text,
                new_text,
            } => diffs.push(ToolDiffItem {
                path: path.clone(),
                old_text: old_text.clone(),
                new_text: new_text.clone(),
            }),
            ToolCallContent::Content { content } => texts.push(content.as_display_text()),
            ToolCallContent::Terminal { .. } | ToolCallContent::Unknown => {}
        }
    }
    (diffs, texts)
}

fn draw_elicitation(f: &mut Frame, app: &App, e: &ElicitationModalState, area: Rect) -> Rect {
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

    let mut focus = 0..0;
    // Row and column of the input, the option in a multi-select or the link that has the focus.
    let mut active_row = 0;
    let mut cursor_col = None;
    if e.is_url_mode {
        active_row = body.len();
        body.extend(link_lines(e, iw, t));
        focus = active_row..body.len();
    }
    for (i, field) in e.fields.iter().enumerate() {
        let focused = i == e.focused_field;
        let start = body.len();
        body.extend(field_label(field, focused, iw, t));
        if focused {
            active_row = body.len();
            match &field.kind {
                ElicitationFieldKind::Input { text, .. } => {
                    cursor_col = Some(3 + cells::width(&visible_input(text, iw)) as u16);
                }
                ElicitationFieldKind::MultiSelect { cursor, .. } => active_row += cursor,
                _ => {}
            }
        }
        body.extend(field_input(field, focused, iw, t));
        if focused {
            focus = start..body.len();
        }
        body.push(Line::raw(""));
    }
    if !e.fields.is_empty() {
        body.pop();
    }

    let title = if e.fields.len() > 1 {
        let position = e.focused_field + 1;
        format!("Agent needs input · {position}/{}", e.fields.len())
    } else {
        "Agent needs input".to_string()
    };
    let hint = match e.link {
        _ if app.typing_guard_active() => TYPING_HINT,
        _ if !e.is_url_mode => "tab/↑↓ field · ←→/space change · enter submit · esc decline",
        LinkState::NotOpened => "enter open · esc decline",
        LinkState::Opening => "esc decline",
        LinkState::Failed => "enter done · esc decline",
    };
    let r = centered(area, w, dialog_height(body.len()));
    let block = dialog_block(&title, hint, r.width, t.border_focused, t.primary, t);
    let inner = draw_request_block(f, block, r);

    // Show the whole focused field or link if it fits, and its active row in any case.
    let shown = inner.height as usize;
    let scroll = focus
        .end
        .saturating_sub(shown)
        .min(focus.start)
        .max((active_row + 1).saturating_sub(shown));
    let visible: Vec<Line<'static>> = body.into_iter().skip(scroll).take(shown).collect();
    render(f, Paragraph::new(visible), inner);
    if let Some(col) = cursor_col
        && !inner.is_empty()
    {
        f.set_cursor_position((
            inner.x + col.min(inner.width - 1),
            inner.y + (active_row - scroll) as u16,
        ));
    }
    inner
}

fn link_lines(e: &ElicitationModalState, width: usize, t: &Theme) -> Vec<Line<'static>> {
    let mut lines = plain_wrap(
        e.pending.request.url.as_deref().unwrap_or_default(),
        width,
        Style::default()
            .fg(t.accent)
            .add_modifier(Modifier::UNDERLINED),
        vec![],
        vec![],
    );
    lines.push(Line::raw(""));
    let help = match e.link {
        LinkState::NotOpened => "Enter opens the link in your browser · Esc declines",
        LinkState::Opening => "Opening the link in your browser…",
        LinkState::Failed => {
            "The browser could not be started. The link is in your clipboard: open it yourself, \
             then press Enter · Esc declines"
        }
    };
    let style = Style::default().fg(t.text_muted);
    lines.extend(plain_wrap(help, width, style, vec![], vec![]));
    lines
}

fn field_label(
    field: &ElicitationField,
    focused: bool,
    width: usize,
    t: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(vec![
        Span::styled(
            if focused { "❯ " } else { "  " },
            Style::default().fg(t.primary),
        ),
        Span::styled(field.label.clone(), name_style(focused, t)),
        Span::styled(
            if field.required { " *" } else { "" },
            Style::default().fg(t.error),
        ),
    ])];
    if let Some(d) = &field.description {
        lines.extend(plain_wrap(
            d,
            width,
            Style::default().fg(t.text_dim),
            vec![Span::raw("  ")],
            vec![Span::raw("  ")],
        ));
    }
    lines
}

/// The part of a text input that is shown, which leaves room for the cursor.
fn visible_input(text: &str, width: usize) -> String {
    tail_w(text, width.saturating_sub(5))
}

fn field_input(
    field: &ElicitationField,
    focused: bool,
    width: usize,
    t: &Theme,
) -> Vec<Line<'static>> {
    const NOT_SET: &str = "(not set)";
    match &field.kind {
        ElicitationFieldKind::Input { text, list, .. } => {
            let bg = if focused { t.selection_bg } else { t.code_bg };
            let content = if text.is_empty() && *list {
                Span::styled("comma-separated", Style::default().fg(t.text_dim))
            } else {
                Span::styled(visible_input(text, width), Style::default().fg(t.text))
            };
            let input = Line::from(vec![Span::raw(" "), content]);
            let mut line = pad_bg(input, width.saturating_sub(3), bg);
            line.spans.insert(0, Span::raw("  "));
            vec![line]
        }
        ElicitationFieldKind::Boolean(value) => {
            let text = match value {
                Some(true) => "  [x] yes".to_string(),
                Some(false) => "  [ ] no".to_string(),
                None => format!("  [ ] {NOT_SET}"),
            };
            vec![Line::from(Span::styled(text, Style::default().fg(t.text)))]
        }
        ElicitationFieldKind::SingleSelect { options, selected } => {
            let dim = Style::default().fg(t.text_dim);
            let (label, style) = match selected.and_then(|i| options.get(i)) {
                Some((_, label)) => (
                    label.clone(),
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                None => (NOT_SET.to_string(), dim),
            };
            let position = selected.map_or(0, |i| i + 1);
            vec![Line::from(vec![
                Span::styled("  ◀ ", dim),
                Span::styled(label, style),
                Span::styled(format!(" ▶  ({position}/{})", options.len()), dim),
            ])]
        }
        ElicitationFieldKind::MultiSelect {
            options,
            checked,
            cursor,
            ..
        } => options
            .iter()
            .zip(checked)
            .enumerate()
            .map(|(i, ((_, label), on))| {
                let here = focused && i == *cursor;
                Line::from(Span::styled(
                    format!(
                        "  {}[{}] {label}",
                        if here { "›" } else { " " },
                        if *on { "x" } else { " " }
                    ),
                    Style::default().fg(if here { t.primary } else { t.text }),
                ))
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use crossterm::event::{KeyCode, MouseEvent, MouseEventKind};
    use ratatui::layout::Position;
    use serde_json::{Value, json};

    const OPTIONS: &[&str] = &["allow_once", "allow_always", "reject_once"];

    fn text(app: &mut App, width: u16, height: u16) -> String {
        screen(app, width, height).join("\n")
    }

    /// Characters of all rows, to find text that wraps.
    fn squashed(screen: &str) -> String {
        screen.chars().filter(|c| c.is_alphanumeric()).collect()
    }

    #[test]
    fn permission_options_stay_visible_on_short_terminals() {
        let mut app = test_app();
        let command = (0..8).map(|i| format!("step{i}\n")).collect::<String>();
        let tool = json!({ "toolCallId": "t", "title": "Run", "rawInput": { "command": command } });
        let _answer = request_permission(&mut app, "s", tool, OPTIONS);
        for height in [9, 14, 24] {
            let shown = text(&mut app, 80, height);
            for option in OPTIONS {
                assert!(
                    shown.contains(option),
                    "{option} at height {height}\n{shown}"
                );
            }
            assert!(shown.contains("EXECUTE Run") || shown.contains("OTHER Run"));
        }
        assert!(text(&mut app, 80, 14).contains("of 9 lines · pgup/pgdn"));

        // Scrolling stops at the end and turns around there.
        for _ in 0..20 {
            app.handle_key(key(KeyCode::PageDown));
            screen(&mut app, 80, 14);
        }
        assert!(text(&mut app, 80, 14).contains("step7"));
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 40,
            row: 5,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(!text(&mut app, 80, 14).contains("step7"));
    }

    #[test]
    fn everything_that_is_approved_can_be_read() {
        let mut app = test_app();
        let title = format!("run {} && DANGEROUS", "x".repeat(200));
        let tool = json!({
            "toolCallId": "t", "title": title,
            "content": [{ "type": "diff", "path": "/a", "newText": format!("{}TAIL\n", "y".repeat(200)) }]
        });
        let _answer = request_permission(&mut app, "s", tool, OPTIONS);
        let shown = squashed(&text(&mut app, 80, 40));
        assert!(
            shown.contains("DANGEROUS") && shown.contains("TAIL"),
            "{shown}"
        );
    }

    #[test]
    fn a_subagent_request_shows_its_own_content() {
        let mut app = test_app();
        app.session_id = Some("main".into());
        let edit = |path: &str| {
            json!({
                "toolCallId": "same", "title": "Edit",
                "content": [{ "type": "diff", "path": path, "newText": "new\n" }]
            })
        };
        let own = request_permission(&mut app, "main", edit("/own.txt"), OPTIONS);
        assert!(text(&mut app, 100, 30).contains("/own.txt"));
        app.handle_key(key(KeyCode::Enter));
        drop(own);

        let _answer = request_permission(&mut app, "child", edit("/child.txt"), OPTIONS);
        assert_eq!(app.timeline.len(), 1);
        assert!(text(&mut app, 100, 30).contains("/child.txt"));
        app.follow_up_at = None;
        app.handle_key(key(KeyCode::Enter));
        let bare = json!({ "toolCallId": "same", "title": "Edit" });
        let _answer = request_permission(&mut app, "child", bare, OPTIONS);
        let dialog = text(&mut app, 100, 30);
        let (_, dialog) = dialog.split_once("Permission required").unwrap();
        assert!(!dialog.contains(".txt"));
    }

    fn cursor(app: &mut App, width: u16, height: u16) -> Position {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        terminal.get_cursor_position().unwrap()
    }

    #[test]
    fn the_focused_field_and_the_end_of_its_text_are_visible() {
        let mut app = test_app();
        let properties: serde_json::Map<String, Value> = (0..15)
            .map(|i| {
                let field = json!({ "type": "string", "description": format!("About {i}") });
                (format!("field{i}"), field)
            })
            .collect();
        let request = json!({
            "mode": "form", "message": "Fill in", "schema": { "properties": properties }
        });
        let _answer = request_input(&mut app, request);
        app.handle_key(key(KeyCode::BackTab));
        type_text(&mut app, "abc");
        for (w, h) in [(80, 24), (80, 9), (40, 7)] {
            let rows = screen(&mut app, w, h);
            let row = rows.iter().position(|r| r.contains("abc")).expect("text");
            let col = rows[row].split("abc").next().unwrap().chars().count() + 3;
            assert_eq!(
                cursor(&mut app, w, h),
                Position::new(col as u16, row as u16)
            );
        }
        type_text(&mut app, &"x".repeat(100));
        type_text(&mut app, "END");
        let shown = text(&mut app, 80, 24);
        assert!(shown.contains("❯ field14") && shown.contains("xEND"));
    }

    #[test]
    fn a_long_message_does_not_hide_the_link_that_enter_opens() {
        let mut app = test_app();
        let url = "https://example.com/login";
        let request = json!({ "mode": "url", "message": "Log in\n".repeat(40), "url": url });
        let _answer = request_input(&mut app, request);
        for height in [12, 24] {
            let shown = text(&mut app, 80, height);
            assert!(shown.contains(url), "{shown}");
        }
    }

    #[test]
    fn the_selected_config_option_is_visible() {
        let mut app = test_app();
        app.config_options = (0..30)
            .map(|i| {
                serde_json::from_value(json!({
                    "id": format!("o{i}"), "name": format!("Option {i:02}"), "type": "boolean",
                    "currentValue": false, "description": format!("Explains {i:02}")
                }))
                .unwrap()
            })
            .collect();
        app.open_config_modal();
        app.handle_key(key(KeyCode::Up));
        let shown = text(&mut app, 90, 30);
        assert!(shown.contains("Option 29") && shown.contains("Explains 29"));
    }

    #[test]
    fn the_jump_hint_names_a_key_that_jumps() {
        let mut app = test_app();
        app.push_item(TimelineItem::SystemInfo {
            text: "line\n".repeat(60),
            is_error: false,
        });
        screen(&mut app, 80, 24);
        app.scroll_up(10);
        assert!(text(&mut app, 80, 24).contains("esc to jump"));
        app.busy = true;
        assert!(text(&mut app, 80, 24).contains("ctrl+end to jump"));
    }
}
