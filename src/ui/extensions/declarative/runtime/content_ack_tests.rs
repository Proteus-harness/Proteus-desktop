//! Exercise the real Runtime producer, parser, queue, and outgoing NDJSON.
use super::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("proteus-render-ack-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn received(&self, count: usize) -> Vec<Value> {
        self.received_until(|rows| rows.len() >= count)
    }

    fn received_until(&self, ready: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let rows: Vec<_> = std::fs::read_to_string(self.0.join("received.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            if ready(&rows) {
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

fn source(revision: u64) -> Arc<Content> {
    Arc::new(Content {
        language: "markdown".into(),
        source: format!("source {revision}").into(),
        context: json!({"custom": "preserved", "theme": "replaced"}).into(),
        source_revision: Some(revision),
    })
}

fn incoming(value: Value) -> Signal {
    Signal::Message(crate::declarative::protocol::parse(&value.to_string()).unwrap())
}

#[::core::prelude::v1::test]
fn actual_runtime_waits_for_barrier_and_only_exact_done_admits_the_next_render() {
    let scratch = Scratch::new();
    let installed = Arc::new(Installed { dir: scratch.0.clone(), revision: 0,
        manifest: serde_json::from_value(json!({"protocol":PROTOCOL, "id":"render-ack-fixture",
            "title":"Render acknowledgement fixture", "surfaces":{"content":{"languages":["markdown"]}},
            "command":["python3", "-u", "-c", "import sys\nwith open('received.jsonl', 'w') as out:\n for line in sys.stdin:\n  out.write(line)\n  out.flush()"]})).unwrap() });
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let (runtime, signals, _workspace) = window.update(|window, cx| {
        let workspace = cx.new(|cx| crate::ui::Workspace::test_empty(window, cx));
        let host = Host::new(workspace.downgrade(), "render-ack-fixture");
        let runtime = cx.new(|cx| Runtime::new(&installed, host.clone(), window, cx));
        let signals = runtime.update(cx, |runtime, cx| {
            let (process, signals) = Process::spawn(&installed).unwrap();
            runtime.process = Some(process);
            runtime.views.insert(
                "content:one".into(),
                Attached {
                    view: WeakEntity::new_invalid(),
                    surface: SurfaceKind::Content,
                    hidden: false,
                    argument: None,
                    content: Some(source(7)),
                    context: host.scope(),
                    pending_host: Some(host),
                    window: window.window_handle(),
                    route_generation: 0,
                    queue: ContentQueue::default(),
                    retry_render: false,
                    sent_to_process: false,
                },
            );
            runtime.render("content:one", cx);
            runtime.handle(
                incoming(json!({"type":"capabilities", "features":[CONTENT_RENDER_ACK]})),
                cx,
            );
            for revision in 8..=200 {
                runtime.set_content("content:one", source(revision), cx);
            }
            signals
        });
        (runtime, signals, workspace)
    });
    let rows = scratch.received(2);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["type"], "render");
    assert!(rows[0].get("render_request_id").is_none());
    let context = rows[0]["content"]["context"].clone();
    assert_eq!(context["custom"], "preserved");
    assert!(context["theme"]["foreground"].is_string());
    assert!(context["theme"]["radius"].is_number());
    assert_eq!(rows[1]["type"], "enable_content_render_ack");
    let nonce = rows[1]["nonce"].as_str().unwrap();
    runtime.update(&mut cx, |runtime, cx| {
        runtime.handle(
            incoming(
                json!({"type":"view", "view":"content:one", "source_revision":7,
            "root":{"type":"text", "text":"old"}}),
            ),
            cx,
        );
        runtime.handle(
            incoming(json!({"type":"content_render_ack_ready", "nonce":"wrong"})),
            cx,
        );
        assert!(runtime.content_ack.waiting());
        runtime.handle(
            incoming(json!({"type":"content_render_ack_ready", "nonce":nonce})),
            cx,
        );
        assert!(runtime.content_ack.enabled());
    });
    let rows = scratch.received(3);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2]["content"]["source_revision"], 200);
    assert_eq!(rows[2]["content"]["context"], context);
    let first_id = rows[2]["render_request_id"].as_str().unwrap();
    runtime.update(&mut cx, |runtime, cx| {
        // Same-source invalidation is pending while several roots arrive.
        runtime.set_content("content:one", source(200), cx);
        for render in [
            Value::Null,
            json!({"request_id":null}),
            json!({"request_id":first_id}),
        ] {
            let mut frame = json!({"type":"view", "view":"content:one", "source_revision":200,
                "root":{"type":"text", "text":"synthetic"}});
            if !render.is_null() {
                frame["content_render"] = render;
            }
            runtime.handle(incoming(frame), cx);
            assert!(
                runtime.views["content:one"]
                    .queue
                    .matches_request(first_id, &None)
            );
        }
        for (view, session, id) in [
            ("content:other", Value::Null, first_id),
            ("content:one", json!("/wrong"), first_id),
            ("content:one", Value::Null, "wrong"),
        ] {
            runtime.handle(
                incoming(json!({"type":"render_done", "view":view,
                "session_dir":session, "render_request_id":id, "outcome":"complete"})),
                cx,
            );
            assert!(
                runtime.views["content:one"]
                    .queue
                    .matches_request(first_id, &None)
            );
        }
        runtime.handle(
            incoming(json!({"type":"render_done", "view":"content:one",
            "render_request_id":first_id, "outcome":"complete"})),
            cx,
        );
    });
    let rows = scratch.received(4);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[3]["content"]["context"], context);
    let second_id = rows[3]["render_request_id"].as_str().unwrap();
    assert_ne!(first_id, second_id);
    runtime.update(&mut cx, |runtime, cx| {
        runtime.handle(
            incoming(json!({"type":"render_done", "view":"content:one",
            "render_request_id":first_id, "outcome":"complete"})),
            cx,
        );
        assert!(
            runtime.views["content:one"]
                .queue
                .matches_request(second_id, &None)
        );
        let retained = runtime.views["content:one"].content.clone().unwrap();
        runtime.handle(Signal::Exited("synthetic process failure".into()), cx);
        assert!(runtime.process.is_none());
        assert!(!runtime.content_ack.enabled());
        assert_eq!(runtime.error.as_deref(), Some("synthetic process failure"));
        assert!(Arc::ptr_eq(
            &retained,
            runtime.views["content:one"].content.as_ref().unwrap()
        ));
        assert!(
            !runtime.views["content:one"]
                .queue
                .matches_request(second_id, &None)
        );
        runtime.handle(
            incoming(json!({"type":"capabilities", "features":[CONTENT_RENDER_ACK]})),
            cx,
        );
        runtime.handle(
            incoming(json!({"type":"content_render_ack_ready", "nonce":nonce})),
            cx,
        );
        assert!(!runtime.content_ack.waiting());
        assert!(!runtime.content_ack.enabled());
        runtime.render("content:one", cx);
        assert!(
            runtime
                .views
                .get_mut("content:one")
                .unwrap()
                .queue
                .begin_with(Some(200), || ())
                .is_some(),
            "terminal failure must release accounting and offline render must not reserve a request"
        );
        runtime.views.get_mut("content:one").unwrap().queue.reset();
        runtime.detach("content:one", cx);
        runtime.handle(
            incoming(json!({"type":"render_done", "view":"content:one",
            "render_request_id":second_id, "outcome":"complete"})),
            cx,
        );
        assert!(runtime.views.is_empty());
        runtime.stop(Reset::Restart, cx);
        runtime.handle(
            incoming(json!({"type":"content_render_ack_ready", "nonce":nonce})),
            cx,
        );
        assert!(!runtime.content_ack.enabled());
    });
    drop(signals);
}

