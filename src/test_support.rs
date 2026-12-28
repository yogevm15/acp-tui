//! Helpers shared by the unit and end-to-end tests.

use crate::acp::client::AgentEvent;
use crate::app::{App, AppInit, AppMsg};
use crate::config::{AppStateStore, ResolvedAgentProfile};
use crate::ui::theme::Theme;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

pub fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

pub fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_key(key(KeyCode::Char(c)));
    }
}

pub fn repo_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The scripted agent in `tests/fixtures/mock_agent.py`. `flags` change how it behaves.
pub fn mock_profile(flags: &[&str]) -> ResolvedAgentProfile {
    let script = repo_dir().join("tests/fixtures/mock_agent.py");
    let mut args = vec![script.to_string_lossy().into_owned()];
    args.extend(flags.iter().map(|f| f.to_string()));
    ResolvedAgentProfile {
        id: "mock".into(),
        command: "python3".into(),
        args,
        env: Default::default(),
        available: true,
        default_config_options: Default::default(),
        mcp_servers: Vec::new(),
    }
}

pub fn python_available() -> bool {
    crate::config::find_binary_in_path("python3", None).is_some()
}

/// An app with the event channels that `main` would read.
pub struct Harness {
    pub app: App,
    acp_rx: UnboundedReceiver<AgentEvent>,
    msg_rx: UnboundedReceiver<AppMsg>,
}

impl Harness {
    pub fn new(cwd: &Path, store: AppStateStore, profile: ResolvedAgentProfile) -> Self {
        Self::with(cwd, store, profile, |_| {})
    }

    pub fn with(
        cwd: &Path,
        store: AppStateStore,
        profile: ResolvedAgentProfile,
        configure: impl FnOnce(&mut AppInit),
    ) -> Self {
        let (acp_tx, acp_rx) = unbounded_channel();
        let (msg_tx, msg_rx) = unbounded_channel();
        let mut init = AppInit {
            acp_json_path: PathBuf::from("acp.json"),
            prefs: store.load_prefs(),
            store,
            theme: Theme::opencode_dark(),
            profiles: vec![profile.clone()],
            profile,
            cwd: cwd.to_path_buf(),
            add_dirs: Vec::new(),
            cli_mode: None,
            cli_model: None,
            initial_prompt: None,
            auto_approve: false,
            warnings: Vec::new(),
            acp_tx,
            msg_tx,
        };
        configure(&mut init);
        Self {
            app: App::new(init),
            acp_rx,
            msg_rx,
        }
    }

    /// Handles events in the order `main` does until `done` returns true.
    pub async fn pump(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done(&self.app) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::select! {
                Some(ev) = self.acp_rx.recv() => self.app.handle_agent_event(ev),
                Some(msg) = self.msg_rx.recv() => {
                    while let Ok(ev) = self.acp_rx.try_recv() {
                        self.app.handle_agent_event(ev);
                    }
                    self.app.handle_msg(msg);
                }
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    }

    pub async fn shutdown(self) {
        if let Some(client) = &self.app.client {
            client.shutdown().await;
        }
    }
}

/// A store that never touches the user's data: nothing can be written below this path.
pub fn null_store() -> AppStateStore {
    AppStateStore::at(PathBuf::from("/dev/null/acp-tui"))
}

/// An app without an agent, for tests that inject events themselves.
pub fn test_app() -> App {
    Harness::new(&repo_dir(), null_store(), mock_profile(&[])).app
}

/// Draws one frame and returns its text, one string per row.
pub fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|f| crate::ui::render::draw(f, app))
        .expect("draw");
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}
