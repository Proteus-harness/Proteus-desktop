use std::path::Path;

use crate::settings::addons::LiveAddons;
use proteus_contracts::app_protocol::config_builder::{
    ConfigBuilderModule, ConfigBuilderPlugin, ConfigBuilderSlot, ConfigBuilderSnapshot,
    ConfigBuilderTool, ConfigBuilderToolPack,
};
use proteus_contracts::domain::{ConfigField, ConfigValueSchema, ModuleConfigSchema};
use serde_json::json;

use super::addons::{mcp_servers, package_contents, package_state, skills, tool_server};
use super::catalog::{
    CONTEXT_PROVIDER_SLOT, HOOK_SLOT, MODEL_SLOT, POLICY_SLOT, PackState, PageId, TOOL_SLOT,
    ToolPlacement, builtin_page_groups, changed_pages, missing_tools, module_info,
    ordered_page_slots, pack_summary, page_labels, page_title, slot_page, slot_title,
};
use super::{Draft, FieldKind, FieldPath, TextFormat, field_kind, format_value, parse_text};

mod connections;
mod mcp_json;
mod models;
mod modes;
mod params;

fn integer(minimum: Option<i64>, maximum: Option<i64>) -> TextFormat {
    TextFormat::Integer { minimum, maximum }
}

#[test]
fn text_values_round_trip_and_validate() {
    assert_eq!(
        parse_text(integer(Some(1), Some(10)), " 7 "),
        Ok(Some(json!(7)))
    );
    assert_eq!(
        parse_text(integer(Some(1), None), "0"),
        Err("Не меньше 1".to_string())
    );
    assert_eq!(
        parse_text(integer(None, None), "x"),
        Err("Нужно целое число".to_string())
    );
    assert_eq!(parse_text(TextFormat::Line, "   "), Ok(None));
    assert_eq!(
        parse_text(TextFormat::Lines, "a\n\n b \n"),
        Ok(Some(json!(["a", "b"])))
    );
    assert_eq!(format_value(TextFormat::Lines, &json!(["a", "b"])), "a\nb");
    assert_eq!(parse_text(TextFormat::Json, "null"), Ok(None));
    assert!(parse_text(TextFormat::Json, "{").is_err());
}

#[test]
fn numeric_fields_preserve_json_integer_spellings_beyond_binary64_precision() {
    for text in [
        "9007199254740993",
        "-9007199254740993",
        "18446744073709551615",
    ] {
        let value = parse_text(TextFormat::Number, text).unwrap().unwrap();
        assert_eq!(value.to_string(), text);
        assert_eq!(format_value(TextFormat::Number, &value), text);
    }
    assert_eq!(parse_text(TextFormat::Number, "1.5"), Ok(Some(json!(1.5))));
    assert_eq!(
        parse_text(TextFormat::Number, "1e3"),
        Ok(Some(json!(1000.0)))
    );
    assert!(parse_text(TextFormat::Number, "NaN").is_err());
}

#[test]
fn changes_send_only_changed_sections() {
    let mut baseline = Draft::default();
    baseline.modules.insert("context".into(), "a".into());
    std::sync::Arc::make_mut(baseline.config.entry("context".into()).or_default())
        .insert("a".into(), json!({"limit": 1, "keep": true}));
    baseline.hooks = vec!["hook.one".into()];
    baseline.mode = "normal".into();

    let mut draft = baseline.clone();
    assert!(!draft.is_dirty(&baseline));

    let limit = FieldPath::new("context", "a", "limit");
    draft.set_value(&limit, Some(json!(5)));
    draft.set_value(&FieldPath::new("workflow", "b", "x"), None);
    draft.set_module("workflow", "b");
    draft.set_hook("hook.one", false);
    draft.mode = "auto".into();

    let request = draft.changes(&baseline);
    assert_eq!(
        request.modules.get("workflow").map(String::as_str),
        Some("b")
    );
    assert!(!request.modules.contains_key("context"));
    assert_eq!(
        request
            .module_config
            .get("context")
            .and_then(|slot| slot.get("a")),
        Some(&json!({"limit": 5, "keep": true}))
    );
    assert!(!request.module_config.contains_key("workflow"));
    assert_eq!(request.hooks, Some(Vec::new()));
    assert!(request.tools_enabled.is_none());
    assert!(request.permission_mode.is_some());
    assert_eq!(
        changed_pages(&draft, &baseline).collect::<Vec<_>>(),
        [
            PageId::Modes,
            PageId::Hooks,
            PageId::Slot("context".into()),
            PageId::Slot("workflow".into())
        ]
    );

    draft.set_value(&limit, Some(json!(1)));
    draft.set_module("workflow", "a");
    draft.set_module("workflow", "b");
    assert!(draft.changes(&baseline).module_config.is_empty());
}

