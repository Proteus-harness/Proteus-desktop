use super::*;
use crate::agents::codex::{Item, ItemKind};
use crate::transcript::{Change, Role};
use serde_json::{Value, json};
use std::sync::Arc;

fn text(id: &str, turn: &str, content: &str) -> Event {
    Event::Delta(Delta {
        kind: DeltaKind::Text,
        id: id.into(),
        turn_id: turn.into(),
        text: content.into(),
    })
}

fn item(id: &str, turn: &str, content: &str, completed: bool) -> Event {
    Event::ItemUpsert(Item {
        id: id.into(),
        turn_id: turn.into(),
        kind: ItemKind::Assistant {
            text: content.into(),
        },
        status: if completed { "completed" } else { "inProgress" }.into(),
        timestamp_ms: Some(42),
    })
}

#[derive(Default, Debug)]
struct Work {
    calls: usize,
    // The retained prefix explicitly copied by external_delta's String build.
    // Excludes delta concatenation, allocation counts and Arc conversion copies.
    prior_prefix_bytes: usize,
}

fn apply(
    transcript: &mut Transcript,
    event: Event,
    headroom: &mut usize,
    bytes: usize,
    work: &mut Work,
) {
    let (growth, previous) = match &event {
        Event::Delta(delta) => {
            let (_, turn, id) = delta.key();
            let previous = (delta.kind != DeltaKind::ToolOutput)
                .then(|| {
                    transcript
                        .entries()
                        .iter()
                        .find(|entry| transcript.external_identity(entry.key) == Some((turn, id)))
                        .map(|entry| Arc::clone(&entry.text))
                })
                .flatten();
            (Some(delta.text.len()), previous)
        }
        _ => (None, None),
    };
    let change = match event {
        Event::ItemUpsert(item) => transcript.external_upsert(item),
        Event::Delta(delta) => transcript.external_delta(
            delta.turn_id,
            delta.id,
            delta.text,
            delta.kind == DeltaKind::Reasoning,
            delta.kind == DeltaKind::ToolOutput,
        ),
        _ => Change::None,
    };
    work.calls += 1;
    if let (Some(before), Change::Updated(index)) = (previous, change)
        && !Arc::ptr_eq(&before, &transcript.entries()[index].text)
    {
        work.prior_prefix_bytes += before.len();
    }
    if change != Change::None {
        transcript.external_trim_after_change(
            50,
            bytes,
            headroom,
            matches!(change, Change::Updated(_))
                .then_some(growth)
                .flatten(),
        );
    }
}

#[derive(Debug, PartialEq)]
struct Row<'a> {
    identity: Option<(&'a str, &'a str)>,
    key: u64,
    role: Role,
    text: &'a str,
    tool: Value,
    streaming: bool,
    time: Option<i64>,
}

fn rows(transcript: &Transcript) -> Vec<Row<'_>> {
    transcript
        .entries()
        .iter()
        .map(|entry| Row {
            identity: transcript.external_identity(entry.key),
            key: entry.key,
            role: entry.role,
            text: &entry.text,
            tool: json!(entry.tool.as_deref()),
            streaming: entry.streaming,
            time: entry.time,
        })
        .collect()
}

fn run(events: &[Event], grouped: bool, bytes: usize) -> (Transcript, Vec<String>, Work) {
    let mut transcript = Transcript::default();
    let mut headroom = 0;
    let mut work = Work::default();
    let mut barriers = vec![];
    let mut ready = events.to_vec().into_iter().peekable();
    while let Some(first) = ready.next() {
        let event = if grouped {
            coalesce(first, &mut ready, &transcript, headroom)
        } else {
            first
        };
        if !matches!(&event, Event::Delta(_)) {
            barriers.push(format!("{event:?}"));
        }
        apply(&mut transcript, event, &mut headroom, bytes, &mut work);
    }
    (transcript, barriers, work)
}

fn equivalent(events: &[Event], bytes: usize) -> (Work, Work) {
    let (expected, expected_barriers, old) = run(events, false, bytes);
    let (actual, actual_barriers, new) = run(events, true, bytes);
    assert_eq!(rows(&actual), rows(&expected));
    assert_eq!(actual_barriers, expected_barriers);
    (old, new)
}

#[test]
fn ready_deltas_copy_the_retained_prefix_once_and_keep_the_reader_snapshot() {
    let prefix = "a".repeat(64 * 1024);
    let mut events = vec![item("answer", "turn", &prefix, false)];
    events.extend((0..64).map(|_| text("answer", "turn", "я")));
    let (old, new) = equivalent(&events, 8 * 1024 * 1024);
    assert_eq!((old.calls, new.calls), (65, 2));
    assert_eq!(
        old.prior_prefix_bytes,
        64 * prefix.len() + 2 * (0..64).sum::<usize>()
    );
    assert_eq!(new.prior_prefix_bytes, prefix.len());
    let mut live = Transcript::default();
    if let Event::ItemUpsert(item) = events.remove(0) {
        live.external_upsert(item);
    }
    let reader = live.clone();
    let mut headroom = 8 * 1024 * 1024 - prefix.len() - 1024;
    let mut ready = events.into_iter().peekable();
    let merged = coalesce(ready.next().unwrap(), &mut ready, &live, headroom);
    assert!(ready.next().is_none());
    apply(
        &mut live,
        merged,
        &mut headroom,
        8 * 1024 * 1024,
        &mut Work::default(),
    );
    assert_eq!(reader.entries()[0].text.as_ref(), prefix);
    assert_eq!(reader.entries()[0].key, live.entries()[0].key);
    assert_eq!(live.entries()[0].text.len(), prefix.len() + 128);
    println!(
        "Codex ready batch: {} -> {} retained-prefix bytes; {} -> {} event folds; not FPS",
        old.prior_prefix_bytes,
        new.prior_prefix_bytes,
        old.calls - 1,
        new.calls - 1
    );
}

