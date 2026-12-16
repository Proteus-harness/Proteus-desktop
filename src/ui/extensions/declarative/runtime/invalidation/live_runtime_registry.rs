//! Registry regressions through the runtime factory, without attaching views
//! or starting a package process.

use super::super::super::{
    Host, Installed, Runtime, Runtimes, live_runtimes, rehost_runtime, runtime_for, runtime_of,
};
use super::runtimes;
use crate::ui::extensions::host::Lifetime;
use crate::ui::workspace::Workspace;
use gpui_kit::*;
use std::collections::HashSet;

fn with_context(run: impl FnOnce(&mut Window, &mut App)) {
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    cx.add_empty_window().update(|window, cx| run(window, cx));
}

fn fixture(
    extension: &'static str,
    lifetime: Lifetime,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<Workspace>, Host, Entity<Runtime>) {
    let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
    let host = Host::new(workspace.downgrade(), extension);
    let host = if lifetime == Lifetime::Workspace {
        host
    } else {
        host.isolated(lifetime)
    };
    let runtime = runtime_for(&host, installation(extension), window, cx);
    (workspace, host, runtime)
}

fn installation(extension: &str) -> &'static Installed {
    Box::leak(Box::new(Installed {
        dir: "/synthetic-registry-fixture".into(),
        revision: 0,
        manifest: serde_json::from_value(serde_json::json!({
            "protocol": 1, "id": extension, "title": "Registry fixture",
            "command": ["never-start"], "surfaces": {"document": {}}
        }))
        .unwrap(),
    }))
}

fn ids(runtimes: Vec<Entity<Runtime>>) -> HashSet<EntityId> {
    let count = runtimes.len();
    let ids: HashSet<_> = runtimes
        .into_iter()
        .map(|runtime| runtime.entity_id())
        .collect();
    assert_eq!(ids.len(), count, "each live recipient is returned once");
    ids
}

#[::core::prelude::v1::test]
fn rehost_keeps_displaced_recipient_and_changes_only_default_selection() {
    with_context(|window, cx| {
        let (_a, host_a, moved) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let (_b, host_b, retained) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        assert_eq!(
            runtime_of(&host_b, cx).unwrap().entity_id(),
            retained.entity_id()
        );
        rehost_runtime(&moved, &host_b, Some(moved.read(cx).extension()), cx);
        assert_eq!(
            runtime_of(&host_a, cx).unwrap().entity_id(),
            moved.entity_id()
        );
        assert_eq!(
            runtime_of(&host_b, cx).unwrap().entity_id(),
            moved.entity_id()
        );
        let expected = HashSet::from([moved.entity_id(), retained.entity_id()]);
        assert_eq!(ids(runtimes("registry-fixture", cx)), expected);
        assert_eq!(ids(live_runtimes(None, cx)), expected);
        // Repeated moves/aliases do not duplicate fanout or reload recipients.
        rehost_runtime(&moved, &host_b, Some(moved.read(cx).extension()), cx);
        assert_eq!(ids(runtimes("registry-fixture", cx)), expected);
    });
}

#[::core::prelude::v1::test]
fn owned_views_and_other_packages_preserve_lookup_and_fanout_boundaries() {
    with_context(|window, cx| {
        let (_a, production_host, production) =
            fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let settings_host = production_host.clone().isolated(Lifetime::Settings);
        let preview_host = production_host.clone().isolated(Lifetime::Preview);
        let installed = installation("registry-fixture");
        let settings = runtime_for(&settings_host, installed, window, cx);
        let preview = runtime_for(&preview_host, installed, window, cx);
        let (_d, foreign_host, foreign) = fixture("other-fixture", Lifetime::Workspace, window, cx);
        for (host, runtime) in [
            (&production_host, &production),
            (&settings_host, &settings),
            (&preview_host, &preview),
            (&foreign_host, &foreign),
        ] {
            assert_eq!(
                runtime_of(host, cx).unwrap().entity_id(),
                runtime.entity_id()
            );
        }
        assert_eq!(
            ids(runtimes("registry-fixture", cx)),
            HashSet::from([
                production.entity_id(),
                settings.entity_id(),
                preview.entity_id()
            ])
        );
        assert_eq!(
            ids(runtimes("other-fixture", cx)),
            HashSet::from([foreign.entity_id()])
        );
        assert!(runtimes("absent-fixture", cx).is_empty());
        assert_eq!(live_runtimes(None, cx).len(), 4);
    });
}

