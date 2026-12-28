use crate::acp::client::{PendingElicitation, PendingPermission, RpcLogEntry};
use crate::acp::types::{AvailableCommand, Cost, SessionInfo, ToolCallLocation, Usage};
use chrono::{DateTime, Local};
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    Connecting,
    Connected,
    AuthRequired,
    Disconnected,
}

#[derive(Debug, Clone)]
pub struct ToolDiffItem {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone)]
pub struct ToolCallCard {
    pub tool_call_id: String,
    pub title: String,
    pub name: Option<String>,
    pub kind: String,
    pub status: String,
    pub locations: Vec<ToolCallLocation>,
    pub diffs: Vec<ToolDiffItem>,
    pub text_outputs: Vec<String>,
    pub terminal_ids: Vec<String>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    pub started_at: Instant,
    pub duration_ms: Option<u128>,
}

impl ToolCallCard {
    pub fn is_running(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "in_progress")
    }

    pub fn is_failed(&self) -> bool {
        self.status == "failed"
    }

    pub fn kind_badge(&self) -> &'static str {
        match self.kind.as_str() {
            "read" => "READ",
            "edit" => "EDIT",
            "delete" => "DEL",
            "move" => "MOVE",
            "search" => "SEARCH",
            "execute" => "BASH",
            "think" => "PLAN",
            "fetch" => "FETCH",
            "switch_mode" => "MODE",
            _ => "TOOL",
        }
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // Tool calls are the common case.
pub enum TimelineItem {
    UserMessage {
        id: String,
        text: String,
        attachments: Vec<String>,
        timestamp: DateTime<Local>,
        steered: bool,
    },
    AssistantThought {
        id: Option<String>,
        text: String,
    },
    AssistantMessage {
        id: Option<String>,
        text: String,
        timestamp: DateTime<Local>,
    },
    ToolCall(ToolCallCard),
    Notice {
        severity: String,
        title: String,
        description: Option<String>,
    },
    Compaction {
        compaction_id: String,
        status: String,
        summary: String,
        error: Option<String>,
    },
    SubagentMessage {
        message_id: String,
        subagent_title: String,
        text: String,
        to_subagent: bool,
    },
    SystemInfo {
        text: String,
        is_error: bool,
    },
    TurnSummary {
        duration_ms: u128,
        gen_duration_ms: u128,
        output_tokens: Option<u64>,
        total_tokens: Option<u64>,
        tps: Option<f64>,
        tps_estimated: bool,
    },
}

#[derive(Debug, Clone, Default)]
pub struct TurnGenTracker {
    pub active_burst_start: Option<Instant>,
    pub last_chunk_at: Option<Instant>,
    pub accumulated: Duration,
    pub chunk_count: usize,
    pub streamed_chars: usize,
}

impl TurnGenTracker {
    pub fn on_chunk(&mut self, chars: usize, now: Instant) {
        self.streamed_chars = self.streamed_chars.saturating_add(chars);
        self.chunk_count = self.chunk_count.saturating_add(1);
        self.last_chunk_at = Some(now);
        if self.active_burst_start.is_none() {
            self.active_burst_start = Some(now);
        }
    }

    pub fn pause(&mut self, now: Instant) {
        if let Some(start) = self.active_burst_start.take() {
            self.accumulated = self
                .accumulated
                .saturating_add(now.saturating_duration_since(start));
        }
    }

    pub fn pause_at_last_chunk(&mut self, fallback_now: Instant) {
        let end = self.last_chunk_at.unwrap_or(fallback_now);
        self.pause(end);
    }

    pub fn finish(&mut self, now: Instant) -> Duration {
        self.pause(now);
        self.accumulated
    }
}

#[derive(Debug, Clone)]
pub struct SubagentSummary {
    pub session_id: String,
    pub title: String,
    pub description: Option<String>,
    pub state_label: String,
    pub is_running: bool,
    pub activity: Option<String>,
    pub tool_count: usize,
}

#[derive(Debug, Clone)]
pub struct ModifiedFileSummary {
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

#[derive(Debug, Clone)]
pub struct ExternalTerminalCommand {
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: std::path::PathBuf,
}

#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub text: String,
    pub is_error: bool,
    pub created_at: Instant,
}

impl ToastMessage {
    pub fn is_expired(&self) -> bool {
        // An error is often shown nowhere else, so there must be time to read it.
        let lifetime = if self.is_error { 8000 } else { 3500 };
        self.created_at.elapsed() >= Duration::from_millis(lifetime)
    }
}

// ============================================================================
// Modals & Interactive Overlays
// ============================================================================

#[derive(Debug, Clone)]
pub struct PaletteItem {
    pub title: String,
    pub subtitle: String,
    pub shortcut: Option<String>,
    pub category: String,
    pub action: PaletteAction,
}

