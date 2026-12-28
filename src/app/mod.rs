//! Application state: the `App` struct, its constructor and small view helpers.
//!
//! Behaviour lives in the submodules, each of which adds an `impl App` block for one concern.

mod completion;
mod events;
mod export;
mod input;
mod interactions;
mod modal_input;
mod mouse;
mod options;
mod pickers;
pub mod prompt;
mod rewind;
pub mod session;
mod undo_log;
mod updates;

use options::SettingChange;
pub use session::{SessionAction, SessionOpened, SessionOverrides};

use crate::acp::client::{
    AcpClientHandle, AcpEvent, AgentEvent, PendingElicitation, PendingPermission, RpcLogEntry,
};
use crate::acp::fs_handler::normalize_fs_path;
use crate::acp::terminal_mgr::TerminalSnapshot;
use crate::acp::types::*;
use crate::config::{AppStateStore, ResolvedAgentProfile, SavedPrefs};
use crate::state::*;
use crate::ui::composer::Composer;
use crate::ui::fuzzy::{FileIndex, rank_candidates};
use crate::ui::mentions::{Prompt, ResolvedPromptPayload, build_prompt_blocks};
use crate::ui::render::SIDEBAR_MIN_COLUMNS;
use crate::ui::theme::Theme;
use base64::Engine;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use input::{is_ctrl, is_text_key, is_typing};
use pickers::exact_match;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinSet;
use undo_log::UndoLog;

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// TUI-side slash commands: (name, description, argument hint).
pub const LOCAL_COMMANDS: &[(&str, &str, Option<&str>)] = &[
    ("new", "Start a new session", None),
    ("sessions", "Browse and resume earlier sessions", None),
    ("resume", "Browse and resume earlier sessions", None),
    ("fork", "Fork the current session", None),
    ("undo", "Undo the last turn and edit its prompt", None),
    ("rewind", "Rewind to a previous message to edit it", None),
    ("agent", "Switch the ACP agent", Some("[agent-id]")),
    ("model", "Choose the model", Some("[model]")),
    ("mode", "Choose the session mode", Some("[mode]")),
    (
        "thinking",
        "Choose the thinking / reasoning level",
        Some("[level]"),
    ),
    ("config", "Show all session config options", None),
    ("theme", "Change the color theme", Some("[name]")),
    ("export", "Export the conversation to Markdown", None),
    ("copy", "Copy the last reply to the clipboard", None),
    ("clear", "Clear the visible timeline", None),
    ("logs", "Show the ACP protocol log", None),
    ("yolo", "Toggle auto-approval of tool permissions", None),
    ("keys", "Show keyboard shortcuts", None),
    ("help", "Show keyboard shortcuts", None),
    ("login", "Authenticate with the agent", None),
    ("logout", "Sign out of the agent", None),
    ("quit", "Exit ACP TUI", None),
    ("exit", "Exit ACP TUI", None),
];

/// Results of background tasks.
pub enum AppMsg {
    Connected {
        instance: u64,
        client: AcpClientHandle,
        init: Box<InitializeResponse>,
    },
    ConnectFailed {
        instance: u64,
        error: String,
    },
    AuthDone {
        instance: u64,
        result: Result<(), RpcError>,
    },
    /// A message that is dropped when another session was opened in the meantime.
    Scoped {
        epoch: u64,
        msg: Box<AppMsg>,
    },
    SessionOpened(Box<SessionOpened>),
    SessionOpenFailed {
        action: SessionAction,
        error: RpcError,
    },
    PromptDone(Result<PromptResponse, RpcError>),
    SteerResult {
        prompt: Prompt,
        attachments: Vec<String>,
        result: Result<Value, RpcError>,
    },
    /// Outcome of starting a browser for a URL elicitation.
    LinkOpened {
        url: String,
        result: Result<(), String>,
    },
    /// The answer to the oldest setting change in flight.
    SettingAnswered(Result<Vec<SessionConfigOption>, RpcError>),
    SessionsListed {
        instance: u64,
        sessions: Vec<SessionInfo>,
        /// Why the list is incomplete.
        error: Option<RpcError>,
    },
    SessionDeleted {
        agent_id: String,
        session_id: String,
    },
    FileIndex(FileIndex),
    Info(String),
    Error(String),
}

/// Everything the look of a timeline item depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderKey {
    pub rev: u64,
    pub width: u16,
    pub epoch: u64,
    pub expanded: bool,
    pub live_thought: bool,
}

