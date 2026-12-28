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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenedKind {
    New,
    Loaded,
    Resumed,
    Forked,
    Rewound,
}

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

#[allow(clippy::too_many_arguments)]
pub(super) async fn open_session_task(
    client: AcpClientHandle,
    action: SessionAction,
    cwd: String,
    dirs: Vec<String>,
    mcp: Vec<McpServer>,
    meta: Option<Value>,
    caps: AgentCapabilities,
    local_latest: Option<String>,
) -> Result<SessionOpened, RpcError> {
    let dirs = if caps.supports_additional_directories() {
        dirs
    } else {
        Vec::new()
    };
    let mut action = match action {
        SessionAction::Load { session_id, cwd }
            if !caps.load_session && caps.supports_resume_session() =>
        {
            SessionAction::Resume { session_id, cwd }
        }
        other => other,
    };
    if matches!(action, SessionAction::ContinueLast) {
        let mut found: Option<(String, String)> = None;
        if caps.supports_list_sessions()
            && let Ok(list) = client.list_sessions(Some(&cwd), None).await
        {
            let mut sessions = list.sessions;
            sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            found = sessions.into_iter().next().map(|s| (s.session_id, s.cwd));
        }
        if found.is_none() {
            found = local_latest.map(|id| (id, cwd.clone()));
        }
        action = match found {
            Some((session_id, cwd)) if caps.load_session => SessionAction::Load { session_id, cwd },
            Some((session_id, cwd)) if caps.supports_resume_session() => {
                SessionAction::Resume { session_id, cwd }
            }
            _ => SessionAction::New,
        };
    }

    match action {
        SessionAction::New | SessionAction::ContinueLast => {
            let r = client.new_session(&cwd, dirs, mcp, meta).await?;
            Ok(SessionOpened {
                kind: OpenedKind::New,
                session_id: r.session_id,
                cwd,
                modes: r.modes,
                models: r.models,
                config_options: r.config_options.unwrap_or_default(),
                fallback_context: None,
            })
        }
        SessionAction::Load { session_id, cwd } => {
            let r = client.load_session(&session_id, &cwd, dirs, mcp).await?;
            Ok(SessionOpened {
                kind: OpenedKind::Loaded,
                session_id,
                cwd,
                modes: r.modes,
                models: r.models,
                config_options: r.config_options.unwrap_or_default(),
                fallback_context: None,
            })
        }
        SessionAction::Resume { session_id, cwd } => {
            let r = client.resume_session(&session_id, &cwd, dirs, mcp).await?;
            Ok(SessionOpened {
                kind: OpenedKind::Resumed,
                session_id,
                cwd,
                modes: r.modes,
                models: r.models,
                config_options: r.config_options.unwrap_or_default(),
                fallback_context: None,
            })
        }
        SessionAction::Fork { session_id } => {
            let r = client
                .fork_session(&session_id, &cwd, dirs, mcp, None)
                .await?;
            Ok(SessionOpened {
                kind: OpenedKind::Forked,
                session_id: r.session_id,
                cwd,
                modes: r.modes,
                models: r.models,
                config_options: r.config_options.unwrap_or_default(),
                fallback_context: None,
            })
        }
        SessionAction::RewindFork {
            session_id,
            message_id,
            ..
        } => {
            let fork_meta = serde_json::json!({
                "jetbrains": {
                    "air": {
                        "fork": {
                            "version": 1,
                            "messageId": message_id,
                        }
                    }
                }
            });
            let r = client
                .fork_session(&session_id, &cwd, dirs, mcp, Some(fork_meta))
                .await?;
            Ok(SessionOpened {
                kind: OpenedKind::Rewound,
                session_id: r.session_id,
                cwd,
                modes: r.modes,
                models: r.models,
                config_options: r.config_options.unwrap_or_default(),
                fallback_context: None,
            })
        }
        SessionAction::RewindNew { fallback_context } => {
            let r = client.new_session(&cwd, dirs, mcp, meta).await?;
            Ok(SessionOpened {
                kind: OpenedKind::Rewound,
                session_id: r.session_id,
                cwd,
                modes: r.modes,
                models: r.models,
                config_options: r.config_options.unwrap_or_default(),
                fallback_context,
            })
        }
    }
}

