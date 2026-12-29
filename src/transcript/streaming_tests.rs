use super::{AppTranscriptMessage, Change, Event, Role, Transcript};
use crate::agents::codex::{Item, ItemKind};
use proteus_contracts::domain::ToolCall;
use uuid::Uuid;

fn message(id: u128, streaming: bool) -> AppTranscriptMessage {
    AppTranscriptMessage {
        timestamp_ms: None,
        message_id: Some(Uuid::from_u128(id)),
        phase: None,
        role: "assistant".into(),
        text: format!("row {id}"),
        images: Vec::new(),
        tool: None,
        subagent: None,
        turn_metrics: None,
        streaming,
    }
}

fn active(transcript: &Transcript) -> Vec<usize> {
    let active: Vec<_> = transcript
        .entries()
        .iter()
        .enumerate()
        .filter_map(|(i, row)| row.streaming.then_some(i))
        .collect();
    assert_eq!(transcript.has_streaming_rows(), !active.is_empty());
    active
}

#[test]
fn untracked_streams_can_leave_only_settled_rows() {
    let mut transcript = Transcript::default();
    transcript.reset(vec![message(1, true), message(2, true), message(3, false)]);
    assert_eq!(active(&transcript), [0, 1]);
    transcript.remove(0..2);
    assert!(matches!(transcript.streaming, super::Streaming::Untracked));
    assert_eq!(transcript.entries().len(), 1);
    assert!(active(&transcript).is_empty());
}

fn request(transcript: &mut Transcript) {
    assert_eq!(
        transcript.apply_runtime_owned(
            Uuid::nil(),
            Event::ToolCallRequested {
                call: ToolCall::new("call", "read_file", serde_json::Value::Null),
                parent_call_id: None,
            },
        ),
        Change::Pushed,
    );
    assert!(active(transcript).is_empty());
}

#[test]
fn snapshot_streams_can_overlap_and_late_answer_updates_can_reopen_an_old_row() {
    let mut t = Transcript::default();
    t.reset(vec![message(1, true), message(2, false), message(3, true)]);
    assert_eq!(active(&t), [0, 2]);
    request(&mut t);
    assert_eq!(
        t.apply_runtime_owned(
            Uuid::nil(),
            Event::AssistantTextDelta {
                message_id: Uuid::from_u128(1),
                phase: None,
                offset: 5,
                text: " resumed".into(),
            },
        ),
        Change::Updated(0),
    );
    assert_eq!(active(&t), [0]);
    request(&mut t);
    assert_eq!(t.entries()[0].text.as_ref(), "row 1 resumed");
    t.replace_snapshot(vec![message(2, false), message(1, true)]);
    assert_eq!(active(&t), [1]);
    request(&mut t);
}

#[test]
fn paging_insertions_and_evictions_keep_a_single_active_row_at_its_new_index() {
    let mut t = Transcript::default();
    t.reset(vec![message(1, false), message(2, true), message(3, false)]);
    t.prepend(vec![message(4, false), message(5, false)]);
    t.remove(1..3);
    assert_eq!(active(&t), [1]);
    t.append_page(vec![message(6, false)], &Transcript::default());
    assert_eq!(active(&t), [1]);
    request(&mut t);

    t.prepend_archive_page(vec![message(7, true)]);
    assert_eq!(active(&t), [0]);
    t.remove(0..1);
    assert!(active(&t).is_empty());
    t.append_page(vec![message(8, true)], &Transcript::default());
    assert_eq!(active(&t), [5]);
    request(&mut t);
}

#[test]
fn appending_live_rows_to_independent_windows_does_not_copy_streaming_authority() {
    let mut live = Transcript::default();
    live.reset(vec![message(1, false), message(2, true), message(3, false)]);
    for keep in 1..=3 {
        let mut archive = live.empty_window();
        archive.prepend(vec![message(4, true), message(5, false)]);
        archive.complete_history_window(&live, keep);
        let expected = if keep == 1 { vec![0] } else { vec![0, 3] };
        assert_eq!(active(&archive), expected);
        request(&mut archive);
        assert_eq!(active(&live), [1]);

        let mut archive = live.empty_window();
        archive.prepend(vec![message(6, false)]);
        for row in live.entries() {
            archive.append_known(std::slice::from_ref(row));
        }
        assert_eq!(active(&archive), [2]);
        request(&mut archive);
    }
}

#[test]
fn active_row_presence_tracks_single_and_untracked_windows() {
    let mut t = Transcript::default();
    assert!(!t.has_streaming_rows());
    t.reset(vec![message(1, false), message(2, true), message(3, false)]);
    assert!(t.has_streaming_rows());
    t.prepend(vec![message(4, false)]);
    t.remove(0..1);
    assert_eq!(t.has_streaming_rows(), !active(&t).is_empty());
    t.remove(1..2);
    assert!(!t.has_streaming_rows());

    t.reset(vec![message(1, true), message(2, false), message(3, true)]);
    assert!(t.has_streaming_rows());
    t.set_streaming(0, false);
    assert!(t.has_streaming_rows());
    t.set_streaming(2, false);
    assert!(!t.has_streaming_rows());
}

fn item(id: &str, streaming: bool) -> Item {
    Item {
        id: id.into(),
        turn_id: "fixture".into(),
        status: if streaming { "inProgress" } else { "completed" }.into(),
        timestamp_ms: None,
        kind: ItemKind::Assistant { text: id.into() },
    }
}

#[test]
fn opaque_history_rotation_remaps_both_sides_without_settling_an_incoming_item() {
    for old_live in [false, true] {
        let mut t = Transcript::default();
        t.external_upsert(item("old", old_live));
        t.external_upsert(item("tail", false));
        t.external_prepend(vec![item("before", !old_live)]);
        assert_eq!(active(&t), [usize::from(old_live)]);
        request(&mut t);
    }
    let mut t = Transcript::default();
    t.external_upsert(item("a", true));
    t.external_upsert(item("a", false));
    t.external_prepend(vec![item("b", true)]);
    t.external_remove("fixture", "a");
    assert_eq!(active(&t), [0]);
    request(&mut t);
}

#[test]
fn late_reasoning_insertion_clears_old_streams_and_preserves_the_inserted_one() {
    let mut t = Transcript::default();
    t.reset(vec![message(1, true), message(2, true)]);
    assert_eq!(
        t.reasoning_text(Uuid::from_u128(1), Some(0), "да"),
        Change::Spliced {
            start: 0,
            removed: 0,
            inserted: 1
        },
    );
    assert_eq!(active(&t), [0]);
    assert_eq!(t.entries()[0].role, Role::Reasoning);
    request(&mut t);
    assert_eq!(
        t.reasoning_text(Uuid::from_u128(1), Some(4), " ещё"),
        Change::Updated(0),
    );
    assert_eq!(active(&t), [0]);
    assert_eq!(
        t.reasoning_text(Uuid::from_u128(1), None, "  "),
        Change::Spliced {
            start: 0,
            removed: 1,
            inserted: 0
        },
    );
    request(&mut t);
}
