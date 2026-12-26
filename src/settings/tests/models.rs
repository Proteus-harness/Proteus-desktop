//! Presets and source role references are independent from provider
//! configuration and transient per-chat model choices.
use super::super::{
    Draft,
    models::{ModelText, edit_model_text, model_problems, model_text},
};
use crate::settings::catalog::{PageId, changed_pages};
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderModelPreset, ConfigBuilderModelRole, ConfigBuilderSnapshot,
};
use std::collections::BTreeMap;

fn preset(model: &str) -> ConfigBuilderModelPreset {
    ConfigBuilderModelPreset {
        provider: "connection".into(),
        model: model.into(),
        stream: true,
        ..Default::default()
    }
}
fn snapshot() -> ConfigBuilderSnapshot {
    ConfigBuilderSnapshot {
        writable: true,
        model: Some("main".into()),
        models_writable: true,
        model_writable: true,
        models: [
            ("main".into(), preset("same-model")),
            ("cheap".into(), preset("same-model")),
        ]
        .into_iter()
        .collect(),
        model_roles: vec![
            ConfigBuilderModelRole {
                name: "explore".into(),
                model: None,
                editable: true,
                description: "inherits".into(),
            },
            ConfigBuilderModelRole {
                name: "review".into(),
                model: Some("cheap".into()),
                editable: true,
                description: "explicit source alias".into(),
            },
            ConfigBuilderModelRole {
                name: "external".into(),
                model: None,
                editable: false,
                description: "own source".into(),
            },
        ],
        ..Default::default()
    }
}

#[test]
fn disabled_connection_keeps_only_unchanged_unselected_presets_valid() {
    use proteus_contracts::app_protocol::config_builder::ConfigBuilderModule;

    let mut saved = snapshot();
    saved.model_roles[1].model = None;
    saved.models.get_mut("cheap").unwrap().provider = "custom-api".into();
    saved.model_modules.push(ConfigBuilderModule {
        id: "connection".into(),
        slot: "model".into(),
        ..Default::default()
    });
    saved.plugins = serde_json::from_value(serde_json::json!([{
        "id":"pack", "command":"fixture", "tool_packs":[],
        "exports":[{"slot":"model","id":"custom-api","active":false}]
    }]))
    .unwrap();
    let baseline = Draft::from_snapshot(&saved);
    let mut draft = baseline.clone();
    assert!(model_problems(&draft, &baseline, &saved).is_empty());
    draft.models.get_mut("main").unwrap().model = "different-id".into();
    assert!(model_problems(&draft, &baseline, &saved).is_empty());
    let submitted = draft.changes(&baseline).models.unwrap();
    assert_eq!(submitted["cheap"], baseline.models["cheap"]);

    draft.model = Some("cheap".into());
    assert_eq!(
        model_problems(&draft, &baseline, &saved),
        ["Основной агент: подключение custom-api недоступно"]
    );
    draft.model = baseline.model.clone();
    draft
        .role_models
        .insert("explore".into(), Some("cheap".into()));
    assert_eq!(
        model_problems(&draft, &baseline, &saved),
        ["explore: подключение custom-api недоступно"]
    );
    let live = std::mem::take(&mut saved.model_modules);
    assert_eq!(model_problems(&draft, &baseline, &saved).len(), 1);
    saved.model_modules = live;
    draft.role_models.insert("explore".into(), None);
    draft.models.get_mut("cheap").unwrap().model = "local-edit".into();
    assert_eq!(model_problems(&draft, &baseline, &saved).len(), 1);
    draft
        .models
        .insert("cheap".into(), baseline.models["cheap"].clone());
    saved.plugins[0].exports[0].slot = "tool".into();
    assert_eq!(model_problems(&draft, &baseline, &saved).len(), 1);
    saved.model_modules.push(ConfigBuilderModule {
        id: "custom-api".into(),
        slot: "model".into(),
        ..Default::default()
    });
    draft.model = Some("cheap".into());
    assert!(model_problems(&draft, &baseline, &saved).is_empty());
}