impl App {
    pub(super) fn default_options_meta(&self) -> Option<Value> {
        let mut root = self
            .profile
            .default_options_json
            .clone()
            .unwrap_or_else(|| serde_json::json!({}));
        let mut defaults = root
            .get("default_config_options")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        if let Some(m) = self.prefs.last_mode_by_agent.get(&self.profile.id) {
            defaults["mode"] = Value::String(m.clone());
        }
        if let Some(m) = self.prefs.last_model_by_agent.get(&self.profile.id) {
            defaults["model"] = Value::String(m.clone());
        }
        if let Some(m) = &self.cli_mode {
            defaults["mode"] = Value::String(m.clone());
        }
        if let Some(m) = &self.cli_model {
            defaults["model"] = Value::String(m.clone());
        }
        if let Some(ov) = &self.pending_session_overrides {
            for (k, v) in &ov.config_selects {
                defaults[k] = Value::String(v.clone());
            }
            for (k, v) in &ov.config_bools {
                defaults[k] = Value::Bool(*v);
            }
            if let Some(m) = &ov.mode {
                defaults["mode"] = Value::String(m.clone());
            }
            if let Some(m) = &ov.model {
                defaults["model"] = Value::String(m.clone());
            }
        }
        if defaults.as_object().is_some_and(|o| o.is_empty()) {
            return None;
        }
        root["default_config_options"] = defaults.clone();
        root["defaultConfigOptions"] = defaults;
        Some(root)
    }

