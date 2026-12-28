use crate::acp::fs_handler::{FileWriteRecord, handle_read_text_file, handle_write_text_file};
use crate::acp::process;
use crate::acp::terminal_mgr::{TerminalManager, TerminalSnapshot};
use crate::acp::types::*;
use anyhow::{Context, Result};
use chrono::Local;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
pub enum RpcDirection {
    Outgoing,
    Incoming,
    Stderr,
}

#[derive(Debug, Clone)]
pub struct RpcLogEntry {
    pub timestamp: String,
    pub direction: RpcDirection,
    pub summary: String,
    pub payload: String,
}

#[derive(Debug)]
pub struct PendingPermission {
    pub request: RequestPermissionRequest,
    pub responder: oneshot::Sender<RequestPermissionResponse>,
}

#[derive(Debug)]
pub struct PendingElicitation {
    pub request: CreateElicitationRequest,
    pub responder: oneshot::Sender<CreateElicitationResponse>,
}

/// An event together with the connection it came from. A connection that was replaced can still
/// deliver events for a while, and the app has to be able to tell those apart.
#[derive(Debug)]
pub struct AgentEvent {
    pub instance: u64,
    pub event: AcpEvent,
}

#[derive(Debug)]
pub enum AcpEvent {
    SessionUpdate(SessionNotification),
    PermissionRequest(PendingPermission),
    ElicitationRequest(PendingElicitation),
    ElicitationComplete {
        elicitation_id: String,
    },
    /// The agent withdrew a request. If it was waiting for the user, its responder is closed.
    RequestCancelled,
    TerminalUpdated(TerminalSnapshot),
    FileWritten(FileWriteRecord),
    ExtNotification {
        method: String,
        params: Value,
    },
    RpcLog(RpcLogEntry),
    StderrLine(String),
    Disconnected {
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct AgentSpawnSpec {
    /// Connection generation, echoed in every [`AgentEvent`].
    pub instance: u64,
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: PathBuf,
}

#[derive(Clone)]
pub struct AcpClientHandle {
    inner: Arc<AcpClientInner>,
}

type PendingMap = HashMap<RequestId, oneshot::Sender<Result<Value, RpcError>>>;

/// How long an agent that closed its output gets to exit and to finish writing to stderr.
const EXIT_GRACE: Duration = Duration::from_millis(300);

struct AcpClientInner {
    spec: AgentSpawnSpec,
    stdin_tx: mpsc::UnboundedSender<String>,
    /// Requests waiting for a response, or why the connection ended.
    pending: Mutex<Result<PendingMap, String>>,
    /// Requests from the agent that are being handled, to be able to cancel them.
    handling: Mutex<HashMap<RequestId, oneshot::Sender<()>>>,
    next_id: AtomicI64,
    terminal_mgr: TerminalManager,
    child: tokio::sync::Mutex<Option<Child>>,
    events: EventSender,
}

/// Sends events tagged with their connection.
#[derive(Clone)]
struct EventSender {
    instance: u64,
    tx: mpsc::UnboundedSender<AgentEvent>,
}

impl EventSender {
    fn send(&self, event: AcpEvent) {
        let _ = self.tx.send(AgentEvent {
            instance: self.instance,
            event,
        });
    }

    fn log(&self, direction: RpcDirection, summary: impl Into<String>, payload: &str) {
        self.send(AcpEvent::RpcLog(RpcLogEntry {
            timestamp: Local::now().format("%H:%M:%S%.3f").to_string(),
            direction,
            summary: summary.into(),
            payload: truncate_log_payload(payload, MAX_LOG_PAYLOAD_CHARS),
        }));
    }
}

impl AcpClientInner {
    fn pending(&self) -> MutexGuard<'_, Result<PendingMap, String>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn handling(&self) -> MutexGuard<'_, HashMap<RequestId, oneshot::Sender<()>>> {
        self.handling.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Says how the agent ended after it closed its output.
    async fn exit_reason(&self) -> String {
        let mut child = self.child.lock().await;
        if let Some(child) = child.as_mut() {
            let pid = child.id();
            if let Ok(Ok(status)) = tokio::time::timeout(EXIT_GRACE, child.wait()).await {
                // Descendants of a wrapper such as `npx` may still hold stderr open.
                process::kill_leftover_group(pid);
                return format!("it exited ({status})");
            }
        }
        "it closed its output".to_string()
    }
}

const MAX_LOG_PAYLOAD_CHARS: usize = 600;

fn truncate_log_payload(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        None => s.to_string(),
        Some((cut, _)) => format!("{}… ({} bytes)", &s[..cut], s.len()),
    }
}

/// Decodes the params of an agent request.
fn decode<T: DeserializeOwned>(method: &str, params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|e| RpcError::invalid_params(format!("Invalid {method}: {e}")))
}

fn closed_error(reason: &str) -> RpcError {
    RpcError::internal_error(format!("The connection to the agent is closed: {reason}"))
}

fn encode<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::internal_error(e.to_string()))
}

