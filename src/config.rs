use crate::acp::client::AgentSpawnSpec;
use crate::acp::types::{EnvVariable, HttpHeader, McpServer};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
struct AcpJson {
    #[serde(default)]
    agent_servers: Map<String, Value>,
    #[serde(default)]
    mcp_servers: Vec<Value>,
}

/// One entry of `agent_servers` in a JetBrains / Zed style `acp.json`.
#[derive(Debug, Deserialize)]
struct AgentServerEntry {
    command: String,
    #[serde(default)]
    args: Vec<Scalar>,
    #[serde(default)]
    env: HashMap<String, Scalar>,
    #[serde(default)]
    default_config_options: Map<String, Value>,
    default_mode: Option<String>,
    default_model: Option<String>,
    #[serde(default)]
    mcp_servers: Vec<Value>,
}

/// An entry of `mcp_servers`: the ACP wire format, plus `env` / `headers` as plain objects.
#[derive(Debug, Deserialize)]
struct McpServerEntry {
    name: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<Scalar>,
    #[serde(default)]
    env: NamedValues,
    url: Option<String>,
    #[serde(default)]
    headers: NamedValues,
}

/// A string that may also be written as a number or boolean, like `"PORT": 3000`.
#[derive(Debug, Deserialize)]
#[serde(untagged, expecting = "expected a string, number or boolean")]
enum Scalar {
    String(String),
    Number(serde_json::Number),
    Bool(bool),
}

impl From<Scalar> for String {
    fn from(value: Scalar) -> Self {
        match value {
            Scalar::String(s) => s,
            Scalar::Number(n) => n.to_string(),
            Scalar::Bool(b) => b.to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(
    untagged,
    expecting = "`env` and `headers` must be an object of strings or a list of {name, value} pairs"
)]
enum NamedValues {
    Object(BTreeMap<String, Scalar>),
    List(Vec<NamedValue>),
}

#[derive(Debug, Deserialize)]
struct NamedValue {
    name: String,
    value: Scalar,
}

impl Default for NamedValues {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

impl NamedValues {
    /// Converts every name and value with `make`.
    fn map<T>(self, make: impl Fn(String, String) -> T) -> Vec<T> {
        match self {
            Self::Object(map) => map.into_iter().map(|(k, v)| make(k, v.into())).collect(),
            Self::List(list) => list
                .into_iter()
                .map(|v| make(v.name, v.value.into()))
                .collect(),
        }
    }
}

/// The usable content of an `acp.json`.
#[derive(Debug)]
pub struct AcpConfig {
    pub path: PathBuf,
    /// Never empty.
    pub agents: Vec<ResolvedAgentProfile>,
    /// Entries that were skipped, and why.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedAgentProfile {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub available: bool,
    /// Session config option values to start with, including `mode` and `model`.
    pub default_config_options: Map<String, Value>,
    pub mcp_servers: Vec<McpServer>,
}

impl ResolvedAgentProfile {
    pub fn to_spawn_spec(&self, cwd: PathBuf, instance: u64) -> AgentSpawnSpec {
        AgentSpawnSpec {
            instance,
            label: self.id.clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
            cwd,
        }
    }

    pub fn command_line_display(&self) -> String {
        if self.args.is_empty() {
            self.command.clone()
        } else {
            format!("{} {}", self.command, self.args.join(" "))
        }
    }
}

pub fn data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("ACP_TUI_DATA_DIR")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("acp-tui")
}

/// Finds an executable in `path_var`, or in the `PATH` of this process.
pub fn find_binary_in_path(bin: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let p = Path::new(bin);
    if p.components().count() > 1 {
        return is_executable(p).then(|| p.to_path_buf());
    }
    let path_var = path_var
        .map(OsStr::to_os_string)
        .or_else(|| std::env::var_os("PATH"))?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(bin))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    let has_permission = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let has_permission = true;
    meta.is_file() && has_permission
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

/// Candidate `acp.json` locations, in lookup order.
fn acp_json_candidates(explicit: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = explicit {
        out.push(p.to_path_buf());
        return out;
    }
    if let Ok(env) = std::env::var("ACP_TUI_ACP_JSON")
        && !env.trim().is_empty()
    {
        out.push(expand_tilde(&env));
    }
    if let Some(cfg) = dirs::config_dir() {
        out.push(cfg.join("acp-tui").join("acp.json"));
    }
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".jetbrains").join("acp.json"));
    }
    out
}