    pub fn connect(&mut self, action: Option<SessionAction>) {
        self.connect_generation += 1;
        let instance = self.connect_generation;
        self.status = ConnectionStatus::Connecting;
        self.pending_action = action;
        self.init = None;
        let spec = self.profile.to_spawn_spec(self.cwd.clone(), instance);
        let meta = self.default_options_meta();
        let acp_tx = self.acp_tx.clone();
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            match AcpClientHandle::spawn(spec, acp_tx).await {
                Ok(client) => match client.initialize(meta).await {
                    Ok(init) => {
                        let _ = tx.send(AppMsg::Connected {
                            instance,
                            client,
                            init,
                        });
                    }
                    Err(e) => {
                        client.shutdown().await;
                        let _ = tx.send(AppMsg::ConnectFailed {
                            instance,
                            error: format!("initialize failed: {e}"),
                        });
                    }
                },
                Err(e) => {
                    let _ = tx.send(AppMsg::ConnectFailed {
                        instance,
                        error: format!("{e:#}"),
                    });
                }
            }
        });
    }

    pub fn reconnect(&mut self) {
        if let Some(c) = self.client.take() {
            tokio::spawn(async move { c.shutdown().await });
        }
        let action = match &self.session_id {
            Some(id) if self.caps().load_session => SessionAction::Load {
                session_id: id.clone(),
                cwd: self.cwd.to_string_lossy().into_owned(),
            },
            Some(id) if self.caps().supports_resume_session() => SessionAction::Resume {
                session_id: id.clone(),
                cwd: self.cwd.to_string_lossy().into_owned(),
            },
            _ => SessionAction::New,
        };
        let keep_timeline = matches!(action, SessionAction::Resume { .. });
        self.reset_session_state(!keep_timeline);
        self.connect(Some(action));
    }

    pub fn switch_agent(&mut self, id: &str) {
        let Some(p) = self.profiles.iter().find(|p| p.id == id).cloned() else {
            self.toast(format!("Unknown agent: {id}"), true);
            return;
        };
        if let Some(c) = self.client.take() {
            tokio::spawn(async move { c.shutdown().await });
        }
        self.reset_session_state(true);
        self.agent_commands.clear();
        self.steering_unsupported = false;
        self.profile = p;
        self.prefs.last_agent_id = Some(id.to_string());
        self.store.save_prefs(&self.prefs);
        self.connect(Some(SessionAction::New));
    }

    pub fn open_session(&mut self, action: SessionAction) {
        let Some(client) = self.client.clone() else {
            self.pending_action = Some(action);
            return;
        };
        if self.busy
            && let Some(sid) = &self.session_id
        {
            let _ = client.cancel(sid);
        }
        let caps = self.caps();
        let preserve_timeline = matches!(
            action,
            SessionAction::Fork { .. }
                | SessionAction::RewindFork { .. }
                | SessionAction::RewindNew { .. }
        );
        if !preserve_timeline {
            if let (Some(old), true) = (self.session_id.clone(), caps.supports_close_session()) {
                let c = client.clone();
                tokio::spawn(async move {
                    let _ = c.close_session(&old).await;
                });
            }
            self.reset_session_state(true);
        } else {
            if matches!(
                action,
                SessionAction::RewindFork { .. } | SessionAction::RewindNew { .. }
            ) && let (Some(old), true) = (self.session_id.clone(), caps.supports_close_session())
                && matches!(action, SessionAction::RewindNew { .. })
            {
                let c = client.clone();
                tokio::spawn(async move {
                    let _ = c.close_session(&old).await;
                });
            }
            self.busy = false;
            self.session_id = None;
        }
        self.opening = true;
        self.pending_updates.clear();
        let local_latest = self
            .store
            .load_session_records()
            .into_iter()
            .find(|r| r.agent_id == self.profile.id && r.cwd == self.cwd.to_string_lossy())
            .map(|r| r.session_id);
        let tx = self.msg_tx.clone();
        let cwd = self.cwd.to_string_lossy().into_owned();
        let dirs = self.add_dirs.clone();
        let mcp = self.profile.mcp_servers.clone();
        let meta = self.default_options_meta();
        tokio::spawn(async move {
            let result = open_session_task(
                client,
                action.clone(),
                cwd,
                dirs,
                mcp,
                meta,
                caps,
                local_latest,
            )
            .await;
            let _ = match result {
                Ok(opened) => tx.send(AppMsg::SessionOpened(opened)),
                Err(error) => tx.send(AppMsg::SessionOpenFailed { action, error }),
            };
        });
    }

    pub(super) fn on_session_opened(&mut self, opened: SessionOpened) {
        self.opening = false;
        self.status = ConnectionStatus::Connected;
        self.session_id = Some(opened.session_id.clone());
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

        // Updates that arrived before the response (history replay for `session/load`).
        let buffered = std::mem::take(&mut self.pending_updates);
        if opened.kind != OpenedKind::Rewound {
            self.replaying = true;
            for n in buffered {
                if n.session_id == opened.session_id {
                    self.apply_session_update(n);
                } else {
                    self.route_foreign_update(n);
                }
            }
            self.replaying = false;
        }

        match opened.kind {
            OpenedKind::New => {}
            OpenedKind::Loaded => {
                self.session_has_prompt = true;
                self.toast("Session loaded", false);
            }
            OpenedKind::Resumed => {
                self.session_has_prompt = true;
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
        if opened.kind != OpenedKind::New {
            self.store.upsert_session_record(
                &self.profile.id,
                &opened.session_id,
                &opened.cwd,
                self.session_title.as_deref().unwrap_or(""),
            );
        }

        self.apply_session_overrides(opened.kind);

        if let Some(p) = self.initial_prompt.take() {
            self.send_prompt(p);
        } else if let Some(next) = self.queued.pop_front() {
            self.send_prompt(next);
        }
        self.dirty = true;
    }

    pub(super) fn apply_session_overrides(&mut self, kind: OpenedKind) {
        let overrides = self.pending_session_overrides.take();
        let cli_mode = self.cli_mode.take();
        let cli_model = self.cli_model.take();

        if kind == OpenedKind::Rewound
            && let Some(ov) = overrides
        {
            if let Some(mode) = ov.mode
                && self.mode_entries().iter().any(|(id, _, _)| *id == mode)
                && self.current_mode_id().as_deref() != Some(mode.as_str())
            {
                self.apply_mode_inner(&mode, false, false);
            }
            if let Some(model) = ov.model
                && self.current_model_id().as_deref() != Some(model.as_str())
                && (self.model_entries().iter().any(|(id, _, _)| *id == model)
                    || self.config_by_category("model").is_some())
            {
                self.apply_model_inner(&model, false, false);
            }
            let mode_opt_id = self.config_by_category("mode").map(|o| o.id.clone());
            let model_opt_id = self.config_by_category("model").map(|o| o.id.clone());
            for (id, val) in ov.config_selects {
                if mode_opt_id.as_deref() == Some(id.as_str())
                    || model_opt_id.as_deref() == Some(id.as_str())
                {
                    continue;
                }
                if self
                    .config_options
                    .iter()
                    .find(|o| o.id == id)
                    .is_some_and(|o| !o.is_boolean() && o.current_str() != val)
                {
                    self.set_config_select_inner(id, val, false);
                }
            }
            for (id, val) in ov.config_bools {
                if self
                    .config_options
                    .iter()
                    .find(|o| o.id == id)
                    .is_some_and(|o| o.is_boolean() && o.current_bool() != Some(val))
                {
                    self.set_config_bool(id, val);
                }
            }
            return;
        }

        if let Some(mode) = cli_mode {
            let exists = self.mode_entries().iter().any(|(id, _, _)| *id == mode);
            if exists && self.current_mode_id().as_deref() != Some(mode.as_str()) {
                self.apply_mode_inner(&mode, true, true);
            }
        } else if kind == OpenedKind::New
            && let Some(mode) = self.prefs.last_mode_by_agent.get(&self.profile.id).cloned()
        {
            let exists = self.mode_entries().iter().any(|(id, _, _)| *id == mode);
            if exists && self.current_mode_id().as_deref() != Some(mode.as_str()) {
                self.apply_mode_inner(&mode, false, false);
            }
        }

        if let Some(model) = cli_model {
            let entries = self.model_entries();
            if let Some((id, _, _)) = entries
                .iter()
                .find(|(id, name, _)| *id == model || name.eq_ignore_ascii_case(&model))
                .cloned()
                && self.current_model_id().as_deref() != Some(id.as_str())
            {
                self.apply_model_inner(&id, true, true);
            }
        } else if kind == OpenedKind::New
            && let Some(model) = self
                .prefs
                .last_model_by_agent
                .get(&self.profile.id)
                .cloned()
        {
            let exists = self.model_entries().iter().any(|(id, _, _)| *id == model);
            if exists && self.current_model_id().as_deref() != Some(model.as_str()) {
                self.apply_model_inner(&model, false, false);
            }
        }
    }

    pub fn fork_session(&mut self) {
        if !self.caps().supports_fork_session() {
            self.toast("This agent does not support forking sessions", true);
            return;
        }
        if let Some(id) = self.session_id.clone() {
            self.open_session(SessionAction::Fork { session_id: id });
        }
    }

    pub(super) fn logout(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.caps().supports_logout() {
            self.toast("This agent does not support logout", true);
            return;
        }
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            let _ = match client.logout().await {
                Ok(_) => tx.send(AppMsg::Info("Signed out".to_string())),
                Err(e) => tx.send(AppMsg::Error(format!("Logout failed: {}", e.message))),
            };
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
            return;
        };
        self.toast(format!("Authenticating with {}…", method.name), false);
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            let result = client.authenticate(&method.id).await.map(|_| ());
            let _ = tx.send(AppMsg::AuthDone(result));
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
        if self.session_id.is_none() {
            let action = self.pending_action.take().unwrap_or(SessionAction::New);
            if let Some(p) = self.auth_retry_prompt.take() {
                self.queued.push_front(p);
            }
            self.open_session(action);
        } else if let Some(p) = self.auth_retry_prompt.take()
            && !self.busy
        {
            self.send_prompt(p);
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
