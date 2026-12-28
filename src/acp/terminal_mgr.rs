//! Client-side terminals (`terminal/*` requests).

use crate::acp::process;
use crate::acp::types::{
    CreateTerminalRequest, CreateTerminalResponse, RpcError, TerminalExitStatus, TerminalIdRequest,
    TerminalOutputResponse,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use uuid::Uuid;

/// Output kept when the agent does not send `outputByteLimit`, or sends 0.
const DEFAULT_OUTPUT_BYTE_LIMIT: usize = 1024 * 1024;
/// Extra bytes buffered beyond the limit, so that trimming is not needed on every read.
const TRIM_SLACK: usize = 256 * 1024;
/// Minimum time between two snapshots of a terminal that keeps printing.
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(80);
/// How long to wait for the output pipes to close once the command itself has exited. A background
/// process started by the command can keep them open for as long as it lives.
const DRAIN_GRACE: Duration = Duration::from_millis(300);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct TerminalSnapshot {
    pub terminal_id: String,
    pub command: String,
    pub cwd: String,
    pub output: String,
    pub truncated: bool,
    pub exit_status: Option<TerminalExitStatus>,
}

struct OutputBuffer {
    text: String,
    limit: usize,
    truncated: bool,
}

impl OutputBuffer {
    fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            limit,
            truncated: false,
        }
    }

    fn push(&mut self, s: &str) {
        self.text.push_str(s);
        if self.text.len() > self.limit {
            self.truncated = true;
            if self.text.len() > self.limit.saturating_add(TRIM_SLACK) {
                let cut = self.tail_start();
                self.text.drain(..cut);
            }
        }
    }

    /// Start of the last `limit` bytes, moved forward to a character boundary.
    fn tail_start(&self) -> usize {
        let mut cut = self.text.len().saturating_sub(self.limit);
        while !self.text.is_char_boundary(cut) {
            cut += 1;
        }
        cut
    }

    fn tail(&self) -> &str {
        &self.text[self.tail_start()..]
    }
}

/// Decodes a byte stream as UTF-8, keeping characters that are split across reads intact.
#[derive(Default)]
struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        let mut pos = 0;
        loop {
            match std::str::from_utf8(&self.pending[pos..]) {
                Ok(s) => {
                    out.push_str(s);
                    pos = self.pending.len();
                    break;
                }
                Err(e) => {
                    let valid = pos + e.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.pending[pos..valid]));
                    pos = valid;
                    match e.error_len() {
                        Some(len) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            pos += len;
                        }
                        // An incomplete character at the end: wait for the rest of it.
                        None => break,
                    }
                }
            }
        }
        self.pending.drain(..pos);
        out
    }

    fn finish(&mut self) -> String {
        let rest = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        rest
    }
}

struct Terminal {
    id: String,
    command: String,
    cwd: String,
    output: Mutex<OutputBuffer>,
    exit: watch::Sender<Option<TerminalExitStatus>>,
    kill: Mutex<Option<oneshot::Sender<()>>>,
}

impl Terminal {
    fn output(&self) -> MutexGuard<'_, OutputBuffer> {
        self.output.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn snapshot(&self) -> TerminalSnapshot {
        let exit_status = self.exit.borrow().clone();
        let out = self.output();
        TerminalSnapshot {
            terminal_id: self.id.clone(),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            output: out.tail().to_string(),
            truncated: out.truncated,
            exit_status,
        }
    }

    fn request_kill(&self) {
        let tx = self.kill.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
    }

    async fn wait(&self) -> TerminalExitStatus {
        let mut rx = self.exit.subscribe();
        match rx.wait_for(Option::is_some).await {
            Ok(status) => status.clone().unwrap_or_default(),
            // Unreachable while `self` holds the sender.
            Err(_) => TerminalExitStatus::default(),
        }
    }
}

#[derive(Clone)]
pub struct TerminalManager {
    terminals: Arc<Mutex<HashMap<String, Arc<Terminal>>>>,
    default_cwd: PathBuf,
    snapshot_tx: mpsc::UnboundedSender<TerminalSnapshot>,
}

impl TerminalManager {
    pub fn new(default_cwd: PathBuf, snapshot_tx: mpsc::UnboundedSender<TerminalSnapshot>) -> Self {
        Self {
            terminals: Arc::default(),
            default_cwd,
            snapshot_tx,
        }
    }

