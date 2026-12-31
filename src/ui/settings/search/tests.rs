use super::*;
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderModelPreset, ConfigBuilderModule, ConfigBuilderPlugin, ConfigBuilderSlot,
    ConfigBuilderTool, ConfigBuilderToolPack,
};
use proteus_contracts::contracts::ProcessToolOwner;
use proteus_contracts::domain::{BehaviorModeDefinition, ModuleConfigSchema};

#[::core::prelude::v1::test]
fn search_builds_only_admitted_destinations() {
    let mut finder = Finder::new("parameter");
    for _ in 0..LIMIT {
        assert!(
            finder
                .add_lazy("parameter", "page", &[], || {
                    Hit::new("parameter", "page", PageId::Chat)
                })
                .is_some()
        );
    }
    assert!(
        finder
            .add_lazy("parameter", "page", &[], || panic!("rank is full"))
            .is_none()
    );
    assert!(
        finder
            .add_lazy("miss", "page", &[], || panic!("not a match"))
            .is_none()
    );
    assert_eq!(finder.finish().len(), LIMIT);
}

#[cfg(target_os = "linux")]
#[::core::prelude::v1::test]
fn memory_meter_search_targets_its_own_appearance_row() {
    for query in ["память", "ОЗУ", "RAM", "PSS", "show_memory_meter"] {
        let mut finder = Finder::new(query);
        search_client_rows(&mut finder);
        let hits = finder.finish();
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].target.page, PageId::Appearance);
        assert_eq!(hits[0].target.spot, Some(spot::row("ОЗУ-метр")));
    }
}

#[::core::prelude::v1::test]
fn assistant_turn_footer_settings_are_searchable_by_section_and_row() {
    let mut finder = Finder::new(TURN_INFO_SECTION);
    search_client_rows(&mut finder);
    let hits = finder.finish();
    assert_eq!(hits.len(), TURN_INFO_ROWS.len());
    // Search ranks title matches before section-only matches. It does not
    // follow the user's drag order in the view.
    for row in TURN_INFO_ROWS {
        let hit = hits
            .iter()
            .find(|h| h.title == row.title)
            .expect("missing footer field");
        assert_eq!(hit.title, row.title);
        assert_eq!(hit.target.page, PageId::Chat);
        assert_eq!(hit.target.spot, Some(spot::row(row.title)));
    }

    for (query, title) in [
        ("cache hit", "Cache hit"),
        ("input tokens", "Входные токены"),
        ("output tokens", "Выходные токены"),
    ] {
        let mut finder = Finder::new(query);
        search_client_rows(&mut finder);
        assert_eq!(finder.finish()[0].target.spot, Some(spot::row(title)));
    }
    let mut finder = Finder::new("TPS");
    search_client_rows(&mut finder);
    let hits = finder.finish();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].target.spot,
        Some(spot::row("Средняя скорость (TPS)"))
    );
}

#[::core::prelude::v1::test]
fn exact_title_remains_visible_among_many_prefix_matches() {
    let mut finder = Finder::new("  ШРИФТ   ЧАТА  ");
    for i in 0..LIMIT * 4 {
        finder.add(Hit::new(format!("Шрифт чата {i}"), "", PageId::Chat), &[]);
    }
    finder.add(
        Hit::new("Параметр", "", PageId::Chat),
        &["Шрифт чата в описании"],
    );
    finder.add(Hit::new("Шрифт чата", "", PageId::Chat), &[]);
    assert_eq!(finder.hits.len(), LIMIT + 1);
    let hits = finder.finish();
    assert_eq!(hits.len(), LIMIT);
    assert_eq!(hits[0].title, "Шрифт чата");
    assert_eq!(hits[1].title, "Шрифт чата 0");
    assert_eq!(
        hits.last().unwrap().title,
        format!("Шрифт чата {}", LIMIT - 2)
    );
}

