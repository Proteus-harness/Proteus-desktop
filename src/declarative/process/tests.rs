use std::sync::atomic::Ordering;

use super::*;
use crate::declarative::manifest::{Manifest, Surfaces};
use crate::declarative::protocol::HostEventKind;

struct PackageFixture(PathBuf);

impl PackageFixture {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("proteus-generation-{}", uuid::Uuid::new_v4())))
    }
}

impl Drop for PackageFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn active_package_leases_keep_the_launched_files_during_update_and_removal() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use crate::declarative::package;
    use crate::packages::Contents;

    let base = PackageFixture::new();
    let root = base.0.join("extensions");
    let current = root.join("demo");
    let source = base.0.join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("extension.json"),
        serde_json::json!({
            "protocol": 1,
            "id": "demo",
            "title": "Fixture",
            "command": [current.join("run"), current.join("asset")],
            "surfaces": {"panel": {"title": "Fixture"}}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        source.join("run"),
        r#"#!/bin/sh
printf '{"type":"clipboard","text":"ready"}\n'
while read -r request; do
    here=$(cat asset) || exit 1
    near_program=$(cat "$(dirname "$0")/asset") || exit 1
    absolute_arg=$(cat "$1") || exit 1
    printf '{"type":"clipboard","text":"%s:%s:%s"}\n' "$here" "$near_program" "$absolute_arg"
done
"#,
    )
    .unwrap();
    fs::set_permissions(source.join("run"), fs::Permissions::from_mode(0o755)).unwrap();

    let install = |label: &str, replace: bool| {
        fs::write(source.join("asset"), label).unwrap();
        package::install_catalog(&root, "demo", &Contents::folder(&source).unwrap(), replace)
            .unwrap();
        let (mut found, problems) = manifest::discover(&root);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(found.len(), 1);
        found.pop().unwrap()
    };
    let expect = |signals: &Signals, value: &str| {
        assert!(
            matches!(next(signals), Signal::Message(Incoming::Clipboard {text}) if text == value)
        );
    };
    let a = install("A", false);
    let a_dir = current.canonicalize().unwrap();
    let (process_a, signals_a) = Process::spawn_for_root(&a, budgets(4), Some(&root)).unwrap();
    expect(&signals_a, "ready");
    let pid_a = pid(&process_a);
    // Simulate losing the parent's descriptor while the process still runs.
    // Only the descriptor inherited through exec can preserve A after update.
    let parent_lease = process_a
        .state
        .child
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .package
        .take();
    drop(parent_lease);
    let b = install("B", true);
    let b_dir = current.canonicalize().unwrap();
    assert_ne!(a_dir, b_dir);
    assert!(Process::spawn_for_root(&a, budgets(4), Some(&root)).is_err());
    let (process_b, signals_b) = Process::spawn_for_root(&b, budgets(4), Some(&root)).unwrap();
    expect(&signals_b, "ready");
    package::remove(&root, "demo").unwrap();
    assert!(!current.exists());
    assert!(manifest::discover(&root).0.is_empty());

    process_a.send(&action(1, 1)).unwrap();
    expect(&signals_a, "A:A:A");
    process_b.send(&action(1, 1)).unwrap();
    expect(&signals_b, "B:B:B");

    drop(process_a);
    wait_for(|| child_gone(pid_a));
    package::remove(&root, "demo").unwrap();
    assert!(!a_dir.exists());
    assert!(b_dir.exists());
    drop(process_b);
    // The executable directory disappears before the reaper removes its
    // enclosing generation. Wait for the whole catalog, not just the child.
    wait_for(|| root.read_dir().unwrap().next().is_none());
    assert!(!b_dir.exists());
}

