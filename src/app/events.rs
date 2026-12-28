//! Dispatch of messages from background tasks and events from the ACP connection.

use super::*;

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
                text,
                attachments,
                result,
            } => {
                let injected = matches!(
                    &result,
                    Ok(v) if v.get("outcome").and_then(|o| o.as_str()) == Some("injected")
                );
                if injected {
                    self.push_item(TimelineItem::UserMessage {
                        id: uuid::Uuid::new_v4().to_string(),
                        text,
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
                    if self.busy {
                        self.queued.push_back(text);
                        self.toast("Queued — sends after the current turn", false);
                    } else {
                        self.send_prompt(text);
                    }
                }
            }
            AppMsg::SessionsListed(sessions) => {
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
                    state.sessions.retain(|s| s.session_id != session_id);
                    let len = state.filtered_indices().len();
                    state.selected = state.selected.min(len.saturating_sub(1));
                }
                self.toast("Session deleted", false);
            }
            AppMsg::SettingChanged(change) => self.on_setting_changed(change),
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
            AppMsg::FileIndex(files) => {
                self.file_index = Some(files);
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
            AcpEvent::ElicitationComplete { elicitation_id } => {
                self.toast(
                    format!("Elicitation {} complete", short_id(&elicitation_id)),
                    false,
                );
            }
            AcpEvent::TerminalUpdated(snap) => {
                let id = snap.terminal_id.clone();
                update_terminal_map(&mut self.terminals, snap);
                if let Some(&idx) = self.terminal_owner.get(&id) {
                    self.touch(idx);
                }
            }
            AcpEvent::FileWritten(rec) => {
                self.fs_write_counter += 1;
                let stats = count_diff(rec.old_text.as_deref(), &rec.new_text);
                let key = format!("fs:{}", self.fs_write_counter);
                self.file_changes
                    .entry(rec.path.clone())
                    .or_default()
                    .insert(key.clone(), stats);
                if !self.replaying
                    && let Some(turn_user_idx) = self.current_turn_user_idx()
                {
                    self.file_undo_log.push(FileEditRecord {
                        turn_user_idx,
                        path: rec.path,
                        restore: FileRestoreContent::Exact(rec.old_text),
                        fs_stats: Some((key, stats)),
                    });
                }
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
                                priority: "medium".to_string(),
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