impl AcpClientHandle {
    /// Starts the agent process and the tasks that speak newline-delimited JSON-RPC with it.
    pub fn spawn(spec: AgentSpawnSpec, tx: mpsc::UnboundedSender<AgentEvent>) -> Result<Self> {
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .envs(&spec.env)
            .current_dir(&spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        process::isolate_group(&mut cmd);

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "Failed to launch ACP agent '{}' ({} {})",
                spec.label,
                spec.command,
                spec.args.join(" ")
            )
        })?;
        let mut stdin = child.stdin.take().context("Failed to open agent stdin")?;
        let stdout = child.stdout.take().context("Failed to open agent stdout")?;
        let stderr = child.stderr.take().context("Failed to open agent stderr")?;

        let events = EventSender {
            instance: spec.instance,
            tx,
        };
        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        let (term_tx, mut term_rx) = mpsc::unbounded_channel::<TerminalSnapshot>();
        let inner = Arc::new(AcpClientInner {
            stdin_tx,
            pending: Mutex::new(Ok(HashMap::new())),
            handling: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(1),
            terminal_mgr: TerminalManager::new(spec.cwd.clone(), term_tx),
            child: tokio::sync::Mutex::new(Some(child)),
            events: events.clone(),
            spec,
        });

        let term_events = events.clone();
        tokio::spawn(async move {
            while let Some(snap) = term_rx.recv().await {
                term_events.send(AcpEvent::TerminalUpdated(snap));
            }
        });

        tokio::spawn(async move {
            while let Some(mut line) = stdin_rx.recv().await {
                line.push('\n');
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::new();
            while let Ok(1..) = reader.read_until(b'\n', &mut buf).await {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if !line.is_empty() {
                    events.log(RpcDirection::Stderr, "stderr", &line);
                    events.send(AcpEvent::StderrLine(line));
                }
            }
        });

        tokio::spawn(Self::read_messages(inner.clone(), stdout, stderr_task));
        Ok(Self { inner })
    }

    async fn read_messages(
        inner: Arc<AcpClientInner>,
        stdout: ChildStdout,
        stderr_task: JoinHandle<()>,
    ) {
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let mut buf = Vec::new();
        let reason = loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) => break inner.exit_reason().await,
                Err(e) => break format!("reading its output failed: {e}"),
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&buf);
            let line = text.trim();
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(line) {
                Ok(Value::Array(batch)) => {
                    for item in batch {
                        Self::dispatch_incoming(&inner, item);
                    }
                }
                Ok(msg) => Self::dispatch_incoming(&inner, msg),
                Err(_) => inner
                    .events
                    .log(RpcDirection::Stderr, "non-json stdout", line),
            }
        };

        // The last lines on stderr often tell why, so the app should have them before the event.
        let _ = tokio::time::timeout(EXIT_GRACE, stderr_task).await;

        // Replacing the map also makes every later request fail right away.
        let waiting = std::mem::replace(&mut *inner.pending(), Err(reason.clone()));
        inner.events.send(AcpEvent::Disconnected {
            reason: reason.clone(),
        });
        for tx in waiting.unwrap_or_default().into_values() {
            let _ = tx.send(Err(RpcError::internal_error(reason.clone())));
        }
    }

    fn dispatch_incoming(inner: &Arc<AcpClientInner>, mut msg: Value) {
        let mut take = |key: &str| msg.get_mut(key).map(Value::take);
        let id = take("id").map(|v| serde_json::from_value(v).unwrap_or(RequestId::Null));
        let method = take("method").and_then(|m| match m {
            Value::String(s) => Some(s),
            _ => None,
        });

        match (id, method) {
            (Some(id), None) => {
                let error = take("error").filter(|e| !e.is_null());
                let result = take("result").unwrap_or(Value::Null);
                inner.events.log(
                    RpcDirection::Incoming,
                    format!(
                        "resp #{id} ({})",
                        if error.is_some() { "error" } else { "ok" }
                    ),
                    &error.as_ref().unwrap_or(&result).to_string(),
                );
                let waiter = inner.pending().as_mut().ok().and_then(|p| p.remove(&id));
                if let Some(tx) = waiter {
                    let _ = tx.send(match error {
                        Some(e) => Err(serde_json::from_value(e).unwrap_or_else(|_| {
                            RpcError::internal_error("Malformed JSON-RPC error response")
                        })),
                        None => Ok(result),
                    });
                }
            }
            (None, Some(method)) => {
                let params = take("params").unwrap_or(Value::Null);
                Self::handle_notification(inner, method, params);
            }
            (Some(id), Some(method)) => {
                let params = take("params").unwrap_or_else(|| json!({}));
                inner.events.log(
                    RpcDirection::Incoming,
                    format!("req #{id} {method}"),
                    &params.to_string(),
                );
                let (cancel, cancelled) = oneshot::channel();
                inner.handling().insert(id.clone(), cancel);
                // On its own task: `request_permission` or `wait_for_exit` can take minutes and
                // must not hold up the updates that follow.
                let inner = inner.clone();
                tokio::spawn(async move {
                    let result = tokio::select! {
                        result = Self::handle_agent_request(&inner, &method, params) => Some(result),
                        Ok(()) = cancelled => None,
                    };
                    inner.handling().remove(&id);
                    let result = result.unwrap_or_else(|| {
                        inner.events.send(AcpEvent::RequestCancelled);
                        Err(RpcError::request_cancelled())
                    });
                    Self::send_response(&inner, id, result);
                });
            }
            (None, None) => {}
        }
    }

    fn handle_notification(inner: &AcpClientInner, method: String, params: Value) {
        let summary = match params.pointer("/update/sessionUpdate") {
            Some(Value::String(kind)) => format!("{method} ({kind})"),
            _ => method.clone(),
        };
        inner
            .events
            .log(RpcDirection::Incoming, summary, &params.to_string());

        inner.events.send(match method.as_str() {
            "session/update" => match serde_json::from_value(params) {
                Ok(update) => AcpEvent::SessionUpdate(update),
                Err(e) => {
                    inner.events.log(
                        RpcDirection::Stderr,
                        "invalid session/update",
                        &e.to_string(),
                    );
                    return;
                }
            },
            "elicitation/complete" => AcpEvent::ElicitationComplete {
                elicitation_id: params
                    .get("elicitationId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
            "$/cancel_request" => {
                if let Some(Ok(id)) = params.get("requestId").map(RequestId::deserialize)
                    && let Some(cancel) = inner.handling().remove(&id)
                {
                    let _ = cancel.send(());
                }
                return;
            }
            _ => AcpEvent::ExtNotification { method, params },
        });
    }

    async fn handle_agent_request(
        inner: &AcpClientInner,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        let terminals = &inner.terminal_mgr;
        match method {
            "fs/read_text_file" => {
                let req = decode(method, params)?;
                encode(handle_read_text_file(req, &inner.spec.cwd).await?)
            }
            "fs/write_text_file" => {
                let req = decode(method, params)?;
                let (resp, record) = handle_write_text_file(req, &inner.spec.cwd).await?;
                inner.events.send(AcpEvent::FileWritten(record));
                encode(resp)
            }
            "terminal/create" => encode(terminals.create(decode(method, params)?)?),
            "terminal/output" => encode(terminals.output(&decode(method, params)?)?),
            "terminal/wait_for_exit" => {
                encode(terminals.wait_for_exit(&decode(method, params)?).await?)
            }
            "terminal/kill" => terminals.kill(&decode(method, params)?),
            "terminal/release" => terminals.release(&decode(method, params)?),
            "session/request_permission" => {
                let request = decode(method, params)?;
                let (responder, rx) = oneshot::channel();
                inner
                    .events
                    .send(AcpEvent::PermissionRequest(PendingPermission {
                        request,
                        responder,
                    }));
                encode(rx.await.unwrap_or(RequestPermissionResponse {
                    outcome: RequestPermissionOutcome::Cancelled,
                }))
            }
            "elicitation/create" => {
                let request: CreateElicitationRequest = decode(method, params)?;
                if !matches!(request.mode.as_str(), "" | "form" | "url") {
                    return Err(RpcError::invalid_params(format!(
                        "Unsupported elicitation mode: {}",
                        request.mode
                    )));
                }
                encode(Self::elicit(inner, request).await)
            }
            "cursor/ask_question" => {
                let resp = Self::elicit(inner, cursor_question(&params)).await;
                let answer = resp.content.and_then(|mut c| c.remove("answer"));
                Ok(json!({ "action": resp.action, "answer": answer }))
            }
            _ => Err(RpcError::method_not_found(method)),
        }
    }

    async fn elicit(
        inner: &AcpClientInner,
        request: CreateElicitationRequest,
    ) -> CreateElicitationResponse {
        let (responder, rx) = oneshot::channel();
        inner
            .events
            .send(AcpEvent::ElicitationRequest(PendingElicitation {
                request,
                responder,
            }));
        rx.await.unwrap_or(CreateElicitationResponse {
            action: "cancel".to_string(),
            content: None,
        })
    }

    fn send_response(inner: &AcpClientInner, id: RequestId, result: Result<Value, RpcError>) {
        let payload = match result {
            Ok(val) => json!({ "jsonrpc": "2.0", "id": id, "result": val }),
            Err(err) => json!({ "jsonrpc": "2.0", "id": id, "error": err }),
        }
        .to_string();
        inner
            .events
            .log(RpcDirection::Outgoing, format!("resp #{id}"), &payload);
        let _ = inner.stdin_tx.send(payload);
    }

    /// Sends a request right away and returns a future for its response.
    ///
    /// The request is written before this returns, so requests reach the agent in the order in
    /// which these methods are called, even if the futures are awaited on different tasks.
    pub fn request<R: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> impl Future<Output = Result<R, RpcError>> + Send + use<R> {
        let response = self.request_raw(method, params);
        async move {
            // Agents answer requests without a result type with `null` or `{}`.
            let val = match response.await? {
                Value::Null => json!({}),
                val => val,
            };
            serde_json::from_value(val).map_err(|e| {
                RpcError::internal_error(format!("Failed to decode {method} response: {e}"))
            })
        }
    }

    /// Like [`Self::request`], without decoding the result.
    pub fn request_raw(
        &self,
        method: &'static str,
        params: Value,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        let response = self.start_request(method, params);
        async move {
            response?
                .await
                .unwrap_or_else(|_| Err(closed_error("no response")))
        }
    }

    fn start_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<oneshot::Receiver<Result<Value, RpcError>>, RpcError> {
        let id = RequestId::Number(self.inner.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.inner
            .pending()
            .as_mut()
            .map_err(|reason| closed_error(reason))?
            .insert(id.clone(), tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        self.inner.events.log(
            RpcDirection::Outgoing,
            format!("req #{id} {method}"),
            &payload,
        );
        self.send_line(payload)?;
        Ok(rx)
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        })
        .to_string();
        self.inner
            .events
            .log(RpcDirection::Outgoing, format!("notify {method}"), &payload);
        self.send_line(payload)
    }

    fn send_line(&self, line: String) -> Result<(), RpcError> {
        self.inner
            .stdin_tx
            .send(line)
            .map_err(|_| closed_error("it closed its input"))
    }

    pub async fn initialize(&self, meta: Option<Value>) -> Result<InitializeResponse, RpcError> {
        let mut params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": client_capabilities(),
            "clientInfo": {
                "name": "acp-tui",
                "title": "ACP TUI",
                "version": env!("CARGO_PKG_VERSION"),
            },
        });
        if let Some(meta) = meta {
            params["_meta"] = meta;
        }
        self.request("initialize", params).await
    }

    pub fn authenticate(
        &self,
        method_id: &str,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        self.request_raw("authenticate", json!({ "methodId": method_id }))
    }

    pub fn logout(&self) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        self.request_raw("logout", json!({}))
    }

    /// `method` is one of `session/new`, `session/load`, `session/resume` and `session/fork`.
    pub async fn setup_session(
        &self,
        method: &'static str,
        req: SessionSetupRequest,
    ) -> Result<SessionSetupResponse, RpcError> {
        self.request(method, encode(req)?).await
    }

    pub async fn list_sessions(
        &self,
        cwd: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<ListSessionsResponse, RpcError> {
        let req = ListSessionsRequest {
            cwd: cwd.map(String::from),
            cursor: cursor.map(String::from),
        };
        self.request("session/list", encode(req)?).await
    }

    pub fn delete_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        self.request_raw("session/delete", json!({ "sessionId": session_id }))
    }

    pub fn close_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        self.request_raw("session/close", json!({ "sessionId": session_id }))
    }

    pub fn set_mode(
        &self,
        session_id: &str,
        mode_id: &str,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        self.request_raw(
            "session/set_mode",
            json!({ "sessionId": session_id, "modeId": mode_id }),
        )
    }

    pub fn set_model_legacy(
        &self,
        session_id: &str,
        model_id: &str,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        self.request_raw(
            "session/set_model",
            json!({ "sessionId": session_id, "modelId": model_id }),
        )
    }

    /// `value` is a string for select options and a boolean for toggles.
    pub fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &Value,
    ) -> impl Future<Output = Result<SetSessionConfigOptionResponse, RpcError>> + Send + use<> {
        let mut params = json!({
            "sessionId": session_id,
            "configId": config_id,
            "value": value,
        });
        if value.is_boolean() {
            params["type"] = "boolean".into();
        }
        let response = self.request_raw("session/set_config_option", params);
        async move { Ok(serde_json::from_value(response.await?).unwrap_or_default()) }
    }

    pub fn prompt(
        &self,
        session_id: &str,
        prompt: &[ContentBlock],
    ) -> impl Future<Output = Result<PromptResponse, RpcError>> + Send + use<> {
        self.request(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": prompt }),
        )
    }

    pub fn steer(
        &self,
        session_id: &str,
        prompt: &[ContentBlock],
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + use<> {
        self.request_raw(
            "_session/steering",
            json!({
                "sessionId": session_id,
                "prompt": prompt,
                "_meta": { "steering": { "idleBehavior": "promptRequired" } },
            }),
        )
    }

    /// Why the connection ended, if it did.
    pub fn closed_reason(&self) -> Option<String> {
        self.inner.pending().as_ref().err().cloned()
    }

    pub fn cancel(&self, session_id: &str) -> Result<(), RpcError> {
        self.notify("session/cancel", json!({ "sessionId": session_id }))
    }

    /// Kills the terminals, asks the agent to exit and kills it if it does not.
    pub async fn shutdown(&self) {
        self.inner.terminal_mgr.shutdown_all().await;
        // Held to the end, so that a second caller also waits until the agent is gone.
        let mut slot = self.inner.child.lock().await;
        let Some(mut child) = slot.take() else {
            return;
        };
        let pid = child.id();
        // SIGTERM first, so that adapters can cancel their active runs cleanly.
        process::terminate_group(&child);
        if tokio::time::timeout(Duration::from_millis(1500), child.wait())
            .await
            .is_err()
        {
            process::kill_group(&mut child);
            let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
        }
        // A wrapper such as `npx` can exit before the agent it started.
        process::kill_leftover_group(pid);
    }
}

