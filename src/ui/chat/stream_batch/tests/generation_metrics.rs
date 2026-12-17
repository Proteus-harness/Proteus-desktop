//! Exercise the cursor, TextRun and public state projection together.
use super::*;
use crate::ui::chats::session_projection;
use proteus_contracts::domain::ModelRef;
use proteus_contracts::model_standard::FinishReason;
use std::time::{Duration, Instant};

fn observe(session: &mut Session, at: u64, thread: u128, item: Event) {
    let mut item = event(item, at);
    let AppServerEvent::Runtime { envelope } = &mut *item else {
        unreachable!()
    };
    envelope.thread_id = id(thread);
    if session.cursor.accept(&item) {
        let AppServerEvent::Runtime { envelope } = *item else {
            unreachable!()
        };
        session.runtime_feedback(&envelope);
    }
}

fn prepare(model: &str) -> Event {
    Event::ModelRequestPrepared {
        model: ModelRef::new("test", model),
    }
}

fn output(at: u64, offset: usize, text: &str) -> Box<AppServerEvent> {
    event(
        Event::AssistantTextDelta {
            offset,
            message_id: id(100),
            phase: None,
            text: text.into(),
        },
        at,
    )
}

fn wire_state(session: &Session) -> Value {
    let state: crate::declarative::session::SnapshotState<'_> =
        session_projection::state(session, &session.execution, None);
    serde_json::to_value(state).unwrap()
}

#[test]
fn ready_text_counts_first_output_once_and_estimates_bytes_not_chunks() {
    for fragmented in [false, true] {
        let (mut session, _) = ready();
        assert!(wire_state(&session).get("generation_metrics").is_none());
        observe(&mut session, 100, 10, prepare("main"));
        observe(&mut session, 120, 20, prepare("child"));
        observe(
            &mut session,
            130,
            20,
            Event::AssistantReasoningDelta {
                text: "child".into(),
            },
        );
        let mut chunks = vec![output(175, 0, ""), output(250, 0, "start")];
        if fragmented {
            chunks.extend([output(400, 5, "аб"), output(750, 9, "вг")]);
        } else {
            chunks.push(output(750, 5, "абвг"));
        }
        let outcome = session.apply_text_run(run(chunks));
        assert!(outcome.shown());
        assert_eq!(&*session.transcript.entries()[0].text, "startабвг");
        assert_eq!(
            wire_state(&session)["generation_metrics"],
            json!({
                "model":{"provider":"test","model":"main"},
                "ttft_ms_sum":150, "ttft_samples":1, "live_tps":4.0
            })
        );
        assert!(session.generation.schedule());
        assert!(!session.generation.schedule());
        let now = Instant::now();
        assert!(session.generation.tick(now));
        assert!(session.generation.schedule());
        assert!(!session.generation.tick(now));
        assert!(session.generation.tick(now + Duration::from_secs(3)));
        assert!(!session.generation.schedule());
        assert!(wire_state(&session)["generation_metrics"]["live_tps"].is_null());
    }
}

#[test]
fn reconnect_does_not_invent_an_inflight_request_or_merge_sessions() {
    let (mut session, mut history) = ready();
    observe(&mut session, 10, 10, prepare("main"));
    observe(
        &mut session,
        11,
        10,
        Event::AssistantToolArgsDelta {
            call_id: "tool".into(),
            args_delta: String::new(),
        },
    );
    observe(
        &mut session,
        42,
        10,
        Event::AssistantToolArgsDelta {
            call_id: "tool".into(),
            args_delta: "{".into(),
        },
    );
    observe(&mut session, 70, 10, prepare("main"));
    session.stream_disconnected("interrupted".into());
    session.stream_connected();
    observe(&mut session, 90, 10, prepare("ignored"));
    apply_snapshot(&mut session, &mut history, snapshot("reconnected", 1, 10));
    session.apply_text_run(run(vec![output(300, 0, "resumed")]));
    let metrics = session.generation_metrics().unwrap();
    assert_eq!((metrics.ttft_ms_sum, metrics.ttft_samples), (32, 1));
    assert_eq!(metrics.live_tps, None);
    session.stream_connected();
    let mut other = snapshot("replaced", 1, 10);
    let AppServerEvent::SessionSnapshot { snapshot } = &mut other else {
        unreachable!()
    };
    snapshot.session_id = id(99);
    apply_snapshot(&mut session, &mut history, other);
    assert!(session.generation_metrics().is_none());
}

