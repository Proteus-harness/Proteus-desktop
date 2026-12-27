use super::*;
use std::future::Future;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::task::{Context, Poll, Wake, Waker};

#[test]
fn initial_snapshot_batch_is_bounded_and_never_consumes_or_reorders_overflow() {
    let (send, receive) = async_channel::unbounded();
    for number in 0..300 {
        assert!(
            send.try_send(PumpItem::Event(Box::new(
                AppServerEvent::UserMessageSubmitted {
                    text: number.to_string(),
                    images: Vec::new(),
                },
            )))
            .is_ok()
        );
    }
    let mut seen = 0;
    for expected in [256, 44, 0] {
        let before = seen;
        initial_batch(&receive).for_each(|item| {
            let BatchItem::Barrier(PumpItem::Event(event)) = item else {
                panic!("expected event")
            };
            let AppServerEvent::UserMessageSubmitted { text, .. } = *event else {
                panic!("expected message")
            };
            assert_eq!(text, seen.to_string());
            seen += 1;
        });
        assert_eq!(seen - before, expected);
    }
}

#[test]
fn ready_batches_leave_overflow_in_fifo_order_including_barriers() {
    let (send, receive) = async_channel::unbounded();
    let mut expected = Vec::new();
    for index in 0..MAX_READY_EVENTS * 2 + 3 {
        let item = match index {
            value if value == MAX_READY_EVENTS - 1 => PumpItem::Disconnected("offline".into()),
            value if value == MAX_READY_EVENTS => PumpItem::Connected,
            value if value == MAX_READY_EVENTS + 1 => {
                PumpItem::Event(Box::new(snapshot("second", 0, 10)))
            }
            value if value == MAX_READY_EVENTS * 2 => {
                PumpItem::Event(Box::new(AppServerEvent::Shutdown))
            }
            _ => PumpItem::Event(text(index as u64 + 11)),
        };
        expected.push(wire(&item));
        assert!(send.try_send(item).is_ok());
    }
    drop(send);
    let first = receive.try_recv().unwrap();
    let first = ready_batch(first, &receive);
    assert_eq!(receive.len(), MAX_READY_EVENTS + 3);
    let mut actual = Vec::new();
    let mut lengths = Vec::new();
    let mut current = Some(first);
    while let Some(batch) = current.take() {
        let before = actual.len();
        batch.for_each(|item| match item {
            BatchItem::Text(run) => actual.extend(
                run.into_events()
                    .iter()
                    .map(|event| serde_json::to_value(event).unwrap()),
            ),
            BatchItem::Barrier(item) => actual.push(wire(&item)),
        });
        lengths.push(actual.len() - before);
        current = receive
            .try_recv()
            .ok()
            .map(|first| ready_batch(first, &receive));
    }
    assert_eq!(lengths, [MAX_READY_EVENTS, MAX_READY_EVENTS, 3]);
    assert_eq!(actual, expected);
}

#[test]
fn tool_result_bodies_share_the_soft_budget_without_splitting_or_dropping() {
    use proteus_contracts::domain::ToolContent;

    let (send, receive) = async_channel::unbounded();
    let body = MAX_READY_TEXT_BYTES * 3 / 4;
    for (seq, result) in [
        (11, ToolResult::ok("plain".into(), "x".repeat(body))),
        (12, ToolResult::error("failure".into(), "y".repeat(body))),
        (
            13,
            ToolResult::ok("structured".into(), "").with_content(vec![
                ToolContent::Text {
                    text: "г".repeat(body / 2),
                },
                ToolContent::Json {
                    value: json!("🦀".repeat(body / 4)),
                },
            ]),
        ),
    ] {
        assert!(
            send.try_send(PumpItem::Event(event(Event::ToolFinished { result }, seq)))
                .is_ok()
        );
    }
    assert!(send.try_send(PumpItem::Event(text(14))).is_ok());
    let mut sequences = Vec::new();
    let mut lengths = Vec::new();
    while let Ok(first) = receive.try_recv() {
        let count = sequences.len();
        ready_batch(first, &receive).for_each(|item| {
            let events = match item {
                BatchItem::Barrier(PumpItem::Event(event)) => vec![event],
                BatchItem::Text(run) => run.into_events(),
                _ => panic!("unexpected event"),
            };
            for event in events {
                let AppServerEvent::Runtime { envelope } = *event else {
                    unreachable!()
                };
                sequences.push(envelope.seq);
                if let Event::ToolFinished { result } = &envelope.event {
                    let size = result.text_or_status().len();
                    let expected = if envelope.seq == 13 {
                        2 * body + 3
                    } else {
                        body
                    };
                    assert_eq!(size, expected);
                }
            }
        });
        lengths.push(sequences.len() - count);
    }
    assert_eq!(sequences, [11, 12, 13, 14]);
    // The second atomic event can cross the soft limit. A first oversized
    // result must not also dequeue the later text.
    assert_eq!(lengths, [2, 1, 1]);
}

#[test]
fn partial_batch_returns_without_waiting_for_the_budget() {
    let (send, receive) = async_channel::unbounded();
    let batch = ready_batch(PumpItem::Connected, &receive);
    assert!(matches!(batch, ReadyBatch::One(PumpItem::Connected)));
    assert!(!receive.is_closed());
    assert!(
        send.try_send(PumpItem::Disconnected("later".into()))
            .is_ok()
    );
    assert_eq!(
        wire(&receive.try_recv().unwrap()),
        json!({"connection":"disconnected", "error":"later"})
    );
}

#[test]
fn text_reducer_matches_unbatched_oracle_across_ready_limits() {
    let (send, receive) = async_channel::unbounded();
    let mut source = String::new();
    for index in 0..MAX_READY_EVENTS * 2 + 3 {
        let offset = if index == MAX_READY_EVENTS - 1 {
            8
        } else {
            source.len()
        };
        source.truncate(offset);
        source.push_str("🦀");
        assert!(
            send.try_send(PumpItem::Event(event(
                Event::AssistantTextDelta {
                    offset,
                    message_id: id(100),
                    phase: None,
                    text: "🦀".into(),
                },
                index as u64 + 11
            )))
            .is_ok()
        );
    }
    let (mut actual, _) = ready();
    let (mut expected, _) = ready();
    while let Ok(first) = receive.try_recv() {
        ready_batch(first, &receive).for_each(|item| {
            let BatchItem::Text(run) = item else {
                panic!("text-only fixture")
            };
            let events = run.clone().into_events();
            let (changes, _) = oracle(&mut expected, &events);
            assert_eq!(
                actual
                    .apply_text_run(run)
                    .event_changes()
                    .collect::<Vec<_>>(),
                changes
            );
            assert_eq!(observed_rows(&actual), observed_rows(&expected));
        });
    }
    assert_eq!(&*actual.transcript.entries()[0].text, source);
}

struct WakeCount(AtomicUsize);
impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn every_batch_yield_returns_pending_once_and_requeues_itself() {
    let count = Arc::new(WakeCount(AtomicUsize::new(0)));
    let waker = Waker::from(count.clone());
    let mut cx = Context::from_waker(&waker);
    for expected in 1..=3 {
        let mut yielding = Box::pin(yield_after_batch());
        assert_eq!(yielding.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(count.0.load(Ordering::Relaxed), expected);
        assert_eq!(yielding.as_mut().poll(&mut cx), Poll::Ready(()));
        assert_eq!(count.0.load(Ordering::Relaxed), expected);
    }
}