#[test]
fn reset_leaves_an_empty_module_object_out_of_the_request() {
    let mut baseline = Draft::default();
    std::sync::Arc::make_mut(baseline.config.entry("tool".into()).or_default())
        .insert("persisted".into(), json!({}));
    let mut draft = baseline.clone();
    let path = FieldPath::new("tool", "memory", "path");
    draft.set_value(&path, Some(json!("x.jsonl")));
    assert!(draft.is_dirty(&baseline));
    assert_eq!(
        draft.changes(&baseline).module_config["tool"]["persisted"],
        json!({})
    );
    draft.set_value(&path, None);
    assert!(!draft.is_dirty(&baseline));
}

fn module(id: &str, slot: &str, fields: Vec<ConfigField>) -> ConfigBuilderModule {
    ConfigBuilderModule {
        id: id.into(),
        slot: slot.into(),
        active: true,
        source: String::new(),
        version: String::new(),
        api_version: String::new(),
        capabilities: Vec::new(),
        description: None,
        config_schema: Some(ModuleConfigSchema { fields }),
    }
}

fn slot(id: &str, order: u32, modules: Vec<ConfigBuilderModule>) -> ConfigBuilderSlot {
    ConfigBuilderSlot {
        id: id.into(),
        title: id.to_uppercase(),
        responsibility: String::new(),
        active_module: modules.first().map(|module| module.id.clone()),
        required: true,
        category: String::new(),
        order,
        modules,
    }
}

fn tool(name: &str, runtime_managed: bool) -> ConfigBuilderTool {
    ConfigBuilderTool {
        name: name.into(),
        source: "process".into(),
        owner: None,
        safety: "ReadOnly".into(),
        description: String::new(),
        enabled: true,
        runtime_managed,
        registered: true,
    }
}

#[test]
fn modules_link_only_to_existing_editors_and_respect_their_drafts() {
    use super::catalog::{export_page, export_selected};
    use proteus_contracts::app_protocol::config_builder::ConfigBuilderPluginExport;

    let export = ConfigBuilderPluginExport {
        slot: "extra".into(),
        id: "audit".into(),
        active: true,
        description: None,
        config_schema: None,
    };
    let mut snapshot = ConfigBuilderSnapshot::default();
    let mut draft = Draft::default();
    assert!(export_selected(&snapshot, &draft, &export));
    assert_eq!(export_page(&snapshot, "extra"), None);
    // Providers share a section on the fixed Context page, not its editor.
    assert_eq!(
        export_page(&snapshot, CONTEXT_PROVIDER_SLOT),
        Some(slot_page(CONTEXT_PROVIDER_SLOT))
    );
    snapshot.slots.push(slot("extra", 9, vec![]));
    assert_eq!(export_page(&snapshot, "extra"), Some(slot_page("extra")));
    assert!(!export_selected(&snapshot, &draft, &export));
    draft.set_module("extra", "audit");
    assert!(export_selected(&snapshot, &draft, &export));
    draft.set_module("extra", "other");
    assert!(!export_selected(&snapshot, &draft, &export));
}

