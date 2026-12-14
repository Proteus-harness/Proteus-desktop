//! The phone receives only choices that Core currently exposes to this chat.
//! Never forward the profile, credentials, permission controls or provider JSON.
use super::Chats;
use proteus_contracts::app_protocol::{
    config::{ConfigSummary, ModelOption},
    settings::{SessionSettingControl, SessionSettingUpdate},
};
use proteus_remote::{Error, Permit, Setting, SettingChoice};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

// Stable across catalog reordering and bounded by the transport's 4096-byte
// choice limit even for long IDs. Never interpret a client value as a route.
fn route_id(route: &ModelOption) -> String {
    let hash = Sha256::new()
        .chain_update((route.provider.len() as u64).to_be_bytes())
        .chain_update(&route.provider)
        .chain_update(&route.name)
        .finalize();
    format!("route:{hash:x}")
}

// Match the model extension's grouped_routes, including a hidden current
// model, and consider only the first visible copy of each provider/model.
fn routes(config: &ConfigSummary) -> impl Iterator<Item = (&ModelOption, bool)> {
    let selected = config
        .session_settings
        .iter()
        .find_map(|row| match &row.control {
            SessionSettingControl::Select { value, .. } if row.id == "model" => Some(value),
            _ => None,
        })
        .filter(|value| !value.is_empty());
    let mut seen = BTreeSet::new();
    config.model_options.iter().filter_map(move |route| {
        if route.provider.is_empty() || route.name.is_empty() {
            return None;
        }
        let current = config.model.as_ref().is_some_and(|model| {
            route.provider == model.provider && &route.name == selected.unwrap_or(&model.name)
        });
        ((!route.hidden || current) && seen.insert((&route.provider, &route.name)))
            .then_some((route, current))
    })
}

fn grouped_models(config: &ConfigSummary) -> Option<Setting> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    let mut value = String::new();
    for (route, current) in routes(config) {
        let provider = route.provider.as_str();
        let title = match provider {
            "openai_codex" => "ChatGPT",
            "opencode" => "OpenCode",
            _ => provider,
        };
        let id = route_id(route);
        if current {
            value.clone_from(&id);
        }
        groups
            .entry((title, provider))
            .or_default()
            .push(SettingChoice {
                value: id,
                name: if route.label.is_empty() {
                    route.name.clone()
                } else {
                    route.label.clone()
                },
                description: route.description.clone(),
                group: None,
            });
    }
    // Adjacent rows with the same title are one group on the phone. As in
    // the desktop picker, fall back to actual IDs for colliding titles.
    let mut groups = groups.into_iter().peekable();
    let mut previous = None;
    let mut options = Vec::new();
    while let Some(((title, provider), choices)) = groups.next() {
        let collision =
            previous == Some(title) || groups.peek().is_some_and(|((next, _), _)| *next == title);
        let group = if collision { provider } else { title };
        previous = Some(title);
        for mut choice in choices {
            choice.group = Some(group.to_owned());
            options.push(choice);
        }
    }
    (!options.is_empty()).then(|| Setting {
        id: "model".into(),
        name: "Модель".into(),
        value,
        options,
    })
}

fn settings(config: ConfigSummary) -> Vec<Setting> {
    let models = grouped_models(&config);
    let legacy = models.is_none();
    let selects = config.session_settings.into_iter().filter_map(|row| {
        let name = match row.id.as_str() {
            "model" if legacy => "Модель",
            "reasoning_effort" => "Рассуждения",
            _ => return None,
        };
        let SessionSettingControl::Select { value, options } = row.control else {
            return None;
        };
        let options: Vec<_> = options
            .into_iter()
            .map(|choice| {
                let label = if row.id == "reasoning_effort" && choice.name == "Default" {
                    "По умолчанию".to_owned()
                } else {
                    choice.name
                };
                SettingChoice {
                    group: None,
                    value: choice.value,
                    name: label,
                    description: choice.description,
                }
            })
            .collect();
        (!options.is_empty()).then(|| Setting {
            id: row.id,
            name: name.into(),
            value,
            options,
        })
    });
    models.into_iter().chain(selects).collect()
}

fn update(config: ConfigSummary, id: String, value: String) -> Result<SessionSettingUpdate, Error> {
    if config
        .activity
        .as_ref()
        .is_some_and(|a| a.running_runs != 0)
    {
        return Err(Error::Busy);
    }
    if id == "model" {
        let mut offered = routes(&config).peekable();
        if offered.peek().is_some() {
            let (route, _) = offered
                .find(|(route, _)| route_id(route) == value)
                .ok_or(Error::Stale)?;
            return Ok(SessionSettingUpdate {
                id,
                value: serde_json::json!({"provider": route.provider, "model": route.name}),
            });
        }
    }
    let valid = matches!(id.as_str(), "model" | "reasoning_effort")
        && config.session_settings.iter().any(|row| {
            row.id == id
                && matches!(&row.control, SessionSettingControl::Select { options, .. }
                if options.iter().any(|option| option.value == value))
        });
    if !valid {
        return Err(Error::Stale);
    }
    Ok(SessionSettingUpdate {
        id,
        value: serde_json::Value::String(value),
    })
}

impl Chats {
    pub(super) fn read_options(&self, chat: &str) -> Result<Vec<Setting>, Error> {
        let (dir, _) = self.resolve(chat)?;
        self.api
            .config(&dir)
            .map(settings)
            .map_err(|_| Error::Unavailable)
    }

