//! ACP wire types.
//!
//! Decoding is as forgiving as the official schema: a malformed optional field counts as absent
//! and a malformed list item is skipped, so that one odd value does not cost a whole message.

use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

pub const PROTOCOL_VERSION: u32 = 1;

pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL_ERROR: i64 = -32603;
pub const ERR_AUTH_REQUIRED: i64 = -32000;
pub const ERR_RESOURCE_NOT_FOUND: i64 = -32002;
pub const ERR_REQUEST_CANCELLED: i64 = -32800;

/// Treats `null` and malformed values like an absent field.
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// Skips malformed items. `None` if the value is not a list.
fn lenient_opt_list<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let items: Option<Vec<Value>> = lenient(deserializer)?;
    Ok(items.map(|items| {
        items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect()
    }))
}

/// Skips malformed items. Empty if the value is not a list.
fn lenient_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    lenient_opt_list(deserializer).map(Option::unwrap_or_default)
}

/// Accepts `null` for the default value but still rejects malformed values.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Option::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// A capability that is announced as an object. `false` means the same as no capability.
fn capability<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Ok(Option::deserialize(deserializer)?.filter(|v| *v != Value::Bool(false)))
}

/// Accepts whole numbers that were written as a float or a string.
fn deserialize_optional_usize<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Value::deserialize(deserializer)? {
        Value::Number(n) => n.as_u64().map(|u| u as usize).or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f as usize)
        }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    String(String),
    Null,
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestId::Number(n) => write!(f, "{n}"),
            RequestId::String(s) => write!(f, "{s}"),
            RequestId::Null => write!(f, "null"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.user_message())
    }
}

impl std::error::Error for RpcError {}

impl RpcError {
    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: ERR_METHOD_NOT_FOUND,
            message: format!("Method not found: {method}"),
            data: Some(serde_json::json!({ "method": method })),
        }
    }

    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self {
            code: ERR_INVALID_PARAMS,
            message: msg.into(),
            data: None,
        }
    }

    pub fn internal_error(msg: impl Into<String>) -> Self {
        Self {
            code: ERR_INTERNAL_ERROR,
            message: msg.into(),
            data: None,
        }
    }

    pub fn request_cancelled() -> Self {
        Self {
            code: ERR_REQUEST_CANCELLED,
            message: "Request cancelled".to_string(),
            data: None,
        }
    }

    pub fn resource_not_found(uri: &str) -> Self {
        Self {
            code: ERR_RESOURCE_NOT_FOUND,
            message: format!("Resource not found: {uri}"),
            data: Some(serde_json::json!({ "uri": uri })),
        }
    }

    /// The message together with the detail that many agents put in `data`, where `message` is
    /// often just "Internal error".
    pub fn user_message(&self) -> String {
        let detail = self.data.as_ref().and_then(|d| {
            d.as_str().or_else(|| {
                ["details", "message", "error", "reason"]
                    .iter()
                    .find_map(|k| d.get(k)?.as_str())
            })
        });
        match detail.map(str::trim) {
            Some(d) if !d.is_empty() && !self.message.contains(d) => {
                format!("{}: {d}", self.message)
            }
            _ => self.message.clone(),
        }
    }

    pub fn is_auth_required(&self) -> bool {
        self.code == ERR_AUTH_REQUIRED
            || self.message.to_lowercase().contains("auth_required")
            || self
                .message
                .to_lowercase()
                .contains("authentication required")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Implementation {
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub version: String,
}

impl Implementation {
    pub fn display_name(&self) -> &str {
        self.title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&self.name)
    }
}

// ============================================================================
// Initialization & Capabilities
// ============================================================================

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
    #[serde(default, deserialize_with = "lenient")]
    pub agent_capabilities: AgentCapabilities,
    #[serde(default, deserialize_with = "lenient_list")]
    pub auth_methods: Vec<AuthMethod>,
    #[serde(default, deserialize_with = "lenient")]
    pub agent_info: Option<Implementation>,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

