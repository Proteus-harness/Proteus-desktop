//! Retained native inputs must follow the current declaration without replacing drafts.
use super::*;
use crate::declarative::{manifest::Installed, protocol::SurfaceKind};
use crate::ui::extensions::{Host, host::Lifetime};
use serde_json::json;

#[::core::prelude::v1::test]
fn cold_preview_queries_respect_replaced_factories_and_current_text() {
    use gpui_kit::component::highlighter::LanguageRegistry;
    use std::rc::Rc;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let visual = app.add_empty_window();
    let language = "__test_deferred_query_rust__";
    let registry = LanguageRegistry::singleton();
    let mut config = registry.language("rust").unwrap();
    config.name = language.into();
    config.highlights = "(identifier) @variable".into();
    registry.register(language, &config);
    let custom = Rc::new(Cell::new(0));
    let (active, replaced) = visual.update(|window, cx| {
        let mut make = |cx: &mut App| {
            cx.new(|cx| {
                let mut state = EditorState::new(window, cx).language(language);
                let pending = preview_highlighter_factory(language, cx);
                assert!(pending(language).is_none());
                state.set_highlighter_factory(pending, cx);
                state
            })
        };
        let active = make(cx);
        let replaced = make(cx);
        let calls = custom.clone();
        replaced.update(cx, |editor, cx| {
            editor.set_highlighter_factory(
                Rc::new(move |_| {
                    calls.set(calls.get() + 1);
                    None
                }),
                cx,
            );
        });
        active.update(cx, |editor, cx| {
            editor.set_value("fn original() {}", window, cx);
            editor.set_value("fn current() {}", window, cx);
        });
        // The reply for the first registration must not pin stale rules.
        config.highlights = "(identifier) @function".into();
        registry.register(language, &config);
        (active, replaced)
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        active.update(cx, |editor, cx| {
            assert_eq!(editor.text().to_string(), "fn current() {}");
            let ready = preview_highlighter_factory(language, cx);
            assert!(ready(language).is_some());
            drop(editor.render(window, cx));
            assert_eq!(editor.text().to_string(), "fn current() {}");
        });
        replaced.update(cx, |editor, cx| {
            drop(editor.render(window, cx));
            assert!(custom.get() > 0);
        });
    });
}

#[::core::prelude::v1::test]
fn input_rebind_keeps_the_native_draft_and_preview_separate_from_disclosures() {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    window.update(|window, cx| {
        let installed = Box::leak(Box::new(Installed {
            dir: "/synthetic-retained-input".into(),
            revision: 0,
            manifest: serde_json::from_value(json!({
                "protocol":4, "id":"input-fixture", "title":"Fixture",
                "command":["never-start"], "surfaces":{"page":{}}
            }))
            .unwrap(),
        }));
        let host =
            Host::new(WeakEntity::new_invalid(), "input-fixture").isolated(Lifetime::Preview);
        let runtime =
            cx.new(|cx| super::super::runtime::Runtime::new(installed, host.clone(), window, cx));
        runtime.update(cx, |runtime, _| runtime.error = Some("hold startup".into()));
        let view =
            cx.new(|cx| DeclarativeView::new(runtime, host, SurfaceKind::Page, None, window, cx));
        let input = |action: &str, submit: Option<&str>, lines: usize| {
            serde_json::from_value::<Node>(json!({
                "type":"input", "id":"note", "value":"declared", "placeholder":"Note",
                "action":action, "submit":submit, "lines":lines
            }))
            .unwrap()
        };
        view.update(cx, |view, cx| {
            view.prepare_fields(&input("old-change", Some("old-submit"), 3), window, cx);
            let Text::Area(state) = &view.fields.inputs["note"].state else {
                panic!("expected textarea")
            };
            let state = state.clone();
            let native = state.entity_id();
            state.update(cx, |state, cx| {
                state.set_value("unsent draft", window, cx);
                state.set_selected_range(0..6, cx);
            });
            view.fields
                .disclosures
                .insert("input-preview:note".into(), false);
            view.fields.set_input_preview("note", true);
            view.prepare_fields(&input("new-change", Some("new-submit"), 7), window, cx);
            let retained = &view.fields.inputs["note"];
            assert!(matches!(&retained.state, Text::Area(state) if state.entity_id() == native));
            assert_eq!(retained.state.text(cx), "unsent draft");
            assert_eq!(state.read(cx).selected_text().to_string(), "unsent");
            assert_eq!(retained.lines, 7);
            let declared = Rope::from("declared");
            let draft = Rope::from("unsent draft");
            assert_eq!(retained.action_for(&declared, &InputEvent::Change), None);
            assert_eq!(
                retained.action_for(&draft, &InputEvent::Change),
                Some("new-change")
            );
            assert_eq!(
                retained.action_for(&declared, &InputEvent::Change),
                Some("new-change")
            );
            assert_eq!(retained.action_for(&declared, &InputEvent::Change), None);
            let enter = InputEvent::PressEnter {
                secondary: true,
                shift: false,
            };
            assert_eq!(retained.action_for(&draft, &enter), Some("new-submit"));
            assert!(retained.preview_open);
            assert!(!view.fields.disclosures["input-preview:note"]);
            view.prepare_fields(&input("new-change", None, 7), window, cx);
            assert_eq!(view.fields.inputs["note"].action_for(&draft, &enter), None);
        });
    });
}