#[::core::prelude::v1::test]
fn multi_term_search_preserves_title_rank_and_fallback_highlights() {
    let mut finder = Finder::new("  ШРИФТ   чата ");
    for (title, fields, id) in [
        ("Режим", &["ШРИФТ темы", "Шрифт ЧАТА"][..], "description"),
        ("Шрифт", &["Ответы чата"][..], "one field"),
        ("Тема", &["Шрифт темы", "ЧАТА"][..], "split fields"),
        ("Размер чата: шрифт", &["Не влияет"][..], "title"),
        ("Шрифт чата", &[][..], "exact"),
        ("Шрифт интерфейса", &["Шрифт темы"][..], "miss"),
    ] {
        finder.add(
            Hit::new(title, id, PageId::Chat).spot(format!("field:{id}")),
            fields,
        );
    }
    let hits = finder.finish();
    assert_eq!(
        hits.iter()
            .map(|hit| hit.place.as_str())
            .collect::<Vec<_>>(),
        ["exact", "title", "description", "one field", "split fields"]
    );
    for hit in hits {
        assert_eq!(hit.target.spot, Some(format!("field:{}", hit.place)));
    }
}

#[::core::prelude::v1::test]
fn section_search_opens_the_correct_advanced_group_without_changing_field_path() {
    let field = ConfigField::new("timeout", "Таймаут", "", ConfigValueSchema::integer(1))
        .advanced()
        .section("network", "Сеть", "Параметры транспорта");
    let sibling = ConfigField::new(
        "retry",
        "Повтор",
        "Параметры транспорта",
        ConfigValueSchema::integer(1),
    );
    let fields = [field, sibling];
    for (slot, page, disclosure) in [
        (
            MODEL_SLOT,
            PageId::Providers,
            super::super::providers::advanced_key("example"),
        ),
        (
            HOOK_SLOT,
            PageId::Hooks,
            "advanced:hook:example:section:network".into(),
        ),
    ] {
        let mut finder = Finder::new("транспорта");
        Scope {
            slot,
            module: "example",
            page: &page,
        }
        .fields(
            &mut finder,
            &fields,
            None,
            &page_title(None, &page),
            &mut Vec::new(),
        );
        let hits = finder.finish();
        assert_eq!(hits.len(), 2);
        assert!(hits[1].target.open.is_empty());
        assert_eq!(hits[0].target.open, [disclosure]);
        assert_eq!(
            hits[0].target.spot,
            Some(spot::field(&FieldPath::new(slot, "example", "timeout")))
        );
    }
}

#[::core::prelude::v1::test]
fn tool_search_targets_exact_rows_and_indexes_stale_names() {
    let snapshot = ConfigBuilderSnapshot {
        plugins: vec![ConfigBuilderPlugin {
            id: "process".into(),
            command: "host".into(),
            description: None,
            icon: None,
            exports: Vec::new(),
            tool_packs: vec![ConfigBuilderToolPack {
                id: "planner".into(),
                tools: vec!["update_plan".into(), "stale_owner".into()],
            }],
        }],
        tools: vec![
            ConfigBuilderTool {
                name: "update_plan".into(),
                source: "process".into(),
                owner: Some(ProcessToolOwner {
                    component_id: "process".into(),
                    module_id: "planner".into(),
                }),
                safety: "ReadOnly".into(),
                description: "Edit plan".into(),
                enabled: true,
                runtime_managed: false,
                registered: true,
            },
            ConfigBuilderTool {
                name: "stale_owner".into(),
                source: "process".into(),
                owner: Some(ProcessToolOwner {
                    component_id: "gone".into(),
                    module_id: "planner".into(),
                }),
                safety: "ReadOnly".into(),
                description: String::new(),
                enabled: true,
                runtime_managed: false,
                registered: true,
            },
        ],
        ..ConfigBuilderSnapshot::default()
    };
    let mut draft = crate::settings::Draft::default();
    draft.set_tool("missing_tool", true);
    let mut finder = Finder::new("plan");
    search_tools(&snapshot, &draft, &mut finder);
    let hits = finder.finish();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].target,
        spot::Destination::new(PageId::Tools).spot(spot::tool("update_plan"))
    );
    for name in ["stale_owner", "missing_tool"] {
        let mut finder = Finder::new(name);
        search_tools(&snapshot, &draft, &mut finder);
        let hits = finder.finish();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].target,
            spot::Destination::new(PageId::Tools).spot(spot::tool(name))
        );
    }
}

