use crate::acp::types::{ContentBlock, EmbeddedResourceContents, PromptCapabilities};
use crate::ui::cells;
use base64::Engine;
use ignore::WalkBuilder;
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

const PASTE_TOKEN_BASE: u32 = 0x10_0000;
const PASTE_TOKEN_MAX: u32 = 0x10_FFFD;
const MAX_UNDO_STEPS: usize = 200;
/// Tabs stay in the text that is sent, but are drawn as this many spaces.
const TAB: &str = "    ";

#[derive(Debug, Clone)]
struct PasteChunk {
    label: String,
    content: String,
}

#[derive(Debug, Clone)]
struct UndoEntry {
    lines: Vec<String>,
    row: usize,
    col: usize,
}

/// Consecutive edits of the same kind that are undone in one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditRun {
    Typing,
    Backspace,
    Delete,
}

/// A row of the input as drawn: the part `bytes` of the logical line `line`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRow {
    line: usize,
    bytes: Range<usize>,
}

/// The input wrapped to its drawn width.
#[derive(Debug)]
pub struct WrappedInput {
    pub rows: Vec<InputRow>,
    /// The cursor as `(row, column in cells)`.
    pub cursor: (usize, usize),
}

/// A piece of a drawn row in one style.
#[derive(Debug, PartialEq, Eq)]
pub struct InputSegment {
    pub text: String,
    pub is_pill: bool,
}

#[derive(Debug, Clone)]
pub struct Composer {
    pub lines: Vec<String>,
    pub row: usize,
    /// Byte offset within `lines[row]`, always at a UTF-8 char boundary.
    pub col: usize,
    undo_stack: Vec<UndoEntry>,
    /// The run that an edit of the same kind would continue.
    edit_run: Option<EditRun>,
    history: Vec<String>,
    /// The recalled history entry, until it is edited. The draft it replaced is on top of `undo_stack`.
    history_index: Option<usize>,
    pastes: HashMap<char, PasteChunk>,
    next_paste_id: u32,
    /// The width of the last `wrap`, by which Up and Down find the row above and below.
    wrap_width: usize,
}

