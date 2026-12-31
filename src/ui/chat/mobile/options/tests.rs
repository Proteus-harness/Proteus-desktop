use super::*;
use proteus_contracts::app_protocol::settings::SessionSetting;

fn settings(config: ConfigSummary) -> Vec<Setting> {
    Menu::new(&config, &Policy::default()).settings()
}
fn update(config: ConfigSummary, id: String, value: String) -> Result<SessionSettingUpdate, Error> {
    Menu::new(&config, &Policy::default()).update(id, value)
}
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
fn config_with_picker() -> ConfigSummary {
    let mut config = legacy_config();
    config.model = Some(proteus_contracts::app_protocol::config::ConfigModel {
        provider: "opencode".into(),
        name: "fallback".into(),
        ..Default::default()
    });
    config.model_options = vec![
        model("opencode", "one"),
        model("opencode", "v2"),
        model("opencode", "v10"),
    ];
    let row = config
        .session_settings
        .iter_mut()
        .find(|s| s.id == "reasoning_effort")
        .unwrap();
    if let SessionSettingControl::Select { value, options } = &mut row.control {
        *value = "effort:low".into();
        *options = ["low", "high"]
            .into_iter()
            .map(|id| SessionSettingChoice {
                value: format!("effort:{id}"),
                name: id.into(),
                description: None,
            })
            .collect();
        options.insert(
            0,
            SessionSettingChoice {
                value: "_default".into(),
                name: "Default".into(),
                description: None,
            },
        );
    }
    config
}

#[test]
fn hidden_even_if_active_or_last_route_and_never_revived_by_legacy_select() {
    let policy = Policy::fixture("opencode", serde_json::json!({"hidden":["one","v2","v10"]}));
    let mut config = config_with_picker();
    let token = route_id(&config.model_options[0]);
    let menu = Menu::new(&config, &policy);
    assert!(menu.blocked());
    assert!(menu.settings().is_empty());
    for (key, value) in [
        ("model", token.as_str()),
        ("model", "one"),
        ("reasoning_effort", "effort:high"),
    ] {
        assert!(matches!(
            menu.update(key.into(), value.into()),
            Err(Error::Stale)
        ));
    }
    config.model_options.clear();
    let legacy = Menu::new(&config, &policy);
    assert!(legacy.settings().is_empty());
    assert!(matches!(
        legacy.update("model".into(), "one".into()),
        Err(Error::Stale)
    ));
    config.model_options.push(model("openai_codex", "one"));
    let menu = Menu::new(&config, &policy);
    assert!(menu.blocked());
    assert_eq!(menu.settings()[0].options.len(), 1);
    assert_eq!(
        menu.settings()[0].options[0].group.as_deref(),
        Some("ChatGPT")
    );
    assert!(
        menu.update("model".into(), menu.settings()[0].options[0].value.clone())
            .is_ok()
    );
}

#[test]
fn same_labels_order_and_efforts_as_desktop_including_stale_clicks() {
    let config = config_with_picker();
    let policy = Policy::fixture(
        "opencode",
        serde_json::json!({"label":"Работа","order":["v2"],"hidden_efforts":{"one":["low"]}}),
    );
    let menu = Menu::new(&config, &policy);
    let fields = menu.settings();
    assert_eq!(fields[0].options[0].group.as_deref(), Some("Работа"));
    assert_eq!(
        fields[0]
            .options
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["v2", "one", "v10"]
    );
    assert_eq!(fields[1].options.len(), 1);
    assert_eq!(fields[1].value, "");
    assert!(matches!(
        menu.update("reasoning_effort".into(), "effort:low".into()),
        Err(Error::Stale)
    ));
    assert!(
        menu.update("reasoning_effort".into(), "effort:high".into())
            .is_ok()
    );
    let catalog = menu.catalog();
    assert_eq!(catalog.providers[0].name, "Работа");
    assert!(!catalog.providers[0].models[1].efforts[0].visible);
    let edit = |change| PickerEdit {
        revision: catalog.revision.clone(),
        provider: 0,
        model: 1,
        change,
    };
    let (_, next) = menu
        .change(edit(PickerChange::Effort {
            index: 0,
            visible: true,
        }))
        .unwrap();
    assert!(next.hidden_efforts.is_empty());
    let (_, next) = menu.change(edit(PickerChange::Move { to: 2 })).unwrap();
    assert_eq!(next.order, ["v2", "v10", "one"]);
    assert!(menu.change(edit(PickerChange::Move { to: 3 })).is_err());
    let stale = edit(PickerChange::Visible { visible: false });
    let (owner, next) = menu.change(stale.clone()).unwrap();
    assert_eq!(owner, "opencode");
    assert!(next.hidden.contains("one"));
    let changed = Policy::fixture(&owner, serde_json::to_value(next).unwrap());
    let fresh = Menu::new(&config, &changed);
    assert!(fresh.blocked());
    assert!(matches!(fresh.change(stale), Err(Error::Stale)));
    let mut newer = config.clone();
    newer.model_options.push(model("opencode", "v50"));
    assert!(
        Menu::new(&newer, &policy)
            .change(edit(PickerChange::Move { to: 0 }))
            .is_err()
    );
}