#[::core::prelude::v1::test]
fn busy_content_closes_precede_retried_and_new_renders_exactly_once() {
    busy_content_closes(true);
}

#[::core::prelude::v1::test]
fn busy_last_content_detach_closes_context_after_views() {
    busy_content_closes(false);
}

fn busy_content_closes(remount: bool) {
    let scratch = Scratch::new();
    let script = r#"
import json, os, sys, time
with open('received.jsonl', 'w') as out:
    for line in sys.stdin:
        msg = json.loads(line)
        if msg['type'] not in ('render', 'close', 'close_context', 'enable_content_render_ack'):
            continue
        out.write(json.dumps([msg['type'], msg.get('view', msg.get('nonce', '')[:6])]) + '\n')
        out.flush()
        if msg.get('view') == 'two':
            while not os.path.exists('resume'):
                time.sleep(0.002)
"#;
    let installed: Arc<Installed> = Arc::new(Installed {
        dir: scratch.0.clone(),
        revision: 0,
        manifest: serde_json::from_value(json!({
            "protocol": PROTOCOL, "id": "busy-close-fixture", "title": "Busy close fixture",
            "surfaces": {"content": {"languages": ["markdown"]}},
            "command": ["python3", "-u", "-c", script]
        }))
        .unwrap(),
    });
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let (runtime, _workspace, _signals, handle) = window.update(|window, cx| {
        let workspace = cx.new(|cx| crate::ui::Workspace::test_empty(window, cx));
        let host = Host::new(workspace.downgrade(), installed.id());
        let runtime = cx.new(|cx| Runtime::new(&installed, host, window, cx));
        let (process, signals) = Process::spawn(&installed).unwrap();
        runtime.update(cx, |runtime, _| runtime.process = Some(process));
        (runtime, workspace, signals, window.window_handle())
    });
    let attach = |runtime: &mut Runtime, view: &str, cx: &mut Context<Runtime>| {
        runtime.attach(
            view.into(),
            SurfaceKind::Content,
            None,
            Some(source(1)),
            WeakEntity::new_invalid(),
            runtime.host.clone(),
            handle,
            cx,
        );
    };
    runtime.update(&mut cx, |runtime, cx| {
        attach(runtime, "one", cx);
        attach(runtime, "two", cx);
    });
    assert_eq!(
        scratch.received(2),
        [json!(["render", "one"]), json!(["render", "two"])]
    );

    // Block the writer in the pipe, then fill the control slots too. The
    // child will not drain anything until all detaches have returned.
    let control = |nonce: String| Outgoing::EnableContentRenderAck { nonce };
    let marker = control("marker".into());
    let filled = runtime.update(&mut cx, |runtime, cx| {
        runtime
            .send_action(&control("x".repeat(2 * 1024 * 1024)))
            .unwrap();
        let mut filled = 1;
        let error = loop {
            match runtime.send_action(&marker) {
                Ok(()) => filled += 1,
                Err(error) => break error,
            }
        };
        assert!(error.is::<Busy>());
        attach(runtime, "unsent", cx);
        assert!(runtime.views["unsent"].retry_render);
        for view in ["one", "unsent", "two"] {
            runtime.detach(view, cx);
        }
        if remount {
            attach(runtime, "retry", cx);
            assert!(runtime.views["retry"].retry_render);
        }
        filled
    });
    let tick = |cx: &::gpui::TestAppContext| {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    };
    // Retry while the pipe is still full to exercise repeated Busy.
    tick(&cx);
    std::fs::write(scratch.0.join("resume"), b"").unwrap();
    let drained = 2 + filled;
    scratch.received(drained);

    // Capacity is now available before the next virtual retry tick.
    if remount {
        runtime.update(&mut cx, |runtime, cx| attach(runtime, "new", cx));
    }
    tick(&cx);
    runtime.update(&mut cx, |runtime, _| {
        runtime.send_action(&control("end".into())).unwrap()
    });
    let end = json!(["enable_content_render_ack", "end"]);
    let rows = scratch.received_until(|rows| rows.last() == Some(&end));
    let events = &rows[drained..rows.len() - 1];
    assert_eq!(events.len(), if remount { 4 } else { 3 }, "{events:?}");
    for view in ["one", "two"] {
        assert!(events[..2].contains(&json!(["close", view])), "{events:?}");
    }
    if remount {
        for view in ["retry", "new"] {
            assert!(events[2..].contains(&json!(["render", view])), "{events:?}");
        }
    } else {
        assert_eq!(events[2], json!(["close_context", ""]));
    }
}