impl Composer {
    pub fn new(history: Vec<String>) -> Self {
        Self {
            lines: vec![String::new()],
            row: 0,
            col: 0,
            undo_stack: Vec::new(),
            edit_run: None,
            history,
            history_index: None,
            pastes: HashMap::new(),
            next_paste_id: 0,
            wrap_width: usize::MAX,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    pub fn text(&self) -> String {
        self.expand_pastes(|p| &p.content)
    }

    #[cfg(test)]
    pub fn display_text(&self) -> String {
        self.expand_pastes(|p| &p.label)
    }

    fn expand_pastes(&self, expansion: impl Fn(&PasteChunk) -> &str) -> String {
        let raw = self.lines.join("\n");
        if self.pastes.is_empty() {
            return raw;
        }
        let mut out = String::with_capacity(raw.len());
        for ch in raw.chars() {
            match self.pastes.get(&ch) {
                Some(p) => out.push_str(expansion(p)),
                None => out.push(ch),
            }
        }
        out
    }

    fn pill(&self, unit: &str) -> Option<&PasteChunk> {
        self.pastes.get(&unit.chars().next()?)
    }

    /// The units that the cursor steps over, with their byte offsets: grapheme clusters, but a pill
    /// is a unit of its own even when a combining mark follows it.
    fn units<'a>(&'a self, s: &'a str) -> impl DoubleEndedIterator<Item = (usize, &'a str)> {
        cells::graphemes(s).flat_map(move |(at, cluster, _)| {
            let len = match cluster.chars().next() {
                Some(ch) if self.pastes.contains_key(&ch) => ch.len_utf8(),
                _ => cluster.len(),
            };
            let (unit, rest) = cluster.split_at(len);
            [(at, unit), (at + len, rest)]
                .into_iter()
                .filter(|(_, unit)| !unit.is_empty())
        })
    }

    /// What is drawn for a unit. Tabs and control characters must not reach the terminal: they would
    /// move its cursor.
    fn display<'a>(&'a self, unit: &'a str) -> Cow<'a, str> {
        if let Some(pill) = self.pill(unit) {
            return Cow::Borrowed(&pill.label);
        }
        match unit.chars().next() {
            Some('\t') => Cow::Borrowed(TAB),
            Some(ch) if ch.is_control() => Cow::Owned(control_picture(ch).to_string()),
            _ => Cow::Borrowed(unit),
        }
    }

    fn unit_width(&self, unit: &str) -> usize {
        cells::width(&self.display(unit))
    }

    /// Wraps the input for drawing at `width`, which Up and Down follow from then on.
    pub fn wrap(&mut self, width: usize) -> WrappedInput {
        self.wrap_width = width;
        self.wrapped()
    }

    fn wrapped(&self) -> WrappedInput {
        let mut rows = Vec::new();
        for (line, text) in self.lines.iter().enumerate() {
            let mut start = 0;
            let mut row_width = 0;
            for (at, unit) in self.units(text) {
                let width = self.unit_width(unit);
                if row_width > 0 && row_width + width > self.wrap_width {
                    rows.push(InputRow {
                        line,
                        bytes: start..at,
                    });
                    start = at;
                    row_width = 0;
                }
                row_width += width;
            }
            let end = text.len();
            rows.push(InputRow {
                line,
                bytes: start..end,
            });
            // Behind a full row there is no cell left for the cursor.
            if (line, end) == (self.row, self.col) && row_width >= self.wrap_width {
                rows.push(InputRow {
                    line,
                    bytes: end..end,
                });
            }
        }
        let row = rows
            .iter()
            .rposition(|r| r.line == self.row && r.bytes.start <= self.col)
            .unwrap_or(0);
        let before_cursor = &self.lines[self.row][rows[row].bytes.start..self.col];
        let col = self
            .units(before_cursor)
            .map(|(_, unit)| self.unit_width(unit))
            .sum();
        WrappedInput {
            rows,
            cursor: (row, col),
        }
    }

    pub fn row_segments(&self, row: &InputRow) -> Vec<InputSegment> {
        let mut segments: Vec<InputSegment> = Vec::new();
        for (_, unit) in self.units(&self.lines[row.line][row.bytes.clone()]) {
            let is_pill = self.pill(unit).is_some();
            let text = self.display(unit);
            match segments.last_mut() {
                Some(last) if !is_pill && !last.is_pill => last.text.push_str(&text),
                _ => segments.push(InputSegment {
                    text: text.into_owned(),
                    is_pill,
                }),
            }
        }
        segments
    }

    /// Replaces the input without an undo step; see `replace_text`.
    pub fn set_text(&mut self, text: &str) {
        self.lines = normalize_newlines(text)
            .split('\n')
            .map(String::from)
            .collect();
        self.history_index = None;
        self.move_to_end();
    }

    /// Replaces the input so that undo brings the draft back, pasted text included.
    #[allow(dead_code)]
    pub fn replace_text(&mut self, text: &str) {
        self.push_undo();
        self.set_text(text);
    }

    pub fn take_text(&mut self) -> String {
        let out = self.text();
        self.set_text("");
        self.undo_stack.clear();
        self.pastes.clear();
        self.next_paste_id = 0;
        out
    }

    pub fn clear(&mut self) {
        if !self.is_empty() {
            self.push_undo();
        }
        self.set_text("");
    }

    pub fn record_history(&mut self, submitted: &str) {
        let trimmed = submitted.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) != Some(trimmed) {
            self.history.push(trimmed.to_string());
        }
        self.history_index = None;
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Whether the input shows a recalled prompt that has not been edited.
    #[allow(dead_code)]
    pub fn is_browsing_history(&self) -> bool {
        self.history_index.is_some()
    }

    /// Starts an undo step. Every edit goes through here or through `push_undo_run`.
    fn push_undo(&mut self) {
        self.history_index = None;
        self.edit_run = None;
        if self.undo_stack.len() >= MAX_UNDO_STEPS {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(UndoEntry {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
        });
    }

    /// Starts an undo step unless the edit continues the current one.
    fn push_undo_run(&mut self, run: EditRun) {
        if self.edit_run != Some(run) {
            self.push_undo();
            self.edit_run = Some(run);
        }
    }

    pub fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            self.lines = prev.lines;
            self.history_index = None;
            self.move_to(prev.row, prev.col);
        }
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch == '\n' {
            self.insert_newline();
            return;
        }
        let starts_word =
            !ch.is_whitespace() && self.before_cursor().ends_with(char::is_whitespace);
        if starts_word {
            self.edit_run = None;
        }
        self.push_undo_run(EditRun::Typing);
        self.lines[self.row].insert(self.col, ch);
        self.col += ch.len_utf8();
    }

    #[cfg(test)]
    pub fn insert_str(&mut self, s: &str) {
        self.push_undo();
        self.insert_text(&normalize_newlines(s));
    }