#[test]
fn replacing_a_legacy_package_preserves_its_pinned_files() {
    use std::fs;

    use crate::declarative::{generation::PinnedPackage, package};
    use crate::packages::Contents;

    let fixture = PackageFixture::new();
    let root = fixture.0.as_path();
    let current = root.join("demo");
    fs::create_dir_all(&current).unwrap();
    fs::write(
        current.join("extension.json"),
        r#"{"protocol":1,"id":"demo","title":"Fixture","command":["cat"],
            "surfaces":{"panel":{"title":"Fixture"}}}"#,
    )
    .unwrap();
    fs::write(current.join("asset"), "legacy").unwrap();
    let legacy = manifest::discover(root).0.pop().unwrap();
    let pinned = PinnedPackage::open(root, &legacy).unwrap();
    let old = pinned.dir.clone();
    fs::write(current.join("asset"), "updated").unwrap();
    package::install_catalog(root, "demo", &Contents::folder(&current).unwrap(), true).unwrap();
    assert!(current.is_symlink());
    assert_eq!(
        fs::read_to_string(current.join("asset")).unwrap(),
        "updated"
    );
    assert_eq!(fs::read_to_string(old.join("asset")).unwrap(), "legacy");
    drop(pinned);
    assert!(!old.exists());
}

fn next(signals: &Signals) -> Signal {
    signals
        .recv_blocking()
        .unwrap()
        .with_signal(|signal| signal)
}

fn fixture(script: &str) -> Installed {
    Installed {
        dir: std::env::temp_dir(),
        revision: 0,
        manifest: Manifest {
            protocol: super::super::protocol::PROTOCOL,
            required_features: Vec::new(),
            metadata: Default::default(),
            id: "transport-test".into(),
            title: "Transport test".into(),
            author: String::new(),
            description: String::new(),
            icon: None,
            command: vec!["python3".into(), "-u".into(), "-c".into(), script.into()],
            session_events: false,
            session_entries: true,
            session_entry_tools: None,
            surfaces: Surfaces::default(),
            dependencies: Default::default(),
            agent_instructions: Vec::new(),
        },
    }
}

fn budgets(count: usize) -> (Arc<Budget>, Arc<Budget>) {
    (
        Budget::new(count, INCOMING_BYTES),
        Budget::new(count, OUTGOING_BYTES),
    )
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(std::time::Instant::now() < deadline, "fixture timed out");
        thread::sleep(Duration::from_millis(2));
    }
}

fn child_gone(pid: u32) -> bool {
    // ESRCH after wait, including the transition through an exited zombie.
    unsafe { libc::kill(pid as libc::pid_t, 0) == -1 }
}

fn pid(process: &Process) -> u32 {
    process
        .state
        .child
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .process
        .id()
}

fn action(sequence: u64, bytes: usize) -> Outgoing<'static> {
    Outgoing::Action {
        sequence,
        view: "fixture".into(),
        action: "append".into(),
        value: Some(serde_json::Value::String("x".repeat(bytes))),
    }
}

fn read_frame_bytes(
    reader: &mut impl std::io::BufRead,
    incoming: &Arc<Budget>,
    lifecycle: &Lifecycle,
) -> Result<Option<(Vec<u8>, Permit)>> {
    io::read_frame(reader, incoming, lifecycle, <[u8]>::to_vec)
}

#[test]
fn framing_logs_keep_empty_lines_and_drain_past_the_byte_limit() {
    let data = format!("\nкофе\r\n{}discard\nlast", "x".repeat(io::MAX_LOG_LINE));
    for width in [1, 7, 8192, data.len()] {
        let mut lines = Vec::new();
        io::read_log(BufReader::with_capacity(width, data.as_bytes()), |line| {
            lines.push(line);
        });
        assert_eq!(
            lines,
            [
                "".to_owned(),
                "кофе".into(),
                "x".repeat(io::MAX_LOG_LINE),
                "last".into()
            ]
        );
    }
}

#[test]
fn framing_borrows_a_contiguous_line_and_keeps_its_permit() {
    use std::io::BufRead as _;

    let source = b"{}\r\n[]";
    let incoming = Budget::new(QUEUE_COUNT, INCOMING_BYTES);
    let lifecycle = Lifecycle::default();
    let mut reader = BufReader::new(source.as_slice());
    let start = reader.fill_buf().unwrap().as_ptr();
    let ((), permit) = io::read_frame(&mut reader, &incoming, &lifecycle, |bytes| {
        assert_eq!(bytes.as_ptr(), start);
        assert_eq!(bytes, b"{}\r");
        assert_eq!(incoming.usage(), (1, 4));
    })
    .unwrap()
    .unwrap();
    assert_eq!(incoming.usage(), (1, 4));
    assert_eq!(reader.fill_buf().unwrap(), b"[]");
    drop(permit);
    assert_eq!(incoming.usage(), (0, 0));
}

