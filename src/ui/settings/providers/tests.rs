use super::super::{SettingsContext, editors::TextInput};
use super::*;
use crate::settings::TextFormat;
use proteus_contracts::app_protocol::config_builder::{ConfigBuilderModule, ConfigBuilderSnapshot};
use proteus_contracts::domain::ModuleConfigSchema;
use serde_json::json;

#[::core::prelude::v1::test]
fn collapsed_card_uses_schema_labels_and_counts_only_hidden_settings() {
    let fields = [
        ConfigField::new(
            "type",
            "Тип",
            "",
            ConfigValueSchema::choices(&[("known", "Подписка")]),
        )
        .required()
        .advanced(),
        ConfigField::new("server", "Адрес", "", ConfigValueSchema::text()),
        ConfigField::new(
            "key",
            "Ключ",
            "",
            ConfigValueSchema::String {
                secret: true,
                multiline: false,
            },
        )
        .advanced(),
        ConfigField::new("cache", "Кэш", "", ConfigValueSchema::Boolean {}).advanced(),
    ];
    let saved = json!({"type":"known", "server":"fixture", "key":"secret", "cache":false, "unknown":"opaque"});
    let mut current = saved.clone();
    current["server"] = json!("changed");
    let form = provider_form(&fields, Some(&current), Some(&saved), |_| false);
    assert_eq!(form.kind, Some("Подписка"));
    assert_eq!(form.primary, [&fields[1]]);
    assert_eq!((form.configured, form.extra), (2, 1));
    assert!(!form.changed && !form.invalid && !form.missing);

    current["type"] = json!("not-a-public-label");
    let form = provider_form(&fields, Some(&current), Some(&saved), |_| false);
    assert_eq!(form.kind, None);
    assert!(form.changed);
    let form = provider_form(&fields, None, None, |_| false);
    assert!(form.missing);
    assert_ne!(advanced_key("a.b"), advanced_key("a%2Eb"));
}

#[::core::prelude::v1::test]
fn search_and_collapse_retain_hidden_input_errors_secrets_and_unmodeled_values() {
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let view = window.update(|window, cx| {
        cx.new(|cx| {
            SettingsView::new(
                WeakEntity::new_invalid(),
                SettingsContext::for_chat(None, || None),
                window,
                cx,
            )
        })
    });
    window.update(|window, cx| {
        view.update(cx, |view, cx| {
            let fields = vec![
                ConfigField::new("key", "Ключ", "", ConfigValueSchema::String {
                    secret: true, multiline: false,
                }),
                ConfigField::new("network", "Сеть", "", ConfigValueSchema::Object {
                    fields: vec![ConfigField::new(
                        "fixture_limit", "Предел", "", ConfigValueSchema::integer(0),
                    )],
                }).advanced().section("transport", "Транспорт", ""),
            ];
            let saved = json!({"key":"fixture_secret", "network":{"fixture_limit":3, "vendor":4}, "other":false});
            let id = "fixture.provider";
            view.accept(ConfigBuilderSnapshot {
                writable: true,
                permission_mode: "normal".into(),
                model_modules: vec![ConfigBuilderModule {
                    id: id.into(),
                    slot: MODEL_SLOT.into(),
                    config_schema: Some(ModuleConfigSchema {fields: fields.clone()}),
                    ..Default::default()
                }],
                module_config: serde_json::from_value(json!({"model":{(id): saved.clone()}})).unwrap(),
                ..Default::default()
            });
            view.page = PageId::Providers;
            view.prepare_editors(window, cx);
            let key = FieldPath::new(MODEL_SLOT, id, "key");
            let group = FieldPath::new(MODEL_SLOT, id, "network");
            let limit = group.child("fixture_limit");
            let TextInput::Line(secret) = &view.editors.fields[&key].input else {panic!("expected masked input")};
            assert!(secret.read(cx).presentation().is_masked());
            assert!(view.search("fixture_secret", cx).is_empty());
            let hits = view.search("fixture_limit", cx);
            let hit = hits.iter().find(|hit| hit.target.spot == Some(spot::field(&limit))).unwrap();
            let outer = advanced_key(id);
            let inner = format!("group:{}", form_scope(MODEL_SLOT, id, &group.keys));
            assert_eq!(hit.target.open, [outer.clone(), inner.clone()]);
            view.go_to(&hit.target, window, cx);
            assert!(view.is_open(&outer) && view.is_open(&inner));
            let TextInput::Line(editor) = &view.editors.fields[&limit].input else {panic!("expected input")};
            let editor = editor.clone();
            let format = TextFormat::Integer {minimum: Some(0), maximum: None};
            editor.update(cx, |editor, cx| editor.set_value("unfinished", window, cx));
            view.text_changed(&limit, format, None, "unfinished", cx);
            view.toggle_open(&outer, cx);
            view.prepare_editors(window, cx);
            assert!(!view.is_open(&outer));
            let form = provider_form(&fields, view.draft.module_config(MODEL_SLOT, id), Some(&saved),
                |field| view.editors.group_error(&FieldPath::new(MODEL_SLOT, id, field)));
            assert!(form.invalid && !form.changed);
            assert!(!view.can_save());
            assert_eq!(editor.read(cx).value().as_ref(), "unfinished");
            view.go_to(&hit.target, window, cx);
            view.prepare_editors(window, cx);
            let TextInput::Line(retained) = &view.editors.fields[&limit].input else {panic!("expected input")};
            assert_eq!(retained.entity_id(), editor.entity_id());
            view.text_changed(&limit, format, None, "8", cx);
            view.toggle_open(&outer, cx);
            assert!(!view.editors.has_errors());
            let mut expected = saved;
            expected["network"]["fixture_limit"] = json!(8);
            assert_eq!(view.draft.changes(&view.baseline).module_config[MODEL_SLOT][id], expected);
        });
    });
}