fn expand_tilde_string(raw: &str) -> String {
    expand_tilde(raw).to_string_lossy().into_owned()
}

fn parse_mcp_server(value: &Value) -> Result<McpServer> {
    let entry = McpServerEntry::deserialize(value)?;
    match entry.kind.as_deref().unwrap_or("stdio") {
        "stdio" => Ok(McpServer::Stdio {
            name: entry.name,
            command: expand_tilde_string(&entry.command.context("missing field `command`")?),
            args: entry.args.into_iter().map(String::from).collect(),
            env: entry.env.map(|name, value| EnvVariable { name, value }),
        }),
        kind @ ("http" | "sse") => Ok(McpServer::Http {
            kind: kind.to_string(),
            name: entry.name,
            url: entry.url.context("missing field `url`")?,
            headers: entry.headers.map(|name, value| HttpHeader { name, value }),
        }),
        other => bail!("unknown type \"{other}\", expected stdio, http or sse"),
    }
}

/// Parses the valid entries and adds a warning for each of the others.
fn parse_mcp_servers(
    entries: &[Value],
    section: &str,
    warnings: &mut Vec<String>,
) -> Vec<McpServer> {
    let mut servers = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        match parse_mcp_server(entry) {
            Ok(server) => servers.push(server),
            Err(e) => {
                let name = match entry.get("name").and_then(Value::as_str) {
                    Some(name) => format!("\"{name}\""),
                    None => format!("#{}", i + 1),
                };
                warnings.push(format!("Skipped MCP server {name} in {section}: {e}"));
            }
        }
    }
    servers
}

/// `base_dir` is where relative paths to agent commands start.
fn parse_agent(
    id: &str,
    value: &Value,
    base_dir: &Path,
    global_mcp: &[McpServer],
    warnings: &mut Vec<String>,
) -> Result<ResolvedAgentProfile> {
    let entry = AgentServerEntry::deserialize(value)?;
    let mut command = expand_tilde(&entry.command);
    // A bare name is looked up in PATH when the agent is started.
    if command.components().count() > 1 {
        command = base_dir.join(command);
    }
    let command = command.to_string_lossy().into_owned();
    let env: HashMap<String, String> = entry
        .env
        .into_iter()
        .map(|(name, value)| (name, value.into()))
        .collect();

    let mut default_config_options = entry.default_config_options;
    for (key, value) in [("mode", entry.default_mode), ("model", entry.default_model)] {
        if let Some(value) = value {
            default_config_options
                .entry(key)
                .or_insert(Value::String(value));
        }
    }
    let mut mcp_servers = global_mcp.to_vec();
    mcp_servers.extend(parse_mcp_servers(
        &entry.mcp_servers,
        &format!("agent \"{id}\""),
        warnings,
    ));
    Ok(ResolvedAgentProfile {
        id: id.to_string(),
        available: find_binary_in_path(&command, env.get("PATH").map(OsStr::new)).is_some(),
        command,
        args: entry
            .args
            .into_iter()
            .map(|arg| expand_tilde_string(&String::from(arg)))
            .collect(),
        env,
        default_config_options,
        mcp_servers,
    })
}