    fn insert_text(&mut self, text: &str) {
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                self.split_line();
            }
            self.lines[self.row].insert_str(self.col, part);
            self.col += part.len();
        }
    }

    fn split_line(&mut self) {
        let tail = self.lines[self.row].split_off(self.col);
        self.row += 1;
        self.col = 0;
        self.lines.insert(self.row, tail);
    }

    fn join_next_line(&mut self) {
        let next = self.lines.remove(self.row + 1);
        self.lines[self.row].push_str(&next);
    }

    fn delete_back_to(&mut self, start: usize) {
        self.lines[self.row].drain(start..self.col);
        self.col = start;
    }

    fn alloc_paste_token(&mut self) -> Option<char> {
        for _ in 0..=PASTE_TOKEN_MAX - PASTE_TOKEN_BASE {
            let code = PASTE_TOKEN_BASE + self.next_paste_id;
            self.next_paste_id = if code >= PASTE_TOKEN_MAX {
                0
            } else {
                self.next_paste_id + 1
            };
            if let Some(ch) = char::from_u32(code)
                && !self.pastes.contains_key(&ch)
            {
                return Some(ch);
            }
        }
        None
    }

    /// Paste text like OpenCode: collapse multiline/long pastes into an inline `[Pasted ~N lines]`
    /// pill on first paste, and expand that pill into raw text on the second paste.
    pub fn paste(&mut self, s: &str) {
        let content = normalize_newlines(s);
        if content.is_empty() {
            return;
        }
        self.push_undo();
        let unit_start = self.prev_boundary();
        if self
            .pill(&self.before_cursor()[unit_start..])
            .is_some_and(|p| p.content == content)
        {
            self.delete_back_to(unit_start);
            self.insert_text(&content);
        } else if should_collapse_paste(&content)
            && let Some(token) = self.alloc_paste_token()
        {
            let label = paste_label(&content);
            self.pastes.insert(token, PasteChunk { label, content });
            self.insert_text(token.encode_utf8(&mut [0; 4]));
        } else {
            self.insert_text(&content);
        }
    }

    pub fn insert_newline(&mut self) {
        self.push_undo();
        self.split_line();
    }

    /// Backslash + Enter continuation support (`\` at end of line turns Enter into newline).
    pub fn try_backslash_newline(&mut self) -> bool {
        let line = &self.lines[self.row];
        if self.col != line.len() || !line.ends_with('\\') {
            return false;
        }
        self.push_undo();
        self.delete_back_to(self.col - 1);
        self.split_line();
        true
    }

    pub fn backspace(&mut self) {
        if self.col > 0 {
            self.push_undo_run(EditRun::Backspace);
            self.delete_back_to(self.prev_boundary());
        } else if self.row > 0 {
            self.push_undo_run(EditRun::Backspace);
            self.row -= 1;
            self.col = self.lines[self.row].len();
            self.join_next_line();
        }
    }

    pub fn delete_forward(&mut self) {
        if self.col < self.lines[self.row].len() {
            self.push_undo_run(EditRun::Delete);
            let end = self.next_boundary();
            self.lines[self.row].drain(self.col..end);
        } else if self.row + 1 < self.lines.len() {
            self.push_undo_run(EditRun::Delete);
            self.join_next_line();
        }
    }

    pub fn delete_word_back(&mut self) {
        if self.col == 0 {
            self.backspace();
            return;
        }
        self.push_undo();
        self.delete_back_to(self.word_left_boundary());
    }

    pub fn delete_word_forward(&mut self) {
        if self.col == self.lines[self.row].len() {
            self.delete_forward();
            return;
        }
        self.push_undo();
        let end = self.word_right_boundary();
        self.lines[self.row].drain(self.col..end);
    }

    pub fn kill_to_line_start(&mut self) {
        if self.col > 0 {
            self.push_undo();
            self.delete_back_to(0);
        }
    }

    pub fn kill_to_line_end(&mut self) {
        if self.col < self.lines[self.row].len() {
            self.push_undo();
            self.lines[self.row].truncate(self.col);
        } else {
            self.delete_forward();
        }
    }

    fn before_cursor(&self) -> &str {
        &self.lines[self.row][..self.col]
    }

    fn after_cursor(&self) -> &str {
        &self.lines[self.row][self.col..]
    }

    fn prev_boundary(&self) -> usize {
        self.units(self.before_cursor())
            .next_back()
            .map_or(0, |(at, _)| at)
    }

    fn next_boundary(&self) -> usize {
        self.units(self.after_cursor())
            .next()
            .map_or(self.col, |(_, unit)| self.col + unit.len())
    }

    fn word_left_boundary(&self) -> usize {
        self.units(self.before_cursor())
            .rev()
            .skip_while(|(_, unit)| is_space(unit))
            .take_while(|(_, unit)| !is_space(unit))
            .last()
            .map_or(0, |(at, _)| at)
    }

    fn word_right_boundary(&self) -> usize {
        self.units(self.after_cursor())
            .skip_while(|(_, unit)| !is_space(unit))
            .find(|(_, unit)| !is_space(unit))
            .map_or(self.lines[self.row].len(), |(at, _)| self.col + at)
    }

    /// Moves the cursor, after which typing starts a new undo step.
    fn move_to(&mut self, row: usize, col: usize) {
        self.row = row;
        self.col = col;
        self.edit_run = None;
    }

    fn move_to_end(&mut self) {
        let row = self.lines.len() - 1;
        self.move_to(row, self.lines[row].len());
    }

    pub fn move_left(&mut self) {
        if self.col > 0 {
            self.move_to(self.row, self.prev_boundary());
        } else {
            self.move_to_prev_line_end();
        }
    }

    pub fn move_right(&mut self) {
        if self.col < self.lines[self.row].len() {
            self.move_to(self.row, self.next_boundary());
        } else {
            self.move_to_next_line_start();
        }
    }

    pub fn move_word_left(&mut self) {
        if self.col > 0 {
            self.move_to(self.row, self.word_left_boundary());
        } else {
            self.move_to_prev_line_end();
        }
    }

    pub fn move_word_right(&mut self) {
        if self.col < self.lines[self.row].len() {
            self.move_to(self.row, self.word_right_boundary());
        } else {
            self.move_to_next_line_start();
        }
    }

    fn move_to_prev_line_end(&mut self) {
        if self.row > 0 {
            self.move_to(self.row - 1, self.lines[self.row - 1].len());
        }
    }

    fn move_to_next_line_start(&mut self) {
        if self.row + 1 < self.lines.len() {
            self.move_to(self.row + 1, 0);
        }
    }

    pub fn move_home(&mut self) {
        self.move_to(self.row, 0);
    }

    pub fn move_end(&mut self) {
        self.move_to(self.row, self.lines[self.row].len());
    }

    /// Moves up a drawn row, or from the first one to the previous prompt in the history.
    pub fn move_up_or_history(&mut self) {
        let WrappedInput { rows, cursor } = self.wrapped();
        if let Some(above) = cursor.0.checked_sub(1) {
            self.move_to_drawn(&rows, above, cursor.1);
            return;
        }
        let index = match self.history_index {
            Some(0) => return,
            Some(i) => i - 1,
            None if self.history.is_empty() => return,
            None => {
                self.push_undo();
                self.history.len() - 1
            }
        };
        self.recall_history(index);
        // On the first row, the next Up goes further back.
        self.move_to_drawn(&self.wrapped().rows, 0, usize::MAX);
    }

    /// Moves down a drawn row, or from the last one to the next prompt in the history and finally
    /// back to the draft.
    pub fn move_down_or_history(&mut self) {
        let WrappedInput { rows, cursor } = self.wrapped();
        if cursor.0 + 1 < rows.len() {
            self.move_to_drawn(&rows, cursor.0 + 1, cursor.1);
        } else if let Some(i) = self.history_index {
            if i + 1 < self.history.len() {
                self.recall_history(i + 1);
            } else {
                self.undo();
            }
        }
    }

    fn recall_history(&mut self, index: usize) {
        let entry = self.history[index].clone();
        self.set_text(&entry);
        self.history_index = Some(index);
    }

    /// Moves to the drawn row `index`, as close to the cell column `target` as the row allows.
    fn move_to_drawn(&mut self, rows: &[InputRow], index: usize, target: usize) {
        let InputRow { line, bytes } = &rows[index];
        let text = &self.lines[*line][bytes.clone()];
        let mut width = 0;
        let nearest = self
            .units(text)
            .find(|(_, unit)| {
                width += self.unit_width(unit);
                width > target
            })
            .map_or(text.len(), |(at, _)| at);
        // The end of a wrapped row is drawn as the start of the next one.
        let continues = rows.get(index + 1).is_some_and(|next| next.line == *line);
        let last = match self.units(text).next_back() {
            Some((at, _)) if continues => at,
            _ => text.len(),
        };
        self.move_to(*line, bytes.start + nearest.min(last));
    }

    /// Returns the active `/command` query when line 0 starts with `/` and cursor is inside the command name.
    pub fn active_slash_query(&self) -> Option<String> {
        if self.row != 0 {
            return None;
        }
        let line = &self.lines[0];
        let trimmed_start = line.trim_start();
        let leading_ws = line.len() - trimmed_start.len();
        if !trimmed_start.starts_with('/') || self.col <= leading_ws {
            return None;
        }
        let after_slash = &line[leading_ws + 1..];
        let cmd_end_rel = after_slash
            .find(char::is_whitespace)
            .unwrap_or(after_slash.len());
        let cmd_end_abs = leading_ws + 1 + cmd_end_rel;
        if self.col <= cmd_end_abs && !line[leading_ws..self.col].contains(char::is_whitespace) {
            Some(line[leading_ws + 1..self.col].to_string())
        } else {
            None
        }
    }

    pub fn complete_slash_command(&mut self, cmd_name: &str, add_trailing_space: bool) {
        let clean = cmd_name.trim_start_matches('/');
        let line = &self.lines[0];
        let trimmed_start = line.trim_start();
        if !trimmed_start.starts_with('/') {
            return;
        }
        let leading_ws = line.len() - trimmed_start.len();
        let after_slash = &line[leading_ws + 1..];
        let cmd_end_rel = after_slash
            .find(char::is_whitespace)
            .unwrap_or(after_slash.len());
        let cmd_end_abs = leading_ws + 1 + cmd_end_rel;
        let line_len = line.len();

        self.push_undo();
        let replacement = if add_trailing_space && cmd_end_abs == line_len {
            format!("/{clean} ")
        } else {
            format!("/{clean}")
        };
        self.lines[0].replace_range(leading_ws..cmd_end_abs, &replacement);
        self.row = 0;
        self.col = leading_ws + replacement.len();
    }

    /// Returns `(command, argument_so_far)` while the cursor is in the argument of a one-line `/command arg`.
    pub fn active_command_arg(&self) -> Option<(String, String)> {
        if self.lines.len() != 1 || self.row != 0 {
            return None;
        }
        let line = &self.lines[0];
        let rest = line.strip_prefix('/')?;
        let (cmd, arg) = rest.split_once(' ')?;
        if cmd.is_empty()
            || self.col < cmd.len() + 2
            || arg.chars().any(|c| self.pastes.contains_key(&c))
        {
            return None;
        }
        Some((cmd.to_lowercase(), arg.to_string()))
    }

    pub fn complete_command_arg(&mut self, value: &str) {
        let Some((cmd, _)) = self.active_command_arg() else {
            return;
        };
        self.push_undo();
        self.lines[0] = format!("/{cmd} {value}");
        self.col = self.lines[0].len();
    }

    /// Returns `(start_byte_in_row, query)` if cursor is actively typing an `@file` reference.
    pub fn active_at_mention(&self) -> Option<(usize, String)> {
        let line = &self.lines[self.row];
        let prefix = &line[..self.col];
        let at_pos = prefix.rfind('@')?;
        // `@` must be at start of line or preceded by whitespace
        if at_pos > 0 {
            let prev_ch = prefix[..at_pos].chars().next_back()?;
            if !prev_ch.is_whitespace() {
                return None;
            }
        }
        let query = &prefix[at_pos + 1..];
        if query.contains(char::is_whitespace)
            || query.chars().any(|c| self.pastes.contains_key(&c))
        {
            return None;
        }
        Some((at_pos, query.to_string()))
    }

    pub fn complete_at_mention(&mut self, rel_path: &str) {
        let Some((at_pos, _)) = self.active_at_mention() else {
            return;
        };
        let line = &self.lines[self.row];
        let tail = &line[self.col..];
        let end_rel = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let end_abs = self.col + end_rel;

        self.push_undo();
        let replacement = format!("@{rel_path} ");
        self.lines[self.row].replace_range(at_pos..end_abs, &replacement);
        self.col = at_pos + replacement.len();
    }
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn is_space(unit: &str) -> bool {
    unit.starts_with(char::is_whitespace)
}