#[test]
fn model_presets_and_role_choices_are_independent_minimal_draft_changes() {
    let snapshot = snapshot();
    let baseline = Draft::from_snapshot(&snapshot);
    assert_eq!(
        baseline.role_models,
        [
            ("explore".into(), None),
            ("review".into(), Some("cheap".into()))
        ]
        .into_iter()
        .collect()
    );
    let mut draft = baseline.clone();
    // Equal definitions do not turn inherited or main roles into cheap references.
    edit_model_text(
        draft.models.get_mut("cheap").unwrap(),
        None,
        ModelText::Effort,
        "high",
    )
    .unwrap();
    let request = draft.changes(&baseline);
    assert!(request.models.is_some());
    assert_eq!(request.expected_models.as_ref(), Some(&baseline.models));
    assert!(request.model.is_none());
    assert!(request.role_models.is_none());
    assert!(request.module_config.is_empty());
    assert_eq!(
        changed_pages(&draft, &baseline).collect::<Vec<_>>(),
        [PageId::Models]
    );
    edit_model_text(
        draft.models.get_mut("cheap").unwrap(),
        None,
        ModelText::Effort,
        "",
    )
    .unwrap();
    assert!(!draft.is_dirty(&baseline));
    draft.role_models.insert("review".into(), None);
    assert_eq!(
        draft.changes(&baseline).role_models,
        Some([("review".into(), None)].into_iter().collect())
    );
    draft
        .role_models
        .insert("review".into(), Some("cheap".into()));
    assert!(!draft.is_dirty(&baseline));
    draft.model = None;
    assert_eq!(draft.changes(&baseline).model, Some(None));
}

#[test]
fn removing_referenced_models_and_invalid_budget_are_not_silently_accepted() {
    let snapshot = snapshot();
    let baseline = Draft::from_snapshot(&snapshot);
    let mut draft = baseline.clone();
    draft.models.remove("cheap");
    assert!(
        model_problems(&draft, &baseline, &snapshot)
            .iter()
            .any(|problem| problem.contains("review") && problem.contains("cheap"))
    );
    draft.models.remove("main");
    assert!(
        model_problems(&draft, &baseline, &snapshot)
            .iter()
            .any(|problem| problem.contains("Основной агент"))
    );
    let mut model = preset("id");
    model.reasoning.budget_tokens = Some(64);
    assert!(edit_model_text(&mut model, None, ModelText::Budget, "invalid").is_err());
    assert_eq!(model.reasoning.budget_tokens, Some(64));
    assert!(edit_model_text(&mut model, None, ModelText::Budget, "4294967296").is_err());
    edit_model_text(&mut model, None, ModelText::Budget, "").unwrap();
    assert_eq!(model.reasoning.budget_tokens, None);
    let mut readonly = snapshot;
    readonly.models_writable = false;
    draft.models = BTreeMap::new();
    assert!(
        model_problems(&draft, &baseline, &readonly)
            .iter()
            .any(|problem| problem.contains("другому файлу"))
    );
}

#[test]
fn undo_of_lossy_model_fields_preserves_saved_values() {
    let mut saved = preset("opaque");
    saved.reasoning.effort = Some(String::new());
    saved.reasoning_efforts = vec!["one,two".into(), " three ".into(), String::new()];
    let mut model = saved.clone();
    for (field, input) in [
        (ModelText::Effort, "high"),
        (ModelText::Efforts, "low, high"),
    ] {
        edit_model_text(&mut model, Some(&saved), field, input).unwrap();
        assert_ne!(model, saved);
        let original = model_text(&saved, field);
        edit_model_text(&mut model, Some(&saved), field, &original).unwrap();
        assert_eq!(model, saved);
    }

    // The same input without a matching baseline is still an ordinary edit.
    edit_model_text(&mut model, None, ModelText::Effort, "").unwrap();
    edit_model_text(
        &mut model,
        None,
        ModelText::Efforts,
        model_text(&saved, ModelText::Efforts).as_str(),
    )
    .unwrap();
    assert_eq!(model.reasoning.effort, None);
    assert_eq!(model.reasoning_efforts, ["one", "two", "three"]);
}

#[test]
fn editing_a_role_keeps_the_main_model_when_both_share_a_definition() {
    use super::super::models::ModelTarget;
    let mut snapshot = snapshot();
    snapshot.model_roles[1].model = snapshot.model.clone();
    snapshot
        .models
        .insert("model-role-review".into(), preset("unrelated"));
    let baseline = Draft::from_snapshot(&snapshot);
    let mut draft = baseline.clone();
    let review = ModelTarget::Role("review".into());
    let original = review.configured(&baseline).unwrap().clone();
    let mut choice = original.clone();
    choice.model = "review-only".into();
    choice.reasoning.summary = true;
    review.set_model(&mut draft, &baseline, &snapshot, Some(choice.clone()));
    assert_eq!(ModelTarget::Root.configured(&draft), Some(&original));
    assert_eq!(review.configured(&draft), Some(&choice));
    assert_eq!(
        draft.models["model-role-review"],
        baseline.models["model-role-review"]
    );
    assert!(draft.changes(&baseline).model.is_none());
    assert!(draft.changes(&baseline).role_models.is_some());

    review.set_model(&mut draft, &baseline, &snapshot, Some(original));
    assert_eq!(draft, baseline);
}

