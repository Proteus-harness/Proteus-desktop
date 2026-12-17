//! Exercise the handlers used by schema controls, including their saved raw
//! representation. A clean indicator alone would not protect the save request.

use super::*;
use crate::ui::settings::SettingsContext;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;
use proteus_contracts::domain::ConfigValueSchema;
use serde_json::json;

fn with_view(config: Value, run: impl FnOnce(Entity<SettingsView>, &mut App)) {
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
    view.update(&mut cx, |view, _| {
        view.accept(ConfigBuilderSnapshot {
            writable: true,
            permission_mode: "normal".into(),
            module_config: serde_json::from_value(json!({"tool":{"codex_patch":config}})).unwrap(),
            ..Default::default()
        });
    });
    cx.update(|cx| run(view, cx));
}

fn switch(view: &Entity<SettingsView>, path: FieldPath) -> FieldSpec {
    FieldSpec {
        path,
        view: view.downgrade(),
    }
}

fn assert_clean(view: &SettingsView) {
    assert_eq!(&view.draft, view.baseline.as_ref());
    assert!(!view.dirty());
    assert!(!view.has_unsaved_changes());
    assert!(
        crate::settings::catalog::changed_pages(&view.draft, &view.baseline)
            .next()
            .is_none()
    );
    assert!(view.draft.changes(&view.baseline).module_config.is_empty());
}

#[::core::prelude::v1::test]
fn reset_restores_the_saved_list_order_and_keeps_other_edits() {
    let saved = json!(["read", "shell", "read"]);
    with_view(
        json!({"input":{"tools":saved,"other":false}}),
        |view, cx| {
            let group = FieldPath::new("tool", "codex_patch", "input");
            let tools = group.child("tools");
            let other = group.child("other");
            view.update(cx, |view, cx| {
                view.edit_field(&tools, Some(json!([])), None, cx);
                view.edit_field(&other, Some(json!(true)), None, cx);
                view.reset_field(&tools, cx);
                assert_eq!(view.draft.value(&tools), Some(&saved));
                assert_eq!(view.draft.value(&other), Some(&json!(true)));
                view.reset_field(&group, cx);
                assert_clean(view);
            });
        },
    );
}

#[::core::prelude::v1::test]
fn checkbox_membership_revert_restores_the_saved_order_and_omission() {
    let original = json!([false, 4, "x"]);
    for explicit in [false, true] {
        let config = if explicit {
            json!({"choices":original})
        } else {
            json!({})
        };
        with_view(config, |view, cx| {
            let spec = FieldSpec {
                path: FieldPath::new("tool", "codex_patch", "choices"),
                view: view.downgrade(),
            };
            let options = [json!("x"), json!(4), json!(false)];
            spec.set_choice(&options, Some(&original), 2, false, cx);
            spec.set_choice(&options, Some(&original), 2, true, cx);
            view.update(cx, |view, _| assert_clean(view));
        });
    }
    assert_eq!(
        checkbox_value(vec![json!(1), json!(2)], Some(&json!([2, 2]))),
        json!([1, 2])
    );
}

#[::core::prelude::v1::test]
fn checkbox_edits_from_the_same_frame_keep_each_others_values() {
    with_view(json!({"choices":[1], "other":true}), |view, cx| {
        let path = FieldPath::new("tool", "codex_patch", "choices");
        let options = [json!(1), json!(2), json!(3)];
        let field = ConfigField::new(
            "choices",
            "Choices",
            "",
            ConfigValueSchema::Array {
                items: Box::new(ConfigValueSchema::Enum {
                    options: options
                        .iter()
                        .map(|value| ConfigChoice {
                            value: value.clone(),
                            title: value.to_string(),
                        })
                        .collect(),
                }),
            },
        );
        assert!(!field_kind(&field).is_tag_list());
        let spec = FieldSpec {
            path: path.clone(),
            view: view.downgrade(),
        };
        spec.set_choice(&options, None, 1, true, cx);
        spec.set_choice(&options, None, 2, true, cx);
        spec.set_choice(&options, None, 0, false, cx);
        view.update(cx, |view, _| {
            assert_eq!(view.draft.value(&path), Some(&json!([2, 3])));
            let other = FieldPath::new("tool", "codex_patch", "other");
            assert_eq!(view.draft.value(&other), Some(&json!(true)));
        });
    });
}

