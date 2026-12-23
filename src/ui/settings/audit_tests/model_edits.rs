//! Exercise the retained form handler across a delayed Save response.
use super::*;
use crate::settings::models::{ModelTarget, ModelText};

#[::core::prelude::v1::test]
fn model_form_retains_invalid_late_budget_text_until_it_is_reverted() {
    let mut cx = context();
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
            view.accept(snapshot("initial"));
            view.page = PageId::Models;
            view.prepare_model_editors(window, cx);
            view.model_text_changed(&ModelTarget::Root, ModelText::Model, "submitted-id", cx);
            let submitted = view.draft.clone();
            let submitted_revision = view.edit_revision;
            let entity = view.editors.models.fields[&(ModelTarget::Root, ModelText::Budget)]
                .state
                .entity_id();
            view.model_text_changed(&ModelTarget::Root, ModelText::Budget, "invalid", cx);
            assert!(view.dirty());
            assert!(!view.can_save());
            let mut saved = snapshot("initial");
            saved.models.get_mut("initial").unwrap().model = "submitted-id".into();
            view.accept_save(saved, submitted_revision, ProfileChange::Save(&submitted));
            let field = &view.editors.models.fields[&(ModelTarget::Root, ModelText::Budget)];
            assert_eq!(field.state.entity_id(), entity);
            assert!(field.error.is_some());
            assert!(!view.can_save());
            assert_eq!(view.draft.models["initial"].reasoning.budget_tokens, None);
            view.model_text_changed(&ModelTarget::Root, ModelText::Budget, "", cx);
            assert!(!view.dirty());
            assert!(!view.has_errors());
            assert_eq!(&view.draft, view.baseline.as_ref());
        })
    });
}

#[::core::prelude::v1::test]
fn model_effort_list_undo_restores_exact_source_values_without_reverting_other_fields() {
    for efforts in [
        vec!["low", " high"],
        vec!["opaque,provider-id", " strange "],
    ] {
        let mut cx = context();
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
                let mut saved = snapshot("initial");
                saved.models.get_mut("initial").unwrap().reasoning_efforts =
                    efforts.into_iter().map(str::to_owned).collect();
                view.accept(saved);
                view.page = PageId::Models;
                view.prepare_model_editors(window, cx);
                assert_eq!(
                    &view.draft,
                    view.baseline.as_ref(),
                    "Opening must not normalize opaque IDs"
                );
                let displayed = crate::settings::models::model_text(
                    &view.baseline.models["initial"],
                    ModelText::Efforts,
                );
                view.model_text_changed(&ModelTarget::Root, ModelText::Model, "local-model", cx);
                view.model_text_changed(&ModelTarget::Root, ModelText::Efforts, "low, medium", cx);
                assert_ne!(
                    view.draft.models["initial"].reasoning_efforts,
                    view.baseline.models["initial"].reasoning_efforts
                );
                view.model_text_changed(&ModelTarget::Root, ModelText::Efforts, &displayed, cx);
                assert_eq!(
                    view.draft.models["initial"].reasoning_efforts,
                    view.baseline.models["initial"].reasoning_efforts
                );
                assert_eq!(view.draft.models["initial"].model, "local-model");
                assert!(view.dirty());
                view.model_text_changed(&ModelTarget::Root, ModelText::Model, "test", cx);
                assert!(!view.dirty());
                assert!(view.draft.changes(&view.baseline).models.is_none());
            })
        });
    }
}

#[::core::prelude::v1::test]
fn model_form_rebuilds_only_the_agent_whose_provider_changed() {
    let mut cx = context();
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let view = cx.new(|cx| {
            SettingsView::new(
                WeakEntity::new_invalid(),
                SettingsContext::for_chat(None, || None),
                window,
                cx,
            )
        });
        view.update(cx, |view, cx| {
            use proteus_contracts::app_protocol::config_builder::ConfigBuilderModelRole;

            let root = ModelTarget::Root;
            let role = ModelTarget::Role("review".into());
            let mut saved = snapshot("initial");
            saved.model_roles.push(ConfigBuilderModelRole {
                name: "review".into(),
                model: Some("initial".into()),
                editable: true,
                description: String::new(),
            });
            view.accept(saved);
            view.page = PageId::Models;
            view.open.insert(spot::model_target(&role));
            view.prepare_model_editors(window, cx);

            let root_id = (root.clone(), ModelText::Model);
            let root_budget = (root.clone(), ModelText::Budget);
            let role_id = (role, ModelText::Model);
            let old_root = view.editors.models.fields[&root_id].state.entity_id();
            let old_role = view.editors.models.fields[&role_id].state.entity_id();
            view.model_text_changed(&root, ModelText::Budget, "invalid", cx);

            let mut same_provider = root.configured(&view.draft).unwrap().clone();
            same_provider.stream = false;
            view.set_target_model(&root, Some(same_provider.clone()), cx);
            assert_eq!(
                view.editors.models.fields[&root_id].state.entity_id(),
                old_root
            );
            assert!(view.editors.models.fields[&root_budget].error.is_some());
            assert_ne!(root.alias(&view.draft), Some("initial"));

            let mut next = same_provider;
            next.provider = "other".into();
            next.model = "other-model".into();
            next.reasoning.budget_tokens = Some(4096);
            if let LoadState::Ready(snapshot) = &mut view.state {
                snapshot.models_writable = false;
            }
            view.set_target_model(&root, Some(next.clone()), cx);
            assert_eq!(
                view.editors.models.fields[&root_id].state.entity_id(),
                old_root
            );
            assert!(view.editors.models.fields[&root_budget].error.is_some());
            if let LoadState::Ready(snapshot) = &mut view.state {
                snapshot.models_writable = true;
            }

            view.set_target_model(&root, Some(next), cx);
            assert!(!view.editors.models.fields.contains_key(&root_budget));
            view.prepare_model_editors(window, cx);
            let fields = &view.editors.models.fields;
            assert_ne!(fields[&root_id].state.entity_id(), old_root);
            assert_eq!(fields[&role_id].state.entity_id(), old_role);
            assert_eq!(fields[&role_id].state.read(cx).value().as_ref(), "test");
            assert_eq!(
                fields[&root_id].state.read(cx).value().as_ref(),
                "other-model"
            );
            assert_eq!(fields[&root_budget].state.read(cx).value().as_ref(), "4096");
            assert!(view.can_save());
        });
    });
}