#[derive(Debug, Clone)]
pub enum PaletteAction {
    NewSession,
    OpenSessions,
    ForkSession,
    UndoTurn,
    OpenRewind,
    OpenAgents,
    OpenModels,
    OpenModes,
    OpenThinking,
    OpenConfig,
    OpenThemes,
    OpenLogs,
    OpenHelp,
    ToggleSidebar,
    ToggleThoughts,
    ToggleExpandTools,
    ToggleAutoApprove,
    CopyLastReply,
    ExportMarkdown,
    ClearTimeline,
    Login,
    Logout,
    Reconnect,
    Quit,
    SlashPrompt(String),
}

#[derive(Debug, Clone)]
pub struct PaletteModalState {
    pub query: String,
    pub items: Vec<PaletteItem>,
    pub selected: usize,
}

impl PaletteModalState {
    pub fn filtered_indices(&self) -> Vec<usize> {
        let keys: Vec<String> = self
            .items
            .iter()
            .map(|i| format!("{} {}", i.title, i.subtitle))
            .collect();
        crate::ui::fuzzy::rank_candidates(&self.query, &keys)
    }
}

#[derive(Debug, Clone)]
pub struct PickerEntry {
    pub id: String,
    pub label: String,
    pub description: String,
    pub badge: Option<String>,
    pub current: bool,
}

#[derive(Debug, Clone)]
pub enum PickerKind {
    Agent,
    Model,
    Mode,
    ConfigSelect { config_id: String },
    Theme,
    AuthMethod,
    History,
}

#[derive(Debug, Clone)]
pub struct PickerModalState {
    pub title: String,
    pub kind: PickerKind,
    pub query: String,
    pub items: Vec<PickerEntry>,
    pub selected: usize,
}

impl PickerModalState {
    pub fn filtered_indices(&self) -> Vec<usize> {
        if matches!(self.kind, PickerKind::History) {
            return self.matching_history();
        }
        let keys: Vec<String> = self
            .items
            .iter()
            .map(|i| format!("{} {}", i.label, i.id))
            .collect();
        crate::ui::fuzzy::rank_candidates(&self.query, &keys)
    }

    /// Prompts that contain all words of the query, still ordered from new to old.
    fn matching_history(&self) -> Vec<usize> {
        let query = self.query.to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let matches = |prompt: &str| {
            let prompt = prompt.to_lowercase();
            words.iter().all(|w| prompt.contains(w))
        };
        (0..self.items.len())
            .filter(|&i| words.is_empty() || matches(&self.items[i].id))
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct SessionPickerState {
    pub query: String,
    pub sessions: Vec<SessionInfo>,
    pub selected: usize,
    pub loading: bool,
    /// The session that is deleted if the user confirms it.
    pub confirm_delete: Option<String>,
}

impl SessionPickerState {
    pub fn filtered_indices(&self) -> Vec<usize> {
        let keys: Vec<String> = self
            .sessions
            .iter()
            .map(|s| {
                format!(
                    "{} {} {}",
                    s.title.as_deref().unwrap_or(""),
                    s.cwd,
                    s.session_id
                )
            })
            .collect();
        crate::ui::fuzzy::rank_candidates(&self.query, &keys)
    }

    pub fn remove(&mut self, session_id: &str) {
        self.sessions.retain(|s| s.session_id != session_id);
        let shown = self.filtered_indices().len();
        self.selected = self.selected.min(shown.saturating_sub(1));
    }
}

#[derive(Debug, Clone)]
pub struct ConfigModalState {
    pub selected: usize,
}

#[derive(Debug, Clone)]
pub struct LogsModalState {
    pub scroll: usize,
    pub filter: String,
}

#[derive(Debug, Clone)]
pub struct HelpModalState {
    pub scroll: usize,
}

#[derive(Debug)]
pub struct PermissionModalState {
    pub pending: PendingPermission,
    pub selected: usize,
    pub diff_scroll: usize,
    pub detail: Option<PermissionDetail>,
}

/// The rendered command or diff that a permission is about.
#[derive(Debug)]
pub struct PermissionDetail {
    pub key: PermissionDetailKey,
    pub header: Line<'static>,
    pub lines: Vec<Line<'static>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionDetailKey {
    pub card_rev: Option<u64>,
    pub width: usize,
    pub epoch: u64,
}

/// JSON type of a value that is entered as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputType {
    Text,
    Integer,
    Number,
}

/// `None` in a field means that the user has not answered it. Options are `(value, label)`.
#[derive(Debug, Clone)]
pub enum ElicitationFieldKind {
    Input {
        text: String,
        ty: InputType,
        /// Whether the text is a comma-separated list, for arrays without fixed options.
        list: bool,
    },
    Boolean(Option<bool>),
    SingleSelect {
        options: Vec<(String, String)>,
        selected: Option<usize>,
    },
    MultiSelect {
        options: Vec<(String, String)>,
        checked: Vec<bool>,
        cursor: usize,
        answered: bool,
    },
}

#[derive(Debug, Clone)]
pub struct ElicitationField {
    pub key: String,
    pub label: String,
    pub description: Option<String>,
    pub required: bool,
    pub kind: ElicitationFieldKind,
}

/// Progress of opening the link of a URL elicitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    NotOpened,
    Opening,
    /// The browser could not be started, so the user has to open the link by hand.
    Failed,
}