#[test]
fn pages_cover_known_slots_and_append_unknown_ones() {
    let trigger = ConfigField::new("trigger", "Порог", "", ConfigValueSchema::integer(1));
    let mut later = slot("later", 9, Vec::new());
    later.responsibility = "Profile slot".into();
    let snapshot = ConfigBuilderSnapshot {
        slots: vec![
            slot(
                "workflow",
                2,
                vec![module("codex", "workflow", vec![trigger])],
            ),
            later,
            slot("earlier", 7, Vec::new()),
            slot(POLICY_SLOT, 8, Vec::new()),
            slot(MODEL_SLOT, 4, Vec::new()),
            slot(HOOK_SLOT, 6, Vec::new()),
            slot(TOOL_SLOT, 5, Vec::new()),
            slot(
                "session_storage",
                10,
                vec![module("jsonl", "session_storage", vec![])],
            ),
        ],
        ..ConfigBuilderSnapshot::default()
    };
    let pages: Vec<_> = ordered_page_slots(Some(&snapshot)).map(slot_page).collect();
    assert_eq!(
        pages,
        [
            PageId::Slot("workflow".into()),
            PageId::Slot("context".into()),
            PageId::Modes,
            PageId::Hooks,
            PageId::Slot("session_storage".into()),
            PageId::Slot("earlier".into()),
            PageId::Slot("later".into()),
        ]
    );
    let mut expected = builtin_page_groups(None);
    expected[3]
        .1
        .extend([slot_page("earlier"), slot_page("later")]);
    assert_eq!(builtin_page_groups(Some(&snapshot)), expected);
    assert_eq!(slot_page(POLICY_SLOT), PageId::Modes);
    assert!(!PageId::Configurations.is_agent());
    assert!(!pages.contains(&PageId::Configurations));
    assert_eq!(
        slot_page(CONTEXT_PROVIDER_SLOT),
        PageId::Slot("context".into())
    );
    let page = PageId::Slot("later".into());
    assert_eq!(super::catalog::page_text(None, &page), ("later", ""));
    assert_eq!(
        super::catalog::page_text(Some(&snapshot), &page),
        ("LATER", "Profile slot")
    );
    assert_eq!(
        page_title(Some(&snapshot), &slot_page("session_storage")),
        "Хранилище чатов"
    );
    assert_eq!(slot_title(&snapshot, "session_storage"), "Session Storage");
    let during_load: Vec<_> = ordered_page_slots(None).map(slot_page).collect();
    assert!(during_load.contains(&slot_page("session_storage")));
    assert!(pages.starts_with(&during_load));
    assert!(
        module_info(&snapshot, "workflow", "codex")
            .and_then(|info| info.schema)
            .is_some()
    );
}

#[test]
fn navigation_keeps_extensions_in_the_client_group() {
    let groups = builtin_page_groups(None);
    assert_eq!(
        groups.each_ref().map(|(title, _)| *title),
        ["Клиент", "Профиль", "Инструменты и навыки", "Работа агента"]
    );
    let pages: Vec<_> = groups.into_iter().flat_map(|(_, pages)| pages).collect();
    assert_eq!(
        pages,
        [
            PageId::Chat,
            PageId::Appearance,
            PageId::Shortcuts,
            PageId::Phone,
            PageId::Extensions,
            PageId::Providers,
            PageId::Models,
            PageId::Modes,
            PageId::Configurations,
            PageId::Tools,
            PageId::Mcp,
            PageId::Skills,
            PageId::Packages,
            PageId::Catalog,
            PageId::Modules,
            slot_page("workflow"),
            slot_page("context"),
            PageId::Hooks,
            slot_page("session_storage"),
        ]
    );
}

#[test]
fn unsaved_changes_use_the_visible_page_names_once_per_page() {
    let pages = [
        PageId::Modes,
        PageId::Modes,
        slot_page(POLICY_SLOT),
        slot_page(MODEL_SLOT),
        PageId::Models,
        PageId::Tools,
        slot_page(TOOL_SLOT),
        PageId::Hooks,
        slot_page(HOOK_SLOT),
        slot_page(CONTEXT_PROVIDER_SLOT),
    ];
    assert_eq!(
        page_labels(&ConfigBuilderSnapshot::default(), pages),
        [
            "Режимы и разрешения",
            "Провайдеры",
            "Модели",
            "Инструменты",
            "Хуки",
            "Контекст"
        ]
    );
}

#[test]
fn hook_enable_disable_preserves_order_and_areas_follow_edits() {
    let mut baseline = Draft::default();
    baseline.hooks = vec!["a".into(), "b".into(), "c".into()];
    let mut draft = baseline.clone();
    draft.set_hook("b", false);
    assert_eq!(draft.hooks, ["a", "c"]);
    draft.set_hook("b", true);
    draft.set_hook("b", true);
    assert_eq!(draft.hooks, ["a", "c", "b"]);
    draft.set_value(
        &FieldPath::new("model", "openai", "effort"),
        Some(json!("high")),
    );
    draft.set_tool("grep", true);
    assert_eq!(
        changed_pages(&draft, &baseline).collect::<Vec<_>>(),
        [PageId::Tools, PageId::Hooks, PageId::Providers]
    );
}