#[::core::prelude::v1::test]
fn old_names_and_common_queries_open_the_localized_page_once() {
    for (query, page) in [
        ("Workflow", PageId::Slot("workflow".into())),
        ("Рабочий цикл", PageId::Slot("workflow".into())),
        ("Context", PageId::Slot(CONTEXT_SLOT.into())),
        ("Session Storage", PageId::Slot(SESSION_STORAGE_SLOT.into())),
        ("session_storage", PageId::Slot(SESSION_STORAGE_SLOT.into())),
        ("Хранилище", PageId::Slot(SESSION_STORAGE_SLOT.into())),
        ("Tools", PageId::Tools),
        ("Hooks", PageId::Hooks),
        ("Modules", PageId::Modules),
        ("Policy", PageId::Modes),
        ("MCP", PageId::Mcp),
        ("Skills", PageId::Skills),
        ("Packages", PageId::Packages),
        ("Agent Plugins", PageId::Packages),
        ("Extensions", PageId::Extensions),
        ("быстрые клавиши", PageId::Shortcuts),
        ("горячие клавиши", PageId::Shortcuts),
        ("KEYBINDINGS", PageId::Shortcuts),
    ] {
        let mut finder = Finder::new(query);
        search_pages(None, &mut finder);
        search_client_rows(&mut finder);
        let hits = finder.finish();
        assert_eq!(
            hits[0].target,
            spot::Destination::new(page.clone()),
            "{query}"
        );
        assert_eq!(hits[0].title, page_title(None, &page));
        assert_eq!(
            hits.iter()
                .filter(|hit| hit.target == hits[0].target)
                .count(),
            1
        );
    }
}

#[::core::prelude::v1::test]
fn client_search_uses_real_keys_and_russian_spellings_without_matching_urls() {
    for (query, title) in [
        ("TPS", "Средняя скорость (TPS)"),
        ("view.turn_tps", "Средняя скорость (TPS)"),
        ("токены", "Средняя скорость (TPS)"),
        ("токенов в секунду", "Средняя скорость (TPS)"),
        ("подпись скорость", "Средняя скорость (TPS)"),
        ("темная тема", "Тёмная палитра"),
        ("тёмная палитра", "Тёмная палитра"),
        ("ширина чата", "Ширина диалога"),
        ("view.settings_width", "Ширина настроек"),
    ] {
        let mut finder = Finder::new(query);
        finder.add(
            Hit::new("Ссылка", "", PageId::Providers),
            &["https://example.test"],
        );
        search_client_rows(&mut finder);
        let hits = finder.finish();
        assert_eq!(hits[0].target.spot, Some(spot::row(title)), "{query}");
        assert!(!hits.iter().any(|hit| hit.title == "Ссылка"), "{query}");
    }
    let mut finder = Finder::new("подписи ответов");
    search_client_rows(&mut finder);
    assert_eq!(finder.finish().len(), TURN_INFO_ROWS.len());
}

#[::core::prelude::v1::test]
fn mcp_search_indexes_rendered_controls_and_reveals_only_the_matching_server() {
    use proteus_contracts::app_protocol::addons::AppMcpServerState;

    let mut draft = Draft::default();
    for name in ["atlas", "local"] {
        let index = draft.add_mcp();
        draft.edit_mcp(index, |server| {
            server.name = name.into();
            server.command = "private-command".into();
        });
    }
    let addons = LiveAddons::from(proteus_contracts::app_protocol::addons::AppAddonsSnapshot {
        settings: draft.addons.clone(),
        writable: true,
        catalogs: Vec::new(),
        plugins: Vec::new(),
        reload_error: None,
        mcp_servers: vec![AppMcpServerState {
            name: "package:remote".into(),
            enabled: true,
            tools: Vec::new(),
            error: None,
        }],
    });
    let mut rows = super::super::mcp_rows::Rows::default();
    let atlas = rows.push();
    let local = rows.push();
    let search = |query| {
        let mut finder = Finder::new(query);
        search_addons(&draft, Some(&addons), &rows, &mut finder);
        finder.finish()
    };
    for query in [
        "MCP таймаут atlas",
        "atlas timeout_ms",
        "atlas tools.mcp_servers.timeout_ms",
    ] {
        let hits = search(query);
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(
            hits[0].target,
            spot::Destination::profile_mcp(atlas)
                .open(vec![atlas.key(), atlas.advanced()])
                .spot(atlas.field("timeout_ms"))
        );
    }
    assert_eq!(
        search("MCP atlas")[0].target,
        spot::Destination::profile_mcp(atlas)
    );
    assert_eq!(
        search("remote")[0].target,
        spot::Destination::package_mcp("package:remote")
    );
    assert_eq!(search("local cwd")[0].target.open, [local.key()]);
    for query in ["MCP", "remote timeout_ms", "private-command"] {
        assert!(search(query).is_empty(), "{query}");
    }
    let mut pending = Finder::new("atlas");
    search_addons(&draft, None, &rows, &mut pending);
    assert_eq!(pending.finish().len(), 1);
}

