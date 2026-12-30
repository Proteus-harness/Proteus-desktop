use super::*;
use crate::Edge;

const FIRST: &str = "chat:/first";
const SECOND: &str = "codex:second";
const CHILD: &str = "chat:/first/child";

fn populated() -> ChatSpaces {
    let mut spaces = ChatSpaces::default();
    assert!(spaces.select(FIRST));
    let mut layout = spaces.active_layout().clone();
    layout.open(CHILD, |_| false);
    layout.open("files:first.rs", |_| true);
    layout.keep("files:first.rs");
    layout.set_pinned("files:first.rs", true);
    spaces.save_active(layout);
    spaces
}

#[test]
fn active_snapshot_shares_both_areas_but_outlives_edits() {
    let mut spaces = populated();
    let saved = spaces.active_layout_snapshot();
    assert!(std::ptr::eq(saved.as_ref(), spaces.active_layout()));
    spaces.extract_chat(CHILD);
    spaces.select(SECOND);
    assert!(saved.contains(CHILD));
    assert!(!saved.contains(SECOND));
    assert!(spaces.active_layout().contains(SECOND));

    let mut loose = TabLayout::default();
    loose.open("files:loose.rs", |_| false);
    spaces.set_active(None, loose);
    let saved = spaces.active_layout_snapshot();
    assert!(std::ptr::eq(saved.as_ref(), spaces.active_layout()));
    assert!(Arc::ptr_eq(
        &saved,
        &spaces.clone().active_layout_snapshot()
    ));
    spaces.save_active(TabLayout::default());
    assert!(saved.contains("files:loose.rs"));
}

#[test]
fn unbound_snapshots_keep_open_and_closed_tabs_after_mutation() {
    let mut spaces = ChatSpaces::default();
    let mut loose = TabLayout::default();
    loose.open("files:loose.rs", |_| false);
    loose.open(CHILD, |_| false);
    loose.close(CHILD);
    loose.open(FIRST, |_| false);
    spaces.save_active(loose);
    let frozen = spaces.active_layout_snapshot();

    // Same persisted shape as TabLayout-by-value; the reopen stack stays transient.
    let written = serde_json::to_value(&spaces).unwrap();
    assert_eq!(
        written["loose"],
        serde_json::to_value(frozen.as_ref()).unwrap()
    );
    let restored: ChatSpaces = serde_json::from_value(written.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), written);

    spaces.remove_chats([FIRST, CHILD]);
    assert!(frozen.contains(FIRST));
    assert_eq!(frozen.closed_ids().collect::<Vec<_>>(), [CHILD]);
    assert!(!spaces.active_layout().contains(FIRST));
    assert_eq!(spaces.active_layout().closed_ids().count(), 0);
    assert!(spaces.active_layout().contains("files:loose.rs"));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn omitting_a_draft_root_preserves_other_chats_and_documents() {
    let mut live = populated();
    live.select(SECOND);
    live.select(FIRST);
    let mut saved = live.clone();
    saved.omit_drafts(&HashSet::from([FIRST.to_owned()]));

    assert_eq!(saved.roots().collect::<Vec<_>>(), [SECOND]);
    assert!(saved.active_root().is_none());
    assert!(!saved.contains(FIRST));
    assert!(saved.active_layout().contains(CHILD));
    assert!(saved.active_layout().is_pinned("files:first.rs"));
    assert_eq!(saved.validate(), Ok(()));
    assert_eq!(live.active_root(), Some(FIRST));
    assert!(live.contains(FIRST));
}

