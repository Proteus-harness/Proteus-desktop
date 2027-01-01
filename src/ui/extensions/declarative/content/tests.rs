use super::{Content, ContentView};
use gpui_kit::{App, Entity, Window};
use serde_json::json;
use std::borrow::Cow;

#[test]
fn parked_bodies_preserve_views_with_nested_controls_or_table_scroll() {
    let passive = json!({"type": "rich_text", "id": "prose", "html": "<p>Hello</p>"});
    let root = |leaf| serde_json::from_value(json!({"type": "stack", "children": [leaf]})).unwrap();
    assert!(super::rebuildable_prose(&root(passive.clone())));
    for node in [
        json!({"type": "rich_text", "id": "table", "html": "<table></table>"}),
        json!({"type": "code", "id": "code", "text": "let a = 1;", "language": "rust"}),
        json!({"type": "content", "id": "diagram", "language": "mermaid", "source": "graph LR"}),
        json!({"type": "disclosure", "id": "details", "label": "Details", "children": [passive]}),
    ] {
        assert!(!super::rebuildable_prose(&root(node)));
    }
}

fn current(revision: Option<u64>) -> Content {
    Content {
        language: "fixture".into(),
        source: "original source\n".into(),
        context: json!({"languages": ["fixture"], "custom": {"preserve": true}}).into(),
        source_revision: revision,
    }
}

// Body-style projection for tests that do not mount a content view.
fn updated_content(
    current: &Content,
    language: &str,
    source: impl AsRef<str> + Into<std::sync::Arc<str>>,
    context: Cow<'_, serde_json::Value>,
) -> Option<std::sync::Arc<Content>> {
    super::updated_content(current, language, source, context, |context| {
        std::sync::Arc::new(context.into_owned())
    })
}

#[test]
fn equal_detached_context_does_not_materialize_a_payload_owner() {
    let current = current(Some(7));
    let distinct = current.context.as_ref().clone();
    assert!(
        super::updated_content(
            &current,
            &current.language,
            current.source.as_ref(),
            Cow::Borrowed(&distinct),
            |_| panic!("equal content must not materialize a context owner"),
        )
        .is_none()
    );
}

#[test]
fn unchanged_borrowed_source_keeps_the_current_snapshot_and_revision() {
    let current = current(Some(7));
    let source_pointer = current.source.as_ptr();
    assert!(
        updated_content(
            &current,
            &current.language,
            current.source.as_ref(),
            Cow::Borrowed(&current.context),
        )
        .is_none()
    );
    assert_eq!(current.source.as_ptr(), source_pointer);
    assert_eq!(current.source_revision, Some(7));
}

#[test]
fn changed_source_is_owned_once_then_shared_without_a_payload_clone() {
    let current = current(Some(7));
    let source = "αβ\n😀\0tail\r\n".repeat(4096);
    let next = updated_content(
        &current,
        "fixture",
        source.as_str(),
        Cow::Borrowed(&current.context),
    )
    .unwrap();
    let runtime = std::sync::Arc::clone(&next);
    assert!(std::sync::Arc::ptr_eq(&next, &runtime));
    assert!(std::sync::Arc::ptr_eq(&next.source, &runtime.source));
    assert_eq!(next.source.as_ref(), source);
    assert_eq!(next.source_revision, Some(8));
    assert_eq!(next.context, current.context);
    assert_eq!(current.source.as_ref(), "original source\n");
    assert_eq!(
        serde_json::to_value(next.as_ref()).unwrap(),
        json!({
            "language": "fixture",
            "source": source,
            "context": current.context,
            "source_revision": 8,
        })
    );
}

#[test]
fn language_and_context_changes_still_advance_the_revision() {
    let current = current(Some(7));
    let language = updated_content(
        &current,
        "other",
        current.source.as_ref(),
        Cow::Borrowed(&current.context),
    )
    .unwrap();
    assert_eq!(language.source_revision, Some(8));
    assert_eq!(language.language, "other");
    assert_eq!(language.source, current.source);

    let context = json!({"languages": ["fixture", "new"], "custom": {"preserve": true}});
    let next = updated_content(
        &current,
        "fixture",
        current.source.as_ref(),
        Cow::Owned(context.clone()),
    )
    .unwrap();
    assert_eq!(next.source_revision, Some(8));
    assert_eq!(*next.context, context);
    assert_eq!(next.source, current.source);
}

#[test]
fn absent_and_wrapping_revisions_keep_existing_semantics() {
    for (before, after) in [(None, Some(1)), (Some(u64::MAX), Some(0))] {
        let current = current(before);
        let next =
            updated_content(&current, "fixture", "", Cow::Borrowed(&current.context)).unwrap();
        assert_eq!(next.source_revision, after);
        assert!(next.source.is_empty());
    }
}

#[test]
fn reply_source_shares_text_across_themed_payload_clones() {
    let current = current(Some(4));
    let text: std::sync::Arc<str> = std::sync::Arc::from("shared reply 🦀");
    let next = updated_content(
        &current,
        "fixture",
        text.clone(),
        Cow::Borrowed(&current.context),
    )
    .unwrap();
    let mut themed = next.as_ref().clone();
    std::sync::Arc::make_mut(&mut themed.context)["theme"] = json!({"dark": true});
    assert!(std::sync::Arc::ptr_eq(&next.source, &text));
    assert!(std::sync::Arc::ptr_eq(&themed.source, &text));
    assert_eq!(themed.source, std::sync::Arc::<str>::from(text.as_ref()));
    assert_eq!(
        serde_json::to_value(&themed).unwrap()["source"],
        text.as_ref()
    );
    assert_eq!(themed.source_revision, Some(5));
    let equal = std::sync::Arc::<str>::from(text.as_ref());
    assert!(!std::sync::Arc::ptr_eq(&text, &equal));
    assert!(updated_content(&next, "fixture", equal, Cow::Borrowed(&next.context)).is_none());
    let contextual = updated_content(
        &next,
        "fixture",
        text.clone(),
        Cow::Owned(json!({"variant": 2})),
    )
    .unwrap();
    assert_eq!(contextual.source_revision, Some(6));
    assert!(std::sync::Arc::ptr_eq(&contextual.source, &text));

    assert!(
        updated_content(
            &next,
            "fixture",
            text.as_ref(),
            Cow::Borrowed(&next.context)
        )
        .is_none()
    );
}

#[test]
fn unchanged_routing_borrows_the_complete_context_until_source_changes() {
    let routes = [("fixture", "first"), ("fixture", "second")];
    let source: std::sync::Arc<str> = "immutable shared source 🦀".into();
    let context = super::context_with_languages(
        &json!({"custom": {"large": "я".repeat(32_768)}, "presentation": "inline"}),
        &routes,
    )
    .into_owned();
    let current = Content {
        language: "fixture".into(),
        source: source.clone(),
        context: context.into(),
        source_revision: Some(7),
    };
    let context = super::context_with_languages(&current.context, &routes);
    assert!(matches!(context, Cow::Borrowed(_)));
    assert!(std::ptr::eq(context.as_ref(), current.context.as_ref()));
    assert_eq!(context["languages"], json!(["fixture", "fixture"]));
    assert_eq!(context["contributors"], json!({"fixture": "first"}));
    assert!(updated_content(&current, "fixture", source.clone(), context).is_none());
    assert!(std::sync::Arc::ptr_eq(&current.source, &source));

    let changed: std::sync::Arc<str> = "new shared source 界".into();
    let context = super::context_with_languages(&current.context, &routes);
    let next = updated_content(&current, "fixture", changed.clone(), context).unwrap();
    assert!(std::sync::Arc::ptr_eq(&next.context, &current.context));
    assert_eq!(next.source_revision, Some(8));
    assert!(std::sync::Arc::ptr_eq(&next.source, &changed));
}