/// A rendered timeline item.
#[derive(Debug)]
pub struct RenderCacheEntry {
    pub key: RenderKey,
    pub lines: Vec<Line<'static>>,
    pub expandable: bool,
}

pub struct App {
    pub theme: Theme,
    pub acp_json_path: PathBuf,
    pub store: AppStateStore,
    pub prefs: SavedPrefs,
    pub profiles: Vec<ResolvedAgentProfile>,
    pub profile: ResolvedAgentProfile,
    pub cwd: PathBuf,
    pub add_dirs: Vec<String>,
    pub cli_mode: Option<String>,
    pub cli_model: Option<String>,

    pub client: Option<AcpClientHandle>,
    /// The agent that was started last, until it answered `initialize`.
    starting_client: Option<AcpClientHandle>,
    /// Agents that are being shut down in the background.
    closing: JoinSet<()>,
    pub init: Option<InitializeResponse>,
    pub status: ConnectionStatus,
    pub connect_generation: u64,
    /// Changes whenever another session is opened, to recognize late results for the old one.
    session_epoch: u64,
    /// Connection for which skipped MCP servers were reported.
    mcp_notice_generation: u64,
    /// Requested changes without an answer, oldest first.
    settings_in_flight: VecDeque<SettingChange>,

    pub session_id: Option<String>,
    pub session_title: Option<String>,
    pub opening: bool,
    pub replaying: bool,
    pub pending_updates: Vec<SessionNotification>,
    pub pending_action: Option<SessionAction>,
    pub modes: Option<SessionModeState>,
    pub legacy_models: Option<LegacySessionModels>,
    pub config_options: Vec<SessionConfigOption>,
    pub agent_commands: Vec<SlashCommandDef>,
    pub session_has_prompt: bool,

    pub timeline: Vec<TimelineItem>,
    /// Whether the timeline shows everything the agent remembers. Undo depends on it.
    timeline_complete: bool,
    /// Turn of the undo log in which each item was added.
    item_turns: Vec<u64>,
    pub item_revs: Vec<u64>,
    pub item_expanded: Vec<Option<bool>>,
    pub render_cache: Vec<Option<RenderCacheEntry>>,
    pub render_epoch: u64,
    pub timeline_hit: TimelineHitMap,
    pub pending_timeline_anchor: Option<TimelineScrollAnchor>,
    pub tool_index: HashMap<String, usize>,
    pub terminals: HashMap<String, TerminalSnapshot>,
    pub plan: Vec<PlanEntry>,
    pub plan_markdown: Option<String>,
    pub subagents: Vec<SubagentSummary>,
    undo_log: UndoLog,
    pub usage: SessionUsageState,

    pub busy: bool,
    pub turn_started: Option<Instant>,
    pub last_turn_duration: Option<Duration>,
    pub turn_gen: TurnGenTracker,
    pub last_turn_tps: Option<(f64, bool)>,
    pub last_turn_cancelled: bool,
    pub cancel_requested: bool,
    pub auth_retry_prompt: Option<Prompt>,
    /// The prompt of the running turn, in case it has to be sent again.
    sent_prompt: Option<Prompt>,
    pub pending_rewind_context: Option<String>,
    /// The rewind context that went out with the running prompt.
    sent_rewind_context: Option<String>,
    pub pending_session_overrides: Option<SessionOverrides>,
    pub queued: VecDeque<Prompt>,
    /// Messages sent into the running turn that the agent has neither accepted nor refused yet.
    steering: Vec<Prompt>,
    pub steering_unsupported: bool,

    pub composer: Composer,
    pub completion: Option<CompletionPopup>,
    pub file_index: Option<FileIndex>,
    pub file_index_loading: bool,

    pub modal: Option<ActiveModal>,
    pub permission_queue: VecDeque<PendingPermission>,
    pub elicitation_queue: VecDeque<PendingElicitation>,