#[derive(Debug)]
pub struct ElicitationModalState {
    pub pending: PendingElicitation,
    pub is_url_mode: bool,
    pub link: LinkState,
    pub fields: Vec<ElicitationField>,
    pub focused_field: usize,
}

#[derive(Debug, Clone)]
pub struct RewindEntry {
    pub timeline_idx: usize,
    pub text: String,
    pub timestamp: DateTime<Local>,
    pub files_affected: usize,
    pub turns_removed: usize,
}

#[derive(Debug, Clone)]
pub struct RewindModalState {
    pub query: String,
    pub entries: Vec<RewindEntry>,
    pub selected: usize,
}

impl RewindModalState {
    pub fn filtered_indices(&self) -> Vec<usize> {
        let keys: Vec<String> = self.entries.iter().map(|e| e.text.clone()).collect();
        crate::ui::fuzzy::rank_candidates(&self.query, &keys)
    }
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // There is only one.
pub enum ActiveModal {
    CommandPalette(PaletteModalState),
    Picker(PickerModalState),
    Sessions(SessionPickerState),
    Rewind(RewindModalState),
    Config(ConfigModalState),
    Permission(PermissionModalState),
    Elicitation(ElicitationModalState),
    Logs(LogsModalState),
    Help(HelpModalState),
}

// ============================================================================
// Autocomplete Popup State (Inline above Composer for `/` and `@`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionPopupKind {
    SlashCommand,
    CommandArg,
    FileMention,
}

#[derive(Debug, Clone)]
pub struct CompletionCandidate {
    pub value: String,
    pub label: String,
    pub detail: String,
    pub has_args: bool,
    pub tag: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompletionPopup {
    pub kind: CompletionPopupKind,
    /// What was typed when these candidates were found.
    pub query: String,
    pub candidates: Vec<CompletionCandidate>,
    pub selected: usize,
}

// ============================================================================
// Session Runtime Snapshot
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct SessionUsageState {
    pub context_used: u64,
    pub context_size: u64,
    pub last_turn_usage: Option<Usage>,
    pub cumulative_tokens: u64,
    pub cost: Option<Cost>,
}

#[derive(Debug, Clone)]
pub struct SlashCommandDef {
    pub name: String,
    pub description: String,
    pub hint: Option<String>,
    pub is_builtin_ui: bool,
}

impl SlashCommandDef {
    pub fn from_acp(cmd: &AvailableCommand) -> Self {
        Self {
            name: cmd.name.trim_start_matches('/').to_string(),
            description: cmd.description.clone(),
            hint: cmd
                .input
                .as_ref()
                .map(|i| i.hint.clone())
                .filter(|h| !h.is_empty()),
            is_builtin_ui: false,
        }
    }
}

pub fn merge_rpc_log(logs: &mut Vec<RpcLogEntry>, entry: RpcLogEntry) {
    if logs.len() >= 1000 {
        logs.drain(..200);
    }
    logs.push(entry);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TimelinePos {
    pub line: usize,
    pub col: usize,
}

/// Selected text, from `anchor` to `focus`, both inclusive.
#[derive(Debug, Clone)]
pub enum SelectionState {
    /// Part of the conversation. It moves with the text when the view scrolls.
    Timeline {
        anchor: TimelinePos,
        focus: TimelinePos,
        /// The step to expand or collapse if this turns out to be a click.
        clicked_step: Option<usize>,
    },
    /// Screen cells `(column, row)` within one region, such as the sidebar.
    Screen {
        region: Rect,
        anchor: (u16, u16),
        focus: (u16, u16),
    },
}

/// The left mouse button is down.
#[derive(Debug, Clone, Copy)]
pub struct MouseDrag {
    /// The cell where the button was pressed.
    pub origin: (u16, u16),
    pub moved: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct TimelineHitSpan {
    pub start_line: usize,
    pub end_line: usize,
    pub item_idx: usize,
    pub expandable: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TimelineHitMap {
    pub view_rect: Rect,
    pub inner_rect: Rect,
    pub sidebar_rect: Option<Rect>,
    pub composer_rect: Option<Rect>,
    pub modal_rect: Option<Rect>,
    pub activity_rect: Rect,
    pub jump_pill_rect: Option<Rect>,
    pub completion_rect: Option<Rect>,
    pub toast_rects: Vec<Rect>,
    pub visible_start: usize,
    pub spans: Vec<TimelineHitSpan>,
}

#[derive(Debug, Clone, Copy)]
pub struct TimelineScrollAnchor {
    pub item_idx: usize,
    pub expanding: bool,
    pub old_start: usize,
    pub old_item_start: usize,
}
