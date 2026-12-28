//! Permission prompts and elicitation forms requested by the agent.

use super::*;

impl App {
    /// Whether a request belongs to a turn that the user is interrupting.
    fn is_interrupted(&self, session_id: Option<&String>) -> bool {
        self.cancel_requested && (session_id.is_none() || session_id == self.session_id.as_ref())
    }

    pub(super) fn on_permission_request(&mut self, p: PendingPermission) {
        // Subagents can ask too, but their tool calls are not part of this timeline.
        if self.session_id.as_ref() == Some(&p.request.session_id) {
            let tc = p.request.tool_call.clone();
            let idx = self.ensure_tool(&tc.tool_call_id);
            self.apply_tool_fields(
                idx,
                tc.title,
                tc.name,
                tc.kind,
                None,
                tc.content,
                tc.locations,
                tc.raw_input,
                None,
                None,
            );
        }
        if self.is_interrupted(Some(&p.request.session_id)) {
            self.answer_permission(p, RequestPermissionOutcome::Cancelled);
            return;
        }

        if self.auto_approve {
            // "Always" would outlive the moment when auto-approve is switched off again.
            let pick = ["allow_once", "allow_always"].iter().find_map(|kind| {
                let option = p.request.options.iter().find(|o| o.kind == *kind)?;
                Some(option.option_id.clone())
            });
            if let Some(option_id) = pick {
                self.answer_permission(p, RequestPermissionOutcome::Selected { option_id });
                return;
            }
        }
        if self.busy {
            self.turn_gen.pause(Instant::now());
        }
        self.permission_queue.push_back(p);
        self.show_next_interaction();
    }

    fn answer_permission(&mut self, p: PendingPermission, outcome: RequestPermissionOutcome) {
        self.undo_log.refresh(&p.request.tool_call.tool_call_id);
        let _ = p.responder.send(RequestPermissionResponse { outcome });
    }

    pub(super) fn on_elicitation_request(&mut self, e: PendingElicitation) {
        if self.is_interrupted(e.request.session_id.as_ref()) {
            // Dropping the responder answers with "cancel".
            return;
        }
        if self.busy {
            self.turn_gen.pause(Instant::now());
        }
        self.elicitation_queue.push_back(e);
        self.show_next_interaction();
    }

    pub(super) fn modal_is_interaction(&self) -> bool {
        matches!(
            self.modal,
            Some(ActiveModal::Permission(_)) | Some(ActiveModal::Elicitation(_))
        )
    }

    pub(super) fn show_next_interaction(&mut self) {
        if self.modal_is_interaction() {
            return;
        }
        if let Some(p) = self.permission_queue.pop_front() {
            let selected = p
                .request
                .options
                .iter()
                .position(|o| o.kind == "allow_once")
                .unwrap_or(0);
            self.modal = Some(ActiveModal::Permission(PermissionModalState {
                pending: p,
                selected,
                diff_scroll: 0,
            }));
            self.completion = None;
        } else if let Some(e) = self.elicitation_queue.pop_front() {
            let is_url_mode = e.request.mode == "url";
            let fields = build_elicitation_fields(e.request.schema.as_ref());
            self.modal = Some(ActiveModal::Elicitation(ElicitationModalState {
                pending: e,
                is_url_mode,
                fields,
                focused_field: 0,
            }));
            self.completion = None;
        }
    }

    /// Closes prompts whose request the agent has cancelled.
    pub(super) fn close_withdrawn_interactions(&mut self) {
        self.permission_queue.retain(|p| !p.responder.is_closed());
        self.elicitation_queue.retain(|e| !e.responder.is_closed());
        let withdrawn = match &self.modal {
            Some(ActiveModal::Permission(state)) => state.pending.responder.is_closed(),
            Some(ActiveModal::Elicitation(state)) => state.pending.responder.is_closed(),
            _ => false,
        };
        if withdrawn {
            self.modal = None;
            self.toast("The agent withdrew its request", false);
            self.show_next_interaction();
        }
    }

    pub(super) fn cancel_all_interactions(&mut self) {
        let modal = self.modal.take();
        match modal {
            Some(ActiveModal::Permission(state)) => {
                self.answer_permission(state.pending, RequestPermissionOutcome::Cancelled);
            }
            Some(ActiveModal::Elicitation(state)) => {
                let _ = state.pending.responder.send(CreateElicitationResponse {
                    action: "cancel".to_string(),
                    content: None,
                });
            }
            other => self.modal = other,
        }
        for p in std::mem::take(&mut self.permission_queue) {
            self.answer_permission(p, RequestPermissionOutcome::Cancelled);
        }
        for e in self.elicitation_queue.drain(..) {
            let _ = e.responder.send(CreateElicitationResponse {
                action: "cancel".to_string(),
                content: None,
            });
        }
    }