#[::core::prelude::v1::test]
fn switch_revert_restores_explicit_and_omitted_defaults_without_reverting_siblings() {
    for explicit in [false, true] {
        let mut config = json!({"reject_self_move":false});
        if explicit {
            config["freeform"] = json!(false);
        }
        with_view(config, |view, cx| {
            let spec = switch(&view, FieldPath::new("tool", "codex_patch", "freeform"));
            let sibling = FieldPath::new("tool", "codex_patch", "reject_self_move");
            spec.set(Some(json!(true)), Some(&json!(false)), cx);
            view.update(cx, |view, _| {
                assert!(view.dirty());
                assert_eq!(view.draft.value(&sibling), Some(&json!(false)));
            });
            spec.set(Some(json!(false)), Some(&json!(false)), cx);
            view.update(cx, |view, cx| {
                assert_clean(view);
                view.update_draft(cx, |draft| draft.set_value(&sibling, Some(json!(true))));
            });
            spec.set(Some(json!(true)), Some(&json!(false)), cx);
            spec.set(Some(json!(false)), Some(&json!(false)), cx);
            view.update(cx, |view, _| {
                assert_eq!(
                    view.draft.value(&spec.path),
                    view.baseline.value(&spec.path)
                );
                assert_eq!(view.draft.value(&sibling), Some(&json!(true)));
                assert!(view.dirty());
                assert_eq!(
                    crate::settings::catalog::changed_pages(&view.draft, &view.baseline).count(),
                    1
                );
                let saved = view.draft.changes(&view.baseline);
                assert_eq!(
                    saved.module_config["tool"]["codex_patch"]["reject_self_move"],
                    true
                );
            });
        });
    }
}

#[::core::prelude::v1::test]
fn switch_revert_preserves_saved_empty_ancestors_and_prunes_new_ones() {
    for config in [
        json!({"reject_self_move":false}),
        json!({"options":{},"reject_self_move":false}),
        json!({"options":{"nested":{}},"reject_self_move":false}),
    ] {
        with_view(config, |view, cx| {
            let spec = switch(
                &view,
                FieldPath::new("tool", "codex_patch", "options")
                    .child("nested")
                    .child("freeform"),
            );
            spec.set(Some(json!(true)), Some(&json!(false)), cx);
            spec.set(Some(json!(false)), Some(&json!(false)), cx);
            view.update(cx, |view, _| assert_clean(view));
        });
    }
}

#[::core::prelude::v1::test]
fn text_revert_uses_the_same_raw_baseline_rules_as_switches() {
    for explicit in [false, true] {
        let mut config = json!({"reject_self_move":false});
        if explicit {
            config["limit"] = json!(0);
        }
        with_view(config, |view, cx| {
            view.update(cx, |view, cx| {
                let path = FieldPath::new("tool", "codex_patch", "limit");
                let sibling = FieldPath::new("tool", "codex_patch", "reject_self_move");
                let format = TextFormat::Integer {
                    minimum: None,
                    maximum: None,
                };
                view.text_changed(&path, format, Some(&json!(0)), "7", cx);
                assert!(view.dirty());
                view.text_changed(&path, format, Some(&json!(0)), "0", cx);
                assert_clean(view);
                view.update_draft(cx, |draft| draft.set_value(&sibling, Some(json!(true))));
                view.text_changed(&path, format, Some(&json!(0)), "7", cx);
                view.text_changed(&path, format, Some(&json!(0)), "0", cx);
                assert_eq!(view.draft.value(&path), view.baseline.value(&path));
                assert_eq!(view.draft.value(&sibling), Some(&json!(true)));
                assert!(view.dirty());
                assert!(!view.draft.changes(&view.baseline).module_config.is_empty());
            });
        });
    }
}

#[::core::prelude::v1::test]
fn retained_enum_menu_uses_the_current_schema_after_a_save_ack() {
    use proteus_contracts::app_protocol::config_builder::{ConfigBuilderModule, ConfigBuilderSlot};
    use proteus_contracts::domain::ModuleConfigSchema;
    let make_field = |choices: &[i32], default: i32| {
        ConfigField::new(
            "strategy",
            "Strategy",
            "",
            ConfigValueSchema::Enum {
                options: choices
                    .iter()
                    .map(|&value| ConfigChoice {
                        value: json!(value),
                        title: value.to_string(),
                    })
                    .collect(),
            },
        )
        .with_default(default)
    };
    with_view(json!({}), |view, cx| {
        let path = FieldPath::new("context", "fixture", "group").child("strategy");
        let old_menu = FieldSpec {
            path: path.clone(),
            view: view.downgrade(),
        };
        view.update(cx, |view, cx| {
            let submitted = view.draft.clone();
            let submitted_revision = view.edit_revision;
            view.edit_field(
                &FieldPath::new("context", "fixture", "note"),
                Some(json!("kept")),
                None,
                cx,
            );
            let mut snapshot = ConfigBuilderSnapshot::default();
            snapshot.slots.push(ConfigBuilderSlot {
                id: "context".into(),
                modules: vec![ConfigBuilderModule {
                    id: "fixture".into(),
                    slot: "context".into(),
                    config_schema: Some(ModuleConfigSchema {
                        fields: vec![ConfigField::new(
                            "group",
                            "Group",
                            "",
                            ConfigValueSchema::Object {
                                fields: vec![make_field(&[1, 3], 3)],
                            },
                        )],
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            });
            view.accept_save(
                snapshot,
                submitted_revision,
                crate::ui::settings::save::ProfileChange::Save(&submitted),
            );
        });
        old_menu.select_choice(Some(json!(1)), cx);
        old_menu.select_choice(Some(json!(2)), cx);
        view.update(cx, |view, _| {
            assert_eq!(view.draft.value(&path), Some(&json!(1)))
        });
        old_menu.select_choice(Some(json!(3)), cx);
        view.update(cx, |view, _| assert_eq!(view.draft.value(&path), None));
    });
}
