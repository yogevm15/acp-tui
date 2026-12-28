//! Agent connection, authentication and session lifecycle.

use super::*;

#[derive(Debug, Clone)]
pub enum SessionAction {
    New,
    Load {
        session_id: String,
        cwd: String,
    },
    Resume {
        session_id: String,
        cwd: String,
    },
    Fork {
        session_id: String,
    },
    RewindFork {
        session_id: String,
        message_id: String,
        fallback_context: Option<String>,
    },
    RewindNew {
        fallback_context: Option<String>,
    },
    ContinueLast,
}

impl SessionAction {
    fn is_rewind(&self) -> bool {
        matches!(self, Self::RewindFork { .. } | Self::RewindNew { .. })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OpenedKind {
    #[default]
    New,
    Loaded,
    Resumed,
    Forked,
    Rewound,
}

#[derive(Default)]
pub struct SessionOpened {
    pub kind: OpenedKind,
    pub session_id: String,
    pub cwd: String,
    pub modes: Option<SessionModeState>,
    pub models: Option<LegacySessionModels>,
    pub config_options: Vec<SessionConfigOption>,
    pub fallback_context: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SessionOverrides {
    pub mode: Option<String>,
    pub model: Option<String>,
    pub config_selects: Vec<(String, String)>,
    pub config_bools: Vec<(String, bool)>,
}

/// Sends messages that only matter for the session state in which they were requested.
#[derive(Clone)]
pub(super) struct SessionSender {
    epoch: u64,
    tx: UnboundedSender<AppMsg>,
}

impl SessionSender {
    pub(super) fn send(&self, msg: AppMsg) {
        let _ = self.tx.send(AppMsg::Scoped {
            epoch: self.epoch,
            msg: Box::new(msg),
        });
    }
}

struct OpenSessionTask {
    client: AcpClientHandle,
    caps: AgentCapabilities,
    /// Request template for the workspace of the TUI.
    setup: SessionSetupRequest,
    /// Most recent session in this directory according to the local records.
    local_latest: Option<String>,
}

impl OpenSessionTask {
    async fn run(self, action: SessionAction) -> Result<SessionOpened, RpcError> {
        let action = match action {
            SessionAction::ContinueLast => self.find_last_session().await,
            other => other,
        };
        let existing = |session_id: String, cwd: String| SessionSetupRequest {
            session_id: Some(session_id),
            cwd,
            meta: None,
            ..self.setup.clone()
        };
        let cwd = self.setup.cwd.clone();

        let mut fallback_context = None;
        let (kind, method, req) = match action {
            SessionAction::New | SessionAction::ContinueLast => {
                (OpenedKind::New, "session/new", self.setup.clone())
            }
            SessionAction::Load { .. } | SessionAction::Resume { .. }
                if !self.caps.can_open_sessions() =>
            {
                return Err(RpcError::internal_error(
                    "this agent cannot open earlier sessions",
                ));
            }
            SessionAction::Load { session_id, cwd } if self.caps.load_session => (
                OpenedKind::Loaded,
                "session/load",
                existing(session_id, cwd),
            ),
            SessionAction::Load { session_id, cwd } | SessionAction::Resume { session_id, cwd } => {
                (
                    OpenedKind::Resumed,
                    "session/resume",
                    existing(session_id, cwd),
                )
            }
            SessionAction::Fork { session_id } => (
                OpenedKind::Forked,
                "session/fork",
                existing(session_id, cwd),
            ),
            SessionAction::RewindFork {
                session_id,
                message_id,
                ..
            } => {
                let mut req = existing(session_id, cwd);
                req.meta = Some(serde_json::json!({
                    "jetbrains": { "air": { "fork": { "version": 1, "messageId": message_id } } }
                }));
                (OpenedKind::Rewound, "session/fork", req)
            }
            SessionAction::RewindNew {
                fallback_context: c,
            } => {
                fallback_context = c;
                (OpenedKind::Rewound, "session/new", self.setup.clone())
            }
        };

        let requested_id = match method {
            "session/load" | "session/resume" => req.session_id.clone(),
            _ => None,
        };
        let cwd = req.cwd.clone();
        let resp = self.client.setup_session(method, req).await?;
        let session_id = requested_id.or(resp.session_id).ok_or_else(|| {
            RpcError::internal_error(format!("The {method} response has no sessionId"))
        })?;
        Ok(SessionOpened {
            kind,
            session_id,
            cwd,
            modes: resp.modes,
            models: resp.models,
            config_options: resp.config_options.unwrap_or_default(),
            fallback_context,
        })
    }

    async fn find_last_session(&self) -> SessionAction {
        if !self.caps.can_open_sessions() {
            return SessionAction::New;
        }
        let cwd = &self.setup.cwd;
        let mut found = None;
        if self.caps.supports_list_sessions()
            && let Ok(list) = self.client.list_sessions(Some(cwd), None).await
        {
            found = list
                .sessions
                .into_iter()
                .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
                .map(|s| (s.session_id, s.cwd));
        }
        match found.or_else(|| self.local_latest.clone().map(|id| (id, cwd.clone()))) {
            Some((session_id, cwd)) => SessionAction::Load { session_id, cwd },
            None => SessionAction::New,
        }
    }
}

impl App {
    /// The wanted config options as `_meta`, for agents that can start a session with them.
    fn default_options_meta(&self) -> Option<Value> {
        let mut defaults = self.profile.default_config_options.clone();
        let mut set = |key: &str, value: Option<&String>| {
            if let Some(v) = value {
                defaults.insert(key.to_string(), Value::String(v.clone()));
            }
        };
        set("mode", self.prefs.last_mode_by_agent.get(&self.profile.id));
        set(
            "model",
            self.prefs.last_model_by_agent.get(&self.profile.id),
        );
        set("mode", self.cli_mode.as_ref());
        set("model", self.cli_model.as_ref());
        if let Some(ov) = &self.pending_session_overrides {
            for (id, value) in &ov.config_selects {
                set(id, Some(value));
            }
            set("mode", ov.mode.as_ref());
            set("model", ov.model.as_ref());
            for (id, value) in &ov.config_bools {
                defaults.insert(id.clone(), Value::Bool(*value));
            }
        }
        (!defaults.is_empty()).then(|| {
            serde_json::json!({
                "default_config_options": &defaults,
                "defaultConfigOptions": &defaults,
            })
        })
    }

    /// Starts the agent process and opens a session with `action` once it is ready.
    pub fn connect(&mut self, action: Option<SessionAction>) {
        self.disconnect();
        self.connect_generation += 1;
        let instance = self.connect_generation;
        self.status = ConnectionStatus::Connecting;
        self.pending_action = action;
        self.init = None;
        self.stderr_tail.clear();
        let tx = self.msg_tx.clone();
        let spec = self.profile.to_spawn_spec(self.cwd.clone(), instance);
        let client = match AcpClientHandle::spawn(spec, self.acp_tx.clone()) {
            Ok(client) => client,
            Err(e) => {
                let _ = tx.send(AppMsg::ConnectFailed {
                    instance,
                    error: format!("{e:#}"),
                });
                return;
            }
        };
        self.starting_client = Some(client.clone());
        let meta = self.default_options_meta();
        tokio::spawn(async move {
            let _ = match client.initialize(meta).await {
                Ok(init) => tx.send(AppMsg::Connected {
                    instance,
                    client,
                    init: Box::new(init),
                }),
                Err(e) => {
                    client.shutdown().await;
                    tx.send(AppMsg::ConnectFailed {
                        instance,
                        error: e.user_message(),
                    })
                }
            };
        });
    }

    /// Stops waiting for the answers to all requests that were made for the session so far.
    fn begin_session_epoch(&mut self) {
        self.session_epoch += 1;
        self.settings_in_flight.clear();
        self.requeue_undelivered();
    }

    /// Shuts down the current agent process, if any, in the background.
    fn disconnect(&mut self) {
        self.begin_session_epoch();
        for client in [self.client.take(), self.starting_client.take()]
            .into_iter()
            .flatten()
        {
            self.closing.spawn(async move { client.shutdown().await });
        }
    }

    /// Stops every agent process, including one that is still starting or was just replaced.
    pub async fn shutdown(&mut self) {
        if self.busy
            && let (Some(client), Some(sid)) = (&self.client, &self.session_id)
        {
            let _ = client.cancel(sid);
        }
        self.disconnect();
        while self.closing.join_next().await.is_some() {}
    }

    pub(super) fn on_connected(&mut self, client: AcpClientHandle, init: InitializeResponse) {
        self.starting_client = None;
        if let Some(reason) = client.closed_reason() {
            self.closing.spawn(async move { client.shutdown().await });
            self.on_connect_failed(&reason);
            return;
        }
        if init.protocol_version != PROTOCOL_VERSION {
            self.closing.spawn(async move { client.shutdown().await });
            self.on_connect_failed(&format!(
                "it speaks ACP version {}, but acp-tui supports version {PROTOCOL_VERSION}",
                init.protocol_version
            ));
            return;
        }
        self.client = Some(client);
        self.init = Some(init);
        self.status = ConnectionStatus::Connected;
        if self.prefs.last_agent_id.as_ref() != Some(&self.profile.id) {
            let id = self.profile.id.clone();
            self.update_prefs(|p| p.last_agent_id = Some(id.clone()));
        }
        let action = self.pending_action.take().unwrap_or(SessionAction::New);
        self.open_session(action);
    }

    pub(super) fn on_connect_failed(&mut self, error: &str) {
        self.starting_client = None;
        self.status = ConnectionStatus::Disconnected;
        self.opening = false;
        self.error(format!(
            "Could not start agent \"{}\" ({}): {error}",
            self.profile.id,
            self.profile.command_line_display()
        ));
        self.append_stderr_hint();
        self.info("Press Ctrl+G to choose another agent, or Ctrl+P → Reconnect.");
    }

    pub(super) fn on_disconnected(&mut self, reason: &str) {
        if self.status == ConnectionStatus::Connecting {
            // The failed `initialize` request reports it.
            return;
        }
        self.disconnect();
        self.status = ConnectionStatus::Disconnected;
        self.opening = false;
        self.end_turn("cancelled");
        self.error(format!("Agent disconnected: {reason}"));
        self.append_stderr_hint();
        self.info("Press Ctrl+P → Reconnect, or Ctrl+G to choose another agent.");
    }

    pub fn reconnect(&mut self) {
        let cwd = self.cwd.to_string_lossy().into_owned();
        // The old session still has the turns that an unfinished rewind was about to remove.
        let rewind = self.pending_action.take_if(|a| a.is_rewind());
        let action = match (rewind, self.session_id.clone()) {
            (Some(rewind), _) => rewind,
            (None, Some(session_id)) if self.caps().load_session => {
                SessionAction::Load { session_id, cwd }
            }
            (None, Some(session_id)) if self.caps().supports_resume_session() => {
                SessionAction::Resume { session_id, cwd }
            }
            (None, Some(_)) => SessionAction::New,
            // An earlier attempt did not get as far as opening its session.
            (None, None) => self.pending_action.take().unwrap_or(SessionAction::New),
        };
        let keep_timeline = matches!(action, SessionAction::Resume { .. }) || action.is_rewind();
        let overrides = self.pending_session_overrides.take();
        self.reset_session_state(!keep_timeline);
        self.pending_session_overrides = overrides;
        self.connect(Some(action));
    }

    pub fn switch_agent(&mut self, id: &str) {
        let Some(p) = self.profiles.iter().find(|p| p.id == id).cloned() else {
            self.toast(format!("Unknown agent: {id}"), true);
            return;
        };
        if p.id == self.profile.id {
            self.toast(format!("{id} is already the current agent"), false);
            return;
        }
        self.reclaim_queued();
        self.reset_session_state(true);
        self.agent_commands.clear();
        self.steering_unsupported = false;
        self.profile = p;
        self.connect(Some(SessionAction::New));
    }

    pub(super) fn session_sender(&self) -> SessionSender {
        SessionSender {
            epoch: self.session_epoch,
            tx: self.msg_tx.clone(),
        }
    }

    /// MCP servers whose transport the agent supports.
    fn usable_mcp_servers(&mut self) -> Vec<McpServer> {
        let caps = self.caps().mcp_capabilities;
        let (usable, skipped): (Vec<_>, Vec<_>) = self
            .profile
            .mcp_servers
            .iter()
            .cloned()
            .partition(|s| match s {
                McpServer::Http { kind, .. } if kind == "sse" => caps.sse,
                McpServer::Http { .. } => caps.http,
                McpServer::Stdio { .. } => true,
            });
        if !skipped.is_empty() && self.mcp_notice_generation != self.connect_generation {
            self.mcp_notice_generation = self.connect_generation;
            let names: Vec<&str> = skipped.iter().map(McpServer::name).collect();
            self.toast(
                format!(
                    "Skipped MCP servers (transport not supported by the agent): {}",
                    names.join(", ")
                ),
                true,
            );
        }
        usable
    }

    pub fn open_session(&mut self, action: SessionAction) {
        // Forks and rewinds keep the timeline, and the old session until the new one is open.
        let in_place = matches!(
            action,
            SessionAction::Fork { .. }
                | SessionAction::RewindFork { .. }
                | SessionAction::RewindNew { .. }
        );
        if !in_place && self.session_id.is_some() {
            self.reclaim_queued();
        }
        let Some(client) = self.client.clone() else {
            self.reset_session_state(true);
            if self.status == ConnectionStatus::Connecting {
                self.pending_action = Some(action);
            } else {
                self.connect(Some(action));
            }
            return;
        };
        let caps = self.caps();
        if let Some(old) = self.session_id.clone() {
            if self.busy {
                let _ = client.cancel(&old);
            }
            if !in_place && caps.supports_close_session() {
                tokio::spawn(client.close_session(&old));
            }
        }
        let mcp_servers = self.usable_mcp_servers();
        // The overrides for a rewound session have to survive the reset.
        let meta = self.default_options_meta();
        if in_place {
            self.end_turn("cancelled");
        } else {
            // Without a session, the timeline only has messages about starting up, a session that
            // could not be loaded, or the conversation that is being resumed.
            self.reset_session_state(self.session_id.is_some());
        }
        self.begin_session_epoch();
        self.opening = true;
        // Reconnect tries again if the connection ends before the session is open.
        self.pending_action = Some(action.clone());
        self.pending_updates.clear();

        let cwd = self.cwd.to_string_lossy().into_owned();
        let additional_directories = if caps.supports_additional_directories() {
            self.add_dirs.clone()
        } else {
            if !self.add_dirs.is_empty() {
                self.toast("This agent does not support additional directories", true);
            }
            Vec::new()
        };
        let task = OpenSessionTask {
            local_latest: self
                .store
                .load_session_records()
                .into_iter()
                .find(|r| r.agent_id == self.profile.id && r.cwd == cwd)
                .map(|r| r.session_id),
            client,
            caps,
            setup: SessionSetupRequest {
                session_id: None,
                cwd,
                additional_directories,
                mcp_servers,
                meta,
            },
        };
        let tx = self.session_sender();
        tokio::spawn(async move {
            tx.send(match task.run(action.clone()).await {
                Ok(opened) => AppMsg::SessionOpened(Box::new(opened)),
                Err(error) => AppMsg::SessionOpenFailed { action, error },
            });
        });
    }

    pub(super) fn on_session_open_failed(&mut self, action: SessionAction, error: RpcError) {
        self.opening = false;
        self.pending_action = None;
        // A fork or rewind that failed leaves the original session in place.
        for n in std::mem::take(&mut self.pending_updates) {
            self.on_session_update(n);
        }
        if error.is_auth_required() {
            self.status = ConnectionStatus::AuthRequired;
            self.pending_action = Some(action);
            self.error("The agent requires authentication.");
            self.open_auth_picker();
            return;
        }
        match action {
            SessionAction::RewindFork {
                fallback_context, ..
            } => self.open_session(SessionAction::RewindNew { fallback_context }),
            SessionAction::RewindNew { .. } => {
                self.pending_session_overrides = None;
                self.reclaim_queued();
                self.error(format!(
                    "The conversation was rewound here, but the agent could not start over and \
                     still remembers the undone turns: {}",
                    error.user_message()
                ));
            }
            SessionAction::Load { .. }
            | SessionAction::Resume { .. }
            | SessionAction::ContinueLast => {
                self.error(format!(
                    "Could not open the session: {}",
                    error.user_message()
                ));
                self.info("Starting a new session instead.");
                // The messages were meant for the other conversation.
                self.reclaim_queued();
                self.open_session(SessionAction::New);
            }
            SessionAction::New => {
                self.reclaim_queued();
                self.error(format!(
                    "Could not start a session: {}",
                    error.user_message()
                ));
            }
            SessionAction::Fork { .. } => {
                self.reclaim_queued();
                self.error(format!(
                    "Could not fork the session: {}",
                    error.user_message()
                ));
            }
        }
    }

    pub(super) fn on_session_opened(&mut self, opened: SessionOpened) {
        self.opening = false;
        let action = self.pending_action.take();
        if opened.kind == OpenedKind::New && matches!(action, Some(SessionAction::ContinueLast)) {
            self.info("There is no session to continue here. This is a new one.");
        }
        self.status = ConnectionStatus::Connected;
        let old = self.session_id.replace(opened.session_id.clone());
        if opened.kind == OpenedKind::Rewound
            && let Some(old) = old.filter(|id| *id != opened.session_id)
            && let Some(client) = &self.client
            && self.caps().supports_close_session()
        {
            tokio::spawn(client.close_session(&old));
        }
        match opened.kind {
            OpenedKind::Forked | OpenedKind::Rewound => {
                if opened.modes.is_some() {
                    self.modes = opened.modes;
                }
                if opened.models.is_some() {
                    self.legacy_models = opened.models;
                }
            }
            _ => {
                self.modes = opened.modes;
                self.legacy_models = opened.models;
            }
        }
        if !opened.config_options.is_empty() {
            self.config_options = opened.config_options;
        }

        if self.session_title.is_none() && opened.kind != OpenedKind::New {
            // The replay only has the first message, which is not always the title.
            self.session_title = self
                .store
                .session_title(&self.profile.id, &opened.session_id);
        }

        // Updates that arrived before the response (history replay for `session/load`).
        self.replaying = true;
        for n in std::mem::take(&mut self.pending_updates) {
            // The timeline already shows what a rewound session would replay.
            if opened.kind != OpenedKind::Rewound || !n.update.is_conversation() {
                self.on_session_update(n);
            }
        }
        self.replaying = false;

        match opened.kind {
            OpenedKind::New => {}
            OpenedKind::Loaded => {
                self.session_has_prompt = true;
                self.toast("Session loaded", false);
            }
            OpenedKind::Resumed => {
                self.session_has_prompt = true;
                // A reconnect keeps the timeline.
                self.timeline_complete &= self.timeline.iter().any(starts_turn);
                self.info("Session resumed. The agent does not replay the earlier messages.");
            }
            OpenedKind::Forked => {
                self.session_has_prompt = true;
                self.info(format!(
                    "Forked into a new session ({}).",
                    short_id(&opened.session_id)
                ));
            }
            OpenedKind::Rewound => {
                self.session_has_prompt = self
                    .timeline
                    .iter()
                    .any(|i| matches!(i, TimelineItem::UserMessage { .. }));
                self.pending_rewind_context = opened.fallback_context;
            }
        }
        // Sessions without a prompt are recorded when they get one.
        if self.session_has_prompt {
            self.store.upsert_session_record(
                &self.profile.id,
                &opened.session_id,
                &opened.cwd,
                self.session_title.as_deref().unwrap_or(""),
            );
        }

        self.apply_session_overrides(opened.kind);

        self.send_next_queued();
        self.dirty = true;
    }

    /// Applies settings that were chosen before the session existed.
    fn apply_session_overrides(&mut self, kind: OpenedKind) {
        let overrides = self.pending_session_overrides.take();
        let cli_mode = self.cli_mode.take();
        let cli_model = self.cli_model.take();
        if kind == OpenedKind::Rewound
            && let Some(ov) = overrides
        {
            self.restore_settings(ov);
            return;
        }

        // Precedence: command line, then the user's last choice, then the acp.json defaults.
        // Existing sessions keep their settings unless the command line says otherwise.
        let mut wanted = SessionOverrides::default();
        if kind == OpenedKind::New {
            for (id, value) in self.profile.default_config_options.clone() {
                match value {
                    Value::Bool(b) => wanted.config_bools.push((id, b)),
                    Value::String(s) if id == "mode" => wanted.mode = Some(s),
                    Value::String(s) if id == "model" => wanted.model = Some(s),
                    Value::String(s) => wanted.config_selects.push((id, s)),
                    _ => {}
                }
            }
            let saved = |map: &HashMap<String, String>| map.get(&self.profile.id).cloned();
            wanted.mode = saved(&self.prefs.last_mode_by_agent).or(wanted.mode);
            wanted.model = saved(&self.prefs.last_model_by_agent).or(wanted.model);
        }
        if let Some(name) = cli_mode {
            match find_entry(&self.mode_entries(), &name) {
                Some(id) => wanted.mode = Some(id),
                // `--yolo` only prefers a mode of that name.
                None if self.auto_approve && name == "yolo" => {}
                None => self.report_unknown_choice("mode", &name, &self.mode_entries()),
            }
        }
        if let Some(name) = cli_model {
            match find_entry(&self.model_entries(), &name) {
                Some(id) => wanted.model = Some(id),
                None => self.report_unknown_choice("model", &name, &self.model_entries()),
            }
        }
        self.restore_settings(wanted);
    }

    fn report_unknown_choice(
        &mut self,
        what: &str,
        name: &str,
        entries: &[(String, String, Option<String>)],
    ) {
        let ids: Vec<&str> = entries.iter().map(|(id, _, _)| id.as_str()).collect();
        self.error(if ids.is_empty() {
            format!("--{what} {name} was ignored: this agent has no {what} selection.")
        } else {
            format!(
                "--{what} {name} was ignored: unknown {what}. Available: {}",
                ids.join(", ")
            )
        });
    }

    /// Requests every setting that exists in this session and differs from its current value.
    fn restore_settings(&mut self, wanted: SessionOverrides) {
        if let Some(mode) = wanted.mode
            && let Some(mode) = find_entry(&self.mode_entries(), &mode)
            && self.current_mode_id().as_ref() != Some(&mode)
        {
            self.apply_mode_inner(&mode, false, false);
        }
        if let Some(model) = wanted.model
            && let Some(model) = find_entry(&self.model_entries(), &model)
            && self.current_model_id().as_ref() != Some(&model)
        {
            self.apply_model_inner(&model, false, false);
        }
        let mode_id = self.config_by_category("mode").map(|o| o.id.clone());
        let model_id = self.config_by_category("model").map(|o| o.id.clone());
        for (id, value) in wanted.config_selects {
            if Some(&id) != mode_id.as_ref()
                && Some(&id) != model_id.as_ref()
                && let Some(opt) = self.config_options.iter().find(|o| o.id == id)
                && !opt.is_boolean()
                && opt.current_str() != value
                && opt.options.flatten().iter().any(|o| o.value == value)
            {
                self.set_config_select(id, value);
            }
        }
        for (id, value) in wanted.config_bools {
            if let Some(opt) = self.config_options.iter().find(|o| o.id == id)
                && opt.is_boolean()
                && opt.current_bool() != Some(value)
            {
                self.set_config_bool(id, value);
            }
        }
    }

    pub fn fork_session(&mut self) {
        if self.client.is_none() {
            self.toast("Not connected to an agent", true);
            return;
        }
        if !self.caps().supports_fork_session() {
            self.toast("This agent does not support forking sessions", true);
            return;
        }
        if self.busy || self.opening {
            self.toast(
                "Wait for the current turn to finish (Esc to interrupt)",
                true,
            );
            return;
        }
        if let Some(id) = self.session_id.clone() {
            self.open_session(SessionAction::Fork { session_id: id });
        }
    }

    pub(super) fn logout(&mut self) {
        let Some(client) = self.client.clone() else {
            self.toast("Not connected to an agent", true);
            return;
        };
        if !self.caps().supports_logout() {
            self.toast("This agent does not support logout", true);
            return;
        }
        let tx = self.msg_tx.clone();
        let response = client.logout();
        tokio::spawn(async move {
            let _ = tx.send(match response.await {
                Ok(_) => AppMsg::Info("Signed out".to_string()),
                Err(e) => AppMsg::Error(format!("Logout failed: {}", e.user_message())),
            });
        });
    }

    pub(super) fn start_auth(&mut self, method_id: &str) {
        let Some(method) = self
            .init
            .as_ref()
            .and_then(|i| i.auth_methods.iter().find(|m| m.id == method_id).cloned())
        else {
            return;
        };
        if method.is_terminal() {
            let mut args = self.profile.args.clone();
            args.extend(method.args.clone());
            let mut env = self.profile.env.clone();
            env.extend(method.env.clone());
            self.pending_external = Some(ExternalTerminalCommand {
                label: method.name,
                command: self.profile.command.clone(),
                args,
                env,
                cwd: self.cwd.clone(),
            });
            return;
        }
        let Some(client) = self.client.clone() else {
            self.toast("Not connected to an agent", true);
            return;
        };
        self.toast(format!("Authenticating with {}…", method.name), false);
        let tx = self.msg_tx.clone();
        let instance = self.connect_generation;
        let response = client.authenticate(&method.id);
        tokio::spawn(async move {
            let result = response.await.map(|_| ());
            let _ = tx.send(AppMsg::AuthDone { instance, result });
        });
    }

    pub fn on_external_auth_done(&mut self, success: bool, detail: String) {
        self.dirty = true;
        if success {
            self.toast("Login finished", false);
            self.after_auth_success();
        } else {
            self.error(format!("Login command failed: {detail}"));
        }
    }

    pub(super) fn after_auth_success(&mut self) {
        if self.client.is_none() {
            return;
        }
        self.status = ConnectionStatus::Connected;
        if let Some(action) = self.pending_action.take() {
            self.open_session(action);
        } else if self.session_id.is_none() {
            self.open_session(SessionAction::New);
        } else if let Some(prompt) = self.auth_retry_prompt.take()
            && !self.busy
        {
            // The timeline still shows the message from the first attempt.
            self.send_prompt_with(prompt, false);
        }
    }

    pub(super) fn open_selected_session(&mut self, info: SessionInfo) {
        let caps = self.caps();
        if self.session_id.as_deref() == Some(info.session_id.as_str()) {
            return;
        }
        let title = info.title.clone();
        let action = if caps.load_session {
            SessionAction::Load {
                session_id: info.session_id,
                cwd: info.cwd,
            }
        } else if caps.supports_resume_session() {
            SessionAction::Resume {
                session_id: info.session_id,
                cwd: info.cwd,
            }
        } else {
            self.toast("This agent cannot load or resume sessions", true);
            return;
        };
        self.open_session(action);
        self.session_title = title;
    }
}

/// The id of the entry whose id or name is `query`, ignoring case.
fn find_entry(entries: &[(String, String, Option<String>)], query: &str) -> Option<String> {
    entries
        .iter()
        .find(|(id, _, _)| id == query)
        .or_else(|| {
            entries.iter().find(|(id, name, _)| {
                id.eq_ignore_ascii_case(query) || name.eq_ignore_ascii_case(query)
            })
        })
        .map(|(id, _, _)| id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn login_and_logout_need_a_connection() {
        let mut app = test_app();
        let init = serde_json::json!({ "authMethods": [{ "id": "key", "name": "API key" }] });
        app.init = Some(serde_json::from_value(init).unwrap());
        for command in ["/login", "/logout"] {
            app.toasts.clear();
            app.try_local_command(command);
            app.handle_key(key(crossterm::event::KeyCode::Enter));
            let toast = app.toasts.last().map(|t| t.text.as_str());
            assert_eq!(toast, Some("Not connected to an agent"), "{command}");
        }
    }

    #[test]
    fn messages_return_to_the_input_if_no_session_can_be_started() {
        let mut app = test_app();
        app.status = ConnectionStatus::Connected;
        app.opening = true;
        app.submit_prompt("hello".into());
        assert_eq!(app.queued.len(), 1);
        app.on_session_open_failed(SessionAction::New, RpcError::internal_error("no"));
        assert!(app.queued.is_empty());
        assert_eq!(app.composer.text(), "hello");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn startup_messages_stay_visible_when_the_session_opens() {
        if !python_available() {
            return;
        }
        let mut h = Harness::with(&repo_dir(), null_store(), mock_profile(&[]), |init| {
            init.warnings = vec!["Skipped agent \"X\"".into()];
        });
        // The agent has neither `session/load` nor `session/resume`, so this fails.
        h.app.connect(Some(SessionAction::Resume {
            session_id: "gone".into(),
            cwd: "/".into(),
        }));
        h.pump("a new session", |a| a.session_id.is_some() && !a.opening)
            .await;
        let messages: Vec<&str> = h
            .app
            .timeline
            .iter()
            .filter_map(|item| match item {
                TimelineItem::SystemInfo { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages,
            [
                "Skipped agent \"X\"",
                "Could not open the session: this agent cannot open earlier sessions",
                "Starting a new session instead.",
            ]
        );
        h.shutdown().await;
    }
}