#[test]
fn roots_keep_independent_layouts_focus_and_child_command_context() {
    let mut spaces = populated();
    let first = spaces.active_layout().clone();
    assert_eq!(first.active_chat(None).as_deref(), Some(CHILD));
    assert_eq!(spaces.active_root(), Some(FIRST));
    assert!(spaces.select(SECOND));
    assert_eq!(spaces.active_layout().chats().collect::<Vec<_>>(), [SECOND]);
    let mut second = spaces.active_layout().clone();
    second.open("terminal:second", |_| true);
    second.split_active(Edge::Bottom);
    spaces.save_active(second.clone());
    spaces.select(FIRST);
    assert_eq!(spaces.active_layout(), &first);
    assert!(spaces.active_layout().is_pinned("files:first.rs"));
    spaces.select(SECOND);
    assert_eq!(spaces.active_layout(), &second);
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn documents_with_the_same_id_can_exist_in_distinct_chat_areas() {
    let mut spaces = populated();
    spaces.select(SECOND);
    assert!(spaces.contains_in_root(FIRST, "files:first.rs"));
    assert!(!spaces.contains_in_root(SECOND, "files:first.rs"));
    let mut layout = spaces.active_layout().clone();
    layout.open("files:first.rs", |_| false);
    spaces.save_active(layout);
    assert!(spaces.contains_in_root(SECOND, "files:first.rs"));
    assert_eq!(
        spaces
            .all_tabs()
            .filter(|tab| *tab == "files:first.rs")
            .count(),
        2
    );
    assert_eq!(spaces.owner_of_chat(CHILD), Some(FIRST));
    assert_eq!(spaces.owner_of_chat("files:first.rs"), None);
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn detached_fragment_retains_ownership_without_reopening_root() {
    let mut spaces = ChatSpaces::default();
    let mut fragment = TabLayout::default();
    fragment.open("terminal:detached", |_| false);
    assert!(spaces.set_active(Some(FIRST), fragment.clone()));
    assert!(!spaces.contains(FIRST));
    assert!(spaces.needs_chat(FIRST));
    assert_eq!(spaces.owner_of_chat(FIRST), Some(FIRST));
    assert!(!spaces.active_layout().contains(FIRST));
    spaces.select(FIRST);
    assert_eq!(spaces.active_layout(), &fragment);
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn closing_the_last_tab_releases_root_context_but_preserves_reopen_history() {
    let mut spaces = ChatSpaces::default();
    spaces.select(FIRST);
    let mut layout = spaces.active_layout().clone();
    layout.close(FIRST);
    spaces.save_active(layout);
    spaces.select(SECOND);
    assert!(!spaces.needs_chat(FIRST));
    assert!(spaces.needs_chat(SECOND));
    spaces.select(FIRST);
    assert_eq!(
        spaces.active_layout().closed_ids().collect::<Vec<_>>(),
        [FIRST]
    );
    assert!(!spaces.needs_chat(FIRST));
}

#[test]
fn an_empty_root_can_still_have_a_live_tab_in_another_area() {
    let mut spaces = ChatSpaces::default();
    spaces.set_active(Some(FIRST), TabLayout::default());
    assert!(!spaces.needs_chat(FIRST));

    spaces.select(SECOND);
    let mut other = spaces.active_layout().clone();
    other.open(FIRST, |_| false);
    spaces.save_active(other);
    assert!(spaces.needs_chat(FIRST));
}

#[test]
fn deletion_extracts_children_and_closed_history_from_every_area() {
    let mut spaces = populated();
    let mut first = spaces.active_layout().clone();
    first.close(CHILD);
    assert_eq!(first.closed_ids().collect::<Vec<_>>(), [CHILD]);
    spaces.save_active(first);
    spaces.select(SECOND);
    let mut second = spaces.active_layout().clone();
    second.open(CHILD, |_| false);
    spaces.save_active(second);
    spaces.remove_chats([CHILD]);
    assert!(!spaces.contains(CHILD));
    assert!(
        spaces
            .all_layouts()
            .all(|layout| !layout.closed_ids().any(|id| id == CHILD))
    );
    assert!(spaces.contains(FIRST));
    assert_eq!(spaces.active_root(), Some(SECOND));
    spaces.remove_chats([SECOND]);
    assert_eq!(spaces.active_root(), None);
    assert_eq!(spaces.active_layout(), &TabLayout::default());
    assert!(spaces.contains(FIRST));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn bulk_deletion_detaches_only_layouts_that_contain_deleted_chats() {
    let mut spaces = populated();
    spaces.select(SECOND);
    let mut closed_only = spaces.active_layout().clone();
    closed_only.open(CHILD, |_| false);
    closed_only.close(CHILD);
    spaces.save_active(closed_only);
    let mut unaffected = Vec::new();
    for n in 0..64 {
        let id = format!("chat:/unrelated-{n}");
        spaces.select(&id);
        let mut layout = spaces.active_layout().clone();
        for document in ["files:first.txt", "files:second.txt", "files:closed.txt"] {
            layout.open(document, |_| false);
        }
        layout.close("files:closed.txt");
        spaces.save_active(layout);
        unaffected.push(id);
    }
    let snapshot = spaces.clone();
    spaces.remove_chats([CHILD, "chat:/already-removed"]);

    assert_eq!(spaces.active_root(), snapshot.active_root());
    let shared = unaffected
        .iter()
        .filter(|&root| Arc::ptr_eq(&spaces.roots[root], &snapshot.roots[root]))
        .count()
        + usize::from(Arc::ptr_eq(&spaces.loose, &snapshot.loose));
    assert_eq!(shared, 65, "unrelated layout snapshots stay shared");
    assert!(!spaces.roots[FIRST].contains(CHILD));
    assert!(snapshot.roots[FIRST].contains(CHILD));
    assert_eq!(spaces.roots[SECOND].closed_ids().count(), 0);
    assert_eq!(
        snapshot.roots[SECOND].closed_ids().collect::<Vec<_>>(),
        [CHILD]
    );
    assert!(Arc::ptr_eq(
        &spaces.roots[SECOND].root,
        &snapshot.roots[SECOND].root
    ));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn deleting_root_drops_its_area_without_touching_other_layouts() {
    let mut spaces = populated();
    spaces.select(SECOND);
    let second = spaces.active_layout().clone();
    spaces.remove_chats([FIRST, "files:first.rs"]);
    assert!(!spaces.contains(FIRST));
    assert!(!spaces.contains("files:first.rs"));
    assert!(!spaces.contains(CHILD));
    assert_eq!(spaces.active_layout(), &second);
    assert_eq!(spaces.active_root(), Some(SECOND));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn merge_windows_combines_matching_roots_and_keeps_other_trees_separate() {
    let mut spaces = populated();
    let before = spaces.active_layout().clone();
    let mut other = ChatSpaces::default();
    let mut fragment = TabLayout::default();
    fragment.open("terminal:detached", |_| false);
    fragment.set_pinned("terminal:detached", true);
    other.set_active(Some(FIRST), fragment);
    other.select(SECOND);
    let other_second = other.active_layout().clone();
    spaces.include_window(&other);
    spaces.include_window(&other);
    assert_eq!(spaces.active_root(), Some(FIRST));
    assert_eq!(spaces.active_layout().focused, before.focused);
    assert_eq!(
        spaces.active_layout().active(before.focused),
        before.active(before.focused)
    );
    assert!(spaces.active_layout().is_pinned("terminal:detached"));
    assert_eq!(
        spaces
            .all_tabs()
            .filter(|tab| *tab == "terminal:detached")
            .count(),
        1
    );
    assert!(!spaces.active_layout().contains(SECOND));
    spaces.select(SECOND);
    assert_eq!(spaces.active_layout(), &other_second);
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn loose_documents_stay_separate_and_roundtrip_preserves_all_roots() {
    let mut spaces = ChatSpaces::default();
    let mut loose = TabLayout::default();
    loose.open("files:unowned", |_| false);
    spaces.save_active(loose.clone());
    spaces.select(FIRST);
    spaces.select(SECOND);
    assert!(!spaces.active_layout().contains("files:unowned"));
    let restored: ChatSpaces =
        serde_json::from_str(&serde_json::to_string(&spaces).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(&restored).unwrap(),
        serde_json::to_value(&spaces).unwrap()
    );
    assert_eq!(restored.all_layouts().count(), 3);
    assert_eq!(restored.all_tabs().count(), 3);
    assert_eq!(restored.validate(), Ok(()));
    spaces.set_active(None, loose.clone());
    assert_eq!(spaces.active_root(), None);
    assert_eq!(spaces.active_layout(), &loose);
}

#[test]
fn malformed_identity_and_dangling_active_are_rejected() {
    let mut spaces = populated();
    let before = spaces.clone();
    for bad in ["files:main.rs", "chat:", "codex:", ""] {
        assert!(!spaces.select(bad));
        assert!(!spaces.set_active(Some(bad), TabLayout::default()));
        assert_eq!(spaces, before);
    }
    let mut encoded = serde_json::to_value(&spaces).unwrap();
    encoded["active"] = "chat:/absent".into();
    let invalid: ChatSpaces = serde_json::from_value(encoded).unwrap();
    assert!(invalid.validate().unwrap_err().contains("has no chat area"));
    let invalid: ChatSpaces = serde_json::from_value(serde_json::json!({
        "roots": { "files:invalid": TabLayout::default() }
    }))
    .unwrap();
    assert!(
        invalid
            .validate()
            .unwrap_err()
            .contains("invalid chat area root")
    );
}

#[test]
fn legacy_layout_migration_preserves_tree_and_last_command_chat() {
    let legacy = populated().active_layout().clone();
    let spaces = ChatSpaces::from_layout(legacy.clone());
    assert_eq!(spaces.active_root(), Some(CHILD));
    assert_eq!(spaces.active_layout(), &legacy);
    assert!(spaces.contains(FIRST));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn failed_resume_in_hidden_area_extracts_chat_but_keeps_area_documents() {
    let mut spaces = populated();
    let mut first = spaces.active_layout().clone();
    first.close(FIRST);
    first.open(FIRST, |_| false);
    spaces.save_active(first);
    spaces.select(SECOND);
    let active_before = spaces.active_layout().clone();
    spaces.extract_chat(FIRST);
    assert!(!spaces.contains(FIRST));
    assert_eq!(spaces.owner_of_chat(FIRST), Some(FIRST));
    assert_eq!(spaces.active_root(), Some(SECOND));
    assert_eq!(spaces.active_layout(), &active_before);
    spaces.select(FIRST);
    assert!(!spaces.active_layout().contains(FIRST));
    assert!(spaces.active_layout().contains(CHILD));
    assert!(spaces.active_layout().is_pinned("files:first.rs"));
    assert!(!spaces.active_layout().closed_ids().any(|id| id == FIRST));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn selecting_legacy_chat_can_move_its_tab_to_own_area_without_duplicates() {
    let mut legacy = TabLayout::default();
    legacy.open(FIRST, |_| false);
    legacy.open(SECOND, |_| false);
    legacy.open("files:legacy", |_| true);
    let mut spaces = ChatSpaces::default();
    spaces.set_active(Some(FIRST), legacy);
    spaces.select(SECOND);
    let destination = spaces.active_layout().clone();
    spaces.extract_chat_except(SECOND, SECOND);
    assert_eq!(spaces.active_layout(), &destination);
    assert_eq!(spaces.owner_of_chat(SECOND), Some(SECOND));
    assert_eq!(spaces.all_tabs().filter(|id| *id == SECOND).count(), 1);
    spaces.select(FIRST);
    assert!(!spaces.active_layout().contains(SECOND));
    assert!(spaces.active_layout().contains(FIRST));
    assert!(spaces.active_layout().contains("files:legacy"));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn deleting_a_saved_document_cleans_open_and_closed_tabs_in_hidden_areas() {
    let mut spaces = populated();
    let mut first = spaces.active_layout().clone();
    first.open("subagent:saved", |_| true);
    first.close("subagent:saved");
    spaces.save_active(first);
    spaces.select(SECOND);
    let mut second = spaces.active_layout().clone();
    second.open("subagent:saved", |_| true);
    spaces.save_active(second);
    spaces.retain_documents(|id| id != "subagent:saved");
    assert!(!spaces.all_tabs().any(|id| id == "subagent:saved"));
    assert!(
        !spaces
            .all_layouts()
            .any(|layout| layout.closed_ids().any(|id| id == "subagent:saved"))
    );
    assert_eq!(spaces.active_root(), Some(SECOND));
    assert!(spaces.owner_of_chat(FIRST).is_some());
}

#[test]
fn cloned_workspace_remains_a_frozen_value_across_shared_window_edits() {
    let mut spaces = populated();
    let mut first = spaces.active_layout().clone();
    first.open("files:closed.rs", |_| false);
    first.close("files:closed.rs");
    spaces.save_active(first);
    spaces.select(SECOND);
    let mut second = spaces.active_layout().clone();
    second.open("files:second.rs", |_| false);
    spaces.save_active(second);

    let original = spaces.clone();
    let preferences = serde_json::to_vec(&original).unwrap();
    let mut moved = ChatSpaces::default();
    let mut fragment = TabLayout::default();
    fragment.open("terminal:from-other-window", |_| false);
    moved.set_active(Some(FIRST), fragment);
    spaces.include_window(&moved);
    spaces.select(FIRST);
    assert!(
        spaces
            .active_layout()
            .contains("terminal:from-other-window")
    );
    spaces.remove_chats([CHILD]);
    assert!(spaces.retarget_document(FIRST, "files:first.rs", "files:renamed.rs"));
    spaces.retain_documents(|id| id != "files:second.rs");
    assert!(!spaces.contains(CHILD));
    assert!(!spaces.contains("files:second.rs"));

    assert_eq!(original.active_root(), Some(SECOND));
    assert!(original.contains(CHILD));
    assert!(original.contains("files:second.rs"));
    assert!(!original.contains("terminal:from-other-window"));
    assert_eq!(serde_json::to_vec(&original).unwrap(), preferences);
    let first = original
        .root_layouts()
        .find(|(key, _)| *key == FIRST)
        .unwrap()
        .1;
    assert!(first.is_pinned("files:first.rs"));
    assert_eq!(first.closed_ids().collect::<Vec<_>>(), ["files:closed.rs"]);
    assert_eq!(original.validate(), Ok(()));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn extracting_a_chat_detaches_only_areas_with_an_open_or_closed_occurrence() {
    for except in [None, Some(FIRST)] {
        let mut spaces = populated();
        spaces.select(SECOND);
        let mut layout = spaces.active_layout().clone();
        layout.open(CHILD, |_| false);
        layout.close(CHILD);
        spaces.save_active(layout);
        let unrelated = "chat:/third";
        spaces.select(unrelated);
        let frozen = spaces.clone();
        match except {
            Some(root) => spaces.extract_chat_except(CHILD, root),
            None => spaces.extract_chat(CHILD),
        }
        assert!(Arc::ptr_eq(
            &spaces.roots[unrelated],
            &frozen.roots[unrelated]
        ));
        assert_eq!(spaces.roots[FIRST].contains(CHILD), except.is_some());
        assert_eq!(
            Arc::ptr_eq(&spaces.roots[FIRST], &frozen.roots[FIRST]),
            except.is_some()
        );
        assert!(!spaces.roots[SECOND].closed_ids().any(|tab| tab == CHILD));
        assert!(frozen.roots[SECOND].closed_ids().any(|tab| tab == CHILD));
        assert_eq!(spaces.validate(), Ok(()));
    }
}

#[test]
fn checkpoint_omitting_drafts_only_detaches_affected_state() {
    const DRAFT: &str = "chat:/unsent";
    let mut live = populated();
    let mut bound = live.active_layout().clone();
    bound.open(DRAFT, |_| false);
    bound.close(DRAFT);
    live.save_active(bound);
    assert!(live.active_layout().pane_count() > 1);
    let bound = live.active_layout_snapshot();

    let mut loose = TabLayout::default();
    loose.open("files:one.rs", |_| false);
    loose.open("files:two.rs", |_| false);
    loose.split("files:two.rs", crate::PaneId(0), Edge::Right);
    live.set_active(None, loose);
    let unrelated = live.active_layout_snapshot();

    let mut saved = live.clone();
    saved.omit_drafts(&HashSet::from([DRAFT.to_owned()]));
    assert!(Arc::ptr_eq(&saved.active_layout_snapshot(), &unrelated));
    assert!(saved.select(FIRST));
    assert!(Arc::ptr_eq(&saved.active_layout().root, &bound.root));
    assert!(saved.active_layout().closed_ids().next().is_none());
    assert_eq!(bound.closed_ids().collect::<Vec<_>>(), [DRAFT]);
    assert_eq!(saved.validate(), Ok(()));
}

#[test]
fn document_cleanup_preserves_unrelated_areas_and_closed_only_split_trees() {
    let mut spaces = ChatSpaces::default();
    for i in 0..64 {
        let root = format!("chat:/fixture-{i}");
        spaces.select(&root);
        let mut layout = spaces.active_layout().clone();
        layout.open("files:first.rs", |_| false);
        layout.split_active(Edge::Right);
        layout.open("files:second.rs", |_| false);
        if i == 62 {
            layout.open("subagent:obsolete", |_| false);
            layout.close("subagent:obsolete");
        } else if i == 63 {
            layout.open("subagent:obsolete", |_| false);
        }
        spaces.save_active(layout);
    }
    let frozen = spaces.clone();
    let calls = std::cell::Cell::new(0);
    spaces.retain_documents(|id| {
        calls.set(calls.get() + 1);
        id != "subagent:obsolete"
    });
    // Two local documents per area, plus one obsolete record in each
    // affected area. The predicate must not be repeated during the apply.
    assert_eq!(calls.get(), 64 * 2 + 2);
    assert!(Arc::ptr_eq(&spaces.loose, &frozen.loose));
    for i in 0..62 {
        let root = format!("chat:/fixture-{i}");
        assert!(Arc::ptr_eq(&spaces.roots[&root], &frozen.roots[&root]));
    }

    let closed = "chat:/fixture-62";
    let live = "chat:/fixture-63";
    assert!(!Arc::ptr_eq(&spaces.roots[closed], &frozen.roots[closed]));
    assert!(Arc::ptr_eq(&spaces.roots[closed].root, &frozen.roots[closed].root));
    assert_eq!(spaces.roots[closed].closed_ids().count(), 0);
    assert_eq!(frozen.roots[closed].closed_ids().count(), 1);
    assert!(!spaces.contains_in_root(live, "subagent:obsolete"));
    assert!(frozen.contains_in_root(live, "subagent:obsolete"));
    assert_eq!(spaces.active_root(), frozen.active_root());
    assert!(spaces.validate().is_ok());
}

#[test]
fn saving_two_windows_keeps_unchanged_areas_shared_and_imports_only_new_tabs() {
    let mut spaces = ChatSpaces::default();
    for index in 0..24 {
        let root = format!("chat:/checkpoint/{index}");
        assert!(spaces.select(&root));
        let mut layout = spaces.active_layout().clone();
        layout.open("fixture:present", |_| false);
        for closed in 0..16 {
            let id = format!("fixture:closed/{index}/{closed}");
            layout.open(&id, |_| false);
            layout.close(&id);
        }
        spaces.save_active(layout);
    }
    let frozen = spaces.clone();
    let mut second = spaces.clone();
    let changed = "chat:/checkpoint/0";
    let duplicate = "chat:/checkpoint/1";
    let incoming = "fixture:incoming";
    let changed_layout = Arc::make_mut(Arc::make_mut(&mut second.roots).get_mut(changed).unwrap());
    changed_layout.open(incoming, |_| false);
    changed_layout.set_pinned(incoming, true);
    // Different layout and pane Arcs can still contain only duplicate tabs.
    let duplicate_layout = Arc::make_mut(Arc::make_mut(&mut second.roots).get_mut(duplicate).unwrap());
    duplicate_layout.open("fixture:other-close-history", |_| false);
    duplicate_layout.close("fixture:other-close-history");
    assert!(!Arc::ptr_eq(&second.roots[duplicate], &frozen.roots[duplicate]));

    spaces.include_window(&second);
    assert_eq!(spaces.active_root(), frozen.active_root());
    assert!(spaces.roots[changed].contains(incoming));
    assert!(spaces.roots[changed].is_pinned(incoming));
    assert_eq!(spaces.roots[changed].closed, frozen.roots[changed].closed);
    assert!(!frozen.roots[changed].contains(incoming));

    let retained = spaces
        .roots
        .iter()
        .filter(|(root, layout)| root.as_str() != changed && Arc::ptr_eq(layout, &frozen.roots[*root]))
        .count();
    assert_eq!((retained, Arc::ptr_eq(&spaces.loose, &frozen.loose)), (23, true));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn view_membership_distinguishes_open_tabs_from_context_roots() {
    let mut spaces = populated();
    spaces.extract_chat(FIRST);
    spaces.select(SECOND);
    spaces.extract_chat(SECOND);
    let mut loose = TabLayout::default();
    loose.open("codex:unbound", |_| false);
    loose.open(CHILD, |_| false);
    spaces.set_active(None, loose);

    let only_roots = spaces.membership(100);
    for _ in 0..100 {
        assert!(only_roots.needs_chat(FIRST));
        assert!(only_roots.owns_root(SECOND));
    }
    assert!(only_roots.tabs.as_ref().unwrap().get().is_none());

    for query_count in [3, 100] {
        let views = spaces.membership(query_count);
        assert_eq!(views.tabs.is_some(), query_count == 100);
        for (id, open, needed, root) in [
            (FIRST, false, true, true),
            (SECOND, false, false, true),
            (CHILD, true, true, false),
            ("files:first.rs", true, true, false),
            ("codex:unbound", true, true, false),
            ("chat:/missing", false, false, false),
        ] {
            assert_eq!(views.contains(id), open, "{id}");
            assert_eq!(views.needs_chat(id), needed, "{id}");
            assert_eq!(views.owns_root(id), root, "{id}");
            assert_eq!(views.contains(id), spaces.contains(id));
            assert_eq!(views.needs_chat(id), spaces.needs_chat(id));
            assert_eq!(views.owns_root(id), spaces.owner_of_chat(id) == Some(id));
        }
        assert_eq!(
            views.tabs.as_ref().and_then(OnceCell::get).is_some(),
            query_count == 100
        );
    }
}

#[test]
fn sparse_bulk_chat_deletion_preserves_workspace_and_document_state() {
    let mut spaces = ChatSpaces::default();
    let mut removed = Vec::new();
    for n in 0..12 {
        let root = format!("chat:/root-{n}");
        spaces.select(&root);
        let mut layout = spaces.active_layout().clone();
        for tab in 0..180 {
            layout.open(&format!("files:{n}-{tab}"), |_| false);
        }
        layout.set_pinned(&format!("files:{n}-11"), true);
        let child = format!("chat:/root-{n}/child");
        layout.open(&child, |_| false);
        removed.push(child);
        spaces.save_active(layout);
    }
    let snapshot = spaces.clone();
    let absent: Vec<_> = (0..512).map(|n| format!("chat:/absent-{n}")).collect();
    let ids = absent.iter().chain(&removed).map(String::as_str);

    spaces.remove_chats(ids);

    let mut expected = snapshot.clone();
    for id in &removed {
        // A single deletion follows the regular exact-lookup path.
        expected.remove_chats([id.as_str()]);
    }
    assert_eq!(spaces, expected);
    assert!(removed.iter().all(|id| snapshot.contains(id)));
    assert_eq!(spaces.validate(), Ok(()));
}

#[test]
fn root_catalogue_shares_read_only_navigation_and_detaches_only_for_changes() {
    let mut spaces = populated();
    assert!(spaces.select(SECOND));
    let frozen = spaces.clone();
    assert!(Arc::ptr_eq(&spaces.roots, &frozen.roots));
    assert!(spaces.select(FIRST));
    assert!(spaces.select(SECOND));
    spaces.extract_chat_except("chat:/missing", SECOND);
    spaces.omit_drafts(&HashSet::from(["chat:/missing".to_string()]));
    spaces.remove_chats(["chat:/missing"]);
    spaces.retain_documents(|_| true);
    spaces.retarget_document(SECOND, "file:absent", "file:new");
    assert!(Arc::ptr_eq(&spaces.roots, &frozen.roots));

    let prior = spaces.clone();
    spaces.select("chat:/new-root");
    assert!(!Arc::ptr_eq(&spaces.roots, &prior.roots));
    assert!(!prior.roots.contains_key("chat:/new-root"));
    assert!(Arc::ptr_eq(&spaces.roots[FIRST], &frozen.roots[FIRST]));
    let wire = serde_json::to_string(&spaces).unwrap();
    let reopened = serde_json::from_str::<ChatSpaces>(&wire).unwrap();
    // The existing wire format intentionally omits transient pane visit history.
    assert_eq!(serde_json::to_string(&reopened).unwrap(), wire);
    assert!(reopened.validate().is_ok());
}