/// Loads the agents from the first `acp.json` that exists. Invalid entries only cause warnings.
pub fn load_agents(explicit: Option<&Path>) -> Result<AcpConfig> {
    let candidates = acp_json_candidates(explicit);
    let Some(path) = candidates.iter().find(|p| p.is_file()).cloned() else {
        let list = candidates
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        bail!(
            "No acp.json found. Looked in:\n{list}\n\nCreate one, for example:\n{EXAMPLE_ACP_JSON}"
        );
    };
    let raw =
        fs::read_to_string(&path).with_context(|| format!("Cannot read {}", path.display()))?;
    let parsed: AcpJson = serde_json::from_str(&raw)
        .with_context(|| format!("Invalid JSON in {}", path.display()))?;
    let absolute = std::path::absolute(&path)?;
    let base_dir = absolute.parent().unwrap_or(Path::new("/"));

    let mut warnings = Vec::new();
    let global_mcp = parse_mcp_servers(&parsed.mcp_servers, "mcp_servers", &mut warnings);
    let mut agents = Vec::new();
    for (id, value) in &parsed.agent_servers {
        match parse_agent(id, value, base_dir, &global_mcp, &mut warnings) {
            Ok(agent) => agents.push(agent),
            Err(e) => warnings.push(format!("Skipped agent \"{id}\": {e}")),
        }
    }
    if agents.is_empty() {
        let mut message = format!("{} has no usable agent_servers entries.", path.display());
        for warning in &warnings {
            message.push_str(&format!("\n  {warning}"));
        }
        bail!("{message}\n\nExample:\n{EXAMPLE_ACP_JSON}");
    }
    Ok(AcpConfig {
        path,
        agents,
        warnings,
    })
}

const EXAMPLE_ACP_JSON: &str = r#"{
  "agent_servers": {
    "Cursor": {
      "command": "/usr/local/bin/cursor-acp",
      "args": [],
      "env": {},
      "default_config_options": { "mode": "auto-review" }
    },
    "Claude": {
      "command": "npx",
      "args": ["-y", "@zed-industries/claude-agent-acp"]
    }
  }
}"#;

// ============================================================================
// Persistent Local State (History, Session Index, UI Preferences)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedPrefs {
    pub theme: Option<String>,
    pub show_sidebar: Option<bool>,
    pub show_thoughts: Option<bool>,
    pub expand_tools: Option<bool>,
    pub last_agent_id: Option<String>,
    #[serde(default)]
    pub last_mode_by_agent: HashMap<String, String>,
    #[serde(default)]
    pub last_model_by_agent: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalSessionRecord {
    pub agent_id: String,
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: String,
}

const PREFS_FILE: &str = "prefs.json";
const HISTORY_FILE: &str = "history.json";
const SESSIONS_FILE: &str = "sessions.json";
const MAX_HISTORY: usize = 500;
const MAX_SESSIONS: usize = 200;
/// Title of session records without one.
const UNTITLED: &str = "New Session";

/// State files that all running instances share.
///
/// Saving is best effort: the app works without it, so errors are ignored.
#[derive(Debug, Clone)]
pub struct AppStateStore {
    base_dir: PathBuf,
}

impl AppStateStore {
    pub fn new() -> Self {
        Self::at(data_dir())
    }