/// A visible stand-in for a control character, such as `␛` for escape.
fn control_picture(ch: char) -> char {
    match ch {
        '\0'..='\x1f' => char::from_u32(0x2400 + ch as u32).unwrap_or(char::REPLACEMENT_CHARACTER),
        '\x7f' => '␡',
        _ => char::REPLACEMENT_CHARACTER,
    }
}

fn should_collapse_paste(normalized: &str) -> bool {
    let trimmed = normalized.trim_end_matches('\n');
    trimmed.contains('\n')
        || normalized.matches('\n').count() >= 2
        || normalized.chars().count() > 150
}

fn paste_label(normalized: &str) -> String {
    let trimmed = normalized.trim_end_matches('\n');
    let line_count = if trimmed.is_empty() {
        normalized.matches('\n').count()
    } else {
        trimmed.split('\n').count()
    };
    if line_count >= 2 {
        format!("[Pasted ~{line_count} lines]")
    } else {
        let chars = normalized.chars().count();
        format!("[Pasted ~{chars} chars]")
    }
}

// ============================================================================
// Fuzzy Scorer & Workspace File Indexer (`@file` Picker)
// ============================================================================

pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let q_lower: Vec<char> = query.to_lowercase().chars().collect();
    let c_lower: Vec<char> = candidate.to_lowercase().chars().collect();

    // Fast exact substring bonus
    let q_str: String = q_lower.iter().collect();
    let c_str: String = c_lower.iter().collect();
    let basename = candidate
        .rsplit('/')
        .next()
        .unwrap_or(candidate)
        .to_lowercase();

    if basename == q_str {
        return Some(10_000);
    }
    if basename.starts_with(&q_str) {
        return Some(8_000 - basename.len() as i64);
    }
    if let Some(pos) = basename.find(&q_str) {
        return Some(6_000 - (pos as i64 * 10) - candidate.len() as i64);
    }
    if let Some(pos) = c_str.find(&q_str) {
        return Some(4_000 - (pos as i64 * 5) - candidate.len() as i64);
    }

    // Subsequence match with consecutive & path-separator bonuses
    let mut qi = 0usize;
    let mut score = 0i64;
    let mut prev_match_idx: Option<usize> = None;

    for (ci, &ch) in c_lower.iter().enumerate() {
        if qi < q_lower.len() && ch == q_lower[qi] {
            score += 20;
            if prev_match_idx == Some(ci.saturating_sub(1)) {
                score += 25;
            }
            if ci == 0
                || matches!(
                    c_lower.get(ci.saturating_sub(1)),
                    Some('/' | '_' | '-' | '.')
                )
            {
                score += 30;
            }
            prev_match_idx = Some(ci);
            qi += 1;
        }
    }

    if qi == q_lower.len() {
        Some(score - candidate.len() as i64)
    } else {
        None
    }
}

