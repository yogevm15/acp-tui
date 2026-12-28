//! Permission prompts and elicitation forms requested by the agent.

use super::modal_input::edit_line;
use super::*;

/// Typing this shortly before a request appears means that the user may still be typing.
const RECENT_TYPING: Duration = Duration::from_millis(1000);

/// How long the user must stop typing before a request accepts an answer.
const TYPING_PAUSE: Duration = Duration::from_millis(500);
/// How long a permission dialog that follows another one ignores answers.
const READING_PAUSE: Duration = Duration::from_millis(400);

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

    pub(super) fn answer_permission(
        &mut self,
        p: PendingPermission,
        outcome: RequestPermissionOutcome,
    ) {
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

    /// Whether the agent waits for an answer that another open dialog hides.
    pub fn interaction_is_waiting(&self) -> bool {
        !self.permission_queue.is_empty() || !self.elicitation_queue.is_empty()
    }

    /// Shows the next request of the agent, unless a dialog is open. It is called again when that
    /// dialog closes.
    ///
    /// A request can appear while the user is typing, and the next key must not answer it by
    /// accident. After recent typing, text therefore still goes to the input until there is a pause.
    pub(super) fn show_next_interaction(&mut self) {
        if self.modal.is_some() || !self.interaction_is_waiting() {
            return;
        }
        // The first Esc must answer the request.
        self.clear_selection();
        self.completion = None;
        self.typing_guard = self
            .last_typed_at
            .is_some_and(|t| t.elapsed() < RECENT_TYPING)
            .then(Instant::now);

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
                detail: None,
            }));
        } else if let Some(e) = self.elicitation_queue.pop_front() {
            self.modal = Some(ActiveModal::Elicitation(ElicitationModalState {
                is_url_mode: e.request.mode == "url",
                link: LinkState::NotOpened,
                fields: build_elicitation_fields(e.request.schema.as_ref()),
                focused_field: 0,
                pending: e,
            }));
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

    pub fn typing_guard_active(&self) -> bool {
        self.typing_guard
            .is_some_and(|t| t.elapsed() < TYPING_PAUSE)
    }

    /// Sends keys to the input that the user was still typing when a request appeared. Returns
    /// whether the key was consumed.
    pub(super) fn redirect_typing(&mut self, key: KeyEvent) -> bool {
        if self.is_early_answer(&key) {
            self.follow_up_at = Some(Instant::now());
            return true;
        }
        if !self.modal_is_interaction() || !self.typing_guard_active() {
            return false;
        }
        if is_typing(&key) {
            self.handle_composer_key(key);
        } else if key.code != KeyCode::Enter {
            return false;
        }
        self.note_redirected_typing();
        true
    }

    /// Whether a key would answer a permission request that only just took the place of another,
    /// so that a double press or key repeat does not approve what nobody has read.
    fn is_early_answer(&self, key: &KeyEvent) -> bool {
        let answers = key.code == KeyCode::Enter || is_typing(key);
        answers
            && !self.typing_guard_active()
            && matches!(self.modal, Some(ActiveModal::Permission(_)))
            && self
                .follow_up_at
                .is_some_and(|t| t.elapsed() < READING_PAUSE)
    }

    /// Restarts the wait for a pause.
    pub(super) fn note_redirected_typing(&mut self) {
        let now = Some(Instant::now());
        self.typing_guard = now;
        self.last_typed_at = now;
    }

    /// Continues after a request was answered.
    pub(super) fn after_interaction(&mut self) {
        // The next request may be answered at once, because the answer to this one was not typing.
        // That is not so for Esc and Ctrl+C, which also work while the user types.
        if !self.typing_guard_active() {
            self.last_typed_at = None;
        }
        self.show_next_interaction();
        self.follow_up_at = Some(Instant::now());
    }

    pub(super) fn cancel_all_interactions(&mut self) {
        match self.modal.take() {
            Some(ActiveModal::Permission(state)) => {
                self.answer_permission(state.pending, RequestPermissionOutcome::Cancelled);
            }
            // Dropping the responder of an elicitation answers with "cancel".
            Some(ActiveModal::Elicitation(_)) => {}
            other => self.modal = other,
        }
        for p in std::mem::take(&mut self.permission_queue) {
            self.answer_permission(p, RequestPermissionOutcome::Cancelled);
        }
        self.elicitation_queue.clear();
    }

    /// Answers with the chosen option, or with "cancelled" if the agent offered no suitable one.
    pub(super) fn respond_permission(
        &mut self,
        state: PermissionModalState,
        option: Option<PermissionOption>,
    ) {
        match option.as_ref().map(|o| o.kind.as_str()) {
            Some("reject_once") => {
                self.toast("Rejected — tell the agent what to do differently", false)
            }
            Some("reject_always") => self.toast("Rejected, now and in the future", false),
            _ => {}
        }
        let outcome = match option {
            Some(o) => RequestPermissionOutcome::Selected {
                option_id: o.option_id,
            },
            None => RequestPermissionOutcome::Cancelled,
        };
        self.answer_permission(state.pending, outcome);
        self.after_interaction();
    }

    pub(super) fn respond_elicitation(
        &mut self,
        state: ElicitationModalState,
        action: &str,
        content: Option<HashMap<String, Value>>,
    ) {
        let _ = state.pending.responder.send(CreateElicitationResponse {
            action: action.to_string(),
            content,
        });
        self.after_interaction();
    }

    /// Submits the form, or returns it with the focus on the first field that needs attention.
    pub(super) fn submit_form(
        &mut self,
        mut state: ElicitationModalState,
    ) -> Option<ElicitationModalState> {
        match form_content(&state.fields) {
            Ok(content) => {
                self.respond_elicitation(state, "accept", Some(content));
                None
            }
            Err((field, problem)) => {
                state.focused_field = field;
                self.toast(problem, true);
                Some(state)
            }
        }
    }

    /// Opens the link of a URL elicitation. The request is accepted once that worked, or when the
    /// user confirms after a failure.
    pub(super) fn open_link(
        &mut self,
        mut state: ElicitationModalState,
    ) -> Option<ElicitationModalState> {
        match state.link {
            LinkState::Opening => {}
            LinkState::Failed => {
                self.respond_elicitation(state, "accept", None);
                return None;
            }
            LinkState::NotOpened => {
                let url = state.pending.request.url.clone().unwrap_or_default();
                if !is_web_link(&url) {
                    self.toast("Only http and https links can be opened", true);
                    return Some(state);
                }
                state.link = LinkState::Opening;
                let tx = self.msg_tx.clone();
                // Starting a browser can take a moment.
                tokio::task::spawn_blocking(move || {
                    let result = open::that_detached(&url).map_err(|e| e.to_string());
                    let _ = tx.send(AppMsg::LinkOpened { url, result });
                });
            }
        }
        Some(state)
    }

    pub(super) fn on_link_opened(&mut self, url: &str, result: Result<(), String>) {
        let expected = matches!(
            &self.modal,
            Some(ActiveModal::Elicitation(e))
                if e.link == LinkState::Opening && e.pending.request.url.as_deref() == Some(url)
        );
        if !expected {
            return;
        }
        let Some(ActiveModal::Elicitation(mut state)) = self.modal.take() else {
            return;
        };
        match result {
            Ok(()) => self.respond_elicitation(state, "accept", None),
            Err(e) => {
                state.link = LinkState::Failed;
                self.modal = Some(ActiveModal::Elicitation(state));
                self.copy_to_clipboard(url, "The link was copied to the clipboard");
                self.toast(format!("Could not start a browser: {e}"), true);
            }
        }
    }
}