impl InitializeResponse {
    pub fn supports_steering(&self) -> bool {
        self.meta
            .as_ref()
            .and_then(|m| m.get("steering"))
            .and_then(|s| s.get("supported"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    #[serde(default, alias = "load_session", deserialize_with = "lenient")]
    pub load_session: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub prompt_capabilities: PromptCapabilities,
    #[serde(default, deserialize_with = "lenient")]
    pub mcp_capabilities: McpCapabilities,
    #[serde(default, deserialize_with = "lenient")]
    session_capabilities: SessionCapabilities,
    #[serde(default, deserialize_with = "lenient")]
    auth: AgentAuthCapabilities,
}

impl AgentCapabilities {
    pub fn supports_list_sessions(&self) -> bool {
        self.session_capabilities.list.is_some()
    }

    /// Whether an earlier session can be opened at all.
    pub fn can_open_sessions(&self) -> bool {
        self.load_session || self.supports_resume_session()
    }

    pub fn supports_resume_session(&self) -> bool {
        self.session_capabilities.resume.is_some()
    }

    pub fn supports_fork_session(&self) -> bool {
        self.session_capabilities.fork.is_some()
    }

    /// Whether `session/fork` can leave out everything after a given message. Agents without this
    /// extension ignore the message id and copy the whole conversation.
    pub fn supports_fork_at_message(&self) -> bool {
        self.session_capabilities
            .fork
            .as_ref()
            .is_some_and(|fork| fork.pointer("/_meta/jetbrains/air/fork").is_some())
    }

    pub fn supports_delete_session(&self) -> bool {
        self.session_capabilities.delete.is_some()
    }

    pub fn supports_close_session(&self) -> bool {
        self.session_capabilities.close.is_some()
    }

    pub fn supports_additional_directories(&self) -> bool {
        self.session_capabilities.additional_directories.is_some()
    }

    pub fn supports_logout(&self) -> bool {
        self.auth.logout.is_some()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCapabilities {
    #[serde(default, deserialize_with = "lenient")]
    pub image: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub embedded_context: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct McpCapabilities {
    #[serde(default, deserialize_with = "lenient")]
    pub http: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub sse: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionCapabilities {
    #[serde(default, deserialize_with = "capability")]
    list: Option<Value>,
    #[serde(default, deserialize_with = "capability")]
    delete: Option<Value>,
    #[serde(default, deserialize_with = "capability")]
    additional_directories: Option<Value>,
    #[serde(default, deserialize_with = "capability")]
    fork: Option<Value>,
    #[serde(default, deserialize_with = "capability")]
    resume: Option<Value>,
    #[serde(default, deserialize_with = "capability")]
    close: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct AgentAuthCapabilities {
    #[serde(default, deserialize_with = "capability")]
    logout: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: Option<String>,
    /// `"terminal"` for interactive CLI subcommand login, or omitted/`"agent"` for RPC `authenticate`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub args: Vec<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub env: HashMap<String, String>,
}

impl AuthMethod {
    pub fn is_terminal(&self) -> bool {
        self.kind.as_deref() == Some("terminal")
    }
}

// ============================================================================
// MCP Server Config
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvVariable {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HttpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum McpServer {
    Http {
        #[serde(rename = "type")]
        kind: String, // "http" or "sse"
        name: String,
        url: String,
        headers: Vec<HttpHeader>,
    },
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
        env: Vec<EnvVariable>,
    },
}

impl McpServer {
    pub fn name(&self) -> &str {
        match self {
            Self::Http { name, .. } | Self::Stdio { name, .. } => name,
        }
    }
}

// ============================================================================
// Session Lifecycle, Modes, Models & Config Options
// ============================================================================

/// Params of `session/new`, `session/load`, `session/resume` and `session/fork`.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSetupRequest {
    /// Absent for `session/new`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub cwd: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additional_directories: Vec<String>,
    pub mcp_servers: Vec<McpServer>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// Result of the methods that take a [`SessionSetupRequest`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSetupResponse {
    /// Present for `session/new` and `session/fork`.
    pub session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub modes: Option<SessionModeState>,
    #[serde(default, deserialize_with = "lenient")]
    pub models: Option<LegacySessionModels>,
    #[serde(default, deserialize_with = "lenient_opt_list")]
    pub config_options: Option<Vec<SessionConfigOption>>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSessionsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSessionsResponse {
    #[serde(default, deserialize_with = "lenient_list")]
    pub sessions: Vec<SessionInfo>,
    #[serde(default, deserialize_with = "lenient")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub session_id: String,
    pub cwd: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModeState {
    pub current_mode_id: String,
    #[serde(default, deserialize_with = "lenient_list")]
    pub available_modes: Vec<SessionMode>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionMode {
    pub id: String,
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: Option<String>,
}

/// Pre-ACP-1.4 `models` structure still emitted by many ACP agents (`claude-code-acp`, `codex-acp`, `cursor-acp`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacySessionModels {
    pub current_model_id: String,
    #[serde(default, deserialize_with = "lenient_list")]
    pub available_models: Vec<LegacyModelInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyModelInfo {
    pub model_id: String,
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigSelectOption {
    pub value: String,
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub group_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionConfigSelectGroup {
    pub name: String,
    #[serde(deserialize_with = "lenient_list")]
    pub options: Vec<SessionConfigSelectOption>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum RawSelectOptions {
    Flat(Vec<SessionConfigSelectOption>),
    Grouped(Vec<SessionConfigSelectGroup>),
}

impl Default for RawSelectOptions {
    fn default() -> Self {
        RawSelectOptions::Flat(Vec::new())
    }
}

impl RawSelectOptions {
    pub fn flatten(&self) -> Vec<SessionConfigSelectOption> {
        match self {
            RawSelectOptions::Flat(items) => items.clone(),
            RawSelectOptions::Grouped(groups) => {
                let mut out = Vec::new();
                for g in groups {
                    for opt in &g.options {
                        let mut cloned = opt.clone();
                        if cloned.group_name.is_none() {
                            cloned.group_name = Some(g.name.clone());
                        }
                        out.push(cloned);
                    }
                }
                out
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigOptionKind {
    #[default]
    Select,
    Boolean,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub category: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: ConfigOptionKind,
    /// String for select options, bool for boolean ones.
    #[serde(default)]
    pub current_value: Value,
    #[serde(default, deserialize_with = "lenient")]
    pub options: RawSelectOptions,
}

impl SessionConfigOption {
    pub fn is_boolean(&self) -> bool {
        self.kind == ConfigOptionKind::Boolean || self.current_value.is_boolean()
    }

    pub fn current_bool(&self) -> Option<bool> {
        match &self.current_value {
            Value::Bool(b) => Some(*b),
            Value::String(s) if s == "true" => Some(true),
            Value::String(s) if s == "false" => Some(false),
            _ => None,
        }
    }

    pub fn current_str(&self) -> String {
        match &self.current_value {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            other => other.to_string(),
        }
    }

    pub fn display_value(&self) -> String {
        if self.is_boolean() {
            if self.current_bool().unwrap_or(false) {
                "on".to_string()
            } else {
                "off".to_string()
            }
        } else {
            let cur = self.current_str();
            self.options
                .flatten()
                .into_iter()
                .find(|o| o.value == cur)
                .map(|o| o.name)
                .unwrap_or(cur)
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionConfigOptionResponse {
    #[serde(default, deserialize_with = "lenient_list")]
    pub config_options: Vec<SessionConfigOption>,
}

// ============================================================================
// Content Blocks & Prompts
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
    Audio {
        data: String,
        mime_type: String,
    },
    ResourceLink {
        uri: String,
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
    Resource {
        resource: EmbeddedResourceContents,
    },
    #[serde(other)]
    Unknown,
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text { text: text.into() }
    }

    pub fn as_display_text(&self) -> String {
        match self {
            ContentBlock::Text { text } => text.clone(),
            ContentBlock::Image { mime_type, uri, .. } => {
                if let Some(u) = uri {
                    format!("[Image: {u} ({mime_type})]")
                } else {
                    format!("[Image ({mime_type})]")
                }
            }
            ContentBlock::Audio { mime_type, .. } => format!("[Audio ({mime_type})]"),
            ContentBlock::ResourceLink { uri, name, .. } => format!("[Resource: {name} ({uri})]"),
            ContentBlock::Resource { resource } => {
                if let Some(text) = &resource.text {
                    text.clone()
                } else {
                    format!("[Embedded Resource: {}]", resource.uri)
                }
            }
            ContentBlock::Unknown => String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedResourceContents {
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResponse {
    #[serde(default = "default_stop_reason")]
    pub stop_reason: String,
    #[serde(default, deserialize_with = "lenient")]
    pub usage: Option<Usage>,
}

fn default_stop_reason() -> String {
    "end_turn".to_string()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default, deserialize_with = "lenient")]
    pub total_tokens: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub input_tokens: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub output_tokens: u64,
}

// ============================================================================
// Session Updates (Notifications from Agent)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNotification {
    pub session_id: String,
    pub update: SessionUpdate,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "sessionUpdate",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SessionUpdate {
    UserMessageChunk(ContentChunk),
    AgentMessageChunk(ContentChunk),
    AgentThoughtChunk(ContentChunk),
    ToolCall(ToolCallEvent),
    ToolCallUpdate(ToolCallUpdateEvent),
    Plan(PlanEvent),
    PlanUpdate(PlanUpdateEvent),
    PlanRemoved,
    AvailableCommandsUpdate {
        #[serde(default, deserialize_with = "lenient_list")]
        available_commands: Vec<AvailableCommand>,
    },
    CurrentModeUpdate {
        current_mode_id: String,
    },
    ConfigOptionUpdate {
        #[serde(default, deserialize_with = "lenient_list")]
        config_options: Vec<SessionConfigOption>,
    },
    SessionInfoUpdate(SessionInfoUpdateEvent),
    UsageUpdate(UsageUpdateEvent),
    Notice(NoticeEvent),
    CompactionUpdate(CompactionUpdateEvent),
    CompactionSummaryChunk {
        compaction_id: String,
        content: ContentBlock,
    },
    SubagentUpdate(SubagentUpdateEvent),
    SessionMessage(SessionMessageEvent),
    SessionMessageChunk(SessionMessageChunkEvent),
    #[serde(other)]
    Unknown,
}

impl SessionUpdate {
    /// Whether this adds to the conversation, as opposed to updating session settings or status.
    pub fn is_conversation(&self) -> bool {
        !matches!(
            self,
            Self::AvailableCommandsUpdate { .. }
                | Self::CurrentModeUpdate { .. }
                | Self::ConfigOptionUpdate { .. }
                | Self::SessionInfoUpdate(_)
                | Self::UsageUpdate(_)
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentChunk {
    pub content: ContentBlock,
    #[serde(default, deserialize_with = "lenient")]
    pub message_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallLocation {
    pub path: String,
    #[serde(default, deserialize_with = "deserialize_optional_usize")]
    pub line: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ToolCallContent {
    Content {
        content: ContentBlock,
    },
    Diff {
        path: String,
        #[serde(default, deserialize_with = "lenient")]
        old_text: Option<String>,
        #[serde(default)]
        new_text: String,
    },
    Terminal {
        terminal_id: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallEvent {
    pub tool_call_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "lenient_list")]
    pub content: Vec<ToolCallContent>,
    #[serde(default, deserialize_with = "lenient_list")]
    pub locations: Vec<ToolCallLocation>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdateEvent {
    pub tool_call_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "lenient_opt_list")]
    pub content: Option<Vec<ToolCallContent>>,
    #[serde(default, deserialize_with = "lenient_opt_list")]
    pub locations: Option<Vec<ToolCallLocation>>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    pub content: String,
    #[serde(default = "default_pending_status")]
    pub status: String,
}

fn default_pending_status() -> String {
    "pending".to_string()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEvent {
    #[serde(default, deserialize_with = "lenient_list")]
    pub entries: Vec<PlanEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUpdateEvent {
    pub plan: PlanUpdateContent,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PlanUpdateContent {
    Items {
        #[serde(default, deserialize_with = "lenient_list")]
        entries: Vec<PlanEntry>,
    },
    File {
        uri: String,
    },
    Markdown {
        content: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableCommand {
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: String,
    #[serde(default, deserialize_with = "lenient")]
    pub input: Option<AvailableCommandInput>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableCommandInput {
    #[serde(default, deserialize_with = "lenient")]
    pub hint: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfoUpdateEvent {
    #[serde(default, deserialize_with = "lenient")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cost {
    #[serde(default, deserialize_with = "lenient")]
    pub amount: f64,
    #[serde(default = "default_usd")]
    pub currency: String,
}

fn default_usd() -> String {
    "USD".to_string()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageUpdateEvent {
    #[serde(default, deserialize_with = "lenient")]
    pub used: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub size: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub cost: Option<Cost>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeEvent {
    #[serde(default = "default_info_severity")]
    pub severity: String,
    pub title: String,
    #[serde(default, deserialize_with = "lenient")]
    pub description: Option<String>,
}

fn default_info_severity() -> String {
    "info".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionUpdateEvent {
    pub compaction_id: String,
    pub status: String,
    #[serde(default, deserialize_with = "lenient_opt_list")]
    pub summary: Option<Vec<ContentBlock>>,
    #[serde(default, deserialize_with = "lenient")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentUpdateEvent {
    pub session_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub description: Option<String>,
    pub state: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessageEvent {
    pub message_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub sender_session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub recipient_session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_opt_list")]
    pub content: Option<Vec<ContentBlock>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessageChunkEvent {
    pub message_id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub sender_session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub recipient_session_id: Option<String>,
    pub content: ContentBlock,
}

// ============================================================================
// Client-side Requests (Sent by Agent to TUI Client)
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    /// `"allow_once"`, `"allow_always"`, `"reject_once"`, `"reject_always"`
    pub kind: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionRequest {
    pub session_id: String,
    pub tool_call: ToolCallUpdateEvent,
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "outcome",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RequestPermissionOutcome {
    Cancelled,
    Selected { option_id: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionResponse {
    pub outcome: RequestPermissionOutcome,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadTextFileRequest {
    #[allow(dead_code)]
    pub session_id: String,
    pub path: String,
    #[serde(default, deserialize_with = "deserialize_optional_usize")]
    pub line: Option<usize>,
    #[serde(default, deserialize_with = "deserialize_optional_usize")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadTextFileResponse {
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteTextFileRequest {
    #[allow(dead_code)]
    pub session_id: String,
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteTextFileResponse {}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTerminalRequest {
    #[allow(dead_code)]
    pub session_id: String,
    pub command: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub args: Vec<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub env: Vec<EnvVariable>,
    pub cwd: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_usize")]
    pub output_byte_limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTerminalResponse {
    pub terminal_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalIdRequest {
    #[allow(dead_code)]
    pub session_id: String,
    pub terminal_id: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalExitStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOutputResponse {
    pub output: String,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<TerminalExitStatus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateElicitationRequest {
    #[serde(default)]
    pub mode: String, // "form" or "url"
    pub message: String,
    pub session_id: Option<String>,
    pub url: Option<String>,
    #[serde(rename = "requestedSchema", alias = "schema")]
    pub schema: Option<ElicitationSchema>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationSchema {
    #[serde(default)]
    pub properties: Map<String, Value>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub required: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateElicitationResponse {
    /// `"accept"`, `"decline"`, or `"cancel"`
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<HashMap<String, Value>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode<T: DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn malformed_parts_of_an_update_do_not_cost_the_rest() {
        let update = decode(json!({
            "sessionUpdate": "tool_call", "toolCallId": "t", "title": "Read", "kind": null,
            "content": [
                { "type": "content", "content": { "type": "image", "data": "x" } },
                { "type": "diff", "path": "/a", "oldText": null, "newText": "n" },
            ],
            "locations": null,
        }));
        let SessionUpdate::ToolCall(call) = update else {
            panic!("unexpected {update:?}");
        };
        assert_eq!((call.title.as_str(), call.kind), ("Read", None));
        assert!(matches!(call.content[..], [ToolCallContent::Diff { .. }]));
        assert!(call.locations.is_empty());

        let update = decode(json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{ "name": "a", "description": null }, { "description": "?" }],
        }));
        let SessionUpdate::AvailableCommandsUpdate { available_commands } = update else {
            panic!("unexpected {update:?}");
        };
        assert_eq!(available_commands.len(), 1);
        assert_eq!(available_commands[0].name, "a");
    }

    #[test]
    fn null_in_a_tool_update_means_unchanged() {
        let update: ToolCallUpdateEvent =
            decode(json!({ "toolCallId": "t", "content": null, "locations": [] }));
        assert!(update.content.is_none());
        assert!(update.locations.is_some_and(|l| l.is_empty()));
    }

    #[test]
    fn an_update_without_its_required_fields_is_an_error() {
        for update in [
            json!({ "sessionUpdate": "tool_call" }),
            json!({ "sessionUpdate": "current_mode_update" }),
            json!({}),
        ] {
            assert!(serde_json::from_value::<SessionUpdate>(update).is_err());
        }
        assert!(matches!(
            decode(json!({ "sessionUpdate": "plan_removed", "planId": "p" })),
            SessionUpdate::PlanRemoved
        ));
    }

    #[test]
    fn a_session_opens_despite_unknown_settings() {
        let setup: SessionSetupResponse = decode(json!({
            "sessionId": "s",
            "modes": { "currentModeId": "a", "availableModes": null },
            "models": { "availableModels": 3 },
            "configOptions": [
                { "id": "range", "name": "Range", "type": "slider", "options": { "max": 3 } },
                { "id": "on", "name": "On", "type": "boolean", "currentValue": true },
            ],
        }));
        assert!(setup.modes.unwrap().available_modes.is_empty());
        assert!(setup.models.is_none());
        let options = setup.config_options.unwrap();
        assert_eq!(options.len(), 1);
        assert!(options[0].is_boolean());
    }

    #[test]
    fn capabilities_are_objects() {
        let init: InitializeResponse = decode(json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": null,
                "promptCapabilities": { "image": true, "embeddedContext": "?" },
                "sessionCapabilities": { "list": {}, "fork": null, "close": false },
            },
            "authMethods": [{ "id": "no-name" }, { "id": "a", "name": "A", "args": null }],
        }));
        let caps = init.agent_capabilities;
        assert!(caps.supports_list_sessions());
        assert!(!caps.supports_fork_session() && !caps.supports_close_session());
        assert!(caps.prompt_capabilities.image && !caps.load_session);
        assert_eq!(init.auth_methods.len(), 1);
    }

    #[test]
    fn form_fields_keep_their_order() {
        let request: CreateElicitationRequest = decode(json!({
            "mode": "form", "message": "?", "sessionId": "s",
            "requestedSchema": {
                "type": "object",
                "properties": { "name": {}, "email": {}, "address": {} },
                "required": null,
            },
        }));
        let schema = request.schema.unwrap();
        assert!(schema.required.is_empty());
        let names: Vec<&String> = schema.properties.keys().collect();
        assert_eq!(names, ["name", "email", "address"]);
    }
}
