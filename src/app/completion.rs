//! Slash command, argument and `@file` completion.

use super::*;

const MAX_FILE_CANDIDATES: usize = 50;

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
        // A popup would capture the Up and Down keys that browse the history.
        let found = if self.composer.is_browsing_history() {
            None
        } else {
            self.find_completions()
        };
        let previous = self.completion.take();
        let Some((kind, query, candidates)) = found.filter(|(_, _, c)| !c.is_empty()) else {
            return;
        };
        // The user's choice stays as long as the text does. Then the best match comes first.
        let chosen = previous
            .filter(|p| p.kind == kind && p.query == query)
            .and_then(|p| p.candidates.into_iter().nth(p.selected))
            .map(|c| c.value);
        let selected = candidates
            .iter()
            .position(|c| match &chosen {
                Some(value) => c.value == *value,
                None => query.is_empty() && c.tag.as_deref() == Some("current"),
            })
            .unwrap_or(0);
        self.completion = Some(CompletionPopup {
            kind,
            query,
            candidates,
            selected,
        });
    }

    /// What the text at the cursor can be completed to: the kind, the text and the candidates.
    fn find_completions(
        &mut self,
    ) -> Option<(CompletionPopupKind, String, Vec<CompletionCandidate>)> {
        if let Some(query) = self.composer.active_slash_query() {
            let candidates = self.slash_candidates(&query);
            return Some((CompletionPopupKind::SlashCommand, query, candidates));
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
            let is_complete = candidates.len() == 1 && candidates[0].value == arg.trim();
            return (!is_complete).then_some((CompletionPopupKind::CommandArg, arg, candidates));
        }
        let (_, query) = self.composer.active_at_mention()?;
        let candidates = self.file_candidates(&query)?;
        Some((CompletionPopupKind::FileMention, query, candidates))
    }

    fn slash_candidates(&self, query: &str) -> Vec<CompletionCandidate> {
        let defs = self.all_slash_defs();
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        rank_candidates(query, &names)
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
            .collect()
    }

    /// Files that match `query`, unless it already names one or the first scan is still running.
    fn file_candidates(&mut self, query: &str) -> Option<Vec<CompletionCandidate>> {
        if !self.file_index_loading && self.file_index.as_ref().is_none_or(FileIndex::is_stale) {
            self.file_index_loading = true;
            let tx = self.msg_tx.clone();
            let cwd = self.cwd.clone();
            tokio::task::spawn_blocking(move || {
                let _ = tx.send(AppMsg::FileIndex(FileIndex::scan(&cwd)));
            });
        }
        let index = self.file_index.as_ref()?;
        if index.contains(query) {
            return None;
        }
        let matches = index.search(query, MAX_FILE_CANDIDATES).into_iter();
        let candidates = matches.map(|f| {
            let (dir, base) = f.rsplit_once('/').unwrap_or(("", f));
            CompletionCandidate {
                value: f.to_string(),
                label: base.to_string(),
                detail: dir.to_string(),
                has_args: false,
                tag: None,
            }
        });
        Some(candidates.collect())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    fn popup(app: &App) -> (Vec<&str>, usize) {
        let popup = app.completion.as_ref().expect("a popup");
        let values = popup.candidates.iter().map(|c| c.value.as_str());
        (values.collect(), popup.selected)
    }

    fn app_with_files(files: &[&str]) -> App {
        let mut app = test_app();
        let files = files.iter().map(|f| f.to_string()).collect();
        app.file_index = Some(FileIndex::new(files));
        app
    }

    #[test]
    fn typing_more_selects_the_best_match() {
        let mut app = test_app();
        type_text(&mut app, "/");
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Down));
        }
        app.refresh_completion();
        assert_eq!(popup(&app).1, 3, "nothing was typed");
        type_text(&mut app, "ex");
        assert_eq!(popup(&app), (vec!["exit", "export"], 0));
    }

    #[test]
    fn the_current_value_is_preselected_until_something_is_typed() {
        let mut app = test_app();
        let current = app.theme.id;
        let position = Theme::all().iter().position(|t| t.id == current).unwrap();
        type_text(&mut app, "/theme ");
        assert_eq!(popup(&app).1, position);
        type_text(&mut app, "n");
        assert_eq!(popup(&app).1, 0);
    }

    #[test]
    fn history_with_commands_and_mentions_can_be_browsed() {
        let mut app = test_app();
        app.file_index = Some(FileIndex::new(vec!["src/main.rs".into()]));
        app.composer = Composer::new(vec!["first".into(), "see @src/mai".into(), "/hel".into()]);
        for expected in ["/hel", "see @src/mai", "first"] {
            app.handle_key(key(KeyCode::Up));
            assert_eq!(app.composer.text(), expected);
            assert!(app.completion.is_none());
        }
        app.handle_key(key(KeyCode::Down));
        type_text(&mut app, "n");
        assert_eq!(popup(&app).0, ["src/main.rs"], "completes after an edit");
    }

    #[test]
    fn enter_sends_a_message_that_ends_in_a_complete_path() {
        let mut app = app_with_files(&["src/main.rs", "src/main.rs.bak"]);
        type_text(&mut app, "explain @src/main.rs");
        app.handle_key(key(KeyCode::Enter));
        assert!(app.composer.is_empty());
        assert_eq!(app.queued[0].text, "explain @src/main.rs");
    }

    #[test]
    fn completed_mentions_replace_the_whole_token() {
        let mut app = app_with_files(&["my notes.md", "src/main.rs"]);
        type_text(&mut app, "@notes");
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.composer.text(), "@\"my notes.md\" ");

        app.composer.set_text("see (@\"my no.txt\":3), ok");
        app.composer.col = "see (@\"my no".len();
        app.refresh_completion();
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.composer.text(), "see (@\"my notes.md\"), ok");
    }

    #[tokio::test]
    async fn a_stale_index_is_replaced_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("old.txt"), "").unwrap();
        let mut h = Harness::new(dir.path(), null_store(), mock_profile(&[]));
        type_text(&mut h.app, "@");
        h.pump("the first scan", |a| a.completion.is_some()).await;
        assert_eq!(popup(&h.app).0, ["old.txt"]);

        std::fs::write(dir.path().join("new.txt"), "").unwrap();
        h.app.file_index.as_mut().unwrap().expire();
        type_text(&mut h.app, "o");
        assert_eq!(popup(&h.app).0, ["old.txt"], "usable during the scan");
        h.app.handle_key(key(KeyCode::Backspace));
        h.pump("the second scan", |a| popup(a).0.len() == 2).await;
    }
}