#[::core::prelude::v1::test]
fn large_mcp_profiles_keep_compound_field_hits_on_their_original_rows() {
    let mut draft = Draft::default();
    let mut rows = super::super::mcp_rows::Rows::default();
    let mut expected = Vec::new();
    for index in 0..32 {
        let at = draft.add_mcp();
        let duplicate = [3, 23].contains(&index);
        draft.edit_mcp(at, |server| {
            server.name = if duplicate {
                "Тестовый Атлас".into()
            } else {
                format!("Сервер {index}")
            };
        });
        let id = rows.push();
        if duplicate {
            expected.push(id);
        }
    }
    let mut finder = Finder::new("атлас tools.mcp_servers.timeout_ms");
    search_addons(&draft, None, &rows, &mut finder);
    let hits = finder.finish();
    assert_eq!(hits.len(), 2);
    for ((hit, id), index) in hits.iter().zip(expected).zip([4, 24]) {
        assert!(
            hit.place
                .ends_with(&format!(" · строка {index} · Тестовый Атлас"))
        );
        assert_eq!(
            hit.target,
            spot::Destination::profile_mcp(id)
                .open(vec![id.key(), id.advanced()])
                .spot(id.field("timeout_ms"))
        );
    }
}

#[::core::prelude::v1::test]
fn same_named_mcp_drafts_keep_their_distinct_search_anchors() {
    let mut draft = Draft::default();
    let mut rows = super::super::mcp_rows::Rows::default();
    let ids = std::array::from_fn::<_, 2, _>(|_| {
        let ix = draft.add_mcp();
        draft.edit_mcp(ix, |server| server.name = "same".into());
        rows.push()
    });
    let mut finder = Finder::new("same timeout_ms");
    search_addons(&draft, None, &rows, &mut finder);
    let hits = finder.finish();
    assert_eq!(hits.len(), 2);
    for (hit, id) in hits.iter().zip(ids) {
        assert_eq!(hit.target.open, [id.key(), id.advanced()]);
        assert_eq!(hit.target.spot, Some(id.field("timeout_ms")));
    }
    assert_ne!(hits[0].place, hits[1].place);
}