#[::core::prelude::v1::test]
fn panel_visibility_survives_package_replacement_but_is_opt_in_on_wire() {
    let scratch = Scratch::new();
    let fixture = |name: &str, revision: u64, features: &[&str]| {
        let dir = scratch.0.join(name);
        std::fs::create_dir(&dir).unwrap();
        let installed: Arc<Installed> = Arc::new(Installed {
            dir: dir.clone(),
            revision,
            manifest: serde_json::from_value(json!({
                "protocol": PROTOCOL, "id": "panel-visibility-fixture", "title": "Panel fixture",
                "required_features": features, "surfaces": {"panel": {"title":"Fixture"}},
                "command": ["python3", "-u", "-c",
                    "import sys\nwith open('received.jsonl', 'w') as out:\n for line in sys.stdin:\n  out.write(line)\n  out.flush()"]
            }))
            .unwrap(),
        });
        (installed, Scratch(dir))
    };
    let (legacy, legacy_log) = fixture("legacy", 1, &[]);
    let (opt_in, opt_in_log) = fixture("opt-in", 2, &[PANEL_VISIBILITY]);
    let (downgraded, downgraded_log) = fixture("downgraded", 3, &[]);
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let (runtime, _workspace) = window.update(|window, cx| {
        let workspace = cx.new(|cx| crate::ui::Workspace::test_empty(window, cx));
        let host = Host::new(workspace.downgrade(), legacy.id());
        let runtime = cx.new(|cx| Runtime::new(&legacy, host.clone(), window, cx));
        runtime.update(cx, |runtime, _| {
            for (id, surface) in [
                ("panel", SurfaceKind::Panel),
                ("document", SurfaceKind::Document),
            ] {
                runtime.views.insert(
                    id.into(),
                    Attached {
                        view: WeakEntity::new_invalid(),
                        surface,
                        hidden: false,
                        argument: None,
                        content: None,
                        context: host.scope(),
                        pending_host: Some(host.clone()),
                        window: window.window_handle(),
                        route_generation: 0,
                        queue: ContentQueue::default(),
                        retry_render: false,
                        sent_to_process: false,
                    },
                );
            }
        });
        (runtime, workspace)
    });
    let legacy_signals = runtime.update(&mut cx, |runtime, cx| {
        let (process, signals) = Process::spawn(&legacy).unwrap();
        runtime.process = Some(process);
        runtime.set_panel_hidden("panel", true, cx);
        runtime.set_panel_hidden("document", true, cx);
        runtime.render("panel", cx);
        signals
    });
    assert!(legacy_log.received(1)[0].get("hidden").is_none());

    let opt_in_signals = runtime.update(&mut cx, |runtime, cx| {
        // Model the manifest/process replacement from reload, keeping both views.
        runtime.stop(Reset::Restart, cx);
        runtime.bind_package(&opt_in);
        let (process, signals) = Process::spawn(&opt_in).unwrap();
        runtime.process = Some(process);
        runtime.render("panel", cx);
        runtime.render("document", cx);
        runtime.set_panel_hidden("panel", false, cx);
        runtime.set_panel_hidden("panel", true, cx);
        signals
    });
    let rows = opt_in_log.received(4);
    assert_eq!(rows[0]["hidden"], true);
    assert!(rows[1].get("hidden").is_none());
    assert!(rows[2].get("hidden").is_none());
    assert_eq!(rows[3]["hidden"], true);

    let downgraded_signals = runtime.update(&mut cx, |runtime, cx| {
        runtime.stop(Reset::Restart, cx);
        runtime.bind_package(&downgraded);
        let (process, signals) = Process::spawn(&downgraded).unwrap();
        runtime.process = Some(process);
        runtime.render("panel", cx);
        signals
    });
    assert!(downgraded_log.received(1)[0].get("hidden").is_none());
    drop((legacy_signals, opt_in_signals, downgraded_signals));
}

