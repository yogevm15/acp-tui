//! Sending, steering, queueing and finishing prompts, plus local slash commands.

use super::*;

impl App {
    /// Marks the turn as over: nothing runs any more and nobody waits for an answer.
    pub(super) fn end_turn(&mut self, tool_status: &str) {
        self.busy = false;
        self.turn_started = None;
        self.cancel_requested = false;
        let running: Vec<usize> = self.tool_index.values().copied().collect();
        for idx in running {
            if let Some(TimelineItem::ToolCall(card)) = self.timeline.get_mut(idx)
                && card.is_running()
            {
                // A tool that never started, for example without permission, did not complete.
                let unstarted = card.status == "pending" && tool_status == "completed";
                card.status = if unstarted { "cancelled" } else { tool_status }.to_string();
                card.duration_ms
                    .get_or_insert_with(|| card.started_at.elapsed().as_millis());
                self.touch(idx);
            }
        }
        self.cancel_all_interactions();
        self.undo_log.next_turn();
    }

    /// Sends the next queued message if the session is ready for it.
    pub(super) fn send_next_queued(&mut self) {
        let ready = self.status == ConnectionStatus::Connected
            && self.session_id.is_some()
            && !self.busy
            && !self.opening
            // A message must not overtake a mode or model change that was requested before it.
            && self.settings_in_flight.is_empty();
        if ready && let Some(next) = self.queued.pop_front() {
            self.send_prompt(next);
        }
    }

    /// Queues messages again that were sent, but may not have reached the agent's conversation.
    pub(super) fn requeue_undelivered(&mut self) {
        let undelivered = self.auth_retry_prompt.take().into_iter();
        for prompt in undelivered.chain(self.steering.drain(..)).rev() {
            self.queued.push_front(prompt);
        }
    }

    /// Puts queued messages back into the input when they cannot be sent as planned.
    pub(super) fn reclaim_queued(&mut self) {
        self.requeue_undelivered();
        if self.queued.is_empty() {
            return;
        }
        let mut parts: Vec<String> = self.queued.drain(..).map(|p| p.text).collect();
        if !self.composer.is_empty() {
            parts.push(self.composer.text());
        }
        self.composer.replace_text(&parts.join("\n\n"));
        self.toast("Queued messages moved back to the input", false);
    }

    pub(super) fn on_prompt_done(&mut self, result: Result<PromptResponse, RpcError>) {
        let now = Instant::now();
        let turn_duration = self
            .turn_started
            .take()
            .map(|t| now.saturating_duration_since(t));
        let gen_duration = self.turn_gen.finish(now);
        let chunk_count = self.turn_gen.chunk_count;
        let streamed_chars = self.turn_gen.streamed_chars;
        let cancelled = match &result {
            Ok(r) => r.stop_reason == "cancelled",
            Err(_) => self.cancel_requested,
        };
        // The agent may have finished before it noticed.
        let interrupted = cancelled || self.cancel_requested;
        self.last_turn_cancelled = cancelled;
        self.last_turn_duration = turn_duration.filter(|_| cancelled || result.is_ok());
        let mut turn_usage: Option<Usage> = None;
        let mut had_ok = false;
        match result {
            Ok(resp) => {
                had_ok = true;
                // After a login that the TUI did not see.
                self.status = ConnectionStatus::Connected;
                self.auth_retry_prompt = None;
                if let Some(u) = resp.usage {
                    self.usage.cumulative_tokens += u.total_tokens;
                    self.usage.last_turn_usage = Some(u.clone());
                    turn_usage = Some(u);
                }
                match resp.stop_reason.as_str() {
                    "end_turn" => {}
                    "cancelled" => self.info("Interrupted by user"),
                    "refusal" => self.error("The agent refused to continue."),
                    "max_tokens" => self.error("The reply stopped: maximum token limit reached."),
                    "max_turn_requests" => {
                        self.error("The turn stopped: maximum number of model requests reached.")
                    }
                    other => self.info(format!("Turn ended ({other})")),
                }
            }
            Err(e) => {
                if e.is_auth_required() {
                    self.status = ConnectionStatus::AuthRequired;
                    self.auth_retry_prompt = self.sent_prompt.take();
                    self.error(
                        "The agent requires authentication. The message is sent again after login.",
                    );
                    self.open_auth_picker();
                } else if !self.cancel_requested {
                    self.error(format!("Prompt failed: {}", e.user_message()));
                } else {
                    self.info("Interrupted by user");
                }
            }
        }
        let tps = compute_turn_tps(
            gen_duration,
            chunk_count,
            streamed_chars,
            turn_usage.as_ref(),
        );
        self.last_turn_tps = tps;
        let output_tokens = turn_usage
            .as_ref()
            .map(|u| u.output_tokens)
            .filter(|&t| t > 0);
        let total_tokens = turn_usage
            .as_ref()
            .map(|u| u.total_tokens)
            .filter(|&t| t > 0);
        if had_ok && !cancelled {
            let duration_ms = turn_duration.map(|d| d.as_millis()).unwrap_or(0);
            if tps.is_some()
                || output_tokens.is_some()
                || total_tokens.is_some()
                || duration_ms >= 500
            {
                self.push_item(TimelineItem::TurnSummary {
                    duration_ms,
                    gen_duration_ms: gen_duration.as_millis(),
                    output_tokens,
                    total_tokens,
                    tps: tps.map(|(rate, _)| rate),
                    tps_estimated: tps.is_some_and(|(_, est)| est),
                });
            }
        }
        self.end_turn(match (had_ok, cancelled) {
            (_, true) => "cancelled",
            (true, false) => "completed",
            (false, false) => "failed",
        });
        let context = self.sent_rewind_context.take();
        if !had_ok {
            self.pending_rewind_context = context;
        }
        if had_ok && !interrupted {
            self.send_next_queued();
        } else if self.auth_retry_prompt.is_none() {
            // Whatever comes next should be the user's decision.
            self.reclaim_queued();
        }
    }