#[::core::prelude::v1::test]
fn profile_search_uses_visible_names_and_omits_hidden_values_and_backends() {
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
                super::super::SettingsContext::for_chat(None, || None),
                window,
                cx,
            )
        })
    });
    view.update(&mut cx, |view, cx| {
        let mut snapshot = ConfigBuilderSnapshot {
            model: Some("hidden-alias".into()),
            ..Default::default()
        };
        snapshot.models.insert(
            "hidden-alias".into(),
            ConfigBuilderModelPreset {
                model: "visible-model".into(),
                ..Default::default()
            },
        );
        snapshot.modes.insert(
            "test-mode".into(),
            BehaviorModeDefinition {
                instructions: Some("private-instruction".into()),
                ..Default::default()
            },
        );
        snapshot.slots.push(ConfigBuilderSlot {
            id: SESSION_STORAGE_SLOT.into(),
            active_module: Some("active-storage".into()),
            modules: ["active-storage", "hidden-storage"]
                .into_iter()
                .map(|id| ConfigBuilderModule {
                    id: id.into(),
                    config_schema: Some(ModuleConfigSchema {
                        fields: vec![ConfigField::new(
                            "unused",
                            "hidden-control",
                            "",
                            ConfigValueSchema::text(),
                        )],
                    }),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        view.accept(snapshot);
        let model = view.search("visible-model", cx);
        assert_eq!(model.len(), 1);
        assert_eq!(model[0].target.spot.as_deref(), Some("model:root"));
        assert_eq!(
            view.search("active-storage", cx)[0].target.spot,
            Some(spot::module(SESSION_STORAGE_SLOT, "active-storage"))
        );
        assert!(view.search("new_conversations", cx).is_empty());
        for query in [
            "private-instruction",
            "hidden-alias",
            "hidden-storage",
            "hidden-control",
        ] {
            assert!(view.search(query, cx).is_empty(), "{query}");
        }
    });
}

#[::core::prelude::v1::test]
fn shared_editor_keeps_its_best_match_and_only_uses_one_result_slot() {
    let mut finder = Finder::new("timeout");
    for _ in 0..LIMIT {
        finder.add(Hit::new("Сеть", "JSON", PageId::Providers), &["timeout"]);
    }
    finder.add(Hit::new("Timeout", "JSON", PageId::Providers), &[]);
    finder.keep_best(0);
    finder.add(Hit::new("Сервер", "", PageId::Mcp), &["timeout"]);
    let hits = finder.finish();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].title, "Timeout");
    assert_eq!(hits[1].title, "Сервер");
}

#[::core::prelude::v1::test]
fn nested_key_search_skips_empty_selectors_and_private_defaults() {
    let fields = [ConfigField::new(
        "network",
        "Сеть",
        "",
        ConfigValueSchema::Object {
            fields: vec![
                ConfigField::new("timeout", "Пауза", "", ConfigValueSchema::integer(0)),
                ConfigField::new(
                    "missing",
                    "Недоступно",
                    "",
                    ConfigValueSchema::Enum { options: vec![] },
                ),
                ConfigField::new(
                    "secret",
                    "Ключ",
                    "",
                    ConfigValueSchema::String {
                        multiline: false,
                        secret: true,
                    },
                )
                .with_default("private-value"),
            ],
        },
    )
    .advanced()];
    let search = |query| {
        let mut finder = Finder::new(query);
        Scope {
            slot: MODEL_SLOT,
            module: "fixture",
            page: &PageId::Providers,
        }
        .fields(
            &mut finder,
            &fields,
            None,
            "Провайдеры · fixture",
            &mut vec![],
        );
        finder.finish()
    };
    let hits = search("fixture network.timeout");
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].target.open,
        [
            super::super::providers::advanced_key("fixture"),
            "group:model:fixture:network".into()
        ]
    );
    assert_eq!(
        hits[0].target.spot,
        Some(spot::field(
            &FieldPath::new(MODEL_SLOT, "fixture", "network").child("timeout"),
        ))
    );
    assert!(search("missing").is_empty());
    assert!(search("private-value").is_empty());
}