#[test]
fn byte_cap_keeps_per_event_utf8_discard_and_later_ascii_fill() {
    let cap = 128 * 1024;
    for spare in 0..8 {
        for chunks in [
            vec!["я", "x", "😀", "!"],
            vec!["😀", "a", "b", "é"],
            vec!["", "e\u{301}", "x", ""],
        ] {
            let mut events = vec![item("a", "t", &"p".repeat(cap - spare), false)];
            events.extend(chunks.into_iter().map(|part| text("a", "t", part)));
            equivalent(&events, 8 * 1024 * 1024);
        }
    }
    let events = vec![
        item("a", "t", &"p".repeat(cap - 1), false),
        text("a", "t", "я"),
        text("a", "t", "x"),
    ];
    let (actual, _, _) = run(&events, true, 8 * 1024 * 1024);
    assert!(actual.entries()[0].text.ends_with('x'));
    assert_eq!(actual.entries()[0].text.len(), cap);
}

#[test]
fn identities_kinds_and_lifecycle_events_remain_ordered_barriers() {
    let mut events = vec![
        item("a", "t", "seed", false),
        text("a", "t", "1"),
        text("a", "t", "2"),
    ];
    for barrier in [
        text("b", "t", "different item"),
        text("a", "other turn", "different turn"),
        Event::Delta(Delta {
            kind: DeltaKind::Reasoning,
            id: "a".into(),
            turn_id: "t".into(),
            text: "reason".into(),
        }),
        Event::Delta(Delta {
            kind: DeltaKind::ToolOutput,
            id: "a".into(),
            turn_id: "t".into(),
            text: "no tool".into(),
        }),
        Event::TurnStarted { id: "t".into() },
        Event::Usage(json!({"tokens": 1})),
        Event::Plan(json!(["step"])),
        Event::PendingRequest {
            id: json!(1),
            method: "approve".into(),
            params: json!({}),
        },
        Event::RequestResolved { id: json!(1) },
        Event::SubscriptionSuspended,
        Event::ResyncStarted,
        Event::Resynced {
            current_turn: None,
            history: vec![],
        },
        Event::TurnCompleted {
            id: "t".into(),
            status: "completed".into(),
            error: None,
        },
        Event::Disconnected("fixture".into()),
    ] {
        events.push(barrier);
        events.extend([text("a", "t", "a"), text("a", "t", "b")]);
    }
    events.extend([
        item("a", "t", "canonical", true),
        text("a", "t", "stale"),
        text("a", "t", "late"),
    ]);
    equivalent(&events, 8 * 1024 * 1024);
    let (actual, _, _) = run(&events, true, 8 * 1024 * 1024);
    assert_eq!(actual.entries()[0].text.as_ref(), "canonical");
    assert!(!actual.entries()[0].streaming);
}

#[test]
fn absent_rows_and_large_first_delta_keep_creation_semantics() {
    for first in [String::new(), "a".into(), "a".repeat(128 * 1024 + 37)] {
        equivalent(
            &[
                text("new", "t", &first),
                text("new", "t", "я"),
                text("new", "t", "x"),
            ],
            8 * 1024 * 1024,
        );
    }
    let (actual, _, _) = run(
        &[text("new", "t", ""), text("new", "t", "")],
        true,
        8 * 1024 * 1024,
    );
    assert_eq!(actual.entries().len(), 1);
    assert_eq!(actual.entries()[0].role, Role::Assistant);
}

#[test]
fn byte_eviction_reasoning_and_tool_snapshots_match_sequential_folding() {
    let mut events = vec![];
    for index in 0..80 {
        let id = format!("item-{index}");
        events.push(match index % 3 {
            0 => item(&id, "t", &"prefix".repeat(20), false),
            1 => Event::ItemUpsert(Item {
                id: id.clone(),
                turn_id: "t".into(),
                kind: ItemKind::Reasoning {
                    text: "thought".into(),
                },
                status: "inProgress".into(),
                timestamp_ms: None,
            }),
            _ => Event::ItemUpsert(Item {
                id: id.clone(),
                turn_id: "t".into(),
                kind: ItemKind::Tool {
                    name: "tool".into(),
                    input: json!({"nested": [1, 2, 3]}),
                    output: "out".into(),
                },
                status: "running".into(),
                timestamp_ms: None,
            }),
        });
        for piece in ["", "a", "β", "😀", "longer chunk", "tail"] {
            events.push(match index % 3 {
                0 => text(&id, "t", piece),
                1 => Event::Delta(Delta {
                    kind: DeltaKind::Reasoning,
                    id: id.clone(),
                    turn_id: "t".into(),
                    text: piece.into(),
                }),
                _ => Event::Delta(Delta {
                    kind: DeltaKind::ToolOutput,
                    id: id.clone(),
                    turn_id: "t".into(),
                    text: piece.into(),
                }),
            });
        }
    }
    for budget in [0, 512, 1024, 4096, 8 * 1024 * 1024] {
        equivalent(&events, budget);
    }
}