#[::core::prelude::v1::test]
fn retained_widget_actions_send_the_current_binding() {
    let app = ::gpui::TestAppContext::single();
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = sent.clone();
    let mut action = WidgetAction::new("old", move |name, value, _| {
        observed.borrow_mut().push((name, value))
    });
    app.update(|cx| {
        action.row("row", "preview", cx);
        action.rebind("current");
        action.row("row", "open", cx);
        action.emit(json!("node"), cx);
    });
    assert_eq!(
        *sent.borrow(),
        vec![
            ("old".into(), json!({"id":"row","event":"preview"})),
            ("current".into(), json!({"id":"row","event":"open"})),
            ("current".into(), json!("node")),
        ]
    );
}

#[::core::prelude::v1::test]
fn unchanged_code_declarations_retain_the_native_highlighter() {
    use gpui_kit::component::input::{
        FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, Rope,
    };
    use std::{cell::RefCell, ops::Range, rc::Rc};

    struct Highlighter(SharedString);
    impl InputHighlighter for Highlighter {
        fn language(&self) -> SharedString {
            self.0.clone()
        }
        fn update(
            &mut self,
            _: Option<InputEdit>,
            _: &Rope,
            _: bool,
            _: &mut Window,
            _: &mut Context<EditorState>,
        ) {
        }
        fn styles(
            &self,
            range: &Range<usize>,
            _: &dyn HighlightStyleResolver,
        ) -> Vec<(Range<usize>, HighlightStyle)> {
            vec![(range.clone(), HighlightStyle::default())]
        }
        fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
            Vec::new()
        }
    }

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    window.update(|window, cx| {
        let installed = Box::leak(Box::new(Installed {
            dir: "/synthetic-retained-code".into(),
            revision: 0,
            manifest: serde_json::from_value(json!({
                "protocol":4, "id":"code-fixture", "title":"Fixture",
                "command":["never-start"], "surfaces":{"page":{}}
            }))
            .unwrap(),
        }));
        let host = Host::new(WeakEntity::new_invalid(), "code-fixture").isolated(Lifetime::Preview);
        let runtime =
            cx.new(|cx| super::super::runtime::Runtime::new(installed, host.clone(), window, cx));
        runtime.update(cx, |runtime, _| runtime.error = Some("hold startup".into()));
        let view =
            cx.new(|cx| DeclarativeView::new(runtime, host, SurfaceKind::Page, None, window, cx));
        let code = |language: &str| {
            serde_json::from_value::<Node>(json!({
                "type":"code", "id":"source", "language":language,
                "text":"let answer = 42;", "embedded":true
            }))
            .unwrap()
        };
        let created = Rc::new(RefCell::new(Vec::<String>::new()));
        view.update(cx, |view, cx| {
            view.prepare_fields(&code("rust"), window, cx);
            let editor = view.fields.codes["source"].editor().unwrap().clone();
            editor.update(cx, |state, cx| {
                let created = created.clone();
                state.set_highlighter_factory(
                    Rc::new(move |language| {
                        created.borrow_mut().push(language.to_owned());
                        Some(Box::new(Highlighter(language.to_owned().into())))
                    }),
                    cx,
                );
                drop(state.render(window, cx));
            });
            assert_eq!(*created.borrow(), ["rust"]);

            // Repeat an accepted declaration as a streaming parent would.
            // No new parser should be created while source/language are equal.
            for _ in 0..4 {
                view.prepare_fields(&code("rust"), window, cx);
                editor.update(cx, |state, cx| drop(state.render(window, cx)));
            }
            assert_eq!(*created.borrow(), ["rust"]);

            // A changed grammar/provider registry must refresh even when the
            // declaration's language and text are unchanged. Record a new
            // alias rather than replacing another test's built-in grammar.
            let registry = gpui_kit::component::highlighter::LanguageRegistry::singleton();
            let config = registry.language("rust").unwrap();
            registry.register("__audit_declarative_revision_rust__", &config);
            view.prepare_fields(&code("rust"), window, cx);
            editor.update(cx, |state, cx| drop(state.render(window, cx)));
            assert_eq!(*created.borrow(), ["rust", "rust"]);
            view.prepare_fields(&code("rust"), window, cx);
            editor.update(cx, |state, cx| drop(state.render(window, cx)));
            assert_eq!(*created.borrow(), ["rust", "rust"]);

            // Compare declared names, not display aliases: changed names still
            // reach the factory, including a differently cased declaration.
            for language in ["RUST", "unknown-language"] {
                view.prepare_fields(&code(language), window, cx);
                editor.update(cx, |state, cx| drop(state.render(window, cx)));
                assert_eq!(editor.read(cx).language_name().as_ref(), language);
            }
            assert_eq!(
                *created.borrow(),
                ["rust", "rust", "RUST", "unknown-language"]
            );
            assert_eq!(
                view.fields.codes["source"].editor().unwrap().entity_id(),
                editor.entity_id()
            );
        });
    });
}