fn is_web_link(url: &str) -> bool {
    let url = url.to_ascii_lowercase();
    url.starts_with("https://") || url.starts_with("http://")
}

/// The string options of a schema as `(value, label)`.
fn enum_options_from(schema: &Value) -> Option<Vec<(String, String)>> {
    let titled = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|o| {
            let value = o.get("const")?.as_str()?;
            let title = o.get("title").and_then(Value::as_str).unwrap_or(value);
            Some((value.to_string(), title.to_string()))
        });
    let options: Vec<_> = titled.collect();
    if !options.is_empty() {
        return Some(options);
    }
    let names = schema.get("enumNames").and_then(Value::as_array);
    let options: Vec<_> = schema
        .get("enum")?
        .as_array()?
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            let value = v.as_str()?;
            let name = names.and_then(|n| n.get(i)?.as_str()).unwrap_or(value);
            Some((value.to_string(), name.to_string()))
        })
        .collect();
    (!options.is_empty()).then_some(options)
}

pub fn build_elicitation_fields(schema: Option<&ElicitationSchema>) -> Vec<ElicitationField> {
    let Some(schema) = schema else {
        return Vec::new();
    };
    schema
        .properties
        .iter()
        .map(|(key, prop)| {
            let text = |name: &str| prop.get(name).and_then(Value::as_str).map(String::from);
            let required = schema.required.contains(key);
            ElicitationField {
                key: key.clone(),
                label: text("title").unwrap_or_else(|| key.clone()),
                description: text("description"),
                required,
                kind: field_kind(prop, required),
            }
        })
        .collect()
}