#[test]
fn routing_changes_advance_same_source_and_preserve_custom_context() {
    let routes = [("fixture", "first"), ("fixture", "second")];
    let custom = json!({"custom": {"preserve": [null, "界", 3]}, "presentation": "inline"});
    let current = Content {
        context: super::context_with_languages(&custom, &routes)
            .into_owned()
            .into(),
        ..current(Some(7))
    };
    for changed_routes in [
        vec![("fixture", "second"), ("fixture", "first")],
        vec![("fixture", "second")],
        vec![],
        vec![("new", "third"), ("fixture", "first")],
    ] {
        let context = super::context_with_languages(&current.context, &changed_routes);
        assert!(matches!(context, Cow::Owned(_)));
        let next = updated_content(&current, "fixture", current.source.as_ref(), context)
            .expect("configuration changes must reach the renderer");
        assert_eq!(next.source, current.source);
        assert_eq!(next.source_revision, Some(8));
        assert_eq!(next.context["custom"], custom["custom"]);
        assert_eq!(next.context["presentation"], custom["presentation"]);
    }
}

#[test]
fn route_only_update_with_equal_borrowed_source_reuses_the_body() {
    use std::sync::Arc;

    let borrowed = "линк 🦀\r\nraw\0tail".repeat(16_384);
    let current = Content {
        source: Arc::from(borrowed.as_str()),
        ..current(Some(19))
    };
    assert_ne!(current.source.as_ptr(), borrowed.as_ptr());
    let old_owner = Arc::downgrade(&current.source);
    let routes = [("fixture", "first"), ("inline", "new")];
    let next = updated_content(
        &current,
        &current.language,
        borrowed.as_str(),
        super::context_with_languages(&current.context, &routes),
    )
    .expect("the route change still requires a render");
    assert!(Arc::ptr_eq(&current.source, &next.source));
    assert_eq!(next.source_revision, Some(20));
    assert_eq!(next.source.as_ref(), borrowed);
    assert_eq!(
        next.context["contributors"],
        json!({"fixture": "first", "inline": "new"})
    );
    assert_eq!(next.context["custom"], current.context["custom"]);
    drop(current);
    assert!(old_owner.upgrade().is_some());
    drop(next);
    assert!(
        old_owner.upgrade().is_none(),
        "the update must not retain obsolete source"
    );
}

#[test]
fn a_same_address_shorter_source_is_not_the_same_snapshot() {
    let current = Content {
        source: "Привет 🦀\r\nmore".into(),
        ..current(Some(u64::MAX))
    };
    let short = &current.source[.."Привет 🦀".len()];
    assert_eq!(short.as_ptr(), current.source.as_ptr());
    let next = updated_content(&current, "fixture", short, Cow::Borrowed(&current.context))
        .expect("a truncated source is a change even when it starts at the same address");
    assert_eq!(next.source_revision, Some(0));
    assert_eq!(next.source.as_ref(), short);
    assert!(std::sync::Arc::ptr_eq(&current.context, &next.context));
    assert!(!std::sync::Arc::ptr_eq(&current.source, &next.source));
}

#[test]
fn replacing_routing_fields_preserves_the_order_of_unrelated_context() {
    let original = json!({
        "before": ["世界", 1],
        "contributors": {"outdated": {"discard": "界".repeat(131_072)}},
        "between": {"retain": [null, false]},
        "languages": [null, "old"],
        "after": true,
    });
    let routes = [("math", "first"), ("math", "second")];
    let projected = super::context_with_languages(&original, &routes);
    let mut expected = original.clone();
    expected["languages"] = json!(["math", "math"]);
    expected["contributors"] = json!({"math": "first"});

    assert!(matches!(projected, Cow::Owned(_)));
    assert_eq!(projected.as_ref(), &expected);
    assert_eq!(
        serde_json::to_vec(projected.as_ref()).unwrap(),
        serde_json::to_vec(&expected).unwrap(),
    );
    assert!(matches!(
        super::context_with_languages(projected.as_ref(), &routes),
        Cow::Borrowed(_)
    ));
}

#[test]
fn routing_match_checks_every_name_and_only_the_first_claim_for_each() {
    let routes = [("math", "first"), ("math", "second"), ("tex", "second")];
    let canonical = json!({
        "languages": ["math", "math", "tex"],
        "contributors": {"math": "first", "tex": "second"},
        "custom": [null, 2],
    });
    let matches = super::context_with_languages(&canonical, &routes);
    assert!(std::ptr::eq(matches.as_ref(), &canonical));
    for (field, wrong) in [
        ("languages", json!(["math", "tex", "math"])),
        ("languages", json!(["math", "math"])),
        ("languages", json!(["math", null, "tex"])),
        ("contributors", json!({"math": "second", "tex": "second"})),
        ("contributors", json!({"math": 3, "tex": "second"})),
        ("contributors", json!({"math": "first"})),
        ("contributors", json!({"math": "first", "extra": "unused"})),
        (
            "contributors",
            json!({"math": "first", "tex": "second", "extra": "unused"}),
        ),
    ] {
        let mut wrong_context = canonical.clone();
        wrong_context[field] = wrong;
        let repaired = super::context_with_languages(&wrong_context, &routes);
        assert!(matches!(repaired, Cow::Owned(_)), "{wrong_context}");
        assert_eq!(repaired.as_ref(), &canonical);
    }
}