#[test]
fn a_private_edit_keeps_its_binding_and_an_external_owner_keeps_its_preset() {
    use super::super::models::ModelTarget;
    let mut snapshot = snapshot();
    snapshot.model_roles[2].model = Some("cheap".into());
    let baseline = Draft::from_snapshot(&snapshot);
    let mut draft = baseline.clone();
    let role = ModelTarget::Role("review".into());
    role.set_model(&mut draft, &baseline, &snapshot, Some(preset("one")));
    assert_eq!(draft.models["cheap"], baseline.models["cheap"]);
    assert_eq!(role.alias(&draft), Some("model-role-review"));
    role.set_model(&mut draft, &baseline, &snapshot, Some(preset("two")));
    assert_eq!(role.alias(&draft), Some("model-role-review"));
    assert_eq!(draft.models["model-role-review"].model, "two");

    ModelTarget::Root.set_choice(&mut draft, Some("model-role-review".into()));
    role.set_model(&mut draft, &baseline, &snapshot, Some(preset("same-model")));
    assert_eq!(role.alias(&draft), Some("cheap"));
    assert_eq!(ModelTarget::Root.configured(&draft).unwrap().model, "two");
}

#[test]
fn inheriting_a_model_discards_only_an_uncommitted_role_definition() {
    use super::super::models::ModelTarget;
    let snapshot = snapshot();
    let baseline = Draft::from_snapshot(&snapshot);
    let mut draft = baseline.clone();
    let role = ModelTarget::Role("explore".into());
    role.set_model(&mut draft, &baseline, &snapshot, Some(preset("new-model")));
    assert_eq!(role.configured(&draft).unwrap().model, "new-model");
    role.set_model(&mut draft, &baseline, &snapshot, None);
    assert_eq!(draft, baseline);

    let existing_role = ModelTarget::Role("review".into());
    existing_role.set_model(&mut draft, &baseline, &snapshot, None);
    assert!(existing_role.configured(&draft).is_none());
    assert_eq!(draft.models, baseline.models);
}

#[test]
fn explicit_clear_removes_a_dangling_choice_after_registration_rebase() {
    use super::super::models::ModelTarget;

    let mut initial = snapshot();
    initial.models_writable = false;
    initial.models.insert("retired".into(), preset("old-model"));
    let submitted = Draft::from_snapshot(&initial);

    // Another writer replaces an inherited catalogue with a local one before
    // the provider operation returns. Both snapshots have valid selections.
    let mut registered = initial;
    registered.models_writable = true;
    registered.models.remove("retired");
    let accepted = Draft::from_snapshot(&registered);

    for target in [ModelTarget::Root, ModelTarget::Role("review".into())] {
        let mut draft = submitted.clone();
        // The read-only catalogue menu can still select an existing preset
        // while a provider write is in flight.
        target.set_choice(&mut draft, Some("retired".into()));
        draft.rebase_registration(&submitted, &accepted);
        assert_eq!(target.alias(&draft), Some("retired"));
        assert!(target.configured(&draft).is_none());
        assert_eq!(draft.models, accepted.models);
        assert_eq!(model_problems(&draft, &accepted, &registered).len(), 1);

        let mut read_only = registered.clone();
        read_only.writable = false;
        let unresolved = draft.clone();
        target.set_model(&mut draft, &accepted, &read_only, None);
        assert_eq!(draft, unresolved);

        target.set_model(&mut draft, &accepted, &registered, None);
        assert_eq!(target.alias(&draft), None);
        assert!(model_problems(&draft, &accepted, &registered).is_empty());
        let mut expected = accepted.clone();
        target.set_choice(&mut expected, None);
        assert_eq!(draft, expected);

        let request = draft.changes(&accepted);
        assert!(request.models.is_none());
        match &target {
            ModelTarget::Root => {
                assert_eq!(request.model, Some(None));
                assert!(request.role_models.is_none());
            }
            ModelTarget::Role(role) => {
                assert!(request.model.is_none());
                assert_eq!(
                    request.role_models,
                    Some(BTreeMap::from([(role.clone(), None)]))
                );
            }
        }

        target.set_model(&mut draft, &accepted, &registered, None);
        assert_eq!(draft, expected);
    }
}

#[test]
fn connection_choice_prefers_explicit_then_root_then_named_before_new_preset() {
    use super::super::models::ModelTarget;

    let mut draft = Draft::from_snapshot(&snapshot());
    let role = ModelTarget::Role("review".into());
    draft.models.get_mut("cheap").unwrap().model.clear();
    draft.models.get_mut("main").unwrap().model = "root".into();
    draft.models.insert("a-first".into(), preset("catalog"));
    let choose = |draft: &Draft| role.preset_for_provider(draft, "connection".into()).model;
    assert_eq!(choose(&draft), "");
    role.set_choice(&mut draft, None);
    assert_eq!(choose(&draft), "root");
    draft.model = None;
    assert_eq!(choose(&draft), "catalog");
    let new = role.preset_for_provider(&draft, "other".into());
    assert_eq!(new.provider, "other");
    assert!(new.stream && new.model.is_empty());
}