fn field_kind(prop: &Value, required: bool) -> ElicitationFieldKind {
    let default = prop.get("default");
    let input = |schema: &Value, list: bool| ElicitationFieldKind::Input {
        text: default.map(default_text).unwrap_or_default(),
        ty: match schema.get("type").and_then(Value::as_str) {
            Some("integer") => InputType::Integer,
            Some("number") => InputType::Number,
            _ => InputType::Text,
        },
        list,
    };
    match prop.get("type").and_then(Value::as_str) {
        // A required answer is visibly "no" until it is changed.
        Some("boolean") => ElicitationFieldKind::Boolean(
            default
                .and_then(Value::as_bool)
                .or(required.then_some(false)),
        ),
        Some("array") => {
            let items = prop.get("items").unwrap_or(&Value::Null);
            let Some(options) = enum_options_from(items) else {
                return input(items, true);
            };
            let defaults = default.and_then(Value::as_array);
            let is_default =
                |value: &str| defaults.is_some_and(|d| d.iter().any(|d| d.as_str() == Some(value)));
            ElicitationFieldKind::MultiSelect {
                checked: options.iter().map(|(v, _)| is_default(v)).collect(),
                options,
                cursor: 0,
                answered: defaults.is_some(),
            }
        }
        _ => match enum_options_from(prop) {
            Some(options) => {
                let default = default.and_then(Value::as_str);
                ElicitationFieldKind::SingleSelect {
                    selected: default.and_then(|d| options.iter().position(|(v, _)| v == d)),
                    options,
                }
            }
            None => input(prop, false),
        },
    }
}

fn default_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(default_text).collect();
            items.join(", ")
        }
        _ => String::new(),
    }
}

pub(super) fn edit_elicitation_field(f: &mut ElicitationField, key: KeyEvent) {
    let change = matches!(
        key.code,
        KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
    );
    match &mut f.kind {
        ElicitationFieldKind::Input { text, .. } => {
            edit_line(key, text);
        }
        ElicitationFieldKind::Boolean(value) if change => {
            *value = match value {
                Some(true) => Some(false),
                Some(false) if !f.required => None,
                _ => Some(true),
            };
        }
        ElicitationFieldKind::SingleSelect { options, selected } if change => {
            let forward = key.code != KeyCode::Left;
            *selected = next_option(*selected, options.len(), !f.required, forward);
        }
        ElicitationFieldKind::MultiSelect {
            checked,
            cursor,
            answered,
            ..
        } if key.code == KeyCode::Char(' ') => {
            if let Some(c) = checked.get_mut(*cursor) {
                *c = !*c;
                *answered = true;
            }
        }
        _ => {}
    }
}

/// Cycles through the options and, for an `optional` answer, through "not set".
fn next_option(
    selected: Option<usize>,
    len: usize,
    optional: bool,
    forward: bool,
) -> Option<usize> {
    let last = len.saturating_sub(1);
    let (start, end) = if forward { (0, last) } else { (last, 0) };
    match selected {
        None => Some(start),
        Some(i) if i == end => (!optional).then_some(start),
        Some(i) if forward => Some(i + 1),
        Some(i) => Some(i - 1),
    }
}

/// The answers of a form by key, or the index of the first field with a problem and its description.
fn form_content(fields: &[ElicitationField]) -> Result<HashMap<String, Value>, (usize, String)> {
    let mut content = HashMap::new();
    for (i, f) in fields.iter().enumerate() {
        match elicitation_field_value(f) {
            Ok(Some(value)) => {
                content.insert(f.key.clone(), value);
            }
            Ok(None) if !f.required => {}
            Ok(None) => return Err((i, format!("\"{}\" is required", f.label))),
            Err(problem) => return Err((i, format!("\"{}\" {problem}", f.label))),
        }
    }
    Ok(content)
}

