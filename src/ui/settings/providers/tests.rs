use super::super::{SettingsContext, editors::TextInput};
use super::*;
use crate::settings::TextFormat;
use crate::settings::catalog::PageId;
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
    assert!(form.primary().eq([&fields[1]]));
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

#[::core::prelude::v1::test]
fn bound_subscriptions_do_not_offer_transport_edits_or_prepare_raw_profile_editors() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    window.update(|window,cx| {
        let view = cx.new(|cx| SettingsView::new(
            WeakEntity::new_invalid(), SettingsContext::for_chat(None, || None), window, cx,
        ));
        view.update(cx, |view,cx| {
            let kind = |key:&str, id:&str, label:&str| ConfigField::new(
                key, "Тип подключения", "", ConfigValueSchema::choices(&[(id, label)])
            ).required().advanced().with_default(id.to_owned());
            let key = ConfigField::new("api_key", "Ключ API", "", ConfigValueSchema::String {
                secret:true, multiline:false,
            });
            let server=ConfigField::new("base_url","Адрес сервера","",ConfigValueSchema::text());
            let custom_limit=ConfigField::new("max_input_tokens","Лимит своего сервера","",ConfigValueSchema::integer(1)).advanced();
            let module=|id:&str,fields:Vec<ConfigField>|ConfigBuilderModule{
                id:id.into(),slot:MODEL_SLOT.into(),
                config_schema:Some(ModuleConfigSchema{fields}), ..Default::default()
            };
            let login=json!({"implementation":"openai_codex","auth_file":"/synthetic/user.json",
                "base_url":"https://staging.invalid","capabilities":{"old":true},"client_version":"private-revision"});
            let go=json!({"provider":"opencode-go","database_path":"private-path","models_url":"https://private.invalid","api_key":"old"});
            let modules=vec![
                module("work",vec![kind("implementation","openai_codex","Подписка ChatGPT")]),
                module("home",vec![kind("provider","opencode-go","OpenCode Go"),key.clone()]),
                module("local",vec![kind("implementation","openai_compatible","Своё подключение"),server,key,custom_limit]),
            ];
            for (index,settings) in [&login,&go].into_iter().enumerate(){
                let fields=&modules[index].config_schema.as_ref().unwrap().fields;
                let form=provider_form(fields,Some(settings),Some(settings),|_|false);
                assert!(form.compact);
                assert_eq!(form.primary().count(),index);
                assert_eq!((form.configured,form.extra),(0,0));
                assert!(form.kind.is_some());
            }
            let cfg=json!({"model":{"work":login.clone(),"home":go.clone(),
                "local":{"implementation":"openai_compatible","base_url":"http://localhost"}}});
            view.accept(ConfigBuilderSnapshot{
                writable:true,permission_mode:"normal".into(),model_modules:modules,
                module_config:serde_json::from_value(cfg).unwrap(),..Default::default()
            });
            view.page=PageId::Providers;
            view.prepare_editors(window,cx);
            assert_eq!(view.providers_page(cx).len(),2);
            assert_eq!(view.selected_provider(),Some("work"));
            let work_page = view.frame_key();
            assert!(view.editors.fields.is_empty());
            assert!(view.editors.json.is_empty());
            assert!(!view.is_json(MODEL_SLOT,"work"));
            assert!(!view.editors.fields.keys().any(|f| f.module=="work"));
            for query in ["private-revision","private-path","client_version","models_url","auth_file"]{
                assert!(view.search(query,cx).is_empty(),"leaked preset parameter {query}");
            }
            assert!(view.search("ChatGPT",cx).iter().any(|hit|hit.target.spot==Some(spot::module(MODEL_SLOT,"work"))));
            let hits=view.search("base_url",cx);
            assert!(hits.iter().any(|h|h.target.spot==Some(spot::field(&FieldPath::new(MODEL_SLOT,"local","base_url")))));
            assert!(hits.iter().all(|h|h.target.spot!=Some(spot::field(&FieldPath::new(MODEL_SLOT,"work","base_url")))));
            let target = hits.iter().find(|hit| hit.target.provider.as_deref() == Some("local")).unwrap().target.clone();
            view.go_to(&target,window,cx);
            view.prepare_editors(window,cx);
            assert_eq!(view.selected_provider(),Some("local"));
            assert_ne!(work_page, view.frame_key());
            let local_page = view.frame_key();
            view.select_provider("local");
            assert_eq!(local_page, view.frame_key());
            view.select_provider("home");
            view.prepare_editors(window,cx);
            let path=FieldPath::new(MODEL_SLOT,"home","api_key");
            let TextInput::Line(input)=&view.editors.fields[&path].input else {panic!("expected masked key")};
            assert!(input.read(cx).presentation().is_masked());
            view.text_changed(&path,TextFormat::Secret,None,"new",cx);
            let mut expected=go;
            expected["api_key"]=json!("new");
            let changes=view.draft.changes(&view.baseline);
            assert_eq!(changes.module_config[MODEL_SLOT]["home"],expected);
            // Saving a slot replaces its entire mapping. Untouched providers
            // must survive even when their fields have no form controls.
            assert_eq!(changes.module_config[MODEL_SLOT]["work"], login);
            assert_eq!(view.draft.module_config(MODEL_SLOT,"work"),Some(&login));
        });
    });
}

#[::core::prelude::v1::test]
fn disabled_export_stays_at_its_original_tab_even_if_all_providers_are_off() {
    let mut snapshot = ConfigBuilderSnapshot {
        plugins: serde_json::from_value(
            json!([{"id":"pack","command":"fixture","tool_packs":[],"exports":[
                {"slot":"model","id":"alpha","active":false},
                {"slot":"model","id":"zeta","active":false},
                {"slot":"tool","id":"other","active":true}
            ]}]),
        )
        .unwrap(),
        ..Default::default()
    };
    for id in ["alpha", "zeta"] {
        assert_eq!(
            super::super::tabs::provider_ids(&snapshot),
            ["alpha", "zeta"]
        );
        snapshot.model_modules.push(ConfigBuilderModule {
            id: id.into(),
            slot: MODEL_SLOT.into(),
            ..Default::default()
        });
    }
    assert_eq!(
        super::super::tabs::provider_ids(&snapshot),
        ["alpha", "zeta"]
    );
}