#[test]
fn framing_reassembles_utf8_json_across_single_byte_chunks() {
    let source = "{\"type\":\"clipboard\",\"text\":\"кофе ☕😀\\nготово\"}\n";
    let incoming = Budget::new(QUEUE_COUNT, INCOMING_BYTES);
    let lifecycle = Lifecycle::default();
    let mut reader = BufReader::with_capacity(1, source.as_bytes());
    let (bytes, permit) = read_frame_bytes(&mut reader, &incoming, &lifecycle)
        .unwrap()
        .unwrap();
    assert_eq!(incoming.usage(), (1, source.len()));
    assert_eq!(bytes, source.as_bytes()[..source.len() - 1]);
    assert!(matches!(
        protocol::parse(std::str::from_utf8(&bytes).unwrap()).unwrap(),
        Incoming::Clipboard { text } if text == "кофе ☕😀\nготово"
    ));
    drop((bytes, permit));
    assert_eq!(incoming.usage(), (0, 0));
    assert!(
        read_frame_bytes(&mut reader, &incoming, &lifecycle)
            .unwrap()
            .is_none()
    );
    assert_eq!(incoming.usage(), (0, 0));
}

#[test]
fn framing_accepts_a_complete_final_json_message_without_line_feed() {
    let source = br#"{"type":"clipboard","text":"last message"}"#;
    let incoming = Budget::new(QUEUE_COUNT, INCOMING_BYTES);
    let lifecycle = Lifecycle::default();
    let mut reader = BufReader::with_capacity(3, source.as_slice());
    let (bytes, permit) = read_frame_bytes(&mut reader, &incoming, &lifecycle)
        .unwrap()
        .unwrap();
    assert_eq!(incoming.usage(), (1, source.len()));
    assert_eq!(bytes, source);
    assert!(matches!(
        protocol::parse(std::str::from_utf8(&bytes).unwrap()).unwrap(),
        Incoming::Clipboard { text } if text == "last message"
    ));
    drop((bytes, permit));
    assert!(
        read_frame_bytes(&mut reader, &incoming, &lifecycle)
            .unwrap()
            .is_none()
    );
    assert_eq!(incoming.usage(), (0, 0));
}

#[test]
fn framing_accepts_exact_byte_limit_plus_newline_and_releases_rejected_frame() {
    let incoming = Budget::new(QUEUE_COUNT, INCOMING_BYTES);
    let lifecycle = Lifecycle::default();
    for extra in [0, 1] {
        let mut source = br#"{"type":"clipboard","text":""#.to_vec();
        source.resize(io::MAX_FRAME + extra - 2, b'x');
        source.extend_from_slice(b"\"}\n");
        assert_eq!(source.len(), io::MAX_FRAME + extra + 1);
        // Odd-sized chunks exercise the byte boundary independently from
        // both the frame limit and BufReader's ordinary power-of-two size.
        let mut reader = BufReader::with_capacity(8191, source.as_slice());
        let result = read_frame_bytes(&mut reader, &incoming, &lifecycle);
        if extra == 0 {
            let (bytes, permit) = result.unwrap().unwrap();
            assert_eq!(bytes.len(), io::MAX_FRAME);
            assert_eq!(incoming.usage(), (1, io::MAX_FRAME + 1));
            assert!(bytes.ends_with(b"\"}"));
            drop((bytes, permit));
            assert!(
                read_frame_bytes(&mut reader, &incoming, &lifecycle)
                    .unwrap()
                    .is_none()
            );
        } else {
            assert!(
                result.is_err(),
                "one excess content byte must fail before LF"
            );
        }
        assert_eq!(incoming.usage(), (0, 0));
    }
}