    fn terminals(&self) -> MutexGuard<'_, HashMap<String, Arc<Terminal>>> {
        self.terminals.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, id: &str) -> Result<Arc<Terminal>, RpcError> {
        self.terminals()
            .get(id)
            .cloned()
            .ok_or_else(|| RpcError::invalid_params(format!("Unknown terminal: {id}")))
    }

    pub fn create(&self, req: CreateTerminalRequest) -> Result<CreateTerminalResponse, RpcError> {
        let cwd = match req.cwd.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(dir) => self.default_cwd.join(dir),
            None => self.default_cwd.clone(),
        };

        // Agents send either an executable with arguments or a whole shell command line.
        let mut cmd = if req.args.is_empty() && !cwd.join(&req.command).is_file() {
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
            let mut c = Command::new(shell);
            c.arg("-c").arg(&req.command);
            c
        } else {
            let mut c = Command::new(&req.command);
            c.args(&req.args);
            c
        };
        cmd.current_dir(&cwd)
            .envs(req.env.iter().map(|e| (&e.name, &e.value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        process::isolate_group(&mut cmd);

        let mut child = cmd.spawn().map_err(|e| {
            RpcError::internal_error(format!("Failed to run '{}': {e}", req.command))
        })?;

        let mut command = req.command;
        for arg in &req.args {
            command.push(' ');
            command.push_str(arg);
        }
        let (kill_tx, mut kill_rx) = oneshot::channel();
        let terminal = Arc::new(Terminal {
            id: format!("term-{}", Uuid::new_v4().simple()),
            command,
            cwd: cwd.to_string_lossy().into_owned(),
            output: Mutex::new(OutputBuffer::new(
                req.output_byte_limit
                    .filter(|&limit| limit > 0)
                    .unwrap_or(DEFAULT_OUTPUT_BYTE_LIMIT),
            )),
            exit: watch::Sender::new(None),
            kill: Mutex::new(Some(kill_tx)),
        });
        self.terminals()
            .insert(terminal.id.clone(), terminal.clone());
        let _ = self.snapshot_tx.send(terminal.snapshot());

        // The channel is bounded so that a command printing faster than we decode is slowed down.
        let (chunk_tx, chunk_rx) = mpsc::channel::<String>(16);
        if let Some(out) = child.stdout.take() {
            tokio::spawn(read_stream(out, chunk_tx.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(read_stream(err, chunk_tx.clone()));
        }
        drop(chunk_tx);
        let mut reader = tokio::spawn(collect_output(
            terminal.clone(),
            chunk_rx,
            self.snapshot_tx.clone(),
        ));

        let snapshot_tx = self.snapshot_tx.clone();
        let terminal_id = terminal.id.clone();
        tokio::spawn(async move {
            let pid = child.id();
            let mut killed = false;
            let status = tokio::select! {
                status = child.wait() => status,
                _ = &mut kill_rx => {
                    killed = true;
                    process::kill_group(&mut child);
                    child.wait().await
                }
            };
            let _ = tokio::time::timeout(DRAIN_GRACE, &mut reader).await;
            terminal.exit.send_replace(Some(to_exit_status(status)));
            let _ = snapshot_tx.send(terminal.snapshot());

            // Background jobs outlive the command until the agent is done with the terminal.
            if !killed && process::has_leftover_group(pid) {
                tokio::select! {
                    _ = &mut kill_rx => process::hang_up_leftover_group(pid),
                    // Once the group is gone its id can belong to somebody else.
                    _ = process::wait_for_leftover_group(pid) => {}
                }
            }
        });

        Ok(CreateTerminalResponse { terminal_id })
    }

    pub fn output(&self, req: &TerminalIdRequest) -> Result<TerminalOutputResponse, RpcError> {
        let snap = self.get(&req.terminal_id)?.snapshot();
        Ok(TerminalOutputResponse {
            output: snap.output,
            truncated: snap.truncated,
            exit_status: snap.exit_status,
        })
    }

    pub async fn wait_for_exit(
        &self,
        req: &TerminalIdRequest,
    ) -> Result<TerminalExitStatus, RpcError> {
        let terminal = self.get(&req.terminal_id)?;
        Ok(terminal.wait().await)
    }

    pub fn kill(&self, req: &TerminalIdRequest) -> Result<Value, RpcError> {
        self.get(&req.terminal_id)?.request_kill();
        Ok(serde_json::json!({}))
    }

    pub fn release(&self, req: &TerminalIdRequest) -> Result<Value, RpcError> {
        let terminal = self.get(&req.terminal_id)?;
        self.terminals().remove(&req.terminal_id);
        terminal.request_kill();
        Ok(serde_json::json!({}))
    }

    /// Kills every terminal and waits briefly for the processes to be reaped.
    pub async fn shutdown_all(&self) {
        let all: Vec<Arc<Terminal>> = self.terminals().drain().map(|(_, t)| t).collect();
        for t in &all {
            t.request_kill();
        }
        let exits = futures::future::join_all(all.iter().map(|t| t.wait()));
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, exits).await;
    }
}

async fn read_stream(mut stream: impl AsyncRead + Unpin, tx: mpsc::Sender<String>) {
    let mut buf = vec![0u8; 16 * 1024];
    let mut decoder = Utf8Decoder::default();
    while let Ok(n @ 1..) = stream.read(&mut buf).await {
        if tx.send(decoder.push(&buf[..n])).await.is_err() {
            return;
        }
    }
    let _ = tx.send(decoder.finish()).await;
}

/// Appends output to the buffer and publishes rate-limited snapshots.
async fn collect_output(
    terminal: Arc<Terminal>,
    mut chunks: mpsc::Receiver<String>,
    snapshot_tx: mpsc::UnboundedSender<TerminalSnapshot>,
) {
    let mut last_sent: Option<Instant> = None;
    let mut unsent = false;
    loop {
        let due = last_sent.map_or_else(Instant::now, |t| t + SNAPSHOT_INTERVAL);
        tokio::select! {
            chunk = chunks.recv() => match chunk {
                Some(text) if text.is_empty() => {}
                Some(text) => {
                    terminal.output().push(&text);
                    unsent = true;
                }
                None => break,
            },
            _ = tokio::time::sleep_until(due), if unsent => {
                let _ = snapshot_tx.send(terminal.snapshot());
                last_sent = Some(Instant::now());
                unsent = false;
            }
        }
    }
    if unsent {
        let _ = snapshot_tx.send(terminal.snapshot());
    }
}

fn to_exit_status(status: std::io::Result<ExitStatus>) -> TerminalExitStatus {
    let Ok(status) = status else {
        return TerminalExitStatus {
            exit_code: Some(1),
            signal: None,
        };
    };
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status).map(process::signal_name);
    #[cfg(not(unix))]
    let signal = None;
    TerminalExitStatus {
        exit_code: status.code(),
        signal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> (TerminalManager, mpsc::UnboundedReceiver<TerminalSnapshot>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (TerminalManager::new(std::env::temp_dir(), tx), rx)
    }

    fn create(mgr: &TerminalManager, script: &str, limit: Option<usize>) -> TerminalIdRequest {
        let req = serde_json::json!({
            "sessionId": "s",
            "command": "/bin/sh",
            "args": ["-c", script],
            "outputByteLimit": limit,
        });
        let created = mgr.create(serde_json::from_value(req).unwrap()).unwrap();
        serde_json::from_value(serde_json::json!({
            "sessionId": "s",
            "terminalId": created.terminal_id,
        }))
        .unwrap()
    }

    async fn wait(mgr: &TerminalManager, id: &TerminalIdRequest) -> TerminalExitStatus {
        tokio::time::timeout(Duration::from_secs(5), mgr.wait_for_exit(id))
            .await
            .expect("terminal did not report its exit")
            .unwrap()
    }

    #[test]
    fn decoder_keeps_characters_split_across_reads() {
        let mut d = Utf8Decoder::default();
        let bytes = "a日本🎉z".as_bytes();
        let out: String = bytes.chunks(1).map(|b| d.push(b)).collect();
        assert_eq!(out + &d.finish(), "a日本🎉z");
        assert_eq!(d.push(b"x\xffy\xe6"), "x\u{fffd}y");
        assert_eq!(d.finish(), "\u{fffd}");
    }

    #[test]
    fn output_buffer_keeps_the_tail_on_a_char_boundary() {
        let mut b = OutputBuffer::new(4);
        b.push("ab");
        assert!(!b.truncated);
        b.push("日本");
        assert_eq!((b.tail(), b.truncated), ("本", true));
        for _ in 0..TRIM_SLACK {
            b.push("xy");
        }
        assert!(b.text.len() <= TRIM_SLACK + 6);
        assert_eq!(b.tail(), "xyxy");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn background_jobs_do_not_delay_the_exit_and_end_with_the_terminal() {
        let (mgr, _rx) = manager();
        let script = "sleep 30 & echo $!; nohup sleep 2 >/dev/null 2>&1 & echo $!; exit 3";
        let id = create(&mgr, script, None);
        assert_eq!(wait(&mgr, &id).await.exit_code, Some(3));
        let out = mgr.output(&id).unwrap().output;
        let running = |pid: &str| {
            // A zombie waiting for init no longer runs.
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
        };
        let (job, daemon) = out.trim().split_once('\n').unwrap();
        assert!(running(job) && running(daemon));

        mgr.release(&id).unwrap();
        assert!(mgr.output(&id).is_err());
        let ended = async {
            while running(job) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(1), ended)
            .await
            .expect("the background job survived the release");
        assert!(running(daemon), "nohup is respected");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kill_reaches_grandchildren_and_reports_the_signal() {
        let (mgr, mut rx) = manager();
        let id = create(&mgr, "echo up; sleep 30; echo never", None);
        while rx.recv().await.is_some_and(|s| s.output.is_empty()) {}
        mgr.kill(&id).unwrap();
        let status = wait(&mgr, &id).await;
        assert_eq!(status.signal.as_deref(), Some("SIGKILL"));
        // The terminal stays readable until it is released.
        assert_eq!(mgr.output(&id).unwrap().output, "up\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_output_limit_of_zero_means_the_default() {
        let (mgr, _rx) = manager();
        let id = create(&mgr, "echo out", Some(0));
        wait(&mgr, &id).await;
        assert_eq!(mgr.output(&id).unwrap().output, "out\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn large_output_is_truncated_and_snapshots_are_rate_limited() {
        let (mgr, mut rx) = manager();
        let id = create(&mgr, "yes 0123456789 | head -c 8000000", Some(1000));
        assert_eq!(wait(&mgr, &id).await.exit_code, Some(0));
        let out = mgr.output(&id).unwrap();
        assert!(out.truncated && out.output.len() <= 1000);
        let mut snapshots = 0;
        while rx.try_recv().is_ok() {
            snapshots += 1;
        }
        assert!(snapshots < 100, "{snapshots} snapshots for one command");
    }
}