/// Ranks candidates for a query. Exact, prefix, word-prefix and substring matches come first;
/// loose subsequence matches are used only when nothing matches better.
pub fn rank_candidates<S: AsRef<str>>(query: &str, candidates: &[S]) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return (0..candidates.len()).collect();
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut scored: Vec<(u8, i64, usize)> = Vec::new();
    for (i, c) in candidates.iter().enumerate() {
        let cl = c.as_ref().to_lowercase();
        let tier = if cl == q {
            Some((0, 0))
        } else if cl.starts_with(&q) {
            Some((1, cl.len() as i64))
        } else if let Some(pos) = cl
            .match_indices(|ch: char| !ch.is_alphanumeric())
            .map(|(p, sep)| p + sep.len())
            .find(|&p| cl[p..].starts_with(&q))
        {
            Some((2, pos as i64))
        } else if let Some(pos) = cl.find(&q) {
            Some((3, pos as i64))
        } else if words.len() > 1 && words.iter().all(|w| cl.contains(w)) {
            Some((3, cl.len() as i64))
        } else {
            fuzzy_score(&q, &cl).map(|s| (4, -s))
        };
        if let Some((t, k)) = tier {
            scored.push((t, k, i));
        }
    }
    let has_strong = scored.iter().any(|(t, _, _)| *t < 4);
    if has_strong {
        scored.retain(|(t, _, _)| *t < 4);
    }
    scored.sort();
    scored.into_iter().map(|(_, _, i)| i).collect()
}

