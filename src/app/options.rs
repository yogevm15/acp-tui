//! Session modes, models and config options.

use super::*;
use futures::{FutureExt, TryFutureExt};
use tokio::task::JoinHandle;

/// Something the user can change about a session.
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    /// A session config option, by id.
    Config(String),
    /// The mode of an agent without a config option for it.
    Mode,
    /// The model of an agent without a config option for it.
    Model,
}

/// A requested change that the agent has not answered yet.
pub(super) struct SettingChange {
    setting: Setting,
    value: Value,
    /// What the agent uses if it refuses the change.
    previous: Option<Value>,
    save_pref: bool,
    /// Delivers the answer. Taken by the next change, which has to wait for it.
    task: Option<JoinHandle<()>>,
}

fn entry_label(entries: Vec<(String, String, Option<String>)>, id: &str) -> String {
    entries
        .into_iter()
        .find(|(entry, _, _)| entry == id)
        .map_or_else(|| id.to_string(), |(_, name, _)| name)
}

impl App {
    pub fn config_by_category(&self, cat: &str) -> Option<&SessionConfigOption> {
        self.config_options
            .iter()
            .find(|o| o.category.as_deref() == Some(cat))
            .or_else(|| self.config_options.iter().find(|o| o.id == cat))
    }

    pub fn thinking_option(&self) -> Option<&SessionConfigOption> {
        self.config_options
            .iter()
            .find(|o| o.category.as_deref() == Some("thought_level"))
            .or_else(|| {
                self.config_options.iter().find(|o| {
                    matches!(
                        o.id.as_str(),
                        "thinking" | "reasoning_effort" | "effort" | "thought_level" | "reasoning"
                    )
                })
            })
    }