/// The value of a field, `None` if it was not answered, or what is wrong with it.
fn elicitation_field_value(f: &ElicitationField) -> Result<Option<Value>, &'static str> {
    Ok(match &f.kind {
        ElicitationFieldKind::Input {
            text,
            ty,
            list: false,
        } => {
            if text.is_empty() || (*ty != InputType::Text && text.trim().is_empty()) {
                None
            } else {
                Some(parse_input(text, *ty)?)
            }
        }
        ElicitationFieldKind::Input {
            text,
            ty,
            list: true,
        } => {
            let items = text
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(|item| parse_input(item, *ty))
                .collect::<Result<Vec<_>, _>>()?;
            (!items.is_empty()).then_some(Value::Array(items))
        }
        ElicitationFieldKind::Boolean(value) => value.map(Value::Bool),
        ElicitationFieldKind::SingleSelect { options, selected } => selected
            .and_then(|i| options.get(i))
            .map(|(value, _)| Value::from(value.as_str())),
        ElicitationFieldKind::MultiSelect {
            options,
            checked,
            answered,
            ..
        } => {
            let values: Vec<Value> = options
                .iter()
                .zip(checked)
                .filter(|(_, checked)| **checked)
                .map(|((value, _), _)| Value::from(value.as_str()))
                .collect();
            let given = *answered && !(f.required && values.is_empty());
            given.then_some(Value::Array(values))
        }
    })
}