#[test]
fn framing_closed_transport_still_reports_empty_eof_before_reserving() {
    let incoming = Budget::new(QUEUE_COUNT, INCOMING_BYTES);
    let lifecycle = Lifecycle::default();
    assert!(lifecycle.terminate(None));
    let mut empty = std::io::Cursor::new(b"");
    assert!(
        read_frame_bytes(&mut empty, &incoming, &lifecycle)
            .unwrap()
            .is_none()
    );

    let mut frame = std::io::Cursor::new(b"{}\n");
    let Err(error) = read_frame_bytes(&mut frame, &incoming, &lifecycle) else {
        panic!("closed transport must reject a nonempty frame");
    };
    assert_eq!(error.to_string(), "транспорт расширения закрыт");
    assert_eq!(frame.position(), 0);
    assert_eq!(incoming.usage(), (0, 0));
}

#[test]
fn empty_delivery_slots_only_reserve_space_for_a_pointer_and_permit() {
    // There are QUEUE_COUNT slots per reader even when no extension is active.
    assert!(size_of::<Delivery>() <= size_of::<usize>() + size_of::<Option<Permit>>());
}

#[test]
fn incoming_backpressure_preserves_every_message_and_current_delivery() {
    let limits = budgets(2);
    let (process, signals) = Process::spawn_with_budgets(&fixture(
            "import json\nfor i in range(20): print(json.dumps({'type':'clipboard','text':str(i)}), flush=True)"
        ), limits.clone()).unwrap();
    wait_for(|| limits.0.usage().0 == 2 && signals.incoming.len() == 2);
    let held = signals.recv_blocking().unwrap();
    assert_eq!(
        limits.0.usage().0,
        2,
        "receiving must not release admission"
    );
    held.with_signal(|signal| {
        assert!(matches!(signal, Signal::Message(Incoming::Clipboard { text }) if text == "0"));
        assert_eq!(limits.0.usage().0, 2, "handler owns the delivery permit");
    });
    for index in 1..20 {
        assert!(
            matches!(next(&signals), Signal::Message(Incoming::Clipboard { text }) if text == index.to_string())
        );
    }
    assert!(matches!(next(&signals), Signal::Exited(_)));
    drop(process);
    assert_eq!(limits.0.usage(), (0, 0));
}

#[test]
fn incoming_budget_is_shared_across_processes_and_shutdown_unblocks_reader() {
    let limits = budgets(1);
    let script = "import json,time\nfor i in range(100): print(json.dumps({'type':'clipboard','text':str(i)}), flush=True)\ntime.sleep(30)";
    let (first, first_signals) =
        Process::spawn_with_budgets(&fixture(script), limits.clone()).unwrap();
    wait_for(|| first_signals.incoming.len() == 1);
    let (second, second_signals) =
        Process::spawn_with_budgets(&fixture(script), limits.clone()).unwrap();
    let first_pid = pid(&first);
    let second_pid = pid(&second);
    let second_state = Arc::downgrade(&second.state);
    wait_for(|| limits.0.waiters() == 2);
    assert_eq!(limits.0.usage().0, 1);
    assert!(second_signals.incoming.is_empty());
    drop((second, second_signals));
    wait_for(|| child_gone(second_pid));
    wait_for(|| second_state.upgrade().is_none());
    // Even while another child's permit is retained, a stopped reader
    // must leave the shared condvar and release its process resources.
    assert_eq!(limits.0.usage().0, 1);
    drop(first);
    wait_for(|| child_gone(first_pid));
    wait_for(|| limits.0.usage() == (0, 0));
}