#[test]
fn pack_switch_leaves_runtime_tools_alone() {
    let snapshot = ConfigBuilderSnapshot {
        tools: vec![
            tool("grep", false),
            tool("spawn_agent", true),
            tool("shell", false),
        ],
        ..ConfigBuilderSnapshot::default()
    };
    let pack = |names: &[&str]| ConfigBuilderToolPack {
        id: "pack".into(),
        tools: names.iter().map(|name| (*name).into()).collect(),
    };
    let ordinary = pack(&["grep", "spawn_agent", "shell"]);
    let mut draft = Draft::from_snapshot(&snapshot);
    draft.set_tool("grep", true);
    let summary = pack_summary(&snapshot, &draft, &ordinary);
    assert_eq!(summary.state, PackState::Mixed);
    assert_eq!(summary.switchable, ["grep", "shell"]);
    let runtime_only = pack_summary(&snapshot, &draft, &pack(&["spawn_agent"]));
    assert_eq!(runtime_only.state, PackState::Off);
    assert!(runtime_only.switchable.is_empty());

    draft.set_tool("removed_tool", true);
    let repeated = pack(&["removed_tool", "grep", "removed_tool", "spawn_agent"]);
    let summary = pack_summary(&snapshot, &draft, &repeated);
    assert_eq!(summary.state, PackState::On);
    assert_eq!(summary.switchable, ["removed_tool", "grep", "removed_tool"]);
}

fn addons_snapshot() -> LiveAddons {
    let skill = |id: &str| {
        json!({
            "id": id, "name": id, "description": "", "path": format!("/skills/{id}"),
            "source": "project", "enabled": true,
        })
    };
    let server = |name: &str, tool: &str| json!({ "name": name, "enabled": true, "tools": [tool], "error": null });
    serde_json::from_value::<proteus_contracts::app_protocol::addons::AppAddonsSnapshot>(json!({
        "reload_error": null,
        "writable": true,
        "settings": {
            "addons": {
                "disabled_skills": [],
                "disabled_mcp_servers": [],
                "plugins": [{ "path": "pkg", "enabled": true }],
            },
            "mcp_servers": [{ "name": "db", "command": "db-mcp" }],
        },
        "catalogs": [{
            "provider": "skills",
            "catalog": { "skills": [skill("review"), skill("team:deploy")], "warnings": [] },
            "error": null,
        }],
        "mcp_servers": [server("db", "query"), server("team:x", "x_run")],
        "plugins": [{
            "path": "/work/pkg", "name": "team", "version": "1.0", "description": null,
            "enabled": true, "warnings": [], "error": null,
        }],
    }))
    .expect("addons snapshot")
    .into()
}

#[test]
fn addon_switches_stay_sets_and_mark_their_pages() {
    let baseline = Draft::from_snapshot(&ConfigBuilderSnapshot {
        addon_settings: serde_json::from_value(json!({
            "addons": {
                "disabled_skills": ["b", "a", "b"],
                "disabled_mcp_servers": ["z", "team:x", "a", "team:x"],
                "plugins": [{ "path": "pkg", "enabled": true }],
            },
            "mcp_servers": [{ "name": "db", "command": "db-mcp", "enabled": false }],
        }))
        .expect("addon settings"),
        ..Default::default()
    });
    assert_eq!(baseline.addons.addons.disabled_skills, ["a", "b"]);
    assert_eq!(
        baseline.addons.addons.disabled_mcp_servers,
        ["a", "team:x", "z"]
    );
    let mut draft = baseline.clone();
    draft.set_skill("a", true);
    draft.set_skill("a", false);
    assert!(!draft.is_dirty(&baseline));

    // The package server has no configured entry; only the disable list changes.
    assert!(draft.configured_mcp("team:x").is_none());
    draft.set_mcp("team:x", false);
    assert!(!draft.mcp_enabled("team:x"));
    draft.set_mcp("team:x", true);
    assert!(draft.mcp_enabled("team:x"));
    assert!(draft.changes(&baseline).addon_settings.is_some());
    draft.set_mcp("team:x", false);
    assert!(!draft.mcp_enabled("team:x"));
    assert_eq!(draft, baseline);
    assert!(!draft.is_dirty(&baseline));
    assert!(draft.changes(&baseline).addon_settings.is_none());

    assert!(!draft.mcp_enabled("db"));
    draft.set_mcp("db", true);
    assert!(draft.configured_mcp("db").unwrap().enabled);
    draft.set_skill("c", false);
    draft.set_package(Path::new("pkg"), false);
    assert!(draft.mcp_enabled("db") && !draft.mcp_enabled("team:x"));
    assert_eq!(
        changed_pages(&draft, &baseline).collect::<Vec<_>>(),
        [PageId::Mcp, PageId::Skills, PageId::Packages]
    );
}

