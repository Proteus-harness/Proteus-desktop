use super::*;

#[test]
fn saved_chat_areas_restore_together_only_in_their_namespace() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target = crate::launch::Target::Spawn {
        profile: Some("areas".into()),
    };
    let mut prefs = Preferences::default();
    prefs.tabs_workspace = TabWorkspace::new(workspace, &target);
    prefs.tabs.select("chat:/first");
    let mut first = prefs.tabs.active_layout().clone();
    first.open("files:first.rs", |_| true);
    prefs.tabs.save_active(first.clone());
    prefs.tabs.select("codex:second");
    let encoded = serde_json::to_string(&prefs).unwrap();
    let restored = parse(&encoded, Path::new("fixture.json")).unwrap();
    assert_eq!(
        serde_json::to_value(&restored.tabs).unwrap(),
        serde_json::to_value(&prefs.tabs).unwrap()
    );
    assert_eq!(
        restored
            .tabs_for(workspace, &target)
            .chats()
            .collect::<Vec<_>>(),
        ["codex:second"]
    );
    let mut areas = restored.spaces_for(workspace, &target);
    areas.select("chat:/first");
    assert_eq!(
        serde_json::to_value(areas.active_layout()).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    let other = crate::launch::Target::Spawn {
        profile: Some("other".into()),
    };
    assert!(restored.spaces_for(workspace, &other).is_empty());
    assert!(
        restored
            .spaces_for(workspace.parent().unwrap(), &target)
            .is_empty()
    );
    assert!(
        restored
            .spaces_for(
                workspace,
                &crate::launch::Target::Attach {
                    origin: "http://localhost:9".into(),
                    token: "unpersisted".into()
                }
            )
            .is_empty()
    );
}

#[test]
fn only_current_chat_spaces_are_accepted() {
    let legacy = serde_json::json!({ "tabs": TabLayout::default() }).to_string();
    assert!(parse(&legacy, Path::new("legacy.json")).is_err());
    let dangling = serde_json::json!({ "tabs": { "active": "chat:/missing" } }).to_string();
    assert!(parse(&dangling, Path::new("invalid.json")).is_err());
}