#[test]
fn blocked_writer_rejects_overflow_without_stopping_the_process() {
    let limits = budgets(2);
    let (process, signals) =
        Process::spawn_with_budgets(&fixture("import time; time.sleep(30)"), limits.clone())
            .unwrap();
    let child = pid(&process);
    let message = action(1, 1024 * 1024);
    process.send(&message).unwrap();
    process.send(&message).unwrap();
    assert_eq!(limits.1.usage().0, 2, "currently blocked write counts too");
    let used = limits.1.usage().1;
    assert!(used >= 2 * 1024 * 1024 && used < 3 * 1024 * 1024);
    let started = std::time::Instant::now();
    assert!(process.send(&message).is_err());
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "UI must not wait for the pipe"
    );
    assert!(signals.state.lifecycle.take_failure().is_none());
    assert!(!process.state.lifecycle.is_closed());
    drop((process, signals));
    wait_for(|| child_gone(child));
    wait_for(|| limits.1.usage() == (0, 0));
}

#[test]
fn writer_byte_budget_applies_across_children_before_encoding() {
    let outgoing = Budget::new(128, 2 * 1024 * 1024);
    let incoming = Budget::new(128, INCOMING_BYTES);
    let limits = (incoming, outgoing.clone());
    let script = "import time; time.sleep(30)";
    let (first, first_signals) =
        Process::spawn_with_budgets(&fixture(script), limits.clone()).unwrap();
    let echo = "import sys,json\nfor line in sys.stdin:\n m=json.loads(line)\n print(json.dumps({'type':'clipboard','text':str(m['sequence'])}), flush=True)";
    let (second, second_signals) = Process::spawn_with_budgets(&fixture(echo), limits).unwrap();
    let message = action(1, 1024 * 1024);
    first.send(&message).unwrap();
    assert!(second.send(&message).unwrap_err().is::<Busy>());
    assert_eq!(outgoing.usage().0, 1);
    second.send(&action(2, 4)).unwrap();
    assert!(
        matches!(next(&second_signals), Signal::Message(Incoming::Clipboard { text }) if text == "2")
    );
    drop((first, first_signals, second, second_signals));
    wait_for(|| outgoing.usage() == (0, 0));
}

#[test]
fn admitted_actions_arrive_in_the_original_order() {
    let script = "import sys,json\nfor line in sys.stdin:\n m=json.loads(line)\n print(json.dumps({'type':'clipboard','text':str(m['sequence'])}), flush=True)";
    let (process, signals) = Process::spawn_with_budgets(&fixture(script), budgets(128)).unwrap();
    for index in 0..32 {
        process.send(&action(index, 4)).unwrap();
    }
    for index in 0..32 {
        assert!(
            matches!(next(&signals), Signal::Message(Incoming::Clipboard { text }) if text == index.to_string())
        );
    }
}

#[test]
fn write_failure_is_reported_even_with_stdout_backpressured() {
    let script = "import os,json,time\nos.close(0)\nfor i in range(100): print(json.dumps({'type':'clipboard','text':str(i)}),flush=True)\ntime.sleep(30)";
    let limits = budgets(1);
    let (process, signals) = Process::spawn_with_budgets(&fixture(script), limits.clone()).unwrap();
    let child = pid(&process);
    wait_for(|| signals.incoming.len() == 1);
    process.send(&action(1, 64 * 1024)).unwrap();
    wait_for(|| process.state.lifecycle.is_closed());
    assert!(matches!(next(&signals), Signal::Exited(text) if text.contains("записи")));
    wait_for(|| child_gone(child));
    wait_for(|| limits.0.usage() == (0, 0) && limits.1.usage() == (0, 0));
}

#[test]
fn size_count_matches_escaped_utf8_json_and_rejects_oversized_frame() {
    let message = Outgoing::Action {
        sequence: 1,
        view: "файл\n\"".into(),
        action: "\\".into(),
        value: Some(serde_json::json!({"key":"\u{0}\nя😀"})),
    };
    assert_eq!(
        io::encoded_size(&message).unwrap(),
        serde_json::to_vec(&message).unwrap().len() + 1
    );
    let message = action(2, io::MAX_FRAME);
    assert!(io::encoded_size(&message).is_err());
}

