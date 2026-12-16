//! Exercise the actual Runtime producer and NDJSON transport, without a backend.

use super::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("proteus-navigation-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn extension(&self) -> &'static Installed {
        Box::leak(Box::new(Installed {
            dir: self.0.clone(),
            revision: 0,
            manifest: serde_json::from_value(json!({
                "protocol": PROTOCOL,
                "id": "navigation-fixture",
                "title": "Navigation fixture",
                "session_events": true,
                "surfaces": {"document": {}},
                "command": ["python3", "-u", "-c",
                    "import sys\nwith open('received.jsonl', 'w') as out:\n for line in sys.stdin:\n  out.write(line)\n  out.flush()"]
            }))
            .unwrap(),
        }))
    }

    fn received(&self, count: usize) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let rows: Vec<_> = std::fs::read_to_string(self.0.join("received.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect();
            if rows.len() >= count {
                assert_eq!(rows.len(), count);
                return rows;
            }
            assert!(Instant::now() < deadline, "extension fixture timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[::core::prelude::v1::test]
fn actual_scope_bootstrap_seeds_each_context_after_context_and_snapshot() {
    let scratch = Scratch::new();
    let installed = scratch.extension();
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let (runtime, signals, first, second) = window.update(|window, cx| {
        let a = cx.new(|cx| Workspace::test_empty(window, cx));
        let b = cx.new(|cx| Workspace::test_empty(window, cx));
        let host_a = Host::new(a.downgrade(), "navigation-fixture");
        let host_b = Host::new(b.downgrade(), "navigation-fixture");
        let first = host_a.scope();
        let second = host_b.scope();
        assert_ne!(first, second);
        let runtime = cx.new(|cx| Runtime::new(installed, host_a.clone(), window, cx));
        let signals = runtime.update(cx, |runtime, cx| {
            runtime.ensure_scope(host_a, window.window_handle(), cx);
            runtime.announce_scope(&first, cx);
            assert!(
                !runtime.scopes[&first].announced,
                "no process received that attempt"
            );
            let (process, signals) = Process::spawn(installed).unwrap();
            runtime.process = Some(process);
            runtime.announce_scope(&first, cx);
            assert!(runtime.scopes[&first].announced);
            // Existing context gets its ordinary metadata/snapshot refresh only.
            runtime.announce_scope(&first, cx);
            // Another context with the same session still needs its own navigation.
            runtime.ensure_scope(host_b, window.window_handle(), cx);
            signals
        });
        (runtime, signals, first, second)
    });
    let rows = scratch.received(7);
    assert_eq!(
        rows.iter()
            .map(|row| row["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "context",
            "session_snapshot",
            "event",
            "context",
            "session_snapshot",
            "context",
            "event"
        ]
    );
    for (row, expected) in [(&rows[2], &first), (&rows[6], &second)] {
        assert_eq!(row["context"], expected.as_str());
        assert_eq!(row["event"], "navigation_changed");
        assert!(
            row.get("document").is_none(),
            "an absent active document is not guessed"
        );
    }
    runtime.update(&mut cx, |runtime, _| runtime.process = None);
    drop(signals);
}

#[::core::prelude::v1::test]
fn late_project_metadata_starts_the_extension_and_admits_its_first_render() {
    let scratch = Scratch::new();
    let installed = scratch.extension();
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let (workspace, runtime, _view) = window.update(|window, cx| {
        let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
        workspace.update(cx, |workspace, _| {
            workspace.test_set_api(crate::api::Api::new("http://127.0.0.1:1", "synthetic"));
        });
        let host = Host::new(workspace.downgrade(), "navigation-fixture")
            .for_space(crate::tabs::ChatKey::Proteus("/sessions/fixture".into()));
        let runtime = cx.new(|cx| Runtime::new(installed, host.clone(), window, cx));
        let view = cx.new(|cx| {
            DeclarativeView::with_content(
                runtime.clone(),
                host,
                SurfaceKind::Content,
                None,
                Some(Arc::new(Content {
                    language: "fixture".into(),
                    source: "first render".into(),
                    context: json!({}).into(),
                    source_revision: Some(1),
                })),
                window,
                cx,
            )
        });
        (workspace, runtime, view)
    });
    cx.run_until_parked();
    runtime.read_with(&cx, |runtime, _| {
        assert!(runtime.process.is_none());
        assert!(!runtime.transport_running());
    });

    workspace.update(&mut cx, |workspace, cx| {
        workspace
            .session_projects
            .insert("/sessions/fixture".into(), "/project/ready".into());
        cx.emit(HostEvent::ContextChanged);
    });
    runtime.update(&mut cx, |runtime, cx| {
        assert!(runtime.transport_running());
        assert!(runtime.process.is_none());
        runtime.restart(cx);
        let view = runtime.views.keys().next().unwrap().clone();
        runtime.render(&view, cx);
    });
    cx.run_until_parked();
    let rows = scratch.received(5);
    assert_eq!(
        rows.iter()
            .map(|row| row["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["hello", "context", "session_snapshot", "event", "render"]
    );
    assert_eq!(rows[0]["workspace"], "/project/ready");
    assert_eq!(rows[4]["content"]["source"], "first render");
}

#[::core::prelude::v1::test]
fn new_package_only_narrows_the_core_access_of_a_reused_route() {
    let scratch = Scratch::new();
    let installed = scratch.extension();
    let mut restricted = (*installed).clone();
    restricted.revision += 1;
    restricted.manifest.dependencies.core = false;
    let restricted: &'static Installed = Box::leak(Box::new(restricted));
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    cx.add_empty_window().update(|window, cx| {
        let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
        let host = Host::new(workspace.downgrade(), installed.id());
        let context = host.scope();
        let runtime = cx.new(|cx| Runtime::new(installed, host.clone(), window, cx));
        runtime.update(cx, |runtime, cx| {
            runtime.ensure_scope(host.clone(), window.window_handle(), cx);
            let active = runtime.scopes.get_mut(&context).unwrap();
            assert!(!active.host.runtime_scope().content_only);
            assert!(active._session_events.is_some());
            active.session = Some("/sessions/fixture".into());

            runtime.bind_package(restricted);
            assert!(runtime.host.runtime_scope().content_only);
            let active = &runtime.scopes[&context];
            assert!(active.host.runtime_scope().content_only);
            assert!(active._session_events.is_none());
            assert!(active.session.is_none());

            runtime.bind_package(installed);
            assert!(runtime.host.runtime_scope().content_only);
            assert!(runtime.scopes[&context].host.runtime_scope().content_only);
        });
        let fresh = cx.new(|cx| Runtime::new(restricted, host, window, cx));
        assert!(fresh.read(cx).host.runtime_scope().content_only);
    });
}