    pub fn send_prompt(&mut self, prompt: Prompt) {
        self.send_prompt_with(prompt, true);
    }

    /// `echo`: whether to add the message to the timeline.
    pub(super) fn send_prompt_with(&mut self, prompt: Prompt, echo: bool) {
        let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
            self.queued.push_back(prompt);
            match self.status {
                ConnectionStatus::Disconnected => self.toast(
                    "Not connected — the message waits until the agent reconnects",
                    true,
                ),
                ConnectionStatus::AuthRequired => {
                    self.toast("The message waits until you log in (/login)", true)
                }
                // An earlier attempt to open a session failed.
                ConnectionStatus::Connected if !self.opening => {
                    self.open_session(SessionAction::New)
                }
                _ => {}
            }
            return;
        };
        let mut payload = self.resolve_prompt(&prompt);
        if let Some(ctx) = self.pending_rewind_context.take()
            && let Some(ContentBlock::Text { text: t }) = payload.blocks.first_mut()
        {
            *t = format!("{ctx}\n\n{t}");
            self.sent_rewind_context = Some(ctx);
        }
        if !self.session_has_prompt {
            self.session_has_prompt = true;
            if self.session_title.is_none() {
                self.session_title = Some(title_from_prompt(&prompt.text));
            }
            self.store.upsert_session_record(
                &self.profile.id,
                &sid,
                &self.cwd.to_string_lossy(),
                self.session_title.as_deref().unwrap_or(""),
            );
        }
        if echo {
            self.push_item(TimelineItem::UserMessage {
                id: uuid::Uuid::new_v4().to_string(),
                text: prompt.text.clone(),
                attachments: payload.attached_labels,
                timestamp: chrono::Local::now(),
                steered: false,
            });
        }
        self.sent_prompt = Some(prompt);
        // An action that waited for a login is given up by going on with this session.
        self.pending_action = None;
        self.busy = true;
        self.cancel_requested = false;
        self.turn_started = Some(Instant::now());
        self.turn_gen = TurnGenTracker::default();
        self.scroll_from_bottom = 0;
        let tx = self.session_sender();
        let response = client.prompt(&sid, &payload.blocks);
        tokio::spawn(async move { tx.send(AppMsg::PromptDone(response.await)) });
    }

    /// Reads the mentioned files and tells the user about those that cannot be attached.
    fn resolve_prompt(&mut self, prompt: &Prompt) -> ResolvedPromptPayload {
        let caps = self.caps().prompt_capabilities;
        let payload = build_prompt_blocks(prompt, &self.cwd, &caps);
        for problem in &payload.problems {
            self.toast(problem, true);
        }
        payload
    }

    pub(super) fn steer_or_queue(&mut self, prompt: Prompt) {
        let supports = self
            .init
            .as_ref()
            .is_some_and(InitializeResponse::supports_steering)
            && !self.steering_unsupported;
        let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
            self.queued.push_back(prompt);
            return;
        };
        if !supports {
            self.queued.push_back(prompt);
            self.toast("Queued — sends after the current turn", false);
            return;
        }
        let payload = self.resolve_prompt(&prompt);
        let tx = self.session_sender();
        let response = client.steer(&sid, &payload.blocks);
        self.steering.push(prompt.clone());
        tokio::spawn(async move {
            tx.send(AppMsg::SteerResult {
                prompt,
                attachments: payload.attached_labels,
                result: response.await,
            });
        });
    }

    pub fn cancel_turn(&mut self) {
        if !self.busy {
            return;
        }
        if let (Some(client), Some(sid)) = (&self.client, &self.session_id) {
            let _ = client.cancel(sid);
        }
        self.cancel_requested = true;
        self.cancel_all_interactions();
        self.toast("Interrupting…", false);
    }

    pub(super) fn submit(&mut self) {
        let text = self.composer.text();
        if text.trim().is_empty() {
            return;
        }
        // Pastes are single placeholder characters in `lines`, so mentions in them do not count.
        let prompt = Prompt::new(text.clone(), &self.composer.lines.join("\n"));
        self.composer.record_history(&text);
        self.store.append_history(&text);
        self.composer.take_text();
        self.completion = None;
        self.submit_prompt(prompt);
    }

    /// Runs a local command, or sends, steers or queues the prompt, without touching the input.
    pub(super) fn submit_prompt(&mut self, prompt: Prompt) {
        if self.try_local_command(prompt.text.trim()) {
            return;
        }
        // Messages from before the session was open may still wait for its settings.
        let behind_others = !self.queued.is_empty() && !self.settings_in_flight.is_empty();
        if self.opening || self.status == ConnectionStatus::Connecting {
            self.queued.push_back(prompt);
            self.toast("Queued — sends when the session is ready", false);
        } else if self.busy {
            self.steer_or_queue(prompt);
        } else if behind_others {
            self.queued.push_back(prompt);
        } else {
            self.send_prompt(prompt);
        }
    }

    /// Returns `true` when the TUI handled the slash command itself.
    pub(super) fn try_local_command(&mut self, text: &str) -> bool {
        let Some(rest) = text.strip_prefix('/') else {
            return false;
        };
        let (name, args) = match rest.split_once(char::is_whitespace) {
            Some((n, a)) => (n.to_lowercase(), a.trim().to_string()),
            None => (rest.to_lowercase(), String::new()),
        };
        let Some((_, _, hint)) = LOCAL_COMMANDS.iter().find(|(n, _, _)| *n == name) else {
            return false;
        };
        if !self.tui_owns_command(&name) {
            return false;
        }
        if hint.is_none() && !args.is_empty() {
            self.composer.set_text(text);
            self.toast(format!("/{name} takes no arguments"), true);
            return true;
        }

        match name.as_str() {
            "new" => self.open_session(SessionAction::New),
            "sessions" | "resume" => self.open_sessions_modal(),
            "fork" => self.fork_session(),
            "undo" => self.undo_last_turn(),
            "rewind" => self.open_rewind_modal(),
            "agent" => {
                let ids: Vec<(String, String, Option<String>)> = self
                    .profiles
                    .iter()
                    .map(|p| (p.id.clone(), p.id.clone(), None))
                    .collect();
                match exact_match(&ids, &args) {
                    Some(id) => self.switch_agent(&id),
                    None => {
                        self.open_agent_picker();
                        self.prefill_picker(&args);
                    }
                }
            }
            "model" => match exact_match(&self.model_entries(), &args) {
                Some(id) => self.apply_model(&id),
                None => {
                    self.open_model_picker();
                    self.prefill_picker(&args);
                }
            },
            "mode" => match exact_match(&self.mode_entries(), &args) {
                Some(id) => self.apply_mode(&id),
                None => {
                    self.open_mode_picker();
                    self.prefill_picker(&args);
                }
            },
            "thinking" => {
                let opt = self.thinking_option().cloned();
                match opt {
                    Some(o) if !args.is_empty() && o.is_boolean() => {
                        let on =
                            matches!(args.to_lowercase().as_str(), "true" | "on" | "yes" | "1");
                        self.set_thinking(&o, on);
                    }
                    Some(o) if !args.is_empty() => {
                        let entries: Vec<(String, String, Option<String>)> = o
                            .options
                            .flatten()
                            .into_iter()
                            .map(|x| (x.value, x.name, None))
                            .collect();
                        match exact_match(&entries, &args) {
                            Some(v) => {
                                let label = entries
                                    .iter()
                                    .find(|e| e.0 == v)
                                    .map(|e| e.1.clone())
                                    .unwrap_or(v.clone());
                                if self.set_config_select(o.id.clone(), v) {
                                    self.toast(format!("{} → {label}", o.name), false);
                                }
                            }
                            None => {
                                self.open_thinking_picker();
                                self.prefill_picker(&args);
                            }
                        }
                    }
                    _ => self.open_thinking_picker(),
                }
            }
            "config" => self.open_config_modal(),
            "theme" => {
                let names: Vec<(String, String, Option<String>)> = Theme::all()
                    .into_iter()
                    .map(|t| (t.id.to_string(), t.name.to_string(), None))
                    .collect();
                match exact_match(&names, &args) {
                    Some(id) => self.set_theme(&id),
                    None => {
                        self.open_theme_picker();
                        self.prefill_picker(&args);
                    }
                }
            }
            "export" => self.export_markdown(),
            "copy" => self.copy_last_reply(),
            "clear" => {
                self.clear_timeline();
                self.toast("Timeline cleared (the agent keeps its context)", false);
            }
            "logs" => self.open_logs(),
            "yolo" => self.toggle_auto_approve(),
            "keys" | "help" => self.open_help(),
            "login" => self.open_auth_picker(),
            "logout" => self.logout(),
            "quit" | "exit" => self.should_quit = true,
            _ => return false,
        }
        true
    }
}

