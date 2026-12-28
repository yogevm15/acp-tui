//! Dispatch of messages from background tasks and events from the ACP connection.

use super::*;
use crate::acp::fs_handler::FileContent;

impl App {
    pub fn handle_msg(&mut self, msg: AppMsg) {
        self.dirty = true;
        match msg {
            AppMsg::Scoped { epoch, msg } => {
                if epoch == self.session_epoch {
                    self.handle_msg(*msg);
                }
            }
            AppMsg::Connected {
                instance,
                client,
                init,
            } => {
                // A replaced connection was already shut down.
                if instance == self.connect_generation {
                    self.on_connected(client, *init);
                }
            }
            AppMsg::ConnectFailed { instance, error } => {
                if instance == self.connect_generation {
                    self.on_connect_failed(&error);
                }
            }
            AppMsg::SessionOpened(opened) => self.on_session_opened(*opened),
            AppMsg::SessionOpenFailed { action, error } => {
                self.on_session_open_failed(action, error);
            }
            AppMsg::PromptDone(result) => self.on_prompt_done(result),
            AppMsg::SteerResult {
                prompt,
                attachments,
                result,
            } => {
                // Without an entry, the message is already back in the input.
                let sent = self.steering.iter().position(|p| *p == prompt);
                if let Some(pos) = sent {
                    self.steering.remove(pos);
                }
                let injected = matches!(
                    &result,
                    Ok(v) if v.get("outcome").and_then(|o| o.as_str()) == Some("injected")
                );
                if injected {
                    self.push_item(TimelineItem::UserMessage {
                        id: uuid::Uuid::new_v4().to_string(),
                        text: prompt.text,
                        attachments,
                        timestamp: chrono::Local::now(),
                        steered: true,
                    });
                    self.scroll_from_bottom = 0;
                } else {
                    if let Err(e) = &result
                        && e.code == ERR_METHOD_NOT_FOUND
                    {
                        self.steering_unsupported = true;
                    }
                    if sent.is_some() {
                        self.queued.push_back(prompt);
                        if self.busy {
                            self.toast("Queued — sends after the current turn", false);
                        }
                        self.send_next_queued();
                    }
                }
            }
            AppMsg::SessionsListed {
                instance,
                sessions,
                error,
            } => {
                if instance != self.connect_generation {
                    return;
                }
                if let Some(e) = error {
                    self.toast(format!("session/list failed: {}", e.user_message()), true);
                }
                if let Some(ActiveModal::Sessions(state)) = self.modal.as_mut() {
                    state.sessions = sessions;
                    state.loading = false;
                    state.selected = 0;
                }
            }
            AppMsg::SessionDeleted {
                agent_id,
                session_id,
            } => {
                self.store.remove_session_record(&agent_id, &session_id);
                if let Some(ActiveModal::Sessions(state)) = self.modal.as_mut() {
                    state.remove(&session_id);
                }
                self.toast("Session deleted", false);
            }
            AppMsg::LinkOpened { url, result } => self.on_link_opened(&url, result),
            AppMsg::SettingAnswered(result) => self.on_setting_answered(result),
            AppMsg::AuthDone { instance, result } => {
                if instance != self.connect_generation {
                    return;
                }
                match result {
                    Ok(()) => {
                        self.toast("Authenticated", false);
                        self.after_auth_success();
                    }
                    Err(e) => self.error(format!("Authentication failed: {}", e.user_message())),
                }
            }
            AppMsg::FileIndex(index) => {
                self.file_index = Some(index);
                self.file_index_loading = false;
                self.refresh_completion();
            }
            AppMsg::Info(t) => self.toast(t, false),
            AppMsg::Error(t) => self.toast(t, true),
        }
    }

    pub(super) fn append_stderr_hint(&mut self) {
        if self.stderr_tail.is_empty() {
            return;
        }
        let tail: Vec<String> = self
            .stderr_tail
            .iter()
            .rev()
            .take(6)
            .rev()
            .cloned()
            .collect();
        self.error(format!("Agent stderr:\n{}", tail.join("\n")));
    }

    /// Handles an event unless it comes from a connection that was replaced.
    pub fn handle_agent_event(&mut self, ev: AgentEvent) {
        // Dropping a stale permission or elicitation request answers it with "cancelled".
        if ev.instance == self.connect_generation {
            self.handle_acp(ev.event);
        }
    }

    pub fn handle_acp(&mut self, ev: AcpEvent) {
        match ev {
            AcpEvent::RpcLog(entry) => {
                merge_rpc_log(&mut self.rpc_logs, entry);
                if matches!(self.modal, Some(ActiveModal::Logs(_))) {
                    self.dirty = true;
                }
                return;
            }
            AcpEvent::StderrLine(line) => {
                if self.stderr_tail.len() >= 200 {
                    self.stderr_tail.pop_front();
                }
                self.stderr_tail.push_back(line);
                return;
            }
            _ => {}
        }
        self.dirty = true;
        match ev {
            AcpEvent::SessionUpdate(n) => {
                if self.opening {
                    self.pending_updates.push(n);
                } else {
                    self.on_session_update(n);
                }
            }
            AcpEvent::PermissionRequest(p) => self.on_permission_request(p),
            AcpEvent::ElicitationRequest(e) => self.on_elicitation_request(e),
            AcpEvent::RequestCancelled => self.close_withdrawn_interactions(),
            AcpEvent::ElicitationComplete { elicitation_id } => {
                self.toast(
                    format!("Elicitation {} complete", short_id(&elicitation_id)),
                    false,
                );
            }
            AcpEvent::TerminalUpdated(snap) => {
                let id = snap.terminal_id.clone();
                self.terminals.insert(id.clone(), snap);
                self.touch_terminal(&id);
            }
            AcpEvent::FileWritten(rec) => {
                let after = FileContent::Bytes(rec.new_text.into_bytes());
                self.undo_log.record(&rec.path, rec.before, after, (0, 0));
            }
            AcpEvent::ExtNotification { method, params } => {
                if method.ends_with("update_todos")
                    && let Some(todos) = params.get("todos").and_then(|t| t.as_array())
                {
                    self.plan = todos
                        .iter()
                        .filter_map(|t| {
                            let content = t
                                .get("content")
                                .or_else(|| t.get("title"))
                                .and_then(|c| c.as_str())?;
                            let status = t
                                .get("status")
                                .and_then(|s| s.as_str())
                                .unwrap_or("pending")
                                .to_lowercase();
                            let status = if status.contains("progress") {
                                "in_progress"
                            } else if status.contains("complete") || status == "done" {
                                "completed"
                            } else {
                                "pending"
                            };
                            Some(PlanEntry {
                                content: content.to_string(),
                                status: status.to_string(),
                            })
                        })
                        .collect();
                }
            }
            AcpEvent::Disconnected { reason } => self.on_disconnected(&reason),
            AcpEvent::RpcLog(_) | AcpEvent::StderrLine(_) => {}
        }
    }
}