#[::core::prelude::v1::test]
fn model_search_follows_the_visible_id_control_in_each_catalogue() {
    for field in ModelText::ALL {
        for &alias in names::model_field(field) {
            assert_eq!(alias, fold(alias));
        }
    }
    for models_writable in [true, false] {
        let snapshot = ConfigBuilderSnapshot {
            writable: true,
            model_writable: true,
            models_writable,
            model: Some("private".into()),
            models: [(
                "private".into(),
                ConfigBuilderModelPreset {
                    model: "fast".into(),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        let draft = Draft::from_snapshot(&snapshot);
        let target = ModelTarget::Root;
        let spot = if models_writable {
            spot::model_row(&target, ModelText::Model.title())
        } else {
            spot::model_target(&target)
        };
        for term in ["ID модели", "model id", ModelText::Model.placeholder()] {
            let mut finder = Finder::new(term);
            search_models(&draft, &snapshot, &mut finder);
            let hits = finder.finish();
            assert_eq!(hits.len(), 1, "{term}");
            assert_eq!(hits[0].target.spot.as_ref(), Some(&spot));
        }
    }
}

#[::core::prelude::v1::test]
fn model_search_keeps_late_role_and_correct_disclosures() {
    use proteus_contracts::app_protocol::config_builder::ConfigBuilderModelRole;

    let mut snapshot = ConfigBuilderSnapshot {
        writable: true,
        model_writable: true,
        models_writable: true,
        models: [(
            "chosen".into(),
            ConfigBuilderModelPreset {
                model: "fixture-model".into(),
                provider: "test-provider".into(),
                ..Default::default()
            },
        )]
        .into(),
        model_roles: (0..LIMIT * 2)
            .map(|ix| ConfigBuilderModelRole {
                name: format!("worker-{ix:03}"),
                model: Some("chosen".into()),
                editable: true,
                description: "Routine worker".into(),
            })
            .collect(),
        ..Default::default()
    };
    snapshot.model_roles.push(ConfigBuilderModelRole {
        name: "reviewer".into(),
        model: Some("chosen".into()),
        editable: true,
        description: "Checks drafts".into(),
    });
    let target = ModelTarget::Role("reviewer".into());
    for models_writable in [true, false] {
        snapshot.models_writable = models_writable;
        let draft = Draft::from_snapshot(&snapshot);
        for (term, anchor, advanced) in [
            ("reviewer", spot::model_target(&target), false),
            (
                "reviewer model id",
                if models_writable {
                    spot::model_row(&target, ModelText::Model.title())
                } else {
                    spot::model_target(&target)
                },
                false,
            ),
            (
                "reviewer reasoning.budget_tokens",
                spot::model_row(&target, ModelText::Budget.title()),
                true,
            ),
        ] {
            let mut finder = Finder::new(term);
            search_models(&draft, &snapshot, &mut finder);
            let hits = finder.finish();
            assert_eq!(hits.len(), 1, "{term}");
            assert_eq!(hits[0].target.page, PageId::Models);
            assert_eq!(hits[0].target.spot, Some(anchor));
            let mut expected = vec![spot::model_target(&target)];
            if advanced {
                expected.push(spot::model_advanced(&target));
            }
            assert_eq!(hits[0].target.open, expected, "{term}");
        }
    }
}

#[::core::prelude::v1::test]
fn field_name_qualified_by_its_place_beats_description_only_matches() {
    let mut finder = Finder::new("review ID модели");
    let place = "Модели · review";
    for _ in 0..LIMIT {
        finder.add(
            Hit::new("Провайдер", place, PageId::Models),
            &["example-provider"],
        );
    }
    finder.add_named(
        Hit::new("Модель", place, PageId::Models),
        names::model_field(ModelText::Model),
        &[],
    );
    finder.keep_best(0);
    let hits = finder.finish();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Модель");
}

#[::core::prelude::v1::test]
fn module_schema_iteration_preserves_first_catalog_owner_including_absent_schema() {
    for count in [4, 63, 64, 65, 1024] {
        let modules: Vec<_> = (0..count)
            .map(|index| ConfigBuilderModule {
                id: match index {
                    0 | 2 => "absent-first".into(),
                    1 | 3 => "present-first".into(),
                    _ => format!("module-{index}"),
                },
                config_schema: (index != 0 && index != 3).then(|| ModuleConfigSchema {
                    fields: vec![ConfigField::new(
                        &format!("field-{index}"),
                        "Parameter",
                        "",
                        ConfigValueSchema::text(),
                    )],
                }),
                ..Default::default()
            })
            .collect();
        let snapshot = ConfigBuilderSnapshot {
            model_modules: modules.clone(),
            hook_modules: modules,
            ..Default::default()
        };
        for (slot, modules) in [
            (MODEL_SLOT, &snapshot.model_modules),
            (HOOK_SLOT, &snapshot.hook_modules),
        ] {
            let resolved: Vec<_> = module_schemas(modules).collect();
            assert_eq!(resolved.len(), count);
            for ((module, schema), original) in resolved.into_iter().zip(modules) {
                assert!(std::ptr::eq(module, original));
                let expected = module_info(&snapshot, slot, &module.id).unwrap().schema;
                assert_eq!(
                    schema.map(std::ptr::from_ref),
                    expected.map(std::ptr::from_ref)
                );
            }
        }
    }
}