#[::core::prelude::v1::test]
fn selecting_again_does_not_duplicate_or_change_defaults() {
    with_context(|window, cx| {
        let (_a, host_a, first) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let (_b, host_b, second) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let installed = installation("registry-fixture");
        for _ in 0..2 {
            assert_eq!(
                runtime_for(&host_a, installed, window, cx).entity_id(),
                first.entity_id(),
            );
        }
        assert_eq!(
            runtime_of(&host_a, cx).unwrap().entity_id(),
            first.entity_id()
        );
        assert_eq!(
            runtime_of(&host_b, cx).unwrap().entity_id(),
            second.entity_id()
        );
        assert_eq!(
            ids(runtimes("registry-fixture", cx)),
            HashSet::from([first.entity_id(), second.entity_id()])
        );
    });
}

#[::core::prelude::v1::test]
fn expired_weak_entries_are_skipped_and_pruned_without_removing_live_entries() {
    with_context(|window, cx| {
        let (_a, host_a, old) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let (_b, _host_b, live) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        // Deterministic expired-reference fixture, not a native GC timing test.
        cx.global_mut::<Runtimes>()
            .live
            .get_mut(&old.entity_id())
            .unwrap()
            .entity = WeakEntity::new_invalid();
        assert!(runtime_of(&host_a, cx).is_none());
        assert_eq!(
            ids(runtimes("registry-fixture", cx)),
            HashSet::from([live.entity_id()])
        );
        assert_eq!(cx.global::<Runtimes>().live.len(), 2);
        let (_c, _host_c, new) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let registry = cx.global::<Runtimes>();
        assert!(!registry.live.contains_key(&old.entity_id()));
        assert!(!registry.defaults.values().any(|id| *id == old.entity_id()));
        assert_eq!(
            ids(runtimes("registry-fixture", cx)),
            HashSet::from([live.entity_id(), new.entity_id()])
        );
        assert_eq!(cx.global::<Runtimes>().live.len(), 2);
    });
}

#[::core::prelude::v1::test]
fn snapshots_release_the_global_borrow_before_subsequent_registration() {
    with_context(|window, cx| {
        let (_a, _host_a, first) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let snapshot = live_runtimes(None, cx);
        let (_b, _host_b, second) = fixture("registry-fixture", Lifetime::Workspace, window, cx);
        assert_eq!(ids(snapshot), HashSet::from([first.entity_id()]));
        assert_eq!(
            ids(live_runtimes(None, cx)),
            HashSet::from([first.entity_id(), second.entity_id()])
        );
    });
}

#[::core::prelude::v1::test]
fn empty_registry_needs_no_default_global() {
    with_context(|_window, cx| {
        assert!(cx.try_global::<Runtimes>().is_none());
        assert!(runtimes("absent-fixture", cx).is_empty());
        assert!(live_runtimes(None, cx).is_empty());
        assert!(cx.try_global::<Runtimes>().is_none());
    });
}

#[::core::prelude::v1::test]
fn a_new_selection_does_not_use_or_rehost_the_previous_default() {
    with_context(|window, cx| {
        let (_workspace, host, old) =
            fixture("registry-fixture", Lifetime::Workspace, window, cx);
        let mut successor = old.read(cx).extension().clone();
        successor.revision += 1;
        successor.manifest.title = "Successor".into();
        let successor: &'static Installed = Box::leak(Box::new(successor));

        // A worker may publish the new catalogue before UI reload runs.
        // Lookup must not borrow old (it may already be updating a view).
        let new = old.update(cx, |_, cx| runtime_for(&host, successor, window, cx));
        assert_ne!(new.entity_id(), old.entity_id());
        assert_eq!(new.read(cx).title(), "Successor");
        assert_ne!(old.read(cx).title(), "Successor");
        rehost_runtime(&old, &host, Some(successor), cx);
        assert_eq!(runtime_of(&host, cx).unwrap().entity_id(), new.entity_id());
        let sibling = new.update(cx, |_, cx| runtime_for(&host, successor, window, cx));
        assert_eq!(sibling.entity_id(), new.entity_id());

        // Tests keep both entities alive. The displaced old one remains a
        // fanout recipient, not a candidate for new surfaces.
        assert_eq!(
            ids(runtimes("registry-fixture", cx)),
            HashSet::from([old.entity_id(), new.entity_id()])
        );
    });
}