#[test]
fn oversized_stdout_fails_without_waiting_for_newline_or_echoing_payload() {
    let (process, signals) = Process::spawn_with_budgets(&fixture(
            "import sys,time\nsys.stdout.write('secret fixture'+ 'x'*(16*1024*1024));sys.stdout.flush();time.sleep(30)"
        ), budgets(2)).unwrap();
    let child = pid(&process);
    assert!(
        matches!(next(&signals), Signal::Exited(text) if text.contains("16 МиБ") && !text.contains("secret fixture"))
    );
    wait_for(|| child_gone(child));
}

#[test]
fn stderr_truncates_long_lines_and_still_drains_later_lines() {
    let input = format!("{}\nlast\n", "x".repeat(io::MAX_LOG_LINE * 4));
    let mut lines = Vec::new();
    io::read_log(std::io::Cursor::new(input), |line| lines.push(line));
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].len(), io::MAX_LOG_LINE);
    assert_eq!(lines[1], "last");
}

#[test]
fn exchanges_lines_and_reports_the_exit() {
    let script = r#"read hello; printf '\377\n'; echo '{"type":"view","view":"panel","root":{"type":"text","text":"ok"}}'; echo 'junk'; echo 'bye' >&2"#;
    let extension = Installed {
        dir: std::env::temp_dir(),
        revision: 0,
        manifest: Manifest {
            protocol: super::super::protocol::PROTOCOL,
            required_features: Vec::new(),
            metadata: Default::default(),
            id: "test".into(),
            title: "Test".into(),
            author: String::new(),
            description: String::new(),
            icon: None,
            command: vec!["sh".into(), "-c".into(), script.into()],
            session_events: false,
            session_entries: true,
            session_entry_tools: None,
            surfaces: Surfaces::default(),
            dependencies: Default::default(),
            agent_instructions: Vec::new(),
        },
    };
    let (process, signals) = Process::spawn(&extension).unwrap();
    process
        .send(&Outgoing::Event {
            context: "fixture".into(),
            event: HostEventKind::RunSettled,
            document: None,
            session_dir: None,
        })
        .unwrap();
    // A line that is not UTF-8 is a bad message, not the end of output.
    assert!(matches!(next(&signals), Signal::Invalid(_)));
    let view = next(&signals);
    assert!(
        matches!(view, Signal::Message(Incoming::View { .. })),
        "{view:?}"
    );
    assert!(matches!(next(&signals), Signal::Invalid(_)));
    let Signal::Exited(text) = next(&signals) else {
        panic!("exit expected");
    };
    assert!(text.ends_with("bye"), "{text}");
}

#[test]
fn priority_shutdown_wakes_pending_receive_and_reports_only_the_first_failure() {
    use std::future::Future;
    use std::task::{Context, Poll, Wake, Waker};
    struct WakeCount(std::sync::atomic::AtomicUsize);
    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let (process, signals) =
        Process::spawn_with_budgets(&fixture("import time; time.sleep(30)"), budgets(2)).unwrap();
    let child = pid(&process);
    let count = Arc::new(WakeCount(std::sync::atomic::AtomicUsize::new(0)));
    let waker = Waker::from(count.clone());
    let mut context = Context::from_waker(&waker);
    let mut pending = std::pin::pin!(signals.recv());
    assert!(pending.as_mut().poll(&mut context).is_pending());

    process.state.stop(Some("first fixture failure".into()));
    process.state.stop(Some("second fixture failure".into()));
    assert!(count.0.load(Ordering::Relaxed) > 0);
    let Poll::Ready(Ok(delivery)) = pending.as_mut().poll(&mut context) else {
        panic!("the pending operation must wake for the first failure");
    };
    delivery.with_signal(|signal| {
        assert!(matches!(signal, Signal::Exited(text) if text == "first fixture failure"))
    });
    assert!(signals.recv_blocking().is_err());
    wait_for(|| child_gone(child));
}