pub fn scan_workspace_files(cwd: &Path, max_files: usize) -> Vec<String> {
    let mut files = Vec::new();
    let walker = WalkBuilder::new(cwd)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git" | "node_modules" | "target" | ".idea" | ".next" | "dist" | "__pycache__"
            )
        })
        .build();

    for entry in walker.flatten() {
        if files.len() >= max_files {
            break;
        }
        if entry.file_type().is_some_and(|ft| ft.is_file())
            && let Ok(rel) = entry.path().strip_prefix(cwd)
        {
            let s = rel.to_string_lossy().into_owned();
            if !s.is_empty() {
                files.push(s);
            }
        }
    }
    files.sort();
    files
}

#[derive(Debug, Clone)]
pub struct ResolvedPromptPayload {
    pub blocks: Vec<ContentBlock>,
    pub attached_labels: Vec<String>,
}

fn image_mime_for_ext(path: &Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn parse_mention_token(token: &str) -> (&str, Option<(usize, Option<usize>)>) {
    // Supports `@src/main.rs` or `@src/main.rs:10-30` or `@src/main.rs:10`
    if let Some((path_part, range_part)) = token.rsplit_once(':') {
        if let Some((start_s, end_s)) = range_part.split_once('-') {
            if let (Ok(s), Ok(e)) = (start_s.parse::<usize>(), end_s.parse::<usize>()) {
                return (path_part, Some((s, Some(e))));
            }
        } else if let Ok(s) = range_part.parse::<usize>() {
            return (path_part, Some((s, None)));
        }
    }
    (token, None)
}

/// Build ACP `ContentBlock`s from user prompt text, resolving `@file` and `@image` mentions!
pub fn build_prompt_blocks(
    raw_text: &str,
    cwd: &Path,
    caps: &PromptCapabilities,
) -> ResolvedPromptPayload {
    let mut blocks: Vec<ContentBlock> = Vec::new();
    let mut attached_labels: Vec<String> = Vec::new();
    let mut seen_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();

    for word in raw_text.split_whitespace() {
        let Some(after_at) = word.strip_prefix('@') else {
            continue;
        };
        let trimmed = after_at.trim_end_matches(&[',', ';', ')', ']'][..]);
        if trimmed.is_empty() {
            continue;
        }
        let (rel_str, line_range) = parse_mention_token(trimmed);
        let full_path = if Path::new(rel_str).is_absolute() {
            PathBuf::from(rel_str)
        } else {
            cwd.join(rel_str)
        };
        if !full_path.is_file() || !seen_paths.insert(full_path.clone()) {
            continue;
        }

        let uri = format!("file://{}", full_path.display());

        // 1. Image attachment
        if let Some(mime) = image_mime_for_ext(&full_path)
            && caps.image
            && let Ok(bytes) = std::fs::read(&full_path)
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            blocks.push(ContentBlock::Image {
                data: b64,
                mime_type: mime.to_string(),
                uri: Some(uri),
            });
            attached_labels.push(format!("🖼 {rel_str}"));
            continue;
        }

        // 2. Text file attachment (Embedded Resource if supported, else ResourceLink)
        if let Ok(content) = std::fs::read_to_string(&full_path) {
            let sliced = if let Some((start, end_opt)) = line_range {
                let all_lines: Vec<&str> = content.lines().collect();
                let s_idx = start.saturating_sub(1).min(all_lines.len());
                let e_idx = end_opt.unwrap_or(start).min(all_lines.len()).max(s_idx);
                all_lines[s_idx..e_idx].join("\n")
            } else {
                content
            };

            if caps.embedded_context {
                blocks.push(ContentBlock::Resource {
                    resource: EmbeddedResourceContents {
                        uri,
                        mime_type: Some("text/plain".to_string()),
                        text: Some(sliced),
                        blob: None,
                    },
                });
            } else {
                blocks.push(ContentBlock::ResourceLink {
                    uri,
                    name: rel_str.to_string(),
                    title: Some(rel_str.to_string()),
                    description: None,
                    mime_type: Some("text/plain".to_string()),
                });
            }
            attached_labels.push(format!("📄 {trimmed}"));
        }
    }

    blocks.insert(0, ContentBlock::text(raw_text));
    ResolvedPromptPayload {
        blocks,
        attached_labels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{screen, test_app, type_text};

    const FAMILY: &str = "👨‍👩‍👧";
    const LONG_PASTE: &str = "one\ntwo\nthree";

    fn composer(history: &[&str]) -> Composer {
        Composer::new(history.iter().map(|s| s.to_string()).collect())
    }

    fn type_into(c: &mut Composer, text: &str) {
        text.chars().for_each(|ch| c.insert_char(ch));
    }

    fn undo_all(c: &mut Composer) -> Vec<String> {
        let mut texts = Vec::new();
        while !c.undo_stack.is_empty() {
            c.undo();
            texts.push(c.text());
        }
        texts
    }

    /// The input as drawn at `width`, with the cursor as `|`.
    fn drawn(c: &mut Composer, width: usize) -> Vec<String> {
        let input = c.wrap(width);
        let mut rows: Vec<String> = input
            .rows
            .iter()
            .map(|r| c.row_segments(r).into_iter().map(|s| s.text).collect())
            .collect();
        let (row, col) = input.cursor;
        let mut left = col;
        let at = cells::graphemes(&rows[row])
            .find(|(_, _, w)| {
                let here = left == 0;
                left = left.saturating_sub(*w);
                here
            })
            .map_or(rows[row].len(), |(at, ..)| at);
        rows[row].insert(at, '|');
        rows
    }

    #[test]
    fn undo_steps_are_words_and_runs() {
        let mut c = composer(&[]);
        type_into(&mut c, "fix the  bug");
        for _ in 0..3 {
            c.backspace();
        }
        assert_eq!(c.text(), "fix the  ");
        assert_eq!(undo_all(&mut c), ["fix the  bug", "fix the  ", "fix ", ""]);
    }

    #[test]
    fn moving_the_cursor_ends_an_undo_step() {
        let mut c = composer(&[]);
        type_into(&mut c, "ac");
        c.move_left();
        type_into(&mut c, "b");
        assert_eq!(c.text(), "abc");
        assert_eq!(undo_all(&mut c), ["ac", ""]);
    }

    #[test]
    fn long_drafts_can_be_undone_completely() {
        let mut c = composer(&[]);
        type_into(&mut c, &"word ".repeat(150));
        assert_eq!(undo_all(&mut c).last().unwrap(), "");
    }

    #[test]
    fn replaced_drafts_can_be_restored() {
        let mut c = composer(&["older"]);
        type_into(&mut c, "see ");
        c.paste(LONG_PASTE);
        let draft = c.text();
        c.replace_text("picked");
        assert_eq!(c.text(), "picked");
        c.undo();
        assert_eq!(c.text(), draft);

        c.move_up_or_history();
        c.replace_text("picked");
        assert!(!c.is_browsing_history());
    }

    #[test]
    fn history_returns_to_the_draft() {
        let mut c = composer(&["first", "second"]);
        type_into(&mut c, "draft");
        c.move_up_or_history();
        c.move_up_or_history();
        c.move_up_or_history();
        assert_eq!(c.text(), "first");
        assert!(c.is_browsing_history());
        c.move_down_or_history();
        assert_eq!(c.text(), "second");
        c.move_down_or_history();
        assert_eq!(c.text(), "draft");
        assert!(!c.is_browsing_history());
        c.move_down_or_history();
        assert_eq!(c.text(), "draft");
        assert_eq!(undo_all(&mut c), [""]);
    }

    #[test]
    fn edits_to_a_recalled_prompt_are_kept() {
        let mut c = composer(&["older"]);
        type_into(&mut c, "draft");
        c.move_up_or_history();
        type_into(&mut c, "!");
        assert!(!c.is_browsing_history());
        c.move_down_or_history();
        assert_eq!(c.text(), "older!");
        assert_eq!(undo_all(&mut c), ["older", "draft", ""]);
    }

    #[test]
    fn up_and_down_follow_wrapped_rows() {
        let mut c = composer(&["older"]);
        c.set_text("abcdefghij");
        assert_eq!(drawn(&mut c, 4), ["abcd", "efgh", "ij|"]);
        c.move_up_or_history();
        assert_eq!(drawn(&mut c, 4), ["abcd", "ef|gh", "ij"]);
        c.move_up_or_history();
        assert_eq!(drawn(&mut c, 4), ["ab|cd", "efgh", "ij"]);
        c.move_down_or_history();
        assert_eq!(drawn(&mut c, 4), ["abcd", "ef|gh", "ij"]);
        c.move_up_or_history();
        c.move_up_or_history();
        assert_eq!(c.text(), "older");
    }

    #[test]
    fn vertical_moves_stay_on_a_row_that_a_wide_character_cut_short() {
        let mut c = composer(&[]);
        c.set_text("abc日本\nabcd");
        c.wrap(4);
        c.move_left();
        assert_eq!(drawn(&mut c, 4), ["abc", "日本", "abc|d"]);
        c.move_up_or_history();
        c.move_right();
        c.move_left();
        assert_eq!(drawn(&mut c, 4), ["abc", "日|本", "abcd"]);
        c.move_right();
        c.move_left();
        c.move_up_or_history();
        assert_eq!(drawn(&mut c, 4), ["ab|c", "日本", "abcd"]);
        c.move_right();
        assert_eq!(drawn(&mut c, 4), ["abc", "|日本", "abcd"]);
    }

    #[test]
    fn up_keeps_going_back_through_wrapped_history() {
        let mut c = composer(&["first", "a second prompt"]);
        c.wrap(6);
        c.move_up_or_history();
        assert_eq!(c.text(), "a second prompt");
        c.move_up_or_history();
        assert_eq!(c.text(), "first");
    }

    #[test]
    fn a_full_row_leaves_room_for_the_cursor() {
        let mut c = composer(&[]);
        c.set_text("abcd");
        assert_eq!(drawn(&mut c, 4), ["abcd", "|"]);
        c.move_up_or_history();
        assert_eq!(drawn(&mut c, 4), ["|abcd"]);
    }

    #[test]
    fn emoji_are_edited_and_measured_as_one_character() {
        let mut c = composer(&[]);
        c.set_text(&format!("{FAMILY}x"));
        assert_eq!(c.wrap(40).cursor, (0, 3));
        c.move_left();
        c.move_left();
        assert_eq!(c.col, 0);
        c.delete_forward();
        assert_eq!(c.text(), "x");

        c.set_text(&format!("a ❤️{FAMILY}"));
        c.backspace();
        assert_eq!(c.text(), "a ❤️");
        c.delete_word_back();
        assert_eq!(c.text(), "a ");
    }

    #[test]
    fn a_pill_is_separate_from_a_combining_mark_behind_it() {
        let mut c = composer(&[]);
        c.paste(LONG_PASTE);
        c.insert_char('\u{301}');
        assert_eq!(c.display_text(), "[Pasted ~3 lines]\u{301}");
        assert_eq!(c.wrap(40).cursor, (0, 17));
        c.move_left();
        c.backspace();
        assert_eq!(c.text(), "\u{301}");
    }

    #[test]
    fn control_characters_are_drawn_visibly_and_sent_unchanged() {
        let text = "a\tb\u{1b}[31m\u{7f}\u{9b}";
        let mut c = composer(&[]);
        c.paste(text);
        assert_eq!(drawn(&mut c, 40), ["a    b␛[31m␡\u{fffd}|"]);
        assert_eq!(c.text(), text);
    }

    #[test]
    fn a_pasted_tab_does_not_corrupt_the_screen() {
        let mut app = test_app();
        app.composer.paste("a\tb\tc 世界");
        let rows = screen(&mut app, 60, 20);
        assert!(rows.iter().any(|r| r.contains("› a    b    c 世 界")));
        assert!(rows.iter().all(|r| !r.contains(char::is_control)));
    }

    #[test]
    fn the_completion_popup_leaves_the_input_visible() {
        let mut app = test_app();
        type_text(&mut app, "/");
        for height in 9..20 {
            let rows = screen(&mut app, 90, height);
            assert!(
                rows.iter().any(|r| r.contains("› /")),
                "hidden at height {height}: {rows:#?}"
            );
        }
    }
}
