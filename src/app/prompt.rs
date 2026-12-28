//! Sending, steering, queueing and finishing prompts, plus local slash commands.

use super::*;

impl App {
    pub(super) fn on_prompt_done(&mut self, result: Result<PromptResponse, RpcError>) {
        self.busy = false;
        let now = Instant::now();
        let turn_duration = self
            .turn_started
            .take()
            .map(|t| now.saturating_duration_since(t));
        self.last_turn_duration = turn_duration;
        let gen_duration = self.turn_gen.finish(now);
        let chunk_count = self.turn_gen.chunk_count;
        let streamed_chars = self.turn_gen.streamed_chars;
        let cancelled = match &result {
            Ok(r) => r.stop_reason == "cancelled",
            Err(_) => self.cancel_requested,
        };
        let mut turn_usage: Option<Usage> = None;
        let mut had_ok = false;
        match result {
            Ok(resp) => {
                had_ok = true;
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
                    self.auth_retry_prompt =
                        self.timeline.iter().rev().find_map(|item| match item {
                            TimelineItem::UserMessage { text, .. } => Some(text.clone()),
                            _ => None,
                        });
                    self.error(
                        "The agent requires authentication. The message is sent again after login.",
                    );
                    self.open_auth_picker();
                } else if !self.cancel_requested {
                    self.error(format!("Prompt failed: {}", e.message));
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
        if had_ok && (!cancelled || tps.is_some()) {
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
        if cancelled {
            let ids: Vec<usize> = self.tool_index.values().copied().collect();
            for idx in ids {
                if let Some(TimelineItem::ToolCall(card)) = self.timeline.get_mut(idx)
                    && card.is_running()
                {
                    card.status = "cancelled".to_string();
                    self.touch(idx);
                }
            }
        }
        self.cancel_requested = false;
        self.cancel_all_interactions();
        if let Some(next) = self.queued.pop_front() {
            self.send_prompt(next);
        }
    }

    pub fn send_prompt(&mut self, text: String) {
        let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
            self.queued.push_back(text);
            if self.status == ConnectionStatus::Disconnected {
                self.toast(
                    "Not connected — the message waits until the agent reconnects",
                    true,
                );
            }
            return;
        };
        let caps = self.caps().prompt_capabilities;
        let mut payload = build_prompt_blocks(&text, &self.cwd, &caps);
        if let Some(ctx) = self.pending_rewind_context.take()
            && let Some(ContentBlock::Text { text: t }) = payload.blocks.first_mut()
        {
            *t = format!("{ctx}\n\n{t}");
        }
        if !self.session_has_prompt {
            self.session_has_prompt = true;
            if self.session_title.is_none() {
                self.session_title = Some(title_from_prompt(&text));
            }
            self.store.upsert_session_record(
                &self.profile.id,
                &sid,
                &self.cwd.to_string_lossy(),
                self.session_title.as_deref().unwrap_or(""),
            );
        }
        self.push_item(TimelineItem::UserMessage {
            id: uuid::Uuid::new_v4().to_string(),
            text,
            attachments: payload.attached_labels,
            timestamp: chrono::Local::now(),
            steered: false,
        });
        self.busy = true;
        self.cancel_requested = false;
        self.turn_started = Some(Instant::now());
        self.turn_gen = TurnGenTracker::default();
        self.scroll_from_bottom = 0;
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            let result = client.prompt(&sid, payload.blocks).await;
            let _ = tx.send(AppMsg::PromptDone {
                session_id: sid,
                result,
            });
        });
    }

    pub(super) fn steer_or_queue(&mut self, text: String) {
        let supports = self
            .init
            .as_ref()
            .is_some_and(InitializeResponse::supports_steering)
            && !self.steering_unsupported;
        let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
            self.queued.push_back(text);
            return;
        };
        if !supports {
            self.queued.push_back(text);
            self.toast("Queued — sends after the current turn", false);
            return;
        }
        let caps = self.caps().prompt_capabilities;
        let payload = build_prompt_blocks(&text, &self.cwd, &caps);
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            let result = client.steer(&sid, payload.blocks).await;
            let _ = tx.send(AppMsg::SteerResult {
                text,
                attachments: payload.attached_labels,
                result,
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
        self.composer.record_history(&text);
        self.store.save_history(self.composer.history());
        self.composer.take_text();
        self.completion = None;
        if self.try_local_command(text.trim()) {
            return;
        }
        if self.opening || self.status == ConnectionStatus::Connecting {
            self.queued.push_back(text);
            self.toast("Queued — sends when the session is ready", false);
        } else if self.busy {
            self.steer_or_queue(text);
        } else {
            self.send_prompt(text);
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
        if !LOCAL_COMMANDS.iter().any(|(n, _, _)| *n == name) || !self.tui_owns_command(&name) {
            return false;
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
                        self.set_config_bool(o.id.clone(), on);
                        self.toast(
                            format!("{} → {}", o.name, if on { "on" } else { "off" }),
                            false,
                        );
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
                                self.set_config_select(o.id.clone(), v);
                                self.toast(format!("{} → {label}", o.name), false);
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
            "logs" => {
                self.modal = Some(ActiveModal::Logs(LogsModalState {
                    scroll: 0,
                    filter: String::new(),
                }))
            }
            "yolo" => self.toggle_auto_approve(),
            "keys" | "help" => self.modal = Some(ActiveModal::Help(HelpModalState { scroll: 0 })),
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
    if secs < 0.02 || (chunk_count <= 1 && secs < 0.05) {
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