    pub fn mode_entries(&self) -> Vec<(String, String, Option<String>)> {
        if let Some(opt) = self.config_by_category("mode").filter(|o| !o.is_boolean()) {
            return opt
                .options
                .flatten()
                .into_iter()
                .map(|o| (o.value, o.name, o.description))
                .collect();
        }
        self.modes
            .as_ref()
            .map(|m| {
                m.available_modes
                    .iter()
                    .map(|md| (md.id.clone(), md.name.clone(), md.description.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn current_mode_id(&self) -> Option<String> {
        if let Some(opt) = self.config_by_category("mode").filter(|o| !o.is_boolean()) {
            return Some(opt.current_str());
        }
        self.modes.as_ref().map(|m| m.current_mode_id.clone())
    }

    pub fn current_mode_label(&self) -> Option<String> {
        let id = self.current_mode_id()?;
        Some(entry_label(self.mode_entries(), &id))
    }

    pub fn model_entries(&self) -> Vec<(String, String, Option<String>)> {
        if let Some(opt) = self.config_by_category("model").filter(|o| !o.is_boolean()) {
            return opt
                .options
                .flatten()
                .into_iter()
                .map(|o| (o.value, o.name, o.description))
                .collect();
        }
        self.legacy_models
            .as_ref()
            .map(|m| {
                m.available_models
                    .iter()
                    .map(|md| (md.model_id.clone(), md.name.clone(), md.description.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn current_model_id(&self) -> Option<String> {
        if let Some(opt) = self.config_by_category("model").filter(|o| !o.is_boolean()) {
            return Some(opt.current_str());
        }
        self.legacy_models
            .as_ref()
            .map(|m| m.current_model_id.clone())
    }

    pub fn current_model_label(&self) -> Option<String> {
        let id = self.current_model_id()?;
        Some(entry_label(self.model_entries(), &id))
    }

    pub(super) fn save_last_mode(&mut self, mode_id: &str) {
        let key = self.profile.id.clone();
        if self.prefs.last_mode_by_agent.get(&key).map(String::as_str) == Some(mode_id) {
            return;
        }
        self.update_prefs(|p| {
            p.last_mode_by_agent
                .insert(key.clone(), mode_id.to_string());
        });
    }

    pub(super) fn save_last_model(&mut self, model_id: &str) {
        let key = self.profile.id.clone();
        if self.prefs.last_model_by_agent.get(&key).map(String::as_str) == Some(model_id) {
            return;
        }
        self.update_prefs(|p| {
            p.last_model_by_agent
                .insert(key.clone(), model_id.to_string());
        });
    }

    pub fn set_config_select(&mut self, config_id: String, value: String) -> bool {
        self.change_setting(Setting::Config(config_id), Value::String(value), true)
    }

    pub fn set_config_bool(&mut self, config_id: String, value: bool) -> bool {
        self.change_setting(Setting::Config(config_id), Value::Bool(value), true)
    }

    /// Whether the agent answered every requested change.
    #[cfg(test)]
    pub fn settings_settled(&self) -> bool {
        self.settings_in_flight.is_empty()
    }

    fn setting_value(&self, setting: &Setting) -> Option<Value> {
        match setting {
            Setting::Config(id) => self
                .config_options
                .iter()
                .find(|o| o.id == *id)
                .map(|o| o.current_value.clone()),
            Setting::Mode => self.modes.as_ref().map(|m| (*m.current_mode_id).into()),
            Setting::Model => self
                .legacy_models
                .as_ref()
                .map(|m| (*m.current_model_id).into()),
        }
    }

    fn set_setting_value(&mut self, setting: &Setting, value: Value) {
        match setting {
            Setting::Config(id) => {
                if let Some(opt) = self.config_options.iter_mut().find(|o| o.id == *id) {
                    opt.current_value = value;
                }
            }
            Setting::Mode => {
                if let (Some(m), Value::String(id)) = (self.modes.as_mut(), value) {
                    m.current_mode_id = id;
                }
            }
            Setting::Model => {
                if let (Some(m), Value::String(id)) = (self.legacy_models.as_mut(), value) {
                    m.current_model_id = id;
                }
            }
        }
    }

    /// Shows the new value at once and asks the agent to change it. If the agent refuses, the old
    /// value is restored. Returns `false` when there is no session to change.
    fn change_setting(&mut self, setting: Setting, value: Value, save_pref: bool) -> bool {
        let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
            self.toast("No open session", true);
            return false;
        };
        let id = value.as_str().unwrap_or_default();
        let response = match &setting {
            Setting::Config(config_id) => client
                .set_config_option(&sid, config_id, &value)
                .map_ok(|r| r.config_options)
                .boxed(),
            Setting::Mode => client.set_mode(&sid, id).map_ok(|_| Vec::new()).boxed(),
            Setting::Model => client
                .set_model_legacy(&sid, id)
                .map_ok(|_| Vec::new())
                .boxed(),
        };
        let tx = self.session_sender();
        let earlier = self.settings_in_flight.back_mut().map(|c| &mut c.task);
        let earlier = earlier.and_then(Option::take);
        let task = tokio::spawn(async move {
            let result = response.await;
            // The last answer decides what is shown, so they must arrive in order.
            if let Some(earlier) = earlier {
                let _ = earlier.await;
            }
            tx.send(AppMsg::SettingAnswered(result));
        });
        self.settings_in_flight.push_back(SettingChange {
            previous: self.setting_value(&setting),
            setting: setting.clone(),
            value: value.clone(),
            save_pref,
            task: Some(task),
        });
        self.set_setting_value(&setting, value);
        true
    }

    /// Handles the answer to the oldest change in flight: the config options after that change, if
    /// the agent sent them.
    pub(super) fn on_setting_answered(
        &mut self,
        result: Result<Vec<SessionConfigOption>, RpcError>,
    ) {
        let Some(change) = self.settings_in_flight.pop_front() else {
            return;
        };
        match result {
            Ok(options) => {
                if !options.is_empty() {
                    self.config_options = options;
                    // The list does not have the changes that are still on their way.
                    let waiting = std::mem::take(&mut self.settings_in_flight);
                    for later in &waiting {
                        self.set_setting_value(&later.setting, later.value.clone());
                    }
                    self.settings_in_flight = waiting;
                }
                if change.save_pref
                    && let Some(value) = change.value.as_str()
                {
                    let is = |cat| match &change.setting {
                        Setting::Config(id) => {
                            self.config_by_category(cat).is_some_and(|o| o.id == *id)
                        }
                        Setting::Mode => cat == "mode",
                        Setting::Model => cat == "model",
                    };
                    if is("mode") {
                        self.save_last_mode(value);
                    } else if is("model") {
                        self.save_last_model(value);
                    }
                }
            }
            Err(e) => {
                let mut later = self.settings_in_flight.iter_mut();
                if let Some(next) = later.find(|c| c.setting == change.setting) {
                    next.previous = change.previous;
                } else if self.setting_value(&change.setting).as_ref() == Some(&change.value)
                    && let Some(previous) = change.previous
                {
                    self.set_setting_value(&change.setting, previous);
                }
                let what = match &change.setting {
                    Setting::Config(id) => id.as_str(),
                    Setting::Mode => "mode",
                    Setting::Model => "model",
                };
                self.toast(format!("Could not set {what}: {}", e.user_message()), true);
            }
        }
        self.send_next_queued();
    }

    pub fn apply_mode(&mut self, mode_id: &str) {
        self.apply_mode_inner(mode_id, true, true);
    }

    pub(super) fn apply_mode_inner(&mut self, mode_id: &str, show_toast: bool, save_pref: bool) {
        let setting = match self.config_by_category("mode").filter(|o| !o.is_boolean()) {
            Some(opt) => Setting::Config(opt.id.clone()),
            None if self.modes.is_some() => Setting::Mode,
            None => {
                if show_toast {
                    self.toast("This agent does not expose modes", true);
                }
                return;
            }
        };
        if self.change_setting(setting, mode_id.into(), save_pref) && show_toast {
            let name = entry_label(self.mode_entries(), mode_id);
            let lower = mode_id.to_lowercase();
            let unsafe_mode = lower.contains("yolo") || lower.contains("bypass");
            let note = if unsafe_mode {
                " (tools run without review)"
            } else {
                ""
            };
            self.toast(format!("Mode → {name}{note}"), false);
        }
    }

    pub fn apply_model(&mut self, model_id: &str) {
        self.apply_model_inner(model_id, true, true);
    }

    pub(super) fn apply_model_inner(&mut self, model_id: &str, show_toast: bool, save_pref: bool) {
        let setting = match self.config_by_category("model").filter(|o| !o.is_boolean()) {
            Some(opt) => Setting::Config(opt.id.clone()),
            None if self.legacy_models.is_some() => Setting::Model,
            None => {
                if show_toast {
                    self.toast("This agent does not expose model selection", true);
                }
                return;
            }
        };
        if self.change_setting(setting, model_id.into(), save_pref) && show_toast {
            let name = entry_label(self.model_entries(), model_id);
            self.toast(format!("Model → {name}"), false);
        }
    }

    pub fn cycle_mode(&mut self) {
        let entries = self.mode_entries();
        if entries.is_empty() {
            self.toast("This agent does not expose modes", true);
            return;
        }
        let cur = self.current_mode_id();
        let idx = entries
            .iter()
            .position(|(id, _, _)| Some(id) == cur.as_ref())
            .map(|i| (i + 1) % entries.len())
            .unwrap_or(0);
        let (id, _, _) = entries[idx].clone();
        self.apply_mode(&id);
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::*;
    use serde_json::json;

    #[test]
    fn a_change_without_a_session_is_not_reported_as_done() {
        let mut app = test_app();
        for (kind, value, arg) in [
            ("select", json!("low"), "high"),
            ("boolean", json!(false), "on"),
        ] {
            app.config_options = serde_json::from_value(json!([{
                "id": "effort", "name": "Effort", "type": kind, "currentValue": value,
                "category": "thought_level",
                "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }]
            }]))
            .unwrap();
            app.try_local_command(&format!("/thinking {arg}"));
            assert_eq!(app.toasts.last().unwrap().text, "No open session");
        }
    }
}