    pub(super) fn set_option(
        &self,
        permit: &Permit,
        chat: String,
        id: String,
        value: String,
    ) -> Result<(), Error> {
        let (dir, _) = self.resolve(&chat)?;
        let config = self.api.config(&dir).map_err(|_| Error::Unavailable)?;
        let setting = update(config, id, value)?;
        permit.check()?;
        self.api
            .set_session_setting(&dir, setting)
            .map_err(|_| Error::Stale)?;
        // Refresh the native model picker only for the affected open session.
        let _ = self.refresh.send_blocking(Some(dir));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_contracts::app_protocol::settings::{SessionSetting, SessionSettingChoice};

    fn legacy_config() -> ConfigSummary {
        let mut config = ConfigSummary::default();
        for name in ["mode", "model", "reasoning_effort", "provider-secret"] {
            config.session_settings.push(SessionSetting {
                id: name.to_owned(),
                name: name.to_owned(),
                category: None,
                control: SessionSettingControl::Select {
                    value: "one".into(),
                    options: vec![SessionSettingChoice {
                        value: "one".to_owned(),
                        name: "Первый".into(),
                        description: None,
                    }],
                },
            });
        }
        config.display_text = "profile-without-mobile-access".into();
        config
    }

    #[test]
    fn only_offered_model_and_effort_choices_leave_desktop() {
        let config = legacy_config();
        let visible = settings(config.clone());
        assert_eq!(visible.len(), 2);
        let json = serde_json::to_string(&visible).unwrap();
        assert!(!json.contains("group"));
        assert!(!json.contains("provider-secret"));
        assert!(!json.contains("profile-without-mobile-access"));
        assert!(update(config.clone(), "mode".into(), "one".into()).is_err());
        assert!(update(config.clone(), "model".into(), "unlisted".into()).is_err());
        assert_eq!(
            update(config, "model".into(), "one".into()).unwrap().value,
            "one"
        );
    }

    fn model(provider: &str, name: &str) -> ModelOption {
        ModelOption {
            provider: provider.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn grouped_routes_replace_the_model_select_and_keep_effort() {
        let mut config = legacy_config();
        config.model = Some(proteus_contracts::app_protocol::config::ConfigModel {
            provider: "opencode".into(),
            name: "fallback".into(),
            ..Default::default()
        });
        config.model_options = vec![
            ModelOption {
                hidden: true,
                ..model("opencode", "one")
            },
            model("opencode", "another"),
            ModelOption {
                hidden: true,
                ..model("openai_codex", "one")
            },
            ModelOption {
                label: "Первый".into(),
                description: Some("Текст".into()),
                reasoning_efforts: vec!["private-data".into()],
                ..model("openai_codex", "one")
            },
            model("openai_codex", "one"),
            model("", "bad"),
            model("bad", ""),
        ];
        let rows = settings(config.clone());
        assert_eq!(rows.len(), 2);
        let options = &rows[0].options;
        assert_eq!(
            options
                .iter()
                .map(|o| (o.group.as_deref(), o.name.as_str()))
                .collect::<Vec<_>>(),
            [
                (Some("ChatGPT"), "Первый"),
                (Some("OpenCode"), "one"),
                (Some("OpenCode"), "another")
            ]
        );
        assert_eq!(options[0].description.as_deref(), Some("Текст"));
        assert_eq!(rows[0].value, options[1].value);
        assert_ne!(options[0].value, options[1].value);
        assert!(
            !serde_json::to_string(&rows)
                .unwrap()
                .contains("private-data")
        );
        assert_eq!(rows[1].id, "reasoning_effort");
        assert_eq!(
            update(config.clone(), rows[1].id.clone(), "one".into())
                .unwrap()
                .value,
            "one"
        );
        assert!(matches!(
            update(config.clone(), "model".into(), "one".into()),
            Err(Error::Stale)
        ));
        config.model_options.reverse();
        let choose = |cfg| update(cfg, "model".into(), options[0].value.clone());
        assert_eq!(
            choose(config.clone()).unwrap().value,
            serde_json::json!({"provider":"openai_codex","model":"one"})
        );
        for item in &mut config.model_options {
            if item.provider == "openai_codex" {
                item.hidden = true;
            }
        }
        assert!(matches!(choose(config.clone()), Err(Error::Stale)));
        config.model_options.clear();
        assert!(matches!(choose(config), Err(Error::Stale)));
    }

    #[test]
    fn catalog_without_select_disambiguates_visible_providers_and_bounds_ids() {
        let mut config = ConfigSummary {
            model_options: vec![
                model("openai_codex", &"x".repeat(5000)),
                model("ChatGPT", "one"),
                model("opencode", "two"),
                ModelOption {
                    hidden: true,
                    ..model("OpenCode", "hidden")
                },
            ],
            ..Default::default()
        };
        let rows = settings(config.clone());
        assert!(rows[0].value.is_empty());
        let options = &rows[0].options;
        assert_eq!(
            options
                .iter()
                .map(|o| o.group.as_deref())
                .collect::<Vec<_>>(),
            [Some("ChatGPT"), Some("openai_codex"), Some("OpenCode")]
        );
        assert_eq!(options[1].value.len(), 70);
        assert_eq!(
            update(config.clone(), "model".into(), options[1].value.clone())
                .unwrap()
                .value["model"],
            "x".repeat(5000)
        );
        config.model_options.retain(|m| m.hidden);
        assert!(settings(config.clone()).is_empty());
        assert!(matches!(
            update(
                config.clone(),
                "model".into(),
                route_id(&config.model_options[0])
            ),
            Err(Error::Stale)
        ));
    }
}