fn render_fixture(source: Option<&str>, seed: usize) -> Outgoing<'static> {
    use super::super::protocol::{Content, SurfaceKind};
    let content = source.map(|source| {
        Content {
            language: "fence\n🧪".into(),
            source: source.into(),
            context: Arc::new(serde_json::json!({
                "nested": {"source": "\u{0000}\n🧪", "seed": seed},
                "unicode": "\t\u{2028}"
            })),
            source_revision: (seed % 2 == 0).then_some(seed as u64),
        }
        .for_render(serde_json::json!({"font":"λ", "colors":["#aabbcc","\""]}))
    });
    Outgoing::Render {
        context: format!("context_{seed}\r"),
        view: format!("view_{seed}"),
        surface: if seed % 2 == 0 {
            SurfaceKind::Content
        } else {
            SurfaceKind::Preview
        },
        hidden: seed % 3 == 0,
        content,
        argument: (seed % 5 == 0).then(|| "escaped \"argument\n".into()),
        session_dir: (seed % 7 == 0).then(|| "/synthetic".into()),
        render_request_id: (seed % 4 == 0).then(|| format!("request-{seed}")),
    }
}

#[test]
fn deferred_render_keeps_the_exact_frame_and_order() {
    let script = "import json,sys\nfor frame in sys.stdin.buffer:\n print(json.dumps({'type':'clipboard','text':frame.decode()}),flush=True)";
    let (process, signals) = Process::spawn_with_budgets(&fixture(script), budgets(128)).unwrap();
    let mut expected = Vec::new();
    for seed in 0..16 {
        let source = (seed % 3 != 0).then_some("\0\\\n\r\tα🧪\u{2028}");
        let message = render_fixture(source, seed);
        expected.push(io::encode(&message, io::encoded_size(&message).unwrap()).unwrap());
        process.send_render(message).unwrap();
    }
    for bytes in expected {
        assert!(
            matches!(next(&signals), Signal::Message(Incoming::Clipboard { text }) if text.as_bytes() == bytes)
        );
    }
    wait_for(|| process.state.local_outgoing.usage() == (0, 0));
}

#[test]
fn large_render_matches_the_old_wire_and_precedes_following_control() {
    let script = "import hashlib,json,sys\nfor frame in sys.stdin.buffer:\n msg=json.loads(frame); print(json.dumps({'type':'clipboard','text':msg['type']+':'+hashlib.sha256(frame).hexdigest()}),flush=True)";
    let (process, signals) = Process::spawn_with_budgets(&fixture(script), budgets(4)).unwrap();
    let source = "\0\\\nα🧪".repeat(160_000);
    let render = render_fixture(Some(&source), 0);
    let control = action(42, 8);
    let digest = |message: &Outgoing<'_>| {
        use sha2::{Digest as _, Sha256};
        format!(
            "{:x}",
            Sha256::digest(io::encode(message, io::encoded_size(message).unwrap()).unwrap())
        )
    };
    let expected = [
        format!("render:{}", digest(&render)),
        format!("action:{}", digest(&control)),
    ];
    process.send_render(render).unwrap();
    process.send(&control).unwrap();
    for expected in expected {
        assert!(
            matches!(next(&signals), Signal::Message(Incoming::Clipboard { text }) if text == expected)
        );
    }
    wait_for(|| process.state.local_outgoing.usage() == (0, 0));
}

