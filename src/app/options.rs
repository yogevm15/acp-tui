//! Session modes, models and config options.

use super::*;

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
        Some(
            self.mode_entries()
                .into_iter()
                .find(|(mid, _, _)| *mid == id)
                .map(|(_, name, _)| name)
                .unwrap_or(id),
        )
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
        Some(
            self.model_entries()
                .into_iter()
                .find(|(mid, _, _)| *mid == id)
                .map(|(_, name, _)| name)
                .unwrap_or(id),
        )
    }

    pub(super) fn set_local_config_value(&mut self, config_id: &str, value: Value) {
        if let Some(opt) = self.config_options.iter_mut().find(|o| o.id == config_id) {
            opt.current_value = value;
        }
    }

    pub(super) fn save_last_mode(&mut self, mode_id: &str) {
        let key = &self.profile.id;
        if self.prefs.last_mode_by_agent.get(key).map(String::as_str) == Some(mode_id) {
            return;
        }
        self.prefs
            .last_mode_by_agent
            .insert(key.clone(), mode_id.to_string());
        self.store.save_prefs(&self.prefs);
    }

    pub(super) fn save_last_model(&mut self, model_id: &str) {
        let key = &self.profile.id;
        if self.prefs.last_model_by_agent.get(key).map(String::as_str) == Some(model_id) {
            return;
        }
        self.prefs
            .last_model_by_agent
            .insert(key.clone(), model_id.to_string());
        self.store.save_prefs(&self.prefs);
    }

    pub fn set_config_select(&mut self, config_id: String, value: String) {
        self.set_config_select_inner(config_id, value, true);
    }

    pub(super) fn set_config_select_inner(
        &mut self,
        config_id: String,
        value: String,
        save_pref: bool,
    ) {
        if save_pref {
            if self
                .config_by_category("mode")
                .is_some_and(|o| o.id == config_id)
            {
                self.save_last_mode(&value);
            } else if self
                .config_by_category("model")
                .is_some_and(|o| o.id == config_id)
            {
                self.save_last_model(&value);
            }
        }
        let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
            return;
        };
        self.set_local_config_value(&config_id, Value::String(value.clone()));
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            match client
                .set_config_option_select(&sid, &config_id, &value)
                .await
            {
                Ok(r) => {
                    let _ = tx.send(AppMsg::ConfigOptions(r.config_options));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Error(format!(
                        "Could not set {config_id}: {}",
                        e.message
                    )));
                }
            }
        });
    }

    pub fn set_config_bool(&mut self, config_id: String, value: bool) {
        let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
            return;
        };
        self.set_local_config_value(&config_id, Value::Bool(value));
        let tx = self.msg_tx.clone();
        tokio::spawn(async move {
            match client.set_config_option_bool(&sid, &config_id, value).await {
                Ok(r) => {
                    let _ = tx.send(AppMsg::ConfigOptions(r.config_options));
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Error(format!(
                        "Could not set {config_id}: {}",
                        e.message
                    )));
                }
            }
        });
    }

    pub fn apply_mode(&mut self, mode_id: &str) {
        self.apply_mode_inner(mode_id, true, true);
    }

    pub(super) fn apply_mode_inner(&mut self, mode_id: &str, show_toast: bool, save_pref: bool) {
        if let Some(opt) = self
            .config_by_category("mode")
            .filter(|o| !o.is_boolean())
            .cloned()
        {
            self.set_config_select_inner(opt.id, mode_id.to_string(), save_pref);
        } else if self.modes.is_some() {
            if save_pref {
                self.save_last_mode(mode_id);
            }
            let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
                return;
            };
            if let Some(m) = self.modes.as_mut() {
                m.current_mode_id = mode_id.to_string();
            }
            let tx = self.msg_tx.clone();
            let mode = mode_id.to_string();
            tokio::spawn(async move {
                if let Err(e) = client.set_mode(&sid, &mode).await {
                    let _ = tx.send(AppMsg::Error(format!("Could not set mode: {}", e.message)));
                }
            });
        } else {
            if show_toast {
                self.toast("This agent does not expose modes", true);
            }
            return;
        }
        if show_toast {
            let name = self
                .mode_entries()
                .into_iter()
                .find(|(id, _, _)| id == mode_id)
                .map(|(_, n, _)| n)
                .unwrap_or_else(|| mode_id.to_string());
            let lower = mode_id.to_lowercase();
            if lower.contains("yolo") || lower.contains("bypass") {
                self.toast(format!("Mode → {name} (tools run without review)"), false);
            } else {
                self.toast(format!("Mode → {name}"), false);
            }
        }
    }

    pub fn apply_model(&mut self, model_id: &str) {
        self.apply_model_inner(model_id, true, true);
    }

    pub(super) fn apply_model_inner(&mut self, model_id: &str, show_toast: bool, save_pref: bool) {
        if let Some(opt) = self
            .config_by_category("model")
            .filter(|o| !o.is_boolean())
            .cloned()
        {
            self.set_config_select_inner(opt.id, model_id.to_string(), save_pref);
        } else if self.legacy_models.is_some() {
            if save_pref {
                self.save_last_model(model_id);
            }
            let (Some(client), Some(sid)) = (self.client.clone(), self.session_id.clone()) else {
                return;
            };
            if let Some(m) = self.legacy_models.as_mut() {
                m.current_model_id = model_id.to_string();
            }
            let tx = self.msg_tx.clone();
            let model = model_id.to_string();
            tokio::spawn(async move {
                if let Err(e) = client.set_model_legacy(&sid, &model).await {
                    let _ = tx.send(AppMsg::Error(format!("Could not set model: {}", e.message)));
                }
            });
        } else {
            if show_toast {
                self.toast("This agent does not expose model selection", true);
            }
            return;
        }
        if show_toast {
            let name = self
                .model_entries()
                .into_iter()
                .find(|(id, _, _)| id == model_id)
                .map(|(_, n, _)| n)
                .unwrap_or_else(|| model_id.to_string());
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