fn parse_input(text: &str, ty: InputType) -> Result<Value, &'static str> {
    let integer = || text.trim().parse::<i64>().map(Value::from);
    match ty {
        InputType::Text => Ok(Value::from(text)),
        InputType::Integer => integer().map_err(|_| "must be a whole number"),
        InputType::Number => integer().or_else(|_| {
            // JSON has no infinity or NaN.
            let number = text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
            number.map(Value::from).ok_or("must be a number")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use serde_json::json;
    use tokio::sync::oneshot::Receiver;

    const ALL_KINDS: &[&str] = &["allow_once", "allow_always", "reject_once"];

    fn ask(app: &mut App, kinds: &[&str]) -> Receiver<RequestPermissionResponse> {
        let tool = json!({ "toolCallId": "t", "title": "rm -rf /" });
        request_permission(app, "s", tool, kinds)
    }

    /// The chosen option, or "cancelled".
    fn chosen(answer: &mut Receiver<RequestPermissionResponse>) -> String {
        match answer.try_recv().expect("an answer").outcome {
            RequestPermissionOutcome::Selected { option_id } => option_id,
            RequestPermissionOutcome::Cancelled => "cancelled".into(),
        }
    }

    fn pause_typing(app: &mut App) {
        assert!(app.typing_guard.is_some());
        app.typing_guard = Instant::now().checked_sub(TYPING_PAUSE);
    }

    #[test]
    fn typing_does_not_answer_a_permission_request() {
        let mut app = test_app();
        app.busy = true;
        type_text(&mut app, "please w");
        let mut answer = ask(&mut app, ALL_KINDS);
        type_text(&mut app, "ait1");
        app.handle_key(key(KeyCode::Backspace));
        app.handle_key(key(KeyCode::Enter));
        app.handle_paste(" a\nb".into());
        assert!(answer.try_recv().is_err());
        assert_eq!(app.composer.text(), "please wait a\nb");
        assert!(
            screen(&mut app, 100, 30)
                .concat()
                .contains("keys go to the input until you pause typing")
        );

        pause_typing(&mut app);
        app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(chosen(&mut answer), "allow_once");
        assert_eq!(app.composer.text(), "please wait a\nb");
    }

    #[test]
    fn a_request_without_recent_typing_accepts_an_answer_at_once() {
        let mut app = test_app();
        type_text(&mut app, "x");
        app.last_typed_at = Instant::now().checked_sub(RECENT_TYPING);
        let mut first = ask(&mut app, ALL_KINDS);
        let mut second = ask(&mut app, ALL_KINDS);
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(chosen(&mut first), "allow_once");
        assert!(second.try_recv().is_err(), "a double press answers once");
        app.follow_up_at = Instant::now().checked_sub(READING_PAUSE);
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(chosen(&mut second), "allow_always");
        assert!(app.modal.is_none());
    }

    #[test]
    fn rejecting_and_interrupting_work_while_typing() {
        let mut app = test_app();
        app.busy = true;
        type_text(&mut app, "x");
        let mut first = ask(&mut app, ALL_KINDS);
        let mut second = ask(&mut app, ALL_KINDS);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(chosen(&mut first), "reject_once");
        type_text(&mut app, "a");
        assert_eq!(app.composer.text(), "xa");
        app.handle_key(ctrl('c'));
        assert_eq!(chosen(&mut second), "cancelled");
        assert!(app.cancel_requested && app.modal.is_none());
    }

    #[test]
    fn a_request_waits_until_another_dialog_is_closed() {
        let mut app = test_app();
        app.handle_key(ctrl('p'));
        type_text(&mut app, "the");
        let mut answer = ask(&mut app, ALL_KINDS);
        type_text(&mut app, "m");
        let Some(ActiveModal::CommandPalette(p)) = &app.modal else {
            panic!("the palette was replaced");
        };
        assert_eq!(p.query, "them");
        let rows = screen(&mut app, 100, 30);
        assert!(rows[29].contains("The agent waits for your answer"));

        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(app.modal, Some(ActiveModal::Permission(_))));
        // The key that closed the palette may repeat.
        app.handle_key(key(KeyCode::Enter));
        assert!(answer.try_recv().is_err());
        pause_typing(&mut app);
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(chosen(&mut answer), "allow_once");
    }

    #[test]
    fn answer_keys_respect_the_offered_options() {
        let mut app = test_app();
        let kinds = &["allow_always", "reject_always"];
        let mut answer = ask(&mut app, kinds);
        app.handle_key(key(KeyCode::Char('y')));
        assert!(answer.try_recv().is_err());
        assert_eq!(
            app.toasts.last().unwrap().text,
            "The agent offers no \"allow once\" option"
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
        assert!(answer.try_recv().is_err());
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(chosen(&mut answer), "reject_always");

        // Esc does not create a permanent rule, and Ctrl+C works without a running turn.
        for k in [key(KeyCode::Esc), ctrl('c')] {
            let mut answer = ask(&mut app, kinds);
            app.handle_key(k);
            assert_eq!(chosen(&mut answer), "cancelled");
            assert!(app.modal.is_none());
        }
    }

    fn form(properties: Value, required: &[&str]) -> Value {
        json!({
            "mode": "form",
            "message": "Please fill in",
            "schema": { "properties": properties, "required": required }
        })
    }

    fn accepted(answer: &mut Receiver<CreateElicitationResponse>) -> Value {
        let answer = answer.try_recv().expect("an answer");
        assert_eq!(answer.action, "accept");
        json!(answer.content.unwrap())
    }

    #[test]
    fn untouched_optional_fields_are_not_submitted() {
        let mut app = test_app();
        let options = json!({ "type": "string", "enum": ["x", "y"] });
        let properties = json!({
            "zeta": { "type": "string" },
            "choice": options,
            "flag": { "type": "boolean" },
            "sure": { "type": "boolean" },
            "many": { "type": "array", "items": options },
            "preset": { "type": "array", "items": options, "default": ["y"] },
            "tags": { "type": "array", "items": { "type": "integer" } },
        });
        let mut answer = request_input(&mut app, form(properties.clone(), &["sure"]));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            accepted(&mut answer),
            json!({ "sure": false, "preset": ["y"] })
        );

        let mut answer = request_input(&mut app, form(properties, &["sure"]));
        let Some(ActiveModal::Elicitation(e)) = &app.modal else {
            panic!("no form");
        };
        let keys: Vec<&str> = e.fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(
            keys,
            ["zeta", "choice", "flag", "sure", "many", "preset", "tags"]
        );
        let mut press = |code| app.handle_key(key(code));
        press(KeyCode::Tab);
        press(KeyCode::Left); // y
        press(KeyCode::Tab);
        press(KeyCode::Right); // yes
        press(KeyCode::Tab);
        press(KeyCode::Tab);
        press(KeyCode::Down); // the second option
        press(KeyCode::Char(' '));
        press(KeyCode::Tab);
        press(KeyCode::Char(' ')); // x as well
        press(KeyCode::Tab);
        app.handle_paste("1, 2\r\n".into());
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            accepted(&mut answer),
            json!({
                "choice": "y", "flag": true, "sure": false,
                "many": ["y"], "preset": ["x", "y"], "tags": [1, 2]
            })
        );
    }

    #[test]
    fn optional_answers_can_be_unset_again() {
        assert_eq!(next_option(None, 2, true, true), Some(0));
        assert_eq!(next_option(Some(1), 2, true, true), None);
        assert_eq!(next_option(Some(1), 2, false, true), Some(0));
        assert_eq!(next_option(None, 2, true, false), Some(1));
        assert_eq!(next_option(Some(0), 2, true, false), None);
        assert_eq!(next_option(Some(0), 1, false, false), Some(0));
    }

    #[test]
    fn invalid_input_is_reported_at_its_field() {
        let mut app = test_app();
        let properties = json!({
            "name": { "type": "string" },
            "age": { "type": "integer", "title": "Age" },
            "size": { "type": "number", "title": "Size" },
            "color": { "type": "string", "title": "Color", "enum": ["red"] },
        });
        let mut answer = request_input(&mut app, form(properties, &["color"]));
        let mut submit = |app: &mut App, field: usize, text: &str| {
            let Some(ActiveModal::Elicitation(e)) = app.modal.as_mut() else {
                panic!("no form");
            };
            e.focused_field = field;
            app.handle_key(ctrl('u'));
            type_text(app, text);
            if let Some(ActiveModal::Elicitation(e)) = app.modal.as_mut() {
                e.focused_field = 0;
            }
            app.handle_key(key(KeyCode::Enter));
            let Some(ActiveModal::Elicitation(e)) = &app.modal else {
                panic!("the form was submitted");
            };
            assert!(answer.try_recv().is_err());
            (e.focused_field, app.toasts.last().unwrap().text.clone())
        };
        let problem = |field, text: &str| (field, text.to_string());
        assert_eq!(
            submit(&mut app, 1, "4.5"),
            problem(1, "\"Age\" must be a whole number")
        );
        assert_eq!(submit(&mut app, 1, "4").0, 3);
        assert_eq!(
            submit(&mut app, 2, "inf"),
            problem(2, "\"Size\" must be a number")
        );
        assert_eq!(
            submit(&mut app, 2, "1.5"),
            problem(3, "\"Color\" is required")
        );
        app.handle_key(key(KeyCode::Right));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            accepted(&mut answer),
            json!({ "age": 4, "size": 1.5, "color": "red" })
        );
    }

    #[test]
    fn a_link_is_accepted_after_it_was_opened() {
        let mut app = test_app();
        let request = |url: &str| json!({ "mode": "url", "message": "Log in", "url": url });
        let web = "https://example.com/login";
        let opening = |app: &mut App| {
            let Some(ActiveModal::Elicitation(e)) = app.modal.as_mut() else {
                panic!("no link");
            };
            e.link = LinkState::Opening;
        };

        let mut answer = request_input(&mut app, request("file:///etc/passwd"));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            app.toasts.last().unwrap().text,
            "Only http and https links can be opened"
        );
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(answer.try_recv().unwrap().action, "decline");

        let mut answer = request_input(&mut app, request(web));
        opening(&mut app);
        app.handle_key(key(KeyCode::Enter));
        app.on_link_opened("https://example.com/other", Ok(()));
        assert!(answer.try_recv().is_err());
        app.on_link_opened(web, Ok(()));
        assert_eq!(answer.try_recv().unwrap().action, "accept");

        let mut answer = request_input(&mut app, request(web));
        opening(&mut app);
        app.on_link_opened(web, Err("no launcher".into()));
        assert!(answer.try_recv().is_err());
        assert!(app.pending_osc52.is_some(), "the link was copied");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(answer.try_recv().unwrap().action, "accept");
    }

    fn question(app: &mut App, message: &str) -> Receiver<CreateElicitationResponse> {
        let (responder, rx) = tokio::sync::oneshot::channel();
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
        let first = question(&mut app, "first");
        let second = question(&mut app, "second");
        let _third = question(&mut app, "third");

        drop(second);
        app.handle_acp(AcpEvent::RequestCancelled);
        assert_eq!(shown_question(&app), Some("first"));
        drop(first);
        app.handle_acp(AcpEvent::RequestCancelled);
        assert_eq!(shown_question(&app), Some("third"));
        assert!(app.elicitation_queue.is_empty());
    }
}