    pub(super) fn respond_permission(&mut self, option_id: Option<String>) {
        if let Some(ActiveModal::Permission(state)) = self.modal.take() {
            let chosen_kind = option_id.as_ref().and_then(|id| {
                state
                    .pending
                    .request
                    .options
                    .iter()
                    .find(|o| o.option_id == *id)
                    .map(|o| o.kind.clone())
            });
            let outcome = match option_id {
                Some(option_id) => RequestPermissionOutcome::Selected { option_id },
                None => RequestPermissionOutcome::Cancelled,
            };
            self.answer_permission(state.pending, outcome);
            if chosen_kind.as_deref() == Some("reject_once")
                || chosen_kind.as_deref() == Some("reject_always")
            {
                self.toast("Rejected — tell the agent what to do differently", false);
            }
        }
        self.show_next_interaction();
    }

    pub(super) fn respond_elicitation(&mut self, action: &str) {
        let Some(ActiveModal::Elicitation(state)) = self.modal.take() else {
            return;
        };
        if action == "accept" && !state.is_url_mode {
            let mut content = HashMap::new();
            for f in &state.fields {
                if let Some(v) = elicitation_field_value(f) {
                    content.insert(f.key.clone(), v);
                } else if f.required {
                    self.toast(format!("\"{}\" is required", f.label), true);
                    self.modal = Some(ActiveModal::Elicitation(state));
                    return;
                }
            }
            let _ = state.pending.responder.send(CreateElicitationResponse {
                action: "accept".to_string(),
                content: Some(content),
            });
        } else {
            let _ = state.pending.responder.send(CreateElicitationResponse {
                action: action.to_string(),
                content: None,
            });
        }
        self.show_next_interaction();
    }
}

pub(super) fn enum_options_from(schema: &Value) -> Option<Vec<(String, String)>> {
    if let Some(one_of) = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(|v| v.as_array())
    {
        let opts: Vec<(String, String)> = one_of
            .iter()
            .filter_map(|o| {
                let v = o.get("const").and_then(|c| c.as_str())?;
                let t = o.get("title").and_then(|t| t.as_str()).unwrap_or(v);
                Some((v.to_string(), t.to_string()))
            })
            .collect();
        if !opts.is_empty() {
            return Some(opts);
        }
    }
    schema.get("enum").and_then(|e| e.as_array()).map(|arr| {
        let names = schema.get("enumNames").and_then(|n| n.as_array());
        arr.iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let val = v.as_str()?;
                let label = names
                    .and_then(|n| n.get(i))
                    .and_then(|n| n.as_str())
                    .unwrap_or(val);
                Some((val.to_string(), label.to_string()))
            })
            .collect()
    })
}