    pub fn at(base_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&base_dir);
        Self { base_dir }
    }

    fn load<T: DeserializeOwned + Default>(&self, file: &str) -> T {
        read_json(&self.base_dir.join(file)).unwrap_or_default()
    }

    /// Applies `change` to the current content of a file, which another instance may have saved.
    fn update<T>(&self, file: &str, change: impl FnOnce(&mut T)) -> io::Result<()>
    where
        T: DeserializeOwned + Serialize + Default,
    {
        // A separate file, because renaming would replace a lock on the state file itself.
        let lock = File::create(self.base_dir.join("state.lock"))?;
        // Some file systems have no locks. Saving without one is better than not saving.
        let _ = lock.lock();

        let path = self.base_dir.join(file);
        let mut state = match read_json(&path) {
            Ok(state) => state,
            Err(e) => {
                match e.kind() {
                    io::ErrorKind::NotFound => {}
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
                        fs::rename(&path, path.with_extension("json.corrupt"))?;
                    }
                    _ => return Err(e),
                }
                T::default()
            }
        };
        change(&mut state);

        // Written in full before it replaces the file, so that a crash cannot truncate it.
        let temp = path.with_extension("json.tmp");
        fs::write(&temp, serde_json::to_string_pretty(&state)?)?;
        fs::rename(&temp, &path)
    }

    pub fn load_prefs(&self) -> SavedPrefs {
        self.load(PREFS_FILE)
    }

    pub fn update_prefs(&self, change: impl FnOnce(&mut SavedPrefs)) {
        let _ = self.update(PREFS_FILE, change);
    }

    pub fn load_history(&self) -> Vec<String> {
        self.load(HISTORY_FILE)
    }

    pub fn append_history(&self, prompt: &str) {
        let prompt = prompt.trim();
        let _ = self.update(HISTORY_FILE, |history: &mut Vec<String>| {
            if history.last().map(String::as_str) != Some(prompt) {
                history.push(prompt.to_string());
            }
            history.drain(..history.len().saturating_sub(MAX_HISTORY));
        });
    }

    pub fn load_session_records(&self) -> Vec<LocalSessionRecord> {
        self.load(SESSIONS_FILE)
    }

    /// An empty `title` keeps the title that is already stored.
    pub fn upsert_session_record(&self, agent_id: &str, session_id: &str, cwd: &str, title: &str) {
        let _ = self.update(SESSIONS_FILE, |records: &mut Vec<LocalSessionRecord>| {
            let old = records
                .iter()
                .position(|r| r.agent_id == agent_id && r.session_id == session_id)
                .map(|i| records.remove(i));
            let title = if title.trim().is_empty() {
                old.map_or_else(|| UNTITLED.to_string(), |r| r.title)
            } else {
                title.to_string()
            };
            records.insert(
                0,
                LocalSessionRecord {
                    agent_id: agent_id.to_string(),
                    session_id: session_id.to_string(),
                    cwd: cwd.to_string(),
                    title,
                    updated_at: Utc::now().to_rfc3339(),
                },
            );
            records.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            records.truncate(MAX_SESSIONS);
        });
    }

    pub fn session_title(&self, agent_id: &str, session_id: &str) -> Option<String> {
        self.load_session_records()
            .into_iter()
            .find(|r| r.agent_id == agent_id && r.session_id == session_id)
            .map(|r| r.title)
            .filter(|title| title != UNTITLED)
    }

    pub fn remove_session_record(&self, agent_id: &str, session_id: &str) {
        let _ = self.update(SESSIONS_FILE, |records: &mut Vec<LocalSessionRecord>| {
            records.retain(|r| r.agent_id != agent_id || r.session_id != session_id);
        });
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(json: &str) -> (tempfile::TempDir, Result<AcpConfig>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acp.json");
        fs::write(&path, json).unwrap();
        let config = load_agents(Some(&path));
        (dir, config)
    }

    #[test]
    fn invalid_entries_are_skipped_with_a_warning() {
        let (_dir, config) = load(
            r#"{
              "mcp_servers": [{"name": "web", "type": "streamable-http", "url": "http://x"}],
              "agent_servers": {
                "Registry": {"type": "registry"},
                "Good": {
                  "command": "agent", "args": ["-p", 1], "env": {"PORT": 3000, "DEBUG": true},
                  "mcp_servers": [
                    {"name": "db", "command": "db", "args": ["--port", 5], "env": {"N": 1}},
                    {"name": "typo", "comand": "x"},
                    {"name": "api", "type": "http", "url": "http://y",
                     "headers": [{"name": "A", "value": "b"}]}
                  ]
                }
              }
            }"#,
        );
        let config = config.unwrap();
        assert_eq!(
            config.warnings,
            [
                "Skipped MCP server \"web\" in mcp_servers: \
                 unknown type \"streamable-http\", expected stdio, http or sse",
                "Skipped agent \"Registry\": missing field `command`",
                "Skipped MCP server \"typo\" in agent \"Good\": missing field `command`",
            ]
        );
        let [agent] = &config.agents[..] else {
            panic!("one agent expected");
        };
        assert_eq!(agent.args, ["-p", "1"]);
        assert_eq!(agent.env["PORT"], "3000");
        assert_eq!(agent.env["DEBUG"], "true");
        assert_eq!(
            serde_json::to_value(&agent.mcp_servers).unwrap(),
            serde_json::json!([
                {"name": "db", "command": "db", "args": ["--port", "5"],
                 "env": [{"name": "N", "value": "1"}]},
                {"type": "http", "name": "api", "url": "http://y",
                 "headers": [{"name": "A", "value": "b"}]},
            ])
        );
    }

    #[test]
    fn a_config_without_usable_agents_says_why() {
        let (_dir, config) = load(r#"{"agent_servers": {"A": {"type": "registry"}}}"#);
        let error = config.unwrap_err().to_string();
        assert!(error.contains("Skipped agent \"A\""), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn availability_matches_what_can_be_started() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, config) = load(
            r#"{"agent_servers": {
              "relative": {"command": "./bin/tool"},
              "not executable": {"command": "./acp.json"},
              "in PATH of env": {"command": "tool", "env": {"PATH": "BIN"}},
              "not in PATH": {"command": "tool"}
            }}"#,
        );
        drop(config);
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::write(bin.join("tool"), "").unwrap();
        fs::set_permissions(bin.join("tool"), fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("acp.json");
        let json = fs::read_to_string(&path).unwrap();
        fs::write(&path, json.replace("BIN", bin.to_str().unwrap())).unwrap();

        let agents = load_agents(Some(&path)).unwrap().agents;
        let available: Vec<bool> = agents.iter().map(|a| a.available).collect();
        assert_eq!(available, [true, false, true, false]);
        assert!(Path::new(&agents[0].command).is_absolute());
        assert_eq!(agents[2].command, "tool");
    }

    #[test]
    fn instances_keep_what_others_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = || AppStateStore::at(dir.path().to_path_buf());
        let (a, b) = (store(), store());
        a.append_history("one");
        b.append_history(" two\n");
        b.append_history("two");
        a.append_history("three");
        assert_eq!(store().load_history(), ["one", "two", "three"]);

        a.update_prefs(|p| p.theme = Some("nord".into()));
        b.update_prefs(|p| p.show_sidebar = Some(false));
        let prefs = store().load_prefs();
        assert_eq!(prefs.theme.as_deref(), Some("nord"));
        assert_eq!(prefs.show_sidebar, Some(false));

        a.upsert_session_record("x", "s1", "/a", "Title");
        b.upsert_session_record("x", "s2", "/a", "");
        a.upsert_session_record("x", "s1", "/a", "");
        let titles: Vec<String> = store()
            .load_session_records()
            .into_iter()
            .map(|r| r.title)
            .collect();
        assert_eq!(titles, ["Title", "New Session"]);
        a.remove_session_record("x", "s1");
        assert_eq!(store().load_session_records().len(), 1);
    }

    #[test]
    fn history_keeps_the_latest_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStateStore::at(dir.path().to_path_buf());
        let full: Vec<String> = (0..MAX_HISTORY).map(|i| i.to_string()).collect();
        fs::write(
            dir.path().join(HISTORY_FILE),
            serde_json::to_string(&full).unwrap(),
        )
        .unwrap();
        store.append_history("new");
        let history = store.load_history();
        assert_eq!(history.len(), MAX_HISTORY);
        assert_eq!(
            (history[0].as_str(), history[MAX_HISTORY - 1].as_str()),
            ("1", "new")
        );
    }

    #[test]
    fn a_corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStateStore::at(dir.path().to_path_buf());
        fs::write(dir.path().join(HISTORY_FILE), r#"["old", "trunc"#).unwrap();
        assert!(store.load_history().is_empty());
        store.append_history("new");
        assert_eq!(store.load_history(), ["new"]);
        let kept = fs::read_to_string(dir.path().join("history.json.corrupt")).unwrap();
        assert!(kept.contains("old"));
    }
}