#[test]
fn picking_a_model_preserves_previous_ids_and_shared_role_settings_across_saves() {
    use super::super::models::ModelTarget;
    let mut snapshot = snapshot();
    let secondary = snapshot.models.get_mut("cheap").unwrap();
    secondary.model = "other".into();
    secondary.reasoning.effort = Some("low".into());
    let second = secondary.clone();
    let root = ModelTarget::Root;
    let saved = Draft::from_snapshot(&snapshot);
    let first = root.configured(&saved).unwrap().clone();
    let mut draft = saved.clone();
    assert!(root.select_model(&mut draft, &saved, &snapshot, Some(second.clone())));
    assert_eq!(root.alias(&draft), Some("cheap"));
    assert_eq!(draft.models, saved.models);
    assert!(draft.changes(&saved).models.is_none());

    let mut custom = second.clone();
    custom.reasoning.effort = Some("high".into());
    assert!(root.set_model(&mut draft, &saved, &snapshot, Some(custom.clone())));
    assert_eq!(draft.models["cheap"], second);
    assert_eq!(draft.models["main"], first);
    assert_eq!(
        draft.model_for_role(&snapshot.model_roles[1]),
        Some(&second)
    );
    assert_eq!(draft.models.len(), 3);
    assert!(root.select_model(&mut draft, &saved, &snapshot, Some(first.clone())));
    assert_eq!(draft, saved);

    assert!(root.select_model(&mut draft, &saved, &snapshot, Some(preset("discovered"))));
    assert_eq!(draft.models["main"], first);
    snapshot.models = draft.models.clone();
    snapshot.model = draft.model.clone();
    let reloaded = Draft::from_snapshot(&snapshot);
    assert_eq!(root.configured(&reloaded).unwrap().model, "discovered");
    assert!(root.select_model(&mut draft, &reloaded, &snapshot, Some(first)));
    assert_eq!(root.alias(&draft), Some("main"));
    assert_eq!(draft.models, reloaded.models);
}

#[test]
fn registration_cannot_ack_a_stale_role_by_its_name() {
    let initial = snapshot();
    let previous = Draft::from_snapshot(&initial);
    for removed in [false, true] {
        for choice in [None, Some("main".to_owned())] {
            let mut next = initial.clone();
            next.model_roles[1].editable = false;
            next.model_roles[1].model = choice.clone();
            if removed {
                next.model_roles.remove(1);
            }
            let accepted = Draft::from_snapshot(&next);
            let mut local = previous.clone();
            local.role_models.insert("review".into(), choice.clone());
            local.rebase_registration(&previous, &accepted);
            let issues = model_problems(&local, &accepted, &next);
            assert_eq!(issues.len(), 1);
            assert!(issues[0].contains("review"));
            assert_eq!(local.role_models["review"], choice);
            assert!(local.is_dirty(&accepted));
            assert!(model_problems(&accepted, &accepted, &next).is_empty());
        }
    }
}

#[test]
fn picker_cannot_edit_read_only_models_or_remove_another_roles_temporary_binding() {
    use super::super::models::ModelTarget;
    let mut snapshot = snapshot();
    let saved = Draft::from_snapshot(&snapshot);
    let mut draft = saved.clone();
    let root = ModelTarget::Root;
    let role = ModelTarget::Role("explore".into());
    let custom = preset("custom");
    assert!(root.select_model(&mut draft, &saved, &snapshot, Some(custom.clone())));
    assert!(role.select_model(&mut draft, &saved, &snapshot, Some(custom.clone())));
    assert_eq!(root.alias(&draft), role.alias(&draft));
    assert!(root.select_model(&mut draft, &saved, &snapshot, None));
    assert_eq!(role.configured(&draft), Some(&custom));
    snapshot.models_writable = false;
    let before = draft.clone();
    assert!(!role.select_model(&mut draft, &saved, &snapshot, None));
    assert_eq!(draft, before);
}

#[test]
fn a_read_only_role_must_not_borrow_a_matching_parent_preset() {
    let mut snapshot = snapshot();
    snapshot.model_roles[2].model = Some("main".into());
    let mut draft = Draft::from_snapshot(&snapshot);
    let source = &snapshot.model_roles[2];
    assert!(draft.model_for_role(source).is_none());
    // A stale draft entry must not override the source’s ownership.
    draft
        .role_models
        .insert(source.name.clone(), source.model.clone());
    assert!(draft.model_for_role(source).is_none());
    assert_eq!(
        draft.model_for_role(&snapshot.model_roles[1]),
        draft.models.get("cheap")
    );
}