#[test]
fn borrowed_context_preserves_legacy_population_and_update_semantics() {
    fn legacy_context(value: &serde_json::Value, routes: &[(&str, &str)]) -> serde_json::Value {
        let mut context = value.as_object().cloned().unwrap_or_default();
        let mut contributors = serde_json::Map::new();
        for (language, id) in routes {
            contributors
                .entry((*language).to_owned())
                .or_insert_with(|| json!(id));
        }
        context.insert(
            "languages".into(),
            json!(
                routes
                    .iter()
                    .map(|(language, _)| language)
                    .collect::<Vec<_>>()
            ),
        );
        context.insert("contributors".into(), contributors.into());
        context.into()
    }

    let contexts = [
        serde_json::Value::Null,
        json!(false),
        json!(42),
        json!(["legacy", {"nested": true}]),
        json!({}),
        json!({"custom": {"preserve": [1, null, "я🦀"]}, "presentation": "inline"}),
        json!({"languages": false, "contributors": null, "custom": "keep"}),
        json!({"languages": ["fixture"], "contributors": {"fixture": "first"}}),
    ];
    let routes = [
        vec![],
        vec![("fixture", "first")],
        vec![("fixture", "first"), ("fixture", "second")],
        vec![
            ("fixture", "second"),
            ("new", "third"),
            ("fixture", "first"),
        ],
    ];
    for value in contexts {
        for routes in &routes {
            let expected_context = legacy_context(&value, routes);
            assert_eq!(
                super::context_with_languages(&value, routes).as_ref(),
                &expected_context
            );
            for revision in [None, Some(7), Some(u64::MAX)] {
                let current = Content {
                    context: value.clone().into(),
                    ..current(revision)
                };
                for language in ["fixture", "other"] {
                    for source in ["original source\n", "changed αβ\n🦀"] {
                        let expected = if current.language == language
                            && current.source.as_ref() == source
                            && *current.context == expected_context
                        {
                            None
                        } else {
                            Some(Content {
                                language: language.into(),
                                source: source.into(),
                                context: expected_context.clone().into(),
                                source_revision: Some(revision.unwrap_or_default().wrapping_add(1)),
                            })
                        };
                        let actual = updated_content(
                            &current,
                            language,
                            source,
                            super::context_with_languages(&current.context, routes),
                        );
                        assert_eq!(actual.as_deref(), expected.as_ref());
                        assert_eq!(
                            actual
                                .as_ref()
                                .map(|value| serde_json::to_vec(value.as_ref()).unwrap()),
                            expected
                                .as_ref()
                                .map(|value| serde_json::to_vec(value).unwrap()),
                            "retain exact serialized context key order as well as value equality"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn reply_bodies_share_only_live_matching_routes() {
    use std::sync::Arc;
    let mut cache = super::BodyContext::default();
    let routes = [("a", "one"), ("a", "two"), ("b", "two")].map(|(language,id)| (language.into(),id.into()));
    let first = cache.for_routes(&routes);
    assert!(Arc::ptr_eq(&first, &cache.for_routes(&routes)));
    let reordered = cache.for_routes(&[("a", "two"), ("a", "one"), ("b", "two")].map(|(language,id)| (language.into(),id.into())));
    assert_eq!(first["contributors"]["a"], "one");
    assert_eq!(reordered["contributors"]["a"], "two");
    assert_eq!(reordered["languages"], json!(["a", "a", "b"]));
    let empty = cache.for_routes(&[]);
    assert_eq!(*empty, json!({"languages": [], "contributors": {}}));
    let weak = Arc::downgrade(&empty);
    drop(empty);
    assert!(weak.upgrade().is_none());
}

#[test]
fn inline_siblings_share_one_snapshot_until_their_routes_change() {
    use std::sync::Arc;
    let routes = super::inline_context(&[("math", "first"), ("latex", "second")].map(|(language,id)| (language.into(),id.into())));
    let left = ContentView::child_payload("math", "a", routes.clone());
    let right = ContentView::child_payload("latex", "b", routes.clone());
    assert!(Arc::ptr_eq(&left.context, &right.context));
    let updated = super::updated_content(&left, "math", "a+b", &routes, Arc::clone).unwrap();
    assert!(Arc::ptr_eq(&updated.context, &right.context));
    let changed = super::inline_context(&[("math", "first"), ("latex", "third")].map(|(language,id)| (language.into(),id.into())));
    let rebound = super::updated_content(&updated, "math", "a+b", &changed, Arc::clone).unwrap();
    assert_eq!(rebound.source_revision, Some(2));
    assert!(Arc::ptr_eq(&rebound.context, &changed));
    assert_eq!(right.context["contributors"]["latex"], "second");
    assert_eq!(rebound.context["presentation"], "inline");
}

fn unstarted_content(
    content: Content,
    window: &Window,
    cx: &mut App,
) -> (Entity<ContentView>, Entity<super::super::Runtime>) {
    use super::*;
    use crate::declarative::manifest::Installed;
    use crate::ui::extensions::{Host, host::Lifetime};

    let installed = Arc::new(Installed {
        dir: "/synthetic-readiness".into(),
        revision: 0,
        manifest: serde_json::from_value(json!({
            "protocol":1, "id":"readiness-fixture", "title":"Fixture",
            "command":["never-start"], "surfaces":{"content":{"languages":["fixture"]}}
        }))
        .unwrap(),
    });
    let host =
        Host::new(WeakEntity::new_invalid(), "readiness-fixture").isolated(Lifetime::Preview);
    let runtime =
        cx.new(|cx| super::super::runtime::Runtime::new(&installed, host.clone(), window, cx));
    // Attach the native surface without starting a renderer process. The
    // test supplies accepted protocol trees directly, not a fake parser.
    runtime.update(cx, |runtime, _| runtime.error = Some("hold startup".into()));
    let content = cx.new(|cx| {
        let source = Arc::new(content);
        let layout_ready = crate::ui::layout_readiness::Token::default();
        let rendered = cx.new(|cx| {
            let mut view = DeclarativeView::with_content(
                runtime.clone(),
                host,
                SurfaceKind::Content,
                Some("fixture".into()),
                Some(source.clone()),
                window,
                cx,
            );
            view.layout_owner = Some(layout_ready.clone());
            view
        });
        ContentView {
            _rendered: cx.observe(&rendered, |_, _, cx| cx.notify()),
            _resize: cx.subscribe(&rendered, |_, _, _: &super::super::view::WillResize, cx| {
                cx.emit(WillResize)
            }),
            rendered,
            content: source,
            extension: "readiness-fixture".into(),
            lifetime: Lifetime::Preview,
            show_source: false,
            body: false,
            body_layout: None,
            pending_body_source: None,
            layout_ready,
        }
    });
    (content, runtime)
}

#[::core::prelude::v1::test]
fn native_inline_snapshot_reuses_payload_for_equal_source_and_routing() {
    use super::*;

    let first: [LanguageBinding; 3] = [("math", "first"), ("math", "second"), ("latex", "first")].map(|(language,id)| (language.into(),id.into()));
    let context = inline_context(&first);
    assert_eq!(
        *context,
        json!({"presentation":"inline","languages":["math","math","latex"],
            "contributors":{"math":"first","latex":"first"}})
    );
    // Another language changes winner without remounting the math renderer.
    let rerouted: [LanguageBinding; 3] = [("math", "first"), ("math", "second"), ("latex", "second")].map(|(language,id)| (language.into(),id.into()));
    let changed = inline_context(&rerouted);
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let (slot, _runtime) = window.update(|window, cx| {
        unstarted_content(
            Content {
                language: "math".into(),
                source: "α + β".into(),
                context: Arc::clone(&context),
                source_revision: Some(0),
            },
            window,
            cx,
        )
    });
    window.update(|window, cx| {
        let initial = Arc::clone(&slot.read(cx).content);
        let routes = Routes::default();
        routes.languages.set(first.to_vec()).unwrap();
        let inline = routes.context(Placement::Inline, Some(slot.read(cx)), cx);
        let block = routes.context(Placement::Block, None, cx);
        assert!(Arc::ptr_eq(inline, &context));
        assert!(Arc::ptr_eq(
            block,
            routes.context(Placement::Document, None, cx)
        ));
        assert_eq!(block["contributors"]["math"], "first");
        assert!(block.get("presentation").is_none());
        assert_eq!(slot.read(cx).child_routes(&rerouted), changed);
        let parent = crate::ui::layout_readiness::Token::default();
        let sync = |source, renderer, routes, cx: &mut App| {
            ContentView::reuse_child(&slot, "math", source, renderer, Some(&parent),
                routes, Placement::Inline, cx)
        };
        for _ in 0..20 {
            // Measurement and paint use the same view; accepted output
            // may also rebuild its parent's inline definitions unchanged.
            slot.update(cx, |slot, cx| { let _ = slot.render(window, cx); });
            assert!(sync("α + β", Some("readiness-fixture"), &routes, cx));
            assert!(Arc::ptr_eq(&slot.read(cx).content, &initial));
        }
        assert!(!sync("α + γ", None, &routes, cx));
        assert!(Arc::ptr_eq(&slot.read(cx).content, &initial));
        let routes = Routes::default();
        routes.languages.set(rerouted.to_vec()).unwrap();
        assert!(sync("α + β", Some("readiness-fixture"), &routes, cx));
        assert_eq!(slot.read(cx).content.source_revision, Some(1));
        assert_eq!(slot.read(cx).content.source.as_ref(), "α + β");
        assert_eq!(slot.read(cx).content.context.as_ref(), changed.as_ref());
        assert!(Arc::ptr_eq(&slot.read(cx).content.context,
            routes.context(Placement::Inline, None, cx)));
        let routed = Arc::clone(&slot.read(cx).content);
        assert!(sync("α + β", Some("readiness-fixture"), &routes, cx));
        assert!(Arc::ptr_eq(&slot.read(cx).content, &routed));
        assert!(sync("α + γ", Some("readiness-fixture"), &routes, cx));
        assert_eq!(slot.read(cx).content.source_revision, Some(2));
        assert_eq!(slot.read(cx).content.source.as_ref(), "α + γ");
        assert!(Arc::ptr_eq(&slot.read(cx).content.context, &routed.context));

        // Equal source still rebinds the layout branch; observing hidden
        // pending content must be equivalent to the old update path.
        use crate::ui::layout_readiness::{Token, observe, track};
        let active = Token::branch();
        active.set_descendants_active(true);
        let hidden = Token::branch();
        slot.read(cx).layout_ready.set_ready(false);
        let unchanged = Arc::clone(&slot.read(cx).content);
        assert!(ContentView::reuse_child(
            &slot, "math", "α + γ", Some("readiness-fixture"), Some(&active),
            &routes, Placement::Inline, cx,
        ));
        let (_, observed) = observe(Default::default(), || track(&slot.read(cx).layout_ready));
        assert!(!observed.is_ready());
        assert!(ContentView::reuse_child(
            &slot, "math", "α + γ", Some("readiness-fixture"), Some(&hidden),
            &routes, Placement::Inline, cx,
        ));
        assert!(observed.is_ready());
        assert!(Arc::ptr_eq(&slot.read(cx).content, &unchanged));
    });
}

impl ContentView {
    pub(in crate::ui) fn test_unstarted(
        content: Content,
        window: &Window,
        cx: &mut App,
    ) -> Entity<Self> {
        unstarted_content(content, window, cx).0
    }

    pub(in crate::ui) fn test_payload(&self) -> (&str, Option<u64>) {
        (self.content.source.as_ref(), self.content.source_revision)
    }

    pub(in crate::ui) fn test_set_parked_rich_body(
        &mut self,
        html: std::sync::Arc<String>,
        window: &mut Window,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        self.extension = "markdown-render".into();
        self.body = true;
        self.body_layout = Some(std::rc::Rc::new(std::cell::Cell::new(Some(
            super::BodyLayout {
                height: gpui_kit::px(800.),
                ready: true,
            },
        ))));
        self.rendered.update(cx, |view, cx| {
            assert!(view.show_with_revision(
                crate::declarative::widget::Node::RichText {
                    id: "prose".into(),
                    html,
                    inlines: Vec::new(),
                },
                0,
                Default::default(),
                self.content.source_revision,
                false,
                cx,
            ));
            // Use the real native HTML TextViewState and readiness machinery.
            // The accepted fixture tree does not launch a renderer process.
            view.prepare(window, cx);
        });
    }

    pub(in crate::ui) fn test_parked_rich_ready(&self, cx: &App) -> bool {
        self.rendered
            .read(cx)
            .fields
            .rich_text
            .get("prose")
            .is_some_and(|text| text.ready(cx))
    }

    pub(in crate::ui) fn test_set_settled_body(&mut self, cx: &mut gpui_kit::Context<Self>) {
        self.extension = "markdown-render".into();
        self.body = true;
        self.body_layout = Some(std::rc::Rc::new(std::cell::Cell::new(Some(
            super::BodyLayout {
                height: gpui_kit::px(0.),
                ready: true,
            },
        ))));
        self.rendered.update(cx, |view, cx| {
            assert!(view.show_with_revision(
                serde_json::from_value(json!({"type": "stack", "children": []})).unwrap(),
                0,
                Default::default(),
                self.content.source_revision,
                false,
                cx,
            ));
        });
    }
}

#[::core::prelude::v1::test]
fn a_formatted_reply_publishes_each_append_without_redrawing_the_previous_prefix() {
    use super::*;
    use crate::declarative::widget::Node;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let language = "text/markdown";
    let (body, runtime) = window.update(|window, cx| {
        let context = populate_context(&serde_json::Value::Null, cx).into_owned();
        let (body, runtime) = unstarted_content(
            Content {
                language: language.into(),
                source: "a".into(),
                context: Arc::new(context),
                source_revision: Some(0),
            },
            window,
            cx,
        );
        body.update(cx, |body, _| {
            body.body = true;
            body.body_layout = Some(Rc::default());
        });
        (body, runtime)
    });
    runtime.update(window, |runtime, _| runtime.error = None);
    let view = body.read_with(window, |body, _| body.rendered.clone());
    let notices = Rc::new(Cell::new(0));
    let _sub = window.update(|_, cx| {
        let count = notices.clone();
        cx.observe(&body, move |_, _| count.set(count.get() + 1))
    });
    let draw = |window: &mut ::gpui::VisualTestContext| {
        window.draw(point(px(0.), px(0.)), size(px(420.), px(300.)), |_, _| {
            body.clone().into_any_element()
        });
        notices.set(0);
    };
    let publish = |window: &mut ::gpui::VisualTestContext, revision, text: &str| {
        view.update(window, |view, cx| {
            view.show_with_revision(
                serde_json::from_value::<Node>(json!({"type": "text", "text": text})).unwrap(),
                0,
                Default::default(),
                Some(revision),
                false,
                cx,
            )
        })
    };
    let edit = |window: &mut ::gpui::VisualTestContext, revision, text: &'static str| {
        notices.set(0);
        body.update(window, |body, cx| {
            body.set_source(language, text, cx);
            assert_eq!(body.test_payload(), (text, Some(revision)));
        });
    };

    // No accepted tree yet: every edit must refresh the source fallback.
    draw(window);
    edit(window, 1, "ab");
    assert_ne!(notices.get(), 0);
    assert!(publish(window, 1, "ab"));
    draw(window);
    for (revision, text) in [(2, "abc"), (3, "abc…")] {
        edit(window, revision, text);
        assert_eq!(
            notices.get(),
            0,
            "an unchanged formatted prefix was redrawn"
        );
        assert!(view.read_with(window, |view, cx| view.ready(cx) && view.layout_pending(cx)));
    }
    assert!(!publish(window, 2, "abc"));
    assert_eq!(notices.get(), 0);
    assert!(publish(window, 3, "abc…"));
    assert_ne!(notices.get(), 0);
    draw(window);

    // A correction, an empty renderer response, or an error cannot coast
    // on the previously formatted text.
    edit(window, 4, "edited");
    assert_ne!(notices.get(), 0);
    assert!(!view.read_with(window, |view, cx| view.ready(cx)));
    view.update(window, |view, cx| {
        view.show(
            serde_json::from_value(json!({"type": "stack", "children": []})).unwrap(),
            0,
            Default::default(),
            cx,
        );
    });
    draw(window);
    edit(window, 5, "edited!");
    assert_ne!(notices.get(), 0);
    assert!(publish(window, 5, "edited!"));
    draw(window);
    edit(window, 6, "edited!!");
    assert_eq!(notices.get(), 0);
    view.update(window, |view, cx| {
        view.fail_with_revision("offline".into(), 0, Some(6), cx)
    });
    assert_ne!(notices.get(), 0);
    draw(window);
    edit(window, 7, "edited!!!");
    assert_ne!(notices.get(), 0);

    assert!(publish(window, 7, "edited!!!"));
    body.update(window, |body, _| body.show_source = true);
    draw(window);
    edit(window, 8, "edited!!! raw");
    assert_ne!(notices.get(), 0, "the visible source must refresh");
}

#[::core::prelude::v1::test]
fn completed_body_keeps_its_provisional_height_until_source_timeout() {
    use super::*;
    use crate::declarative::widget::Node;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let (content, runtime) = window.update(|window, cx| {
        let (content, runtime) = unstarted_content(
            Content {
                language: "fixture".into(),
                source: "# Heading\n\n**Long wrapped Markdown source** "
                    .repeat(12)
                    .into(),
                context: serde_json::Value::Null.into(),
                source_revision: Some(0),
            },
            window,
            cx,
        );
        content.update(cx, |content, _| {
            content.body = true;
            content.body_layout = Some(Rc::default());
            content.pending_body_source = Some(PendingBodySource::default());
        });
        (content, runtime)
    });
    runtime.update(window, |runtime, _| runtime.error = None);

    let draw = |window: &mut ::gpui::VisualTestContext| {
        window.draw(point(px(0.), px(0.)), size(px(180.), px(800.)), |_, _| {
            content.clone().into_any_element()
        });
        content.read_with(window, |view, _| {
            let wait = view.pending_body_source.as_ref().unwrap();
            (
                view.body_layout.as_ref().unwrap().get().unwrap(),
                wait.timeout.is_some(),
                wait.expired,
            )
        })
    };
    let (waiting, scheduled, expired) = draw(window);
    assert!(!waiting.ready && scheduled && !expired);
    window.run_until_parked();
    window
        .executor()
        .advance_clock(BODY_SOURCE_WAIT - Duration::from_millis(1));
    let (_, scheduled, expired) = draw(window);
    assert!(scheduled && !expired);
    window.executor().advance_clock(Duration::from_millis(1));
    window.run_until_parked();
    let (source, scheduled, expired) = draw(window);
    assert!(!source.ready && !scheduled && expired);
    assert!(waiting.height > px(20.));
    assert_eq!(waiting.height, source.height);

    window.update(|_, cx| {
        content.read(cx).rendered.clone().update(cx, |view, cx| {
            view.show(
                serde_json::from_value::<Node>(json!({"type": "text", "text": "Formatted"}))
                    .unwrap(),
                0,
                Default::default(),
                cx,
            );
        });
    });
    let (formatted, scheduled, expired) = draw(window);
    assert!(formatted.ready && !scheduled && !expired);
    assert!(formatted.height < waiting.height);

    window.update(|_, cx| {
        content.read(cx).rendered.clone().update(cx, |view, cx| {
            view.fail("rendering failed".into(), 0, cx);
        });
    });
    let (failed, scheduled, expired) = draw(window);
    assert!(failed.ready && !scheduled && !expired);
    assert!(failed.height > formatted.height);
}

#[::core::prelude::v1::test]
fn native_rich_text_prepares_behind_fallback_and_keeps_ready_replacements_visible() {
    use super::*;
    use crate::declarative::widget::Node;

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let (content, runtime) = window.update(|window, cx| {
        unstarted_content(
            Content {
                language: "fixture".into(),
                source: "raw source remains visible while native HTML is pending".into(),
                context: serde_json::Value::Null.into(),
                source_revision: Some(0),
            },
            window,
            cx,
        )
    });
    runtime.update(window, |runtime, _| runtime.error = None);
    let html = format!("<p>{}</p>", "rendered content ".repeat(700));
    let show = |content: &mut ContentView, id: &str, html: &str, cx: &mut Context<ContentView>| {
        content.rendered.update(cx, |view, cx| {
            view.show(
                Node::RichText {
                    id: id.into(),
                    html: std::sync::Arc::new(html.into()),
                    inlines: vec![],
                },
                0,
                Default::default(),
                cx,
            );
        });
    };
    window.update(|window, cx| {
        content.update(cx, |content, cx| {
            show(content, "initial", &html, cx);
            assert!(!content.rendered.read(cx).ready(cx));
            let _ = content.render(window, cx);
            let view = content.rendered.read(cx);
            assert!(
                view.fields.rich_text.contains_key("initial"),
                "preparation starts before a preview is mounted"
            );
            assert!(
                !view.ready(cx),
                "an unparsed native document must keep the source fallback"
            );
            assert!(!view.ready(cx));
            // Keep the old native document alive while replacing its root.
            // A weak pending witness must not block this new ready root.
            let previous = view.fields.rich_text["initial"]
                .readiness_witness()
                .upgrade()
                .unwrap();
            show(content, "brief", "<p>Ready replacement</p>", cx);
            let _ = content.render(window, cx);
            assert!(!previous.read(cx).is_ready());
            assert!(content.rendered.read(cx).ready(cx));
            drop(previous);

            // A new unparsed document must still establish its own fallback.
            show(content, "initial", &html, cx);
            let _ = content.render(window, cx);
            assert!(!content.rendered.read(cx).ready(cx));
        });
    });
    window.run_until_parked();
    assert!(content.read_with(window, |content, cx| content.rendered.read(cx).ready(cx)));

    // A later full replacement keeps the already committed visual document,
    // rather than switching back to the much taller raw source while parsing.
    window.update(|window, cx| {
        content.update(cx, |content, cx| {
            show(content, "initial", &html.repeat(2), cx);
            let _ = content.render(window, cx);
            assert!(content.rendered.read(cx).ready(cx));

            content.show_source = true;
            show(content, "next-tree", &html, cx);
            assert!(
                !content.rendered.read(cx).ready(cx),
                "the previously ready tree cannot make a new field ready"
            );
            let _ = content.render(window, cx);
            assert!(
                !content
                    .rendered
                    .read(cx)
                    .fields
                    .rich_text
                    .contains_key("next-tree"),
                "forced source stays lazy"
            );
            // This is the source toggle's exit action, allowed even when the
            // newly accepted tree has not prepared a native document yet.
            content.show_source = false;
            let _ = content.render(window, cx);
            assert!(
                content
                    .rendered
                    .read(cx)
                    .fields
                    .rich_text
                    .contains_key("next-tree")
            );
            assert!(!content.rendered.read(cx).ready(cx));
        });
    });
    window.run_until_parked();
    assert!(content.read_with(window, |content, cx| content.rendered.read(cx).ready(cx)));
}

#[::core::prelude::v1::test]
fn table_filter_keeps_its_query_after_the_surface_leaves_the_frame() {
    use super::*;
    use crate::declarative::widget::Node;

    struct Row {
        surface: Entity<DeclarativeView>,
        visible: bool,
    }

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().when(self.visible, |row| row.child(self.surface.clone()))
        }
    }

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let (content, runtime) = window.update(|window, cx| {
        unstarted_content(
            Content {
                language: "fixture".into(),
                source: "fixture".into(),
                context: serde_json::Value::Null.into(),
                source_revision: Some(0),
            },
            window,
            cx,
        )
    });
    runtime.update(window, |runtime, _| runtime.error = None);
    let (row, surface) = window.update(|window, cx| {
        let surface = content.read(cx).rendered.clone();
        surface.update(cx, |view, cx| {
            view.show(
                Node::Table {
                    columns: vec!["Имя".into()],
                    rows: Arc::new(vec![vec!["alpha".into()], vec!["beta".into()]]),
                    filterable: true,
                },
                0,
                Default::default(),
                cx,
            );
        });
        let row = window.replace_root(cx, |_, _| Row {
            surface: surface.clone(),
            visible: true,
        });
        (row, surface)
    });
    let draw = |window: &mut ::gpui::VisualTestContext| {
        window.update(|window, cx| window.draw(cx).clear(cx));
        window.run_until_parked();
    };
    let type_at_end = |window: &mut ::gpui::VisualTestContext, text: &str| {
        window.simulate_click(point(px(180.), px(12.)), Modifiers::default());
        window.simulate_input(text);
        window.run_until_parked();
    };
    let query = |window: &::gpui::VisualTestContext| {
        surface.read_with(window, |view, _| {
            view.fields
                .table_queries
                .get(&SharedString::from("table-filter-root"))
                .cloned()
        })
    };
    draw(window);
    assert_eq!(query(window), None);
    type_at_end(window, "beta");
    assert_eq!(query(window), Some("beta".into()));

    for visible in [false, true] {
        row.update(window, |row, cx| {
            row.visible = visible;
            cx.notify();
        });
        draw(window);
    }
    type_at_end(window, "!");
    assert_eq!(query(window), Some("beta!".into()));
    window.simulate_keystrokes("ctrl-a backspace");
    window.run_until_parked();
    assert_eq!(query(window), None);
}

#[test]
fn package_selection_and_content_are_from_the_same_revision() {
    use gpui_kit::SharedString;
    use crate::declarative::manifest::Installed;
    use crate::preferences::ExtensionPreferences;
    use std::sync::Arc;

    fn fixture(id: &str, revision: u64, language: &str, media_type: &str) -> Installed {
        Installed {
            dir: std::path::Path::new("/fixture").join(id),
            revision,
            manifest: serde_json::from_value(json!({
                "protocol": 1,
                "id": id,
                "title": id,
                "command": ["fixture"],
                "surfaces": {"content": {"languages": [language], "formats": [media_type]}}
            }))
            .unwrap(),
        }
    }

    let a = fixture("a", 1, "diagram", "text/x-diagram");
    let b = fixture("b", 1, "diagram", "text/x-diagram");
    let initial = super::super::reuse_installations(&[], vec![a.clone(), b.clone()]);
    let prefs = ExtensionPreferences {
        order: vec!["b".into(), "a".into()],
        ..Default::default()
    };
    let snapshot =
        crate::order::saved_then_rest(&prefs.order, initial.iter(), |entry| entry.id(), |entry| Some(Arc::clone(entry)));

    let changed = fixture("b", 2, "chart", "text/x-chart");
    let replaced = super::super::reuse_installations(&initial, vec![a, changed]);
    assert!(Arc::ptr_eq(&initial[0], &replaced[0]));
    assert!(!Arc::ptr_eq(&initial[1], &replaced[1]));

    let select = |entries: &[Arc<Installed>], enabled: fn(&str) -> bool| {
        let languages = super::language_entries(super::contributors(entries.iter().map(Arc::as_ref), enabled));
        languages
            .filter(|(name, _)| *name == "diagram")
            .map(|(_, id)| id.to_owned())
            .next()
    };
    assert_eq!(select(&snapshot, |_| true), Some("b".into()));
    assert_eq!(select(&snapshot, |id| id != "b"), Some("a".into()));
    assert_eq!(
        super::select_body_routes(
            ["text/x-diagram", "text/x-chart"],
            super::contributors(snapshot.iter().map(Arc::as_ref), |_| true)
        ),
        ([Some(SharedString::from("b")), None], vec![(SharedString::from("diagram"), SharedString::from("b")), (SharedString::from("diagram"), SharedString::from("a"))]),
    );

    let next =
        crate::order::saved_then_rest(&prefs.order, replaced.iter(), |entry| entry.id(), |entry| Some(Arc::clone(entry)));
    assert_eq!(select(&next, |_| true), Some("a".into()));
    assert_eq!(
        super::select_body_routes(
            ["text/x-diagram", "text/x-chart"],
            super::contributors(next.iter().map(Arc::as_ref), |_| true)
        ),
        (
            [Some(SharedString::from("a")), Some(SharedString::from("b"))],
            vec![(SharedString::from("chart"), SharedString::from("b")), (SharedString::from("diagram"), SharedString::from("a"))]
        ),
    );
}

#[test]
fn document_renderer_preserves_global_format_priority_with_one_catalog_pass() {
    use super::{ContentSurface, first_document_renderer};
    use gpui_kit::SharedString;
    use std::cell::Cell;
    use std::sync::Arc;

    let surface = |languages: &[&str], formats: &[&str]| ContentSurface {
        languages: languages.iter().map(|s| Arc::<str>::from(*s)).collect(),
        formats: formats.iter().map(|s| s.to_string()).collect(),
    };
    let catalog = [
        (Arc::<str>::from("first-language"), surface(&["kind"], &[])),
        (Arc::<str>::from("second-language"), surface(&["kind"], &[])),
        (Arc::<str>::from("first-format"), surface(&[], &["kind"])),
        (Arc::<str>::from("second-format"), surface(&[], &["kind"])),
    ];
    let visited = Cell::new(0);
    let entries = || {
        catalog
            .iter()
            .map(|(id, entry)| (id, entry))
            .inspect(|_| visited.set(visited.get() + 1))
    };
    assert_eq!(
        first_document_renderer("kind", entries()),
        Some(SharedString::from("first-format"))
    );
    assert_eq!(visited.replace(0), 3);
    assert_eq!(
        first_document_renderer("kind", entries().take(2)),
        Some(SharedString::from("first-language"))
    );
    assert_eq!(visited.replace(0), 2);
    assert_eq!(first_document_renderer("missing", entries()), None);
    assert_eq!(visited.get(), 4);
}

#[::core::prelude::v1::test]
fn collapsed_disclosure_does_not_hold_layout_for_retained_pending_content() {
    use super::*;
    use crate::declarative::widget::{Direction, Gap, Node};
    use crate::ui::layout_readiness::{Observation, observe};

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let visual = app.add_empty_window();
    let (outer, outer_runtime, child, child_runtime) = visual.update(|window, cx| {
        let payload = |source: &str| Content {
            language: "disclosure-inert-fixture-language".into(),
            source: source.into(),
            context: serde_json::Value::Null.into(),
            source_revision: Some(0),
        };
        let (outer, outer_runtime) = unstarted_content(payload("outer"), window, cx);
        let (child, child_runtime) =
            unstarted_content(payload("nested source waiting for a renderer"), window, cx);
        (outer, outer_runtime, child, child_runtime)
    });
    // Both runtimes attached while startup was held. Clear the errors so the
    // unstarted child follows the real pending branch, not the error fallback.
    outer_runtime.update(visual, |runtime, _| runtime.error = None);
    child_runtime.update(visual, |runtime, _| runtime.error = None);
    visual.update(|_, cx| {
        assert_eq!(child.read(cx).extension.as_ref(), "readiness-fixture");
        let renderer = "readiness-fixture";
        let installed = Arc::new(Installed {
            dir: "/synthetic-readiness-routes".into(),
            revision: 0,
            manifest: serde_json::from_value(json!({
                "protocol": 1, "id": renderer, "title": "Readiness fixture",
                "command": ["never-start"],
                "surfaces": {"content": {"languages": ["disclosure-inert-fixture-language"]}}
            })).unwrap(),
        });
        cx.set_global(TestContributors(vec![installed]));
    });
    let (surface, root, preview) = visual.update(|window, cx| {
        let surface = outer.update(cx, |outer, _| {
            outer.body = true;
            outer.rendered.clone()
        });
        let (root, preview) = surface.update(cx, |surface, cx| {
            let visible = Node::Disclosure {
                id: "details".into(),
                label: "Details".into(),
                open: true,
                children: vec![Node::Content {
                    id: "delayed".into(),
                    language: "disclosure-inert-fixture-language".into(),
                    source: "nested source waiting for a renderer".into(),
                }],
            };
            // One more occurrence of the same wire id, under a closed parent.
            // Its preparation cannot reparent the first occurrence's gate.
            let preview = visible.clone();
            let root = Node::Stack {
                direction: Direction::Column,
                gap: Gap::None,
                transition: None,
                popup_layout: None,
                children: vec![
                    visible,
                    Node::Disclosure {
                        id: "hidden".into(),
                        label: "Another section".into(),
                        open: false,
                        children: vec![Node::Disclosure {
                            id: "details".into(),
                            label: "Repeated id".into(),
                            open: true,
                            children: vec![],
                        }],
                    },
                ],
            };
            let shared = Node::Stack {
                direction: Direction::Column,
                gap: Gap::None,
                transition: None,
                popup_layout: None,
                children: vec![
                    preview.clone(),
                    Node::Disclosure {
                        id: "hidden".into(),
                        label: "Shared leaf under another branch".into(),
                        open: false,
                        children: vec![preview.clone()],
                    },
                ],
            };
            assert!(surface.show(shared, 0, Default::default(), cx));
            surface.prepare(window, cx);
            // Install the inert child matching this App's renderer. Production
            // preparation still decides reuse and binds its parent readiness.
            let slot = surface.fields.contents.get_mut("delayed").unwrap();
            assert!(matches!(
                &*slot,
                super::super::rich_text::Content::Source(_)
            ));
            *slot = super::super::rich_text::Content::rendered(child.clone(), cx);
            let accepted = surface.snapshot().unwrap();
            surface.prepare_fields(accepted.node(), window, cx);
            (root, preview)
        });
        (surface, root, preview)
    });
    visual.update(|_, cx| {
        let outer = outer.read(cx);
        let child = child.read(cx);
        assert!(outer.rendered.read(cx).ready(cx), "outer tree is accepted");
        assert!(
            child.rendered.read(cx).layout_pending(cx),
            "child is still pending"
        );
    });
    let draw = |visual: &mut ::gpui::VisualTestContext, previous: Observation| {
        let height = Rc::new(Cell::new(None));
        let capture = height.clone();
        let (_, observation) = observe(previous, || {
            visual.draw(
                point(px(0.), px(0.)),
                size(
                    AvailableSpace::Definite(px(600.)),
                    AvailableSpace::MinContent,
                ),
                |window, cx| {
                    let body =
                        outer.update(cx, |outer, cx| outer.render(window, cx).into_any_element());
                    div()
                        .child(body)
                        .on_prepaint(move |bounds, _, _| {
                            capture.set(Some(bounds.size.height));
                        })
                        .into_any_element()
                },
            );
        });
        (observation, height.get().expect("native row was measured"))
    };
    let (shared, _) = draw(visual, Observation::default());
    assert!(
        !shared.is_ready(),
        "a visible shared leaf cannot inherit the later hidden branch's gate"
    );
    let root = visual.update(|window, cx| {
        surface.update(cx, |surface, cx| {
            assert!(surface.show(root, 0, Default::default(), cx));
            surface.prepare(window, cx);
            surface.snapshot().unwrap()
        })
    });
    let (open, open_height) = draw(visual, Observation::default());
    assert!(
        !open.is_ready(),
        "the open child must actually be observed as pending"
    );
    surface.update(visual, |surface, cx| {
        surface.fields.disclosures.insert("details".into(), false);
        assert_eq!(
            surface.fields.contents["delayed"]
                .view()
                .map(Entity::entity_id),
            Some(child.entity_id())
        );
        // The drag-preview path calls node() on deep-cloned widget nodes.
        let _ = surface.node(&preview, "preview", cx);
        cx.notify();
    });
    assert!(
        !open.is_ready(),
        "a copied preview cannot hide the real occurrence"
    );
    let Node::Stack { children, .. } = root.node() else {
        unreachable!();
    };
    surface.update(visual, |surface, _| {
        // Pass an exact closing-frame input to the same gate that controls
        // mounting in render; avoid depending on how fast the OS draws.
        assert!(surface.disclosure_mounted(&children[0], false, true));
    });
    assert!(!open.is_ready(), "the moving child still participates");
    let (carried, carried_height) = draw(visual, open);
    let (clean, collapsed_height) = draw(visual, Observation::default());
    assert!(
        open_height > collapsed_height,
        "the child occupied real native layout"
    );
    assert_eq!(
        carried_height, collapsed_height,
        "identical collapsed layouts"
    );
    assert!(
        clean.is_ready(),
        "the collapsed frame has no visible pending content"
    );
    assert!(
        carried.is_ready(),
        "the same collapsed frame must settle even with the previously measured child retained"
    );
    surface.update(visual, |surface, cx| {
        surface.fields.disclosures.insert("details".into(), true);
        cx.notify();
    });
    let (reopened, reopened_height) = draw(visual, carried);
    assert!(
        !reopened.is_ready(),
        "the child is still pending when reopened"
    );
    assert_eq!(reopened_height, open_height);

    // A previous frame can retain the child even after a root replacement.
    surface.update(visual, |surface, cx| {
        surface.show(Node::Divider {}, 0, Default::default(), cx);
    });
    let (replaced, _) = draw(visual, reopened);
    assert!(
        replaced.is_ready(),
        "retired occurrence no longer controls layout"
    );
    visual.update(|_, cx| assert!(child.read(cx).rendered.read(cx).layout_pending(cx)));
}

#[::core::prelude::v1::test]
fn embedded_host_lookup_retains_a_row_through_unrelated_runtime_updates() {
    use super::*;

    struct Row(Entity<DeclarativeView>, Rc<Cell<usize>>);
    impl Render for Row {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.1.set(self.1.get() + 1);
            let view = self.0.read(cx);
            assert!(view.host(cx).is_some());
            div().child(view.error(cx).unwrap_or_default())
        }
    }
    struct Thread(Entity<Row>);
    impl Render for Thread {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(self.0.clone())
        }
    }

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let (content, runtime) =
        window.update(|window, cx| unstarted_content(current(Some(1)), window, cx));
    let count = Rc::new(Cell::new(0));
    let thread = window.update(|window, cx| {
        window.set_view_retention(true);
        runtime.update(cx, |runtime, _| runtime.error = None);
        let surface = content.read(cx).rendered.clone();
        let row = cx.new(|_| Row(surface, count.clone()));
        window.replace_root(cx, |_, _| Thread(row))
    });
    let draw = |window: &mut ::gpui::VisualTestContext| {
        window.update(|window, cx| window.draw(cx).clear(cx));
        window.run_until_parked();
    };
    draw(window);
    let initial = count.get();
    assert!(initial > 0);
    // A reply for another message updates Runtime silently. A simultaneous
    // scroll notifies the thread but must leave this row reusable.
    window.update(|_, cx| {
        runtime.update(cx, |_, _| {});
        cx.notify(thread.entity_id());
    });
    draw(window);
    assert_eq!(count.get(), initial);
    runtime.update(window, |runtime, cx| {
        runtime.error = Some("worker stopped".into());
        cx.notify();
    });
    draw(window);
    assert!(count.get() > initial);
}

#[test]
fn shared_error_and_recovery_reach_an_already_mounted_content_view() {
    use std::{cell::RefCell, rc::Rc};

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let (slot, runtime) =
        window.update(|window, cx| unstarted_content(current(Some(1)), window, cx));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let events = seen.clone();
    let _subscription = window.update(|_, cx| {
        cx.observe(&slot, move |slot, cx| {
            let error = slot.read(cx).rendered.read(cx).content_status(true, cx).2;
            events.borrow_mut().push(error);
        })
    });
    runtime.update(window, |runtime, cx| {
        runtime.error = Some("worker stopped".into());
        cx.notify();
    });
    assert_eq!(seen.borrow().last(), Some(&Some("worker stopped".into())));
    seen.borrow_mut().clear();
    runtime.update(window, |runtime, cx| {
        runtime.error = None;
        cx.notify();
    });
    assert_eq!(seen.borrow().last(), Some(&None));
}

#[test]
fn canonical_routing_visits_each_binding_once_without_replaying_the_catalog() {
    use std::cell::Cell;
    let binding = [
        ("text/plain", "first"),
        ("text/markdown", "second"),
        ("math", "math"),
    ];
    let current = super::context_with_languages(&serde_json::Value::Null, &binding).into_owned();
    let passes = Cell::new(0);
    let observed = Cell::new(0);
    let next = super::project_context(&current, || {
        passes.set(passes.get() + 1);
        binding
            .iter()
            .copied()
            .inspect(|_| observed.set(observed.get() + 1))
    });
    assert!(matches!(next, Cow::Borrowed(_)));
    assert_eq!(passes.get(), 1);
    assert_eq!(observed.get(), binding.len());
}

#[test]
fn borrowed_routes_keep_producer_map_order_at_small_and_large_claim_counts() {
    for unique in [0, 3, 16, 17, 64] {
        let names: Vec<_> = (0..unique).map(|i| format!("fixture/{i}")).collect();
        let mut routes: Vec<_> = names.iter().map(|name| (name.as_str(), "first")).collect();
        if let Some(name) = names.first() {
            routes.push((name.as_str(), "not-elected"));
        }
        let mut signature =
            super::context_with_languages(&json!({"custom":"🦀"}), &routes).into_owned();
        let contributors = signature["contributors"].as_object_mut().unwrap();
        let reversed: serde_json::Map<_, _> = contributors
            .iter()
            .rev()
            .map(|(key, id)| (key.clone(), id.clone()))
            .collect();
        *contributors = reversed;
        let same = super::context_with_languages(&signature, &routes);
        assert!(std::ptr::eq(same.as_ref(), &signature));
        let wire = serde_json::to_vec(&signature).unwrap();
        assert_eq!(serde_json::to_vec(same.as_ref()).unwrap(), wire);

        if let Some(first) = names.first() {
            signature["contributors"][first] = json!("wrong");
            let repaired = super::context_with_languages(&signature, &routes);
            assert!(matches!(repaired, Cow::Owned(_)));
            assert_eq!(repaired["contributors"][first], "first");
            assert_eq!(repaired["custom"], "🦀");
        }
    }
}

#[test]
fn an_equal_count_does_not_hide_duplicate_names_or_an_extra_contributor() {
    let routes = [("tex", "one"), ("tex", "one"), ("math", "two")];
    let invalid = json!({
        "languages": ["tex","tex","math"],
        "contributors": {"tex": "one","math": "two","extra": "unused"},
    });
    let corrected = super::context_with_languages(&invalid, &routes);
    assert!(matches!(corrected, Cow::Owned(_)));
    assert_eq!(corrected["contributors"], json!({"tex":"one","math":"two"}));
    assert_eq!(corrected["languages"], invalid["languages"]);
}

#[test]
fn owned_route_labels_share_dynamic_manifest_bytes_and_preserve_wire_values() {
    use super::*;
    let id = "dynamic-renderer-identity-with-long-name".to_owned();
    let language = "dynamic-renderer-language-with-long-name".to_owned();
    let encoded = json!({
        "protocol": 1, "id": id, "title": "Fixture", "command": ["never-start"],
        "surfaces": {"content":{"languages": [language], "formats": ["text/x-fixture"]}}
    }).to_string();
    let manifest = crate::declarative::manifest::parse(&encoded).unwrap();
    let content = manifest.surfaces.content.as_ref().unwrap();
    let id_bytes = manifest.id.as_ptr();
    let language_bytes = content.languages[0].as_ptr();

    let ([renderer], routes) = select_body_routes(["text/x-fixture"], [(&manifest.id, content)].into_iter());
    let renderer = renderer.unwrap();
    assert_eq!(renderer.as_ptr(), id_bytes);
    assert_eq!(routes[0].0.as_ptr(), language_bytes);
    assert_eq!(routes[0].1.as_ptr(), id_bytes);

    let borrowed = context_with_languages(&serde_json::Value::Null, &[(language.as_str(), id.as_str())]).into_owned();
    drop(manifest);
    assert_eq!(renderer.as_ref(), id.as_str());
    assert_eq!(routes[0].0.as_ref(), language.as_str());
    let owned = context_with_languages(&serde_json::Value::Null, &routes).into_owned();
    assert_eq!(serde_json::to_vec(&owned).unwrap(), serde_json::to_vec(&borrowed).unwrap());
}