#[test]
fn addons_snapshot_links_servers_tools_skills_and_packages() {
    let addons = addons_snapshot();
    let mut draft = Draft::default();
    draft.addons.mcp_servers = serde_json::from_value(json!([
        { "name": "db", "command": "db-mcp" },
        { "name": "fresh", "command": "fresh-mcp" },
    ]))
    .expect("servers");
    draft.addons.addons.disabled_skills = vec!["gone".into(), "review".into()];

    let origins: Vec<_> = mcp_servers(&draft, Some(&addons))
        .map(|server| {
            let (name, package) = server.label();
            (
                name,
                matches!(server, super::addons::McpServer::Profile(..)),
                server.state(Some(&addons)).is_some(),
                package,
            )
        })
        .collect();
    assert_eq!(
        origins,
        [
            ("db", true, true, None),
            ("fresh", true, false, None),
            ("team:x", false, true, Some("team")),
        ]
    );
    assert_eq!(tool_server(&addons, "x_run"), Some("team:x"));
    let listed: Vec<_> = skills(&addons)
        .map(|(_, skill)| (skill.id.as_str(), draft.skill_enabled(&skill.id)))
        .collect();
    assert_eq!(listed, [("review", false), ("team:deploy", true)]);
    assert_eq!(package_contents(&addons, "team"), (1, 1));
    let state = package_state(&addons, Path::new("pkg")).expect("package state");
    assert_eq!(state.name.as_deref(), Some("team"));
}

#[test]
fn nested_values_create_and_prune_their_objects() {
    let object = ConfigField::new(
        "compress",
        "Сжатие",
        "",
        ConfigValueSchema::Object {
            fields: vec![ConfigField::new(
                "mode",
                "Режим",
                "",
                ConfigValueSchema::text(),
            )],
        },
    );
    assert!(matches!(field_kind(&object), FieldKind::Group(fields) if fields.len() == 1));
    let empty = ConfigField::new(
        "meta",
        "Метаданные",
        "",
        ConfigValueSchema::Object { fields: Vec::new() },
    );
    assert!(matches!(
        field_kind(&empty),
        FieldKind::Text(TextFormat::Json)
    ));
    let limit =
        ConfigField::new("limit", "Предел", "", ConfigValueSchema::Json {}).with_default(100000);
    assert!(matches!(
        field_kind(&limit),
        FieldKind::Text(TextFormat::Value)
    ));
    assert_eq!(parse_text(TextFormat::Value, "80%"), Ok(Some(json!("80%"))));
    assert_eq!(
        parse_text(TextFormat::Value, "100000"),
        Ok(Some(json!(100000)))
    );
    assert_eq!(format_value(TextFormat::Value, &json!("80%")), "80%");
    assert_eq!(format_value(TextFormat::Value, &json!("5")), "\"5\"");

    let mut draft = Draft::default();
    let group = FieldPath::new("hook", "dcp", "compress");
    let mode = group.child("mode");
    let turns = FieldPath::new("hook", "dcp", "strategies")
        .child("purgeErrors")
        .child("turns");
    draft.set_value(&mode, Some(json!("message")));
    draft.set_value(&turns, Some(json!(3)));
    assert_eq!(
        draft.module_config("hook", "dcp"),
        Some(&json!({
            "compress": { "mode": "message" },
            "strategies": { "purgeErrors": { "turns": 3 } },
        }))
    );
    assert_eq!(draft.value(&mode), Some(&json!("message")));
    assert!(mode.starts_with(&group) && !group.starts_with(&mode));
    assert_eq!(turns.dotted(), "strategies.purgeErrors.turns");

    draft.set_value(&turns, None);
    assert_eq!(
        draft.module_config("hook", "dcp"),
        Some(&json!({ "compress": { "mode": "message" } }))
    );
    draft.set_value(&group, None);
    assert_eq!(draft.module_config("hook", "dcp"), Some(&json!({})));
}