fn client_capabilities() -> Value {
    json!({
        "fs": { "readTextFile": true, "writeTextFile": true },
        "terminal": true,
        "session": {
            "compaction": {},
            "configOptions": { "boolean": {} },
            "notices": {},
        },
        "subagents": {},
        "plan": {},
        "auth": { "terminal": true },
        "elicitation": { "form": {}, "url": {} },
        "_meta": { "terminal_output": true },
    })
}

/// Maps Cursor's `cursor/ask_question` extension to a one-field elicitation form.
fn cursor_question(params: &Value) -> CreateElicitationRequest {
    let text = |key: &str| params.get(key).and_then(Value::as_str).map(String::from);
    let answer = json!({ "type": "string", "title": "Answer" });
    CreateElicitationRequest {
        mode: "form".to_string(),
        message: text("question")
            .or_else(|| text("message"))
            .unwrap_or_else(|| "Agent requested input".to_string()),
        session_id: text("sessionId"),
        url: None,
        schema: Some(ElicitationSchema {
            properties: Map::from_iter([("answer".to_string(), answer)]),
            required: vec!["answer".to_string()],
        }),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::sync::mpsc::UnboundedReceiver;

    /// Starts a shell script as the agent.
    fn spawn_script(script: &str) -> (AcpClientHandle, UnboundedReceiver<AgentEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let spec = AgentSpawnSpec {
            instance: 1,
            label: "script".into(),
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            env: HashMap::new(),
            cwd: std::env::temp_dir(),
        };
        (AcpClientHandle::spawn(spec, tx).unwrap(), rx)
    }

    /// The next event other than log entries.
    async fn next_event(rx: &mut UnboundedReceiver<AgentEvent>) -> AcpEvent {
        let next = async {
            loop {
                match rx.recv().await.expect("the client is alive").event {
                    AcpEvent::RpcLog(_) => {}
                    event => return event,
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), next)
            .await
            .expect("an event")
    }

    #[tokio::test]
    async fn an_exit_is_explained_by_its_status_and_stderr() {
        // The background process holds stderr open, as descendants of `npx` can.
        let (client, mut rx) =
            spawn_script("sleep 20 >/dev/null & read line; echo boom >&2; exit 3");
        let error = client.initialize(None).await.unwrap_err();
        assert_eq!(error.user_message(), "it exited (exit status: 3)");
        assert!(matches!(next_event(&mut rx).await, AcpEvent::StderrLine(l) if l == "boom"));
        let event = next_event(&mut rx).await;
        assert!(
            matches!(&event, AcpEvent::Disconnected { reason } if reason == "it exited (exit status: 3)"),
            "{event:?}"
        );
        assert!(client.closed_reason().is_some());
        let error = client.logout().await.unwrap_err();
        assert!(error.message.contains("exit status: 3"), "{error}");
        client.shutdown().await;
    }

    #[tokio::test]
    async fn an_agent_that_only_closes_its_output_is_disconnected() {
        let (client, mut rx) = spawn_script("exec >&-; sleep 20");
        assert!(matches!(
            next_event(&mut rx).await,
            AcpEvent::Disconnected { reason } if reason == "it closed its output"
        ));
        client.shutdown().await;
    }

    #[tokio::test]
    async fn the_agent_can_cancel_its_request() {
        let ask = r#"{"jsonrpc":"2.0","id":"q","method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"t"},"options":[]}}"#;
        let cancel = r#"{"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":"q"}}"#;
        // Waits for a line before it cancels, and shows the answer on stderr.
        let (client, mut rx) = spawn_script(&format!(
            "echo '{ask}'; read line; echo '{cancel}'; read answer; echo \"$answer\" >&2"
        ));
        let AcpEvent::PermissionRequest(pending) = next_event(&mut rx).await else {
            panic!("no permission request");
        };
        client.cancel("s").unwrap();
        assert!(matches!(
            next_event(&mut rx).await,
            AcpEvent::RequestCancelled
        ));
        assert!(pending.responder.is_closed());
        let AcpEvent::StderrLine(answer) = next_event(&mut rx).await else {
            panic!("no answer");
        };
        assert!(answer.contains("-32800") && answer.contains(r#""id":"q""#));
        client.shutdown().await;
    }
}