    pub rpc_logs: Vec<RpcLogEntry>,
    pub stderr_tail: VecDeque<String>,
    pub scroll_from_bottom: usize,
    pub last_total_lines: usize,
    pub last_timeline_height: usize,
    pub last_screen_buf: Buffer,
    pub selection: Option<SelectionState>,
    pub mouse_drag: Option<MouseDrag>,
    pub toasts: Vec<ToastMessage>,
    pub show_sidebar: bool,
    pub show_thoughts: bool,
    pub expand_tools: bool,
    pub auto_approve: bool,
    pub should_quit: bool,
    pub quit_armed_at: Option<Instant>,
    pub esc_armed_at: Option<Instant>,
    /// Last Ctrl+D that deleted text or repeated such a deletion.
    ctrl_d_delete_at: Option<Instant>,
    /// Last time the user typed or used another dialog.
    last_typed_at: Option<Instant>,
    /// Set while a request from the agent waits for a pause in the typing that it interrupted; see
    /// `show_next_interaction`.
    typing_guard: Option<Instant>,
    /// When a permission dialog replaced the one before it, or a key was last ignored because of
    /// that.
    pub follow_up_at: Option<Instant>,
    pub pending_external: Option<ExternalTerminalCommand>,
    pub pending_osc52: Option<String>,
    pub spinner_frame: usize,
    pub dirty: bool,

    pub acp_tx: UnboundedSender<AgentEvent>,
    pub msg_tx: UnboundedSender<AppMsg>,
}

pub struct AppInit {
    pub acp_json_path: PathBuf,
    pub store: AppStateStore,
    pub prefs: SavedPrefs,
    pub theme: Theme,
    pub profiles: Vec<ResolvedAgentProfile>,
    pub profile: ResolvedAgentProfile,
    pub cwd: PathBuf,
    pub add_dirs: Vec<String>,
    pub cli_mode: Option<String>,
    pub cli_model: Option<String>,
    pub initial_prompt: Option<String>,
    pub auto_approve: bool,
    /// Problems in the configuration to tell the user about.
    pub warnings: Vec<String>,
    pub acp_tx: UnboundedSender<AgentEvent>,
    pub msg_tx: UnboundedSender<AppMsg>,
}

impl App {
    pub fn new(init: AppInit) -> Self {
        let history = init.store.load_history();
        let show_sidebar = init.prefs.show_sidebar.unwrap_or(true);
        let show_thoughts = init.prefs.show_thoughts.unwrap_or(false);
        let expand_tools = init.prefs.expand_tools.unwrap_or(false);
        let auto_approve = init.auto_approve;
        let mut app = Self {
            theme: init.theme,
            acp_json_path: init.acp_json_path,
            store: init.store,
            prefs: init.prefs,
            profiles: init.profiles,
            profile: init.profile,
            cwd: init.cwd,
            add_dirs: init.add_dirs,
            cli_mode: init.cli_mode,
            cli_model: init.cli_model,
            client: None,
            starting_client: None,
            closing: JoinSet::new(),
            init: None,
            status: ConnectionStatus::Connecting,
            connect_generation: 0,
            session_epoch: 0,
            mcp_notice_generation: 0,
            settings_in_flight: VecDeque::new(),
            session_id: None,
            session_title: None,
            opening: false,
            replaying: false,
            pending_updates: Vec::new(),
            pending_action: None,
            modes: None,
            legacy_models: None,
            config_options: Vec::new(),
            agent_commands: Vec::new(),
            session_has_prompt: false,
            timeline: Vec::new(),
            timeline_complete: true,
            item_turns: Vec::new(),
            item_revs: Vec::new(),
            item_expanded: Vec::new(),
            render_cache: Vec::new(),
            render_epoch: 0,
            timeline_hit: TimelineHitMap::default(),
            pending_timeline_anchor: None,
            tool_index: HashMap::new(),
            terminals: HashMap::new(),
            plan: Vec::new(),
            plan_markdown: None,
            subagents: Vec::new(),
            undo_log: UndoLog::default(),
            usage: SessionUsageState::default(),
            busy: false,
            turn_started: None,
            last_turn_duration: None,
            turn_gen: TurnGenTracker::default(),
            last_turn_tps: None,
            last_turn_cancelled: false,
            cancel_requested: false,
            auth_retry_prompt: None,
            sent_prompt: None,
            pending_rewind_context: None,
            sent_rewind_context: None,
            pending_session_overrides: None,
            queued: init.initial_prompt.into_iter().map(Prompt::from).collect(),
            steering: Vec::new(),
            steering_unsupported: false,
            composer: Composer::new(history),
            completion: None,
            file_index: None,
            file_index_loading: false,
            modal: None,
            permission_queue: VecDeque::new(),
            elicitation_queue: VecDeque::new(),
            rpc_logs: Vec::new(),
            stderr_tail: VecDeque::new(),
            scroll_from_bottom: 0,
            last_total_lines: 0,
            last_timeline_height: 20,
            last_screen_buf: Buffer::default(),
            selection: None,
            mouse_drag: None,
            toasts: Vec::new(),
            show_sidebar,
            show_thoughts,
            expand_tools,
            auto_approve,
            should_quit: false,
            quit_armed_at: None,
            esc_armed_at: None,
            ctrl_d_delete_at: None,
            last_typed_at: None,
            typing_guard: None,
            follow_up_at: None,
            pending_external: None,
            pending_osc52: None,
            spinner_frame: 0,
            dirty: true,
            acp_tx: init.acp_tx,
            msg_tx: init.msg_tx,
        };
        for warning in init.warnings {
            app.error(warning);
        }
        app
    }