#[test]
fn tool_edits_and_pack_parameters_share_the_tools_page() {
    let baseline = Draft::default();
    let mut draft = baseline.clone();
    draft.set_tool("sample", true);
    draft.set_value(
        &FieldPath::new("tool", "sample-pack", "limit"),
        Some(json!(2)),
    );
    let snapshot = ConfigBuilderSnapshot::default();
    assert_eq!(
        page_labels(&snapshot, changed_pages(&draft, &baseline)),
        ["Инструменты"]
    );
}

#[test]
fn canonical_pack_uses_the_owner_and_keeps_unplaced_and_missing_tools() {
    use proteus_contracts::contracts::ProcessToolOwner;

    let plugin = |id: &str, names: &[&str]| ConfigBuilderPlugin {
        id: id.into(),
        command: "module-host".into(),
        description: None,
        icon: None,
        exports: Vec::new(),
        tool_packs: vec![ConfigBuilderToolPack {
            id: "tools".into(),
            tools: names.iter().map(|name| (*name).into()).collect(),
        }],
    };
    let mut owned = tool("owned", false);
    owned.owner = Some(ProcessToolOwner {
        component_id: "second".into(),
        module_id: "tools".into(),
    });
    let mut stale = tool("stale_owner", false);
    stale.owner = Some(ProcessToolOwner {
        component_id: "gone".into(),
        module_id: "tools".into(),
    });
    let snapshot = ConfigBuilderSnapshot {
        plugins: vec![
            plugin("first", &["ordinary", "owned", "stale_owner", "missing"]),
            plugin("second", &["ordinary", "owned"]),
        ],
        tools: vec![tool("ordinary", false), owned, stale, tool("loose", false)],
        ..ConfigBuilderSnapshot::default()
    };
    let placements = ToolPlacement::new(&snapshot);
    assert_eq!(
        placements
            .pack("ordinary")
            .map(|(plugin, _)| plugin.id.as_str()),
        Some("first")
    );
    assert_eq!(
        placements
            .pack("owned")
            .map(|(plugin, _)| plugin.id.as_str()),
        Some("second")
    );
    assert!(placements.pack("stale_owner").is_none());
    assert!(placements.pack("loose").is_none());
    assert!(placements.pack("missing").is_none());
    let mut draft = Draft::default();
    draft.set_tool("missing", true);
    assert_eq!(
        missing_tools(&snapshot, &draft).collect::<Vec<_>>(),
        ["missing"]
    );
}

#[test]
fn unchanged_config_slots_share_storage_until_a_real_edit() {
    use std::sync::Arc;

    let mut baseline = Draft::default();
    baseline.set_module_config(
        "tool",
        "files",
        json!({"limit": 1}).as_object().unwrap().clone(),
    );
    baseline.set_module_config(
        "context",
        "provider",
        json!({"text": "saved"}).as_object().unwrap().clone(),
    );
    let mut draft = baseline.clone();
    assert!(Arc::ptr_eq(&draft.config["tool"], &baseline.config["tool"]));
    assert!(Arc::ptr_eq(
        &draft.config["context"],
        &baseline.config["context"]
    ));
    assert!(!draft.is_dirty(&baseline));

    let key = FieldPath::new("tool", "files", "limit");
    draft.set_value(&key, Some(json!(2)));
    assert!(!Arc::ptr_eq(
        &draft.config["tool"],
        &baseline.config["tool"]
    ));
    assert!(Arc::ptr_eq(
        &draft.config["context"],
        &baseline.config["context"]
    ));
    assert_eq!(baseline.value(&key), Some(&json!(1)));

    let submitted = draft.clone();
    draft.set_value(&key, Some(json!(3)));
    assert_eq!(submitted.value(&key), Some(&json!(2)));
    assert_eq!(draft.value(&key), Some(&json!(3)));
    let request = submitted.changes(&baseline);
    assert_eq!(request.module_config["tool"]["files"], json!({"limit": 2}));
    assert!(!request.module_config.contains_key("context"));

    draft.reset_value(&key, &baseline);
    assert!(!draft.is_dirty(&baseline));
}