#[::core::prelude::v1::test]
fn published_package_keeps_old_surfaces_and_dispatches_new_surfaces_separately() {
    use super::super::{refresh_runtimes, rehost_runtime, retain_runtime_process, runtime_for, runtime_of};

    let scratch = Scratch::new();
    let a: Arc<Installed> = Arc::new(Installed {
        dir: scratch.0.clone(),
        revision: 1,
        manifest: serde_json::from_value(json!({
            "protocol": PROTOCOL, "id": "active-package-fixture", "title": "Version A",
            "surfaces": {"panel": {"title": "Fixture"}},
            "command": ["python3", "-u", "-c",
                "import sys\nwith open('received.jsonl', 'w') as out:\n for line in sys.stdin:\n  out.write(line)\n  out.flush()"]
        }))
        .unwrap(),
    });
    let mut successor = (*a).clone();
    successor.revision = 2;
    successor.manifest.title = "Version B".into();
    let b: Arc<Installed> = Arc::new(successor);
    let previous = Arc::downgrade(&a);
    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let (workspace, host, old, signals) = window.update(|window, cx| {
        let workspace = cx.new(|cx| crate::ui::Workspace::test_empty(window, cx));
        let host = Host::new(workspace.downgrade(), a.id());
        let old = runtime_for(&host, &a, window, cx);
        retain_runtime_process(&old, &host, cx);
        let signals = old.update(cx, |runtime, _| {
            let (process, signals) = Process::spawn(&a).unwrap();
            runtime.process = Some(process);
            runtime.views.insert(
                "old-panel".into(),
                Attached {
                    view: WeakEntity::new_invalid(),
                    surface: SurfaceKind::Panel,
                    hidden: false,
                    argument: None,
                    content: None,
                    context: host.scope(),
                    pending_host: Some(host.clone()),
                    window: window.window_handle(),
                    route_generation: 0,
                    queue: ContentQueue::default(),
                    retry_render: false,
                    sent_to_process: false,
                },
            );
            signals
        });
        (workspace, host, old, signals)
    });

    window.update(|window, cx| {
        refresh_runtimes(|id| (id == b.id()).then(|| b.clone()), cx);
        assert!(runtime_of(&host, cx).is_none());
        assert_eq!(old.read(cx).title().as_ref(), "Version A");
        assert!(old.read(cx).process.is_some());
        assert_eq!(workspace.read(cx).extension_processes[a.id()].entity_id(), old.entity_id());
        let new = runtime_for(&host, &b, window, cx);
        assert_ne!(new.entity_id(), old.entity_id());
        assert_eq!(new.read(cx).title().as_ref(), "Version B");
        rehost_runtime(&old, &host, Some(&b), cx);
        assert_eq!(runtime_of(&host, cx).unwrap().entity_id(), new.entity_id());
        old.update(cx, |runtime, cx| runtime.render("old-panel", cx));
    });
    assert_eq!(scratch.received(1)[0]["view"], "old-panel");
    drop(a);
    assert!(previous.upgrade().is_some());
    let old_weak = old.downgrade();
    old.update(&mut cx, |runtime, cx| {
        runtime.detach("old-panel", cx);
        assert!(runtime.process.is_none());
    });
    // Entity values are released at the end of an app effect cycle. Dropping
    // the handle alone only makes its weak handle non-upgradable.
    cx.update(|_| drop(old));
    drop(signals);
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!workspace.read(cx).extension_processes.contains_key("active-package-fixture"));
        assert!(old_weak.upgrade().is_none());
        assert!(previous.upgrade().is_none());
    });
}