pub fn build_elicitation_fields(schema: Option<&ElicitationSchema>) -> Vec<ElicitationField> {
    let Some(schema) = schema else {
        return Vec::new();
    };
    schema
        .properties
        .iter()
        .map(|(key, prop)| {
            let ty = prop
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("string");
            let kind = match ty {
                "boolean" => ElicitationFieldKind::Boolean,
                "number" => ElicitationFieldKind::Number { integer: false },
                "integer" => ElicitationFieldKind::Number { integer: true },
                "array" => {
                    let options = prop
                        .get("items")
                        .and_then(enum_options_from)
                        .unwrap_or_default();
                    let checked = vec![false; options.len()];
                    ElicitationFieldKind::MultiSelect {
                        options,
                        checked,
                        cursor: 0,
                    }
                }
                _ => match enum_options_from(prop) {
                    Some(options) if !options.is_empty() => {
                        ElicitationFieldKind::SingleSelect { options }
                    }
                    _ => ElicitationFieldKind::Text,
                },
            };
            let default = prop.get("default");
            let text_val = default
                .map(|d| match d {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let bool_val = default.and_then(|d| d.as_bool()).unwrap_or(false);
            let select_idx = match (&kind, default.and_then(|d| d.as_str())) {
                (ElicitationFieldKind::SingleSelect { options }, Some(d)) => {
                    options.iter().position(|(v, _)| v == d).unwrap_or(0)
                }
                _ => 0,
            };
            ElicitationField {
                key: key.clone(),
                label: prop
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or(key)
                    .to_string(),
                description: prop
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(String::from),
                required: schema.required.contains(key),
                kind,
                text_val,
                bool_val,
                select_idx,
            }
        })
        .collect()
}

pub(super) fn edit_elicitation_field(f: &mut ElicitationField, key: KeyEvent) {
    match &mut f.kind {
        ElicitationFieldKind::Text | ElicitationFieldKind::Number { .. } => match key.code {
            KeyCode::Backspace => {
                f.text_val.pop();
            }
            KeyCode::Char('u') if is_ctrl(&key) => f.text_val.clear(),
            KeyCode::Char(c) if !is_ctrl(&key) => f.text_val.push(c),
            _ => {}
        },
        ElicitationFieldKind::Boolean => {
            if matches!(
                key.code,
                KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
            ) {
                f.bool_val = !f.bool_val;
            }
        }
        ElicitationFieldKind::SingleSelect { options } => {
            let n = options.len().max(1);
            match key.code {
                KeyCode::Left => f.select_idx = f.select_idx.checked_sub(1).unwrap_or(n - 1),
                KeyCode::Right | KeyCode::Char(' ') => f.select_idx = (f.select_idx + 1) % n,
                _ => {}
            }
        }
        ElicitationFieldKind::MultiSelect {
            checked, cursor, ..
        } => {
            if key.code == KeyCode::Char(' ')
                && let Some(c) = checked.get_mut(*cursor)
            {
                *c = !*c;
            }
        }
    }
}

pub(super) fn elicitation_field_value(f: &ElicitationField) -> Option<Value> {
    match &f.kind {
        ElicitationFieldKind::Text => {
            (!f.text_val.is_empty()).then(|| Value::String(f.text_val.clone()))
        }
        ElicitationFieldKind::Number { integer } => {
            let t = f.text_val.trim();
            if t.is_empty() {
                return None;
            }
            if *integer {
                t.parse::<i64>().ok().map(Value::from)
            } else {
                t.parse::<f64>().ok().map(Value::from)
            }
        }
        ElicitationFieldKind::Boolean => Some(Value::Bool(f.bool_val)),
        ElicitationFieldKind::SingleSelect { options } => options
            .get(f.select_idx)
            .map(|(v, _)| Value::String(v.clone())),
        ElicitationFieldKind::MultiSelect {
            options, checked, ..
        } => {
            let vals: Vec<Value> = options
                .iter()
                .zip(checked)
                .filter(|(_, c)| **c)
                .map(|((v, _), _)| Value::String(v.clone()))
                .collect();
            (!vals.is_empty() || !f.required).then_some(Value::Array(vals))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_app;
    use serde_json::json;
    use tokio::sync::oneshot;

    fn ask(app: &mut App, message: &str) -> oneshot::Receiver<CreateElicitationResponse> {
        let (responder, rx) = oneshot::channel();
        let request = serde_json::from_value(json!({ "message": message })).unwrap();
        app.on_elicitation_request(PendingElicitation { request, responder });
        rx
    }

    fn shown_question(app: &App) -> Option<&str> {
        match &app.modal {
            Some(ActiveModal::Elicitation(state)) => Some(&state.pending.request.message),
            _ => None,
        }
    }

    #[test]
    fn withdrawn_questions_make_room_for_the_next_one() {
        let mut app = test_app();
        let first = ask(&mut app, "first");
        let second = ask(&mut app, "second");
        let _third = ask(&mut app, "third");

        drop(second);
        app.handle_acp(AcpEvent::RequestCancelled);
        assert_eq!(shown_question(&app), Some("first"));
        drop(first);
        app.handle_acp(AcpEvent::RequestCancelled);
        assert_eq!(shown_question(&app), Some("third"));
        assert!(app.elicitation_queue.is_empty());
    }

    #[test]
    fn form_fields_are_in_the_order_of_the_schema() {
        let schema = serde_json::from_value(json!({
            "properties": { "q1": {}, "q10": {}, "q2": {} },
            "required": ["q2"],
        }))
        .unwrap();
        let fields = build_elicitation_fields(Some(&schema));
        let keys: Vec<(&str, bool)> = fields
            .iter()
            .map(|f| (f.key.as_str(), f.required))
            .collect();
        assert_eq!(keys, [("q1", false), ("q10", false), ("q2", true)]);
    }
}