#[test]
fn public_summary_retries_and_model_switches_preserve_separate_totals() {
    let (mut session, _) = ready();
    let summary = || Event::AssistantReasoningDelta {
        text: "summary".into(),
    };
    observe(&mut session, 20, 10, prepare("first"));
    observe(&mut session, 50, 10, prepare("first"));
    observe(&mut session, 49, 10, summary());
    observe(&mut session, 100, 10, summary());
    observe(&mut session, 600, 10, summary());
    observe(
        &mut session,
        610,
        10,
        Event::ModelResponseReceived {
            finish_reason: FinishReason::Stop,
        },
    );
    observe(&mut session, 620, 10, summary());
    let first = session.generation_metrics().unwrap();
    assert_eq!(
        (first.ttft_ms_sum, first.ttft_samples, first.live_tps),
        (50, 1, None)
    );
    observe(&mut session, 650, 10, prepare("other"));
    observe(&mut session, 790, 10, summary());
    let other = session.generation_metrics().unwrap();
    assert_eq!((other.ttft_ms_sum, other.ttft_samples), (140, 1));
    observe(&mut session, 855, 10, prepare("first"));
    observe(
        &mut session,
        900,
        10,
        Event::AssistantReasoningTextDelta {
            message_id: id(99),
            offset: 0,
            text: "visible".into(),
        },
    );
    let first = session.generation_metrics().unwrap();
    assert_eq!((first.ttft_ms_sum, first.ttft_samples), (95, 2));
}

#[test]
fn burst_updates_are_coalesced_without_delaying_the_transcript() {
    use crate::ui::chat::{Chat, ChatEvent};
    use gpui_kit::{AppContext as _, WeakEntity};
    use std::{cell::Cell, rc::Rc};

    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = app.add_empty_window();
    let chat = window.update(|window, cx| {
        cx.new(|cx| {
            Chat::base(
                None,
                WeakEntity::new_invalid(),
                ready().0,
                Rc::new(|_, _, _| None),
                window,
                cx,
            )
        })
    });
    let states = Rc::new(Cell::new(0));
    let _subscription = app.update(|cx| {
        let states = states.clone();
        cx.subscribe(&chat, move |_, event: &ChatEvent, _| {
            if matches!(event, ChatEvent::SessionStateChanged(_)) {
                states.set(states.get() + 1);
            }
        })
    });
    chat.update(&mut app, |chat, cx| {
        chat.apply_batch(
            ReadyBatch::Many(vec![
                PumpItem::Event(event(prepare("main"), 100)),
                PumpItem::Event(output(200, 0, "a")),
                PumpItem::Event(output(700, 1, "b")),
            ]),
            cx,
        );
        chat.apply_batch(ReadyBatch::One(PumpItem::Event(output(1200, 2, "cd"))), cx);
        assert_eq!(&*chat.session.transcript.entries()[0].text, "abcd");
        assert_eq!(
            chat.session.generation_metrics().unwrap().live_tps,
            Some(1.)
        );
    });
    app.run_until_parked();
    app.executor().advance_clock(Duration::from_millis(499));
    app.run_until_parked();
    assert_eq!(states.get(), 0);
    app.executor().advance_clock(Duration::from_millis(1));
    app.run_until_parked();
    assert_eq!(states.get(), 1);
    chat.update(&mut app, |chat, cx| {
        chat.apply_batch(
            ReadyBatch::One(PumpItem::Event(event(
                Event::ModelResponseReceived {
                    finish_reason: FinishReason::Stop,
                },
                1300,
            ))),
            cx,
        );
        assert_eq!(chat.session.generation_metrics().unwrap().live_tps, None);
    });
    app.run_until_parked();
    app.executor().advance_clock(Duration::from_millis(500));
    app.run_until_parked();
    assert_eq!(states.get(), 2);
    app.executor().advance_clock(Duration::from_secs(5));
    app.run_until_parked();
    assert_eq!(states.get(), 2);
}