#[test]
fn render_write_does_not_retry_the_buffer_on_failure() {
    #[derive(Default)]
    struct Broken(usize);
    impl Write for Broken {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += 1;
            if self.0 == 1 {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut pipe = Broken::default();
    let message = render_fixture(Some("\n"), 0);
    let size = io::encoded_size(&message).unwrap();
    let error = io::write_render(&mut pipe, &message, size).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    assert_eq!(pipe.0, 1);
}

#[test]
fn oversized_escaped_render_fails_in_writer_and_returns_both_reservations() {
    let limits = budgets(4);
    let (process, signals) = Process::spawn_with_budgets(
        &fixture("import sys\nfor frame in sys.stdin.buffer: pass"),
        limits.clone(),
    )
    .unwrap();
    let source = "\0".repeat(io::MAX_FRAME / 6 + 1);
    let message = render_fixture(Some(&source), 0);
    assert!(io::encoded_size(&message).is_err());
    // The admission policy reserves encoded headroom but only rejects source
    // above the raw limit synchronously; the writer must report the failure.
    process.send_render(message).unwrap();
    assert!(matches!(next(&signals), Signal::Exited(text)
        if text == "ошибка записи расширению: не удалось измерить сообщение расширения"));
    wait_for(|| process.state.local_outgoing.usage() == (0, 0) && limits.1.usage() == (0, 0));
}

#[test]
fn measured_envelope_plus_source_matches_the_old_full_frame_boundary() {
    let alphabet: Vec<char> = (0..=31)
        .map(|byte| char::from_u32(byte).unwrap())
        .chain(['"', '\\', 'ж', '🎛', '\u{2028}', '\u{10ffff}'])
        .collect();
    for seed in 0..1_024 {
        let source: String = (0..seed % 103)
            .map(|offset| alphabet[(offset + 11 * seed) % alphabet.len()])
            .collect();
        let source = (seed % 5 != 0).then_some(source.as_str());
        let metadata = io::encoded_size(&render_fixture(source.map(|_| ""), seed)).unwrap();
        let expected = io::encoded_size(&render_fixture(source, seed)).unwrap();
        assert_eq!(io::encoded_render_size(metadata, source).unwrap(), expected);
    }

    let metadata = io::encoded_size(&render_fixture(Some(""), 0)).unwrap();
    let source_room = io::MAX_FRAME + 1 - metadata;
    for room in [source_room - 1, source_room, source_room + 1] {
        let source = "\0".repeat(room / 6) + &"x".repeat(room % 6);
        let message = render_fixture(Some(&source), 0);
        let result = |size: Result<usize>| size.map_err(|error| format!("{error:#}"));
        assert_eq!(
            result(io::encoded_render_size(metadata, Some(&source))),
            result(io::encoded_size(&message)),
        );
    }
}

#[test]
fn concurrent_termination_has_one_winner_and_consumes_its_reason_once() {
    use std::sync::Barrier;
    for choice in 0..96 {
        let lifecycle = Arc::new(Lifecycle::default());
        let start = Arc::new(Barrier::new(3));
        let reasons = [
            (choice % 3 != 0).then_some("first fixture failure"),
            (choice % 3 != 1).then_some("second fixture failure"),
        ];
        assert!(!lifecycle.is_closed());
        assert!(lifecycle.take_failure().is_none());
        let workers = reasons.map(|reason| {
            let lifecycle = lifecycle.clone();
            let start = start.clone();
            thread::spawn(move || {
                start.wait();
                lifecycle.terminate(reason.map(str::to_owned))
            })
        });
        start.wait();
        let [first, second] = workers.map(|worker| worker.join().unwrap());
        assert_ne!(first, second);
        assert!(lifecycle.is_closed());
        let expected = if first { reasons[0] } else { reasons[1] };
        assert_eq!(lifecycle.take_failure().as_deref(), expected);
        assert!(lifecycle.take_failure().is_none());
        assert!(!lifecycle.terminate(Some("too late".into())));
        assert!(lifecycle.is_closed());
        assert!(lifecycle.take_failure().is_none());
    }
}

#[test]
fn terminal_publication_wakes_a_budget_waiter_before_the_last_permit_drops() {
    let budget = Budget::new(1, 8);
    let lifecycle = Arc::new(Lifecycle::default());
    let permit = budget.reserve(8, &lifecycle).unwrap();
    let (finished, completion) = std::sync::mpsc::channel();
    let worker = thread::spawn({
        let budget = budget.clone();
        let lifecycle = lifecycle.clone();
        move || {
            let error = match budget.reserve(1, &lifecycle) {
                Err(error) => error,
                Ok(_) => panic!("unexpected admission"),
            };
            finished.send(error.to_string()).unwrap();
        }
    });
    wait_for(|| budget.waiters() == 1);
    assert!(lifecycle.terminate(None));
    budget.wake_stopped();
    assert_eq!(
        completion.recv_timeout(Duration::from_secs(2)).unwrap(),
        "транспорт расширения закрыт",
    );
    worker.join().unwrap();
    assert_eq!(budget.usage(), (1, 8));
    drop(permit);
    assert_eq!(budget.usage(), (0, 0));
}
