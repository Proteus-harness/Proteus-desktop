//! The phone receives only choices that Core currently exposes to this chat.
//! Never forward the profile, credentials, permission controls or provider JSON.
use super::Chats;
use proteus_contracts::app_protocol::{
    config::ConfigSummary,
    settings::{SessionSettingControl, SessionSettingUpdate},
};
use proteus_remote::{Error, Permit, Setting, SettingChoice};

fn settings(config: ConfigSummary) -> Vec<Setting> {
    config
        .session_settings
        .into_iter()
        .filter_map(|row| {
            let name = match row.id.as_str() {
                "model" => "Модель",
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
        })
        .collect()
}

fn update(config: ConfigSummary, id: String, value: String) -> Result<SessionSettingUpdate, Error> {
    if config
        .activity
        .as_ref()
        .is_some_and(|a| a.running_runs != 0)
    {
        return Err(Error::Busy);
    }
    let valid = settings(config)
        .into_iter()
        .any(|row| row.id == id && row.options.iter().any(|option| option.value == value));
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

    #[test]
    fn only_offered_model_and_effort_choices_leave_desktop() {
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
        let visible = settings(config.clone());
        assert_eq!(visible.len(), 2);
        let json = serde_json::to_string(&visible).unwrap();
        assert!(!json.contains("provider-secret"));
        assert!(!json.contains("profile-without-mobile-access"));
        assert!(update(config.clone(), "mode".into(), "one".into()).is_err());
        assert!(update(config.clone(), "model".into(), "unlisted".into()).is_err());
        assert_eq!(
            update(config, "model".into(), "one".into()).unwrap().value,
            "one"
        );
    }
}
