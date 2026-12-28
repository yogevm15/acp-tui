//! Slash command, argument and `@file` completion.

use super::*;

impl App {
    /// Whether the TUI answers `/name` itself instead of passing it to the agent.
    pub(super) fn tui_owns_command(&self, name: &str) -> bool {
        let agent_has = self
            .agent_commands
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(name));
        match name {
            "model" => !self.model_entries().is_empty() || !agent_has,
            "mode" => !self.mode_entries().is_empty() || !agent_has,
            "thinking" => self.thinking_option().is_some() || !agent_has,
            "undo" | "rewind" => true,
            _ => LOCAL_COMMANDS.iter().any(|(n, _, _)| *n == name) && !agent_has,
        }
    }

    pub fn all_slash_defs(&self) -> Vec<SlashCommandDef> {
        let mut out: Vec<SlashCommandDef> = self
            .agent_commands
            .iter()
            .filter(|c| !self.tui_owns_command(&c.name.to_lowercase()))
            .cloned()
            .collect();
        for (name, desc, hint) in LOCAL_COMMANDS {
            if self.tui_owns_command(name) {
                out.push(SlashCommandDef {
                    name: (*name).to_string(),
                    description: (*desc).to_string(),
                    hint: hint.map(String::from),
                    is_builtin_ui: true,
                });
            }
        }
        out
    }

    /// Values for the argument of a TUI command, for `/model <tab>` style completion.
    pub(super) fn command_arg_candidates(&self, cmd: &str) -> Option<Vec<CompletionCandidate>> {
        if !self.tui_owns_command(cmd) {
            return None;
        }
        let from_entries = |entries: Vec<(String, String, Option<String>)>,
                            current: Option<String>| {
            entries
                .into_iter()
                .map(|(id, name, desc)| CompletionCandidate {
                    tag: (Some(&id) == current.as_ref()).then(|| "current".to_string()),
                    detail: {
                        let d = desc.unwrap_or_default();
                        let d = d
                            .strip_prefix(name.as_str())
                            .unwrap_or(&d)
                            .trim()
                            .to_string();
                        if !d.is_empty() {
                            d
                        } else if id != name {
                            id.clone()
                        } else {
                            String::new()
                        }
                    },
                    label: name,
                    value: id,
                    has_args: false,
                })
                .collect::<Vec<_>>()
        };
        let list = match cmd {
            "model" => from_entries(self.model_entries(), self.current_model_id()),
            "mode" => from_entries(self.mode_entries(), self.current_mode_id()),
            "thinking" => {
                let opt = self.thinking_option()?;
                let entries = if opt.is_boolean() {
                    vec![
                        ("true".to_string(), "on".to_string(), None),
                        ("false".to_string(), "off".to_string(), None),
                    ]
                } else {
                    opt.options
                        .flatten()
                        .into_iter()
                        .map(|o| (o.value, o.name, o.description))
                        .collect()
                };
                from_entries(entries, Some(opt.current_str()))
            }
            "agent" => self
                .profiles
                .iter()
                .map(|p| CompletionCandidate {
                    value: p.id.clone(),
                    label: p.id.clone(),
                    detail: p.command_line_display(),
                    has_args: false,
                    tag: if p.id == self.profile.id {
                        Some("current".to_string())
                    } else if !p.available {
                        Some("not found".to_string())
                    } else {
                        None
                    },
                })
                .collect(),
            "theme" => Theme::all()
                .into_iter()
                .map(|t| CompletionCandidate {
                    value: t.id.to_string(),
                    label: t.name.to_string(),
                    detail: t.id.to_string(),
                    has_args: false,
                    tag: (t.id == self.theme.id).then(|| "current".to_string()),
                })
                .collect(),
            _ => return None,
        };
        Some(list)
    }

    pub fn refresh_completion(&mut self) {
        let prev_selected = self.completion.as_ref().map(|c| c.selected).unwrap_or(0);
        if let Some(q) = self.composer.active_slash_query() {
            let defs = self.all_slash_defs();
            let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
            let candidates: Vec<CompletionCandidate> = rank_candidates(&q, &names)
                .into_iter()
                .map(|i| {
                    let d = &defs[i];
                    CompletionCandidate {
                        label: format!(
                            "/{}{}",
                            d.name,
                            d.hint.as_ref().map(|h| format!(" {h}")).unwrap_or_default()
                        ),
                        detail: d.description.clone(),
                        has_args: d.hint.is_some(),
                        value: d.name.clone(),
                        tag: Some(if d.is_builtin_ui { "tui" } else { "agent" }.to_string()),
                    }
                })
                .collect();
            self.set_completion(CompletionPopupKind::SlashCommand, candidates, prev_selected);
            return;
        }
        if let Some((cmd, arg)) = self.composer.active_command_arg()
            && let Some(all) = self.command_arg_candidates(&cmd)
        {
            let keys: Vec<String> = all
                .iter()
                .map(|c| format!("{} {}", c.label, c.value))
                .collect();
            let candidates: Vec<CompletionCandidate> = rank_candidates(&arg, &keys)
                .into_iter()
                .map(|i| all[i].clone())
                .collect();
            let exact = candidates.len() == 1 && candidates[0].value == arg.trim();
            if exact {
                self.completion = None;
            } else {
                let selected = if self
                    .completion
                    .as_ref()
                    .is_some_and(|c| matches!(c.kind, CompletionPopupKind::CommandArg))
                {
                    prev_selected
                } else {
                    candidates
                        .iter()
                        .position(|c| c.tag.as_deref() == Some("current"))
                        .unwrap_or(0)
                };
                self.set_completion(CompletionPopupKind::CommandArg, candidates, selected);
            }
            return;
        }
        if let Some((_, q)) = self.composer.active_at_mention() {
            if self.file_index.is_none() {
                if !self.file_index_loading {
                    self.file_index_loading = true;
                    let tx = self.msg_tx.clone();
                    let cwd = self.cwd.clone();
                    tokio::task::spawn_blocking(move || {
                        let files = scan_workspace_files(&cwd, 30_000);
                        let _ = tx.send(AppMsg::FileIndex(files));
                    });
                }
                self.completion = None;
                return;
            }
            let files = self.file_index.as_deref().unwrap_or(&[]);
            let mut scored: Vec<(i64, &String)> = files
                .iter()
                .filter_map(|f| fuzzy_score(&q, f).map(|s| (s, f)))
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
            let candidates: Vec<CompletionCandidate> = scored
                .into_iter()
                .take(50)
                .map(|(_, f)| {
                    let (dir, base) = match f.rsplit_once('/') {
                        Some((d, b)) => (d.to_string(), b.to_string()),
                        None => (String::new(), f.clone()),
                    };
                    CompletionCandidate {
                        value: f.clone(),
                        label: base,
                        detail: dir,
                        has_args: false,
                        tag: None,
                    }
                })
                .collect();
            self.set_completion(CompletionPopupKind::FileMention, candidates, prev_selected);
            return;
        }
        self.completion = None;
    }

    pub(super) fn set_completion(
        &mut self,
        kind: CompletionPopupKind,
        candidates: Vec<CompletionCandidate>,
        selected: usize,
    ) {
        self.completion = (!candidates.is_empty()).then(|| CompletionPopup {
            kind,
            selected: selected.min(candidates.len().saturating_sub(1)),
            candidates,
        });
    }

    pub(super) fn accept_completion(&mut self, submit_if_complete: bool) {
        let Some(popup) = self.completion.take() else {
            return;
        };
        let Some(c) = popup.candidates.get(popup.selected).cloned() else {
            return;
        };
        match popup.kind {
            CompletionPopupKind::SlashCommand => {
                self.composer
                    .complete_slash_command(&c.value, c.has_args || !submit_if_complete);
                if submit_if_complete && !c.has_args {
                    self.submit();
                } else {
                    self.refresh_completion();
                }
            }
            CompletionPopupKind::CommandArg => {
                self.composer.complete_command_arg(&c.value);
                if submit_if_complete {
                    self.submit();
                }
            }
            CompletionPopupKind::FileMention => self.composer.complete_at_mention(&c.value),
        }
    }
}
