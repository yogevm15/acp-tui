use crate::acp::fs_handler::{FileWriteRecord, handle_read_text_file, handle_write_text_file};
use crate::acp::process;
use crate::acp::terminal_mgr::{TerminalManager, TerminalSnapshot};
use crate::acp::types::*;
use anyhow::{Context, Result};
use chrono::Local;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};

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
    ElicitationComplete { elicitation_id: String },
    TerminalUpdated(TerminalSnapshot),
    FileWritten(FileWriteRecord),
    ExtNotification { method: String, params: Value },
    RpcLog(RpcLogEntry),
    StderrLine(String),
    Disconnected { reason: String },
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

struct AcpClientInner {
    spec: AgentSpawnSpec,
    stdin_tx: mpsc::UnboundedSender<String>,
    /// Requests waiting for a response; `None` once the agent closed the connection.
    pending: Mutex<Option<PendingMap>>,
    next_id: AtomicI64,
    terminal_mgr: TerminalManager,
    child: Mutex<Option<Child>>,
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
    fn pending(&self) -> std::sync::MutexGuard<'_, Option<PendingMap>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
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

fn closed_error() -> RpcError {
    RpcError::internal_error("The connection to the agent is closed")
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
            pending: Mutex::new(Some(HashMap::new())),
            next_id: AtomicI64::new(1),
            terminal_mgr: TerminalManager::new(spec.cwd.clone(), term_tx),
            child: Mutex::new(Some(child)),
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

        tokio::spawn(async move {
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

        tokio::spawn(Self::read_messages(inner.clone(), stdout));
        Ok(Self { inner })
    }

    async fn read_messages(inner: Arc<AcpClientInner>, stdout: ChildStdout) {
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let mut buf = Vec::new();
        let reason = loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf).await {
                Ok(0) => break "Agent closed stdout".to_string(),
                Err(e) => break format!("Agent stdout read error: {e}"),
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

        // Taking the map also makes every later request fail right away.
        let waiting = inner.pending().take().unwrap_or_default();
        for tx in waiting.into_values() {
            let _ = tx.send(Err(RpcError::internal_error(reason.clone())));
        }
        inner.events.send(AcpEvent::Disconnected { reason });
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
                let waiter = inner.pending().as_mut().and_then(|p| p.remove(&id));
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
                // On its own task: `request_permission` or `wait_for_exit` can take minutes and
                // must not hold up the updates that follow.
                let inner = inner.clone();
                tokio::spawn(async move {
                    let result = Self::handle_agent_request(&inner, &method, params).await;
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
            "session/update" => match serde_json::from_value::<RawSessionNotification>(params) {
                Ok(raw) => AcpEvent::SessionUpdate(raw.into_typed()),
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
            "elicitation/create" => encode(Self::elicit(inner, decode(method, params)?).await),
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
        async move { response?.await.unwrap_or_else(|_| Err(closed_error())) }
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
            .ok_or_else(closed_error)?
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
        if self.inner.stdin_tx.send(payload).is_err() {
            if let Some(pending) = self.inner.pending().as_mut() {
                pending.remove(&id);
            }
            return Err(closed_error());
        }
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
        self.inner
            .stdin_tx
            .send(payload)
            .map_err(|_| closed_error())
    }

    pub async fn initialize(&self, meta: Option<Value>) -> Result<InitializeResponse, RpcError> {
        let req = InitializeRequest {
            protocol_version: PROTOCOL_VERSION,
            client_capabilities: Some(ClientCapabilities::full_tui()),
            client_info: Some(Implementation {
                name: "acp-tui".to_string(),
                title: Some("ACP TUI".to_string()),
                version: env!("CARGO_PKG_VERSION").to_string(),
            }),
            meta,
        };
        self.request("initialize", encode(req)?).await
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

    /// Whether the agent closed the connection.
    pub fn is_closed(&self) -> bool {
        self.inner.pending().is_none()
    }

    pub fn cancel(&self, session_id: &str) -> Result<(), RpcError> {
        self.notify("session/cancel", json!({ "sessionId": session_id }))
    }

    /// Kills the terminals, asks the agent to exit and kills it if it does not.
    pub async fn shutdown(&self) {
        self.inner.terminal_mgr.shutdown_all().await;
        let child = self
            .inner
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(mut child) = child else {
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
        tool_call_id: None,
        elicitation_id: None,
        url: None,
        schema: Some(ElicitationSchema {
            title: Some("Question".to_string()),
            description: None,
            properties: HashMap::from([("answer".to_string(), answer)]),
            required: vec!["answer".to_string()],
        }),
    }
}