pub fn compute_turn_tps(
    gen_duration: Duration,
    chunk_count: usize,
    streamed_chars: usize,
    usage: Option<&Usage>,
) -> Option<(f64, bool)> {
    let secs = gen_duration.as_secs_f64();
    // A reply that arrives in one burst says nothing about the generation speed.
    if secs < 0.5 {
        return None;
    }
    if let Some(out) = usage.map(|u| u.output_tokens).filter(|&t| t > 0) {
        return Some((out as f64 / secs, false));
    }
    if streamed_chars > 0 && chunk_count >= 2 {
        let est_tokens = (streamed_chars as f64 / 4.0).max(1.0);
        return Some((est_tokens / secs, true));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[tokio::test]
    async fn only_typed_mentions_attach_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["secret.txt", "a.txt"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let mut app = test_app();
        app.handle_paste("line\n@secret.txt\nmore".into());
        app.handle_paste(" look at @a.txt".into());
        app.submit();
        let prompt = &app.queued[0];
        assert!(prompt.text.contains("@secret.txt"));
        let payload = build_prompt_blocks(prompt, dir.path(), &PromptCapabilities::default());
        assert_eq!(payload.attached_labels, ["🔗 a.txt"]);
    }

    fn reply(stop_reason: &str) -> Result<PromptResponse, RpcError> {
        Ok(serde_json::from_value(serde_json::json!({ "stopReason": stop_reason })).unwrap())
    }

    #[test]
    fn an_interruption_counts_even_if_the_turn_ended_by_itself() {
        let mut app = test_app();
        app.busy = true;
        app.submit_prompt("next".into());
        app.handle_key(key(KeyCode::Esc));
        app.on_prompt_done(reply("end_turn"));
        assert!(app.queued.is_empty());
        assert_eq!(app.composer.text(), "next");
    }

    #[test]
    fn a_reply_shows_that_the_login_is_no_longer_missing() {
        let mut app = test_app();
        app.status = ConnectionStatus::Connected;
        app.sent_prompt = Some("first".into());
        app.on_prompt_done(Err(RpcError {
            code: -32000,
            message: "Authentication required".into(),
            data: None,
        }));
        assert_eq!(app.status, ConnectionStatus::AuthRequired);
        assert_eq!(app.auth_retry_prompt, Some("first".into()));
        // The user logged in elsewhere and sent the message again.
        app.on_prompt_done(reply("end_turn"));
        assert_eq!(app.status, ConnectionStatus::Connected);
        assert!(app.auth_retry_prompt.is_none());
    }

    #[tokio::test]
    async fn a_message_that_waits_for_a_login_survives_a_reconnect() {
        let mut app = test_app();
        app.profile.command = "/nonexistent".into();
        app.status = ConnectionStatus::AuthRequired;
        app.session_id = Some("s".into());
        app.auth_retry_prompt = Some("first".into());
        app.queued.push_back("second".into());
        app.reconnect();
        assert_eq!(app.queued, ["first".into(), "second".into()]);
    }
}