    pub fn spinner(&self) -> &'static str {
        SPINNER[self.spinner_frame % SPINNER.len()]
    }

    pub fn caps(&self) -> AgentCapabilities {
        self.init
            .as_ref()
            .map(|i| i.agent_capabilities.clone())
            .unwrap_or_default()
    }

    /// Agent title from `initialize`, without the version.
    pub fn agent_name(&self) -> String {
        self.init
            .as_ref()
            .and_then(|i| i.agent_info.as_ref())
            .map(|a| a.display_name().to_string())
            .unwrap_or_else(|| self.profile.id.clone())
    }

    pub fn agent_display_name(&self) -> String {
        self.init
            .as_ref()
            .and_then(|i| i.agent_info.as_ref())
            .map(|a| {
                if a.version.is_empty() {
                    a.display_name().to_string()
                } else {
                    format!("{} {}", a.display_name(), a.version)
                }
            })
            .unwrap_or_else(|| self.profile.id.clone())
    }

    pub fn rel_path(&self, p: &str) -> String {
        let path = std::path::Path::new(p);
        path.strip_prefix(&self.cwd)
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_else(|_| p.to_string())
    }

    pub fn toast(&mut self, text: impl Into<String>, is_error: bool) {
        let text: String = text.into();
        // A new "X → value" toast replaces the previous one for the same X.
        if let Some((key, _)) = text.split_once(" → ")
            && let Some(last) = self.toasts.last()
            && last.text.starts_with(&format!("{key} → "))
        {
            self.toasts.pop();
        }
        self.toasts.retain(|t| t.text != text);
        self.toasts.push(ToastMessage {
            text,
            is_error,
            created_at: Instant::now(),
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn push_item(&mut self, item: TimelineItem) -> usize {
        if starts_turn(&item) {
            self.undo_log.next_turn();
        }
        self.item_turns.push(self.undo_log.turn());
        self.timeline.push(item);
        self.item_revs.push(0);
        self.item_expanded.push(None);
        self.render_cache.push(None);
        self.timeline.len() - 1
    }

    pub fn touch(&mut self, idx: usize) {
        if let Some(r) = self.item_revs.get_mut(idx) {
            *r = r.wrapping_add(1);
        }
    }

    /// Every tool call that shows this terminal has to be rendered again.
    fn touch_terminal(&mut self, id: &str) {
        for (item, rev) in self.timeline.iter().zip(&mut self.item_revs) {
            if let TimelineItem::ToolCall(card) = item
                && card.terminal_ids.iter().any(|t| t == id)
            {
                *rev = rev.wrapping_add(1);
            }
        }
    }

    pub fn is_item_expanded(&self, idx: usize) -> bool {
        if let Some(Some(explicit)) = self.item_expanded.get(idx) {
            return *explicit;
        }
        match self.timeline.get(idx) {
            Some(TimelineItem::AssistantThought { .. }) => self.show_thoughts,
            Some(
                TimelineItem::ToolCall(_)
                | TimelineItem::Compaction { .. }
                | TimelineItem::SubagentMessage { .. },
            ) => self.expand_tools,
            _ => false,
        }
    }

    pub fn toggle_item_expanded(&mut self, idx: usize, old_item_start: Option<usize>) {
        if idx >= self.timeline.len() {
            return;
        }
        let next = !self.is_item_expanded(idx);
        if let Some(slot) = self.item_expanded.get_mut(idx) {
            *slot = Some(next);
        }
        self.touch(idx);
        if let Some(old_item_start) = old_item_start {
            self.pending_timeline_anchor = Some(TimelineScrollAnchor {
                item_idx: idx,
                expanding: next,
                old_start: self.timeline_hit.visible_start,
                old_item_start,
            });
        }
        self.dirty = true;
    }

    fn active_step_index(&self) -> Option<usize> {
        if !self.busy {
            return None;
        }
        for (idx, item) in self.timeline.iter().enumerate().rev() {
            match item {
                TimelineItem::ToolCall(c) if c.is_running() => return Some(idx),
                TimelineItem::AssistantThought { .. } => return Some(idx),
                TimelineItem::AssistantMessage { .. } | TimelineItem::UserMessage { .. } => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.push_item(TimelineItem::SystemInfo {
            text: text.into(),
            is_error: false,
        });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push_item(TimelineItem::SystemInfo {
            text: text.into(),
            is_error: true,
        });
    }

    fn clear_timeline(&mut self) {
        if self.session_has_prompt {
            self.timeline_complete = false;
        }
        self.timeline.clear();
        self.item_turns.clear();
        self.item_revs.clear();
        self.item_expanded.clear();
        self.render_cache.clear();
        self.timeline_hit.spans.clear();
        self.clear_selection();
        self.pending_timeline_anchor = None;
        self.tool_index.clear();
        self.scroll_from_bottom = 0;
        self.last_total_lines = 0;
    }

    fn reset_session_state(&mut self, clear_timeline: bool) {
        if clear_timeline {
            self.clear_timeline();
            self.timeline_complete = true;
            self.terminals.clear();
            self.undo_log = UndoLog::default();
        }
        self.end_turn("cancelled");
        self.pending_rewind_context = None;
        self.sent_rewind_context = None;
        self.sent_prompt = None;
        self.opening = false;
        self.pending_session_overrides = None;
        self.session_id = None;
        self.session_title = None;
        self.modes = None;
        self.legacy_models = None;
        self.config_options.clear();
        self.plan.clear();
        self.plan_markdown = None;
        self.subagents.clear();
        self.usage = SessionUsageState::default();
        self.last_turn_duration = None;
        self.turn_gen = TurnGenTracker::default();
        self.last_turn_tps = None;
        self.pending_updates.clear();
        self.session_has_prompt = false;
    }

    pub fn toggle_auto_approve(&mut self) {
        self.auto_approve = !self.auto_approve;
        self.toast(
            if self.auto_approve {
                "Auto-approve ON — tool permissions are granted automatically"
            } else {
                "Auto-approve OFF"
            },
            false,
        );
    }

    /// Changes the preferences here and on disk, where another instance may have changed others.
    fn update_prefs(&mut self, change: impl Fn(&mut SavedPrefs)) {
        change(&mut self.prefs);
        self.store.update_prefs(change);
    }

    fn set_theme(&mut self, name: &str) {
        self.theme = Theme::by_name(name);
        let id = self.theme.id;
        self.update_prefs(|p| p.theme = Some(id.to_string()));
        self.render_epoch += 1;
        self.toast(format!("Theme → {}", self.theme.name), false);
    }

    fn toggle_sidebar(&mut self) {
        // The activity line is as wide as the terminal; it has no width before the first frame.
        let columns = self.timeline_hit.activity_rect.width;
        if (1..SIDEBAR_MIN_COLUMNS).contains(&columns) {
            self.toast(
                format!("The sidebar needs at least {SIDEBAR_MIN_COLUMNS} columns"),
                true,
            );
            return;
        }
        self.show_sidebar = !self.show_sidebar;
        let show = self.show_sidebar;
        self.update_prefs(|p| p.show_sidebar = Some(show));
    }

    fn toggle_thoughts(&mut self) {
        self.show_thoughts = !self.show_thoughts;
        for (item, exp) in self.timeline.iter().zip(self.item_expanded.iter_mut()) {
            if matches!(item, TimelineItem::AssistantThought { .. }) {
                *exp = None;
            }
        }
        let show = self.show_thoughts;
        self.update_prefs(|p| p.show_thoughts = Some(show));
        self.render_epoch = self.render_epoch.wrapping_add(1);
        self.toast(
            if self.show_thoughts {
                "Thinking expanded"
            } else {
                "Thinking collapsed"
            },
            false,
        );
    }

    fn toggle_expand(&mut self) {
        self.expand_tools = !self.expand_tools;
        for (item, exp) in self.timeline.iter().zip(self.item_expanded.iter_mut()) {
            if matches!(
                item,
                TimelineItem::ToolCall(_)
                    | TimelineItem::Compaction { .. }
                    | TimelineItem::SubagentMessage { .. }
            ) {
                *exp = None;
            }
        }
        let expand = self.expand_tools;
        self.update_prefs(|p| p.expand_tools = Some(expand));
        self.render_epoch = self.render_epoch.wrapping_add(1);
        self.toast(
            if self.expand_tools {
                "Tool details expanded"
            } else {
                "Tool details collapsed"
            },
            false,
        );
    }

    pub fn modified_files(&self) -> Vec<ModifiedFileSummary> {
        self.undo_log
            .changed_files()
            .into_iter()
            .map(|(path, (added, removed))| ModifiedFileSummary {
                path: self.rel_path(&path.to_string_lossy()),
                added,
                removed,
            })
            .collect()
    }

    pub fn tick(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
        let before = self.toasts.len();
        self.toasts.retain(|t| !t.is_expired());
        if before != self.toasts.len() {
            self.dirty = true;
        }
        if self.busy || self.opening || self.status == ConnectionStatus::Connecting {
            self.dirty = true;
        }
        if self
            .quit_armed_at
            .is_some_and(|t| t.elapsed() > Duration::from_millis(1500))
        {
            self.quit_armed_at = None;
            self.dirty = true;
        }
        if self.typing_guard.is_some() && !self.typing_guard_active() {
            self.typing_guard = None;
            self.dirty = true;
        }
    }

    pub fn scroll_up(&mut self, n: usize) {
        let max = self
            .last_total_lines
            .saturating_sub(self.last_timeline_height);
        self.scroll_from_bottom = (self.scroll_from_bottom + n).min(max);
    }

    pub fn scroll_down(&mut self, n: usize) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(n);
    }
}

/// Whether an item is a message that began a turn, as opposed to one sent into a running turn.
fn starts_turn(item: &TimelineItem) -> bool {
    matches!(item, TimelineItem::UserMessage { steered: false, .. })
}

pub fn short_id(id: &str) -> String {
    let clean: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    clean.chars().take(8).collect()
}

fn title_from_prompt(text: &str) -> String {
    let first = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut t: String = first.chars().take(60).collect();
    if first.chars().count() > 60 {
        t.push('…');
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn thoughts_and_tools_expand_independently() {
        let mut app = test_app();
        let thought = app.push_item(TimelineItem::AssistantThought {
            id: None,
            text: "Hm.\nMore".into(),
        });
        app.handle_key(ctrl('o'));
        assert!(!app.is_item_expanded(thought));
        app.handle_key(ctrl('t'));
        assert!(app.is_item_expanded(thought));
        app.handle_key(ctrl('t'));
        assert!(!app.is_item_expanded(thought));
        assert_eq!(app.toasts.last().unwrap().text, "Thinking collapsed");
    }

    #[test]
    fn a_hidden_sidebar_keeps_its_setting() {
        let mut app = test_app();
        app.handle_key(ctrl('b'));
        assert!(!app.show_sidebar);
        screen(&mut app, 80, 24);
        app.handle_key(ctrl('b'));
        assert!(!app.show_sidebar);
        assert!(app.toasts.last().unwrap().is_error);
        screen(&mut app, 120, 24);
        app.handle_key(ctrl('b'));
        assert!(app.show_sidebar);
    }

    #[test]
    fn the_reading_position_survives_bulk_toggles_and_resizing() {
        let mut app = test_app();
        app.show_sidebar = false;
        for i in 0..30 {
            app.push_item(TimelineItem::AssistantThought {
                id: None,
                text: "a longer line of thinking that wraps on narrow terminals\n".repeat(4),
            });
            app.push_item(TimelineItem::AssistantMessage {
                id: None,
                text: format!("ANSWER{i:02}"),
                timestamp: chrono::Local::now(),
            });
        }
        screen(&mut app, 120, 24);
        app.scroll_up(40);
        let first_answer = |rows: Vec<String>| {
            rows.iter()
                .find_map(|r| Some(r[r.find("ANSWER")?..][..8].to_string()))
                .expect("an answer")
        };
        let before = first_answer(screen(&mut app, 120, 24));
        app.handle_key(ctrl('t'));
        assert_eq!(first_answer(screen(&mut app, 120, 24)), before);
        assert_eq!(first_answer(screen(&mut app, 40, 24)), before);
        app.handle_key(ctrl('t'));
        assert_eq!(first_answer(screen(&mut app, 40, 24)), before);
    }
}
