use super::*;
use crate::agents::codex::{Item, ItemKind};
use proteus_contracts::domain::ToolCall;
use uuid::Uuid;

fn caption(transcript: &Transcript) -> Option<(&str, &str)> {
    let actual = transcript.latest_running_tool();
    let oracle = transcript
        .entries()
        .iter()
        .rev()
        .filter_map(|row| Some((row.key, row.tool.as_deref()?)))
        .find(|(_, tool)| matches!(tool.status.as_str(), "running" | "approved"));
    assert!(match (actual, oracle) {
        (None, None) => true,
        (Some((ka, actual)), Some((ke, expected))) => ka == ke && std::ptr::eq(actual, expected),
        _ => false,
    });
    actual.map(|(_, tool)| (tool.call_id.as_str(), tool.status.as_str()))
}

fn request(id: &str) -> Event {
    Event::ToolCallRequested {
        call: ToolCall::new(id, "read_file", Value::Null),
        parent_call_id: None,
    }
}

fn finish(id: &str) -> Event {
    Event::ToolFinished {
        result: ToolResult::ok(id.to_owned(), "sample".to_owned()),
    }
}

fn row(role: &str, id: Option<Uuid>, tool: Option<(&str, &str)>) -> AppTranscriptMessage {
    AppTranscriptMessage {
        timestamp_ms: None,
        message_id: id,
        phase: None,
        role: role.into(),
        text: "text".into(),
        images: Vec::new(),
        tool: tool.map(|(id, status)| AppTranscriptTool {
            parent_call_id: None,
            terminal: None,
            call_id: id.into(),
            name: "read_file".into(),
            args: Value::Null,
            effective_args: None,
            status: status.into(),
            result: None,
            metadata: Value::Null,
        }),
        subagent: None,
        turn_metrics: None,
        streaming: false,
    }
}

#[test]
fn prose_keeps_the_current_status_without_rescanning_settled_tools() {
    let mut transcript = Transcript::default();
    let root = Uuid::from_u128(1);
    let message = Uuid::from_u128(2);
    let child = Uuid::from_u128(3);
    transcript.set_root_thread(Some(root));
    assert_eq!(caption(&transcript), None);

    transcript.apply_runtime_owned(root, request("one"));
    transcript.apply_runtime_owned(root, request("two"));
    assert_eq!(caption(&transcript), Some(("two", "running")));
    transcript.apply_runtime_owned(
        root,
        Event::ApprovalRequested {
            call_id: "two".into(),
            reason: "test".into(),
        },
    );
    assert_eq!(caption(&transcript), Some(("one", "running")));
    transcript.apply_runtime_owned(
        root,
        Event::ApprovalResolved {
            call_id: "two".into(),
            approved: true,
        },
    );
    assert_eq!(caption(&transcript), Some(("two", "approved")));
    transcript.apply_runtime_owned(root, finish("one"));
    assert_eq!(caption(&transcript), Some(("two", "approved")));
    transcript.apply_runtime_owned(root, finish("two"));
    assert_eq!(caption(&transcript), None);

    transcript.apply_runtime_owned(
        root,
        Event::SubagentStarted {
            child_thread_id: child,
            role: "test".into(),
            description: None,
        },
    );
    transcript.apply_runtime_owned(child, request("nested"));
    for offset in 0..128 {
        transcript.apply_runtime_owned(
            root,
            Event::AssistantTextDelta {
                message_id: message,
                phase: None,
                offset,
                text: "x".into(),
            },
        );
        assert_eq!(transcript.running_tool.get(), RunningTool::Known(None));
        assert_eq!(caption(&transcript), None);
    }
}

#[test]
fn earlier_insertions_replacements_and_page_windows_recompute_the_newest_row() {
    let answer = Uuid::from_u128(3);
    let root = Uuid::from_u128(1);
    let mut transcript = Transcript::default();
    transcript.reset(vec![
        row("assistant", Some(answer), None),
        row("system", None, Some(("later", "running"))),
    ]);
    assert_eq!(caption(&transcript), Some(("later", "running")));
    transcript.apply_runtime_owned(
        root,
        Event::AssistantReasoningMessageCompleted {
            message_id: answer,
            text: "late reasoning".into(),
        },
    );
    assert_eq!(caption(&transcript), Some(("later", "running")));
    assert_eq!(transcript.running_tool.get(), RunningTool::Known(Some(2)));

    let mut window = transcript.empty_window();
    window.reset(vec![row("system", None, Some(("early", "approved")))]);
    assert_eq!(caption(&window), Some(("early", "approved")));
    window.complete_history_window(&transcript, 3);
    assert_eq!(caption(&window), Some(("later", "running")));
    window.remove(3..4);
    assert_eq!(caption(&window), Some(("early", "approved")));
    window.append_known(&transcript.entries()[2..]);
    assert_eq!(caption(&window), Some(("later", "running")));
    window.prepend(vec![row("system", None, Some(("oldest", "running")))]);
    assert_eq!(caption(&window), Some(("later", "running")));
    window.append_page(
        vec![row("system", None, Some(("newest", "approved")))],
        &transcript,
    );
    assert_eq!(caption(&window), Some(("newest", "approved")));
    window.replace_snapshot(vec![row("assistant", Some(answer), None)]);
    assert_eq!(caption(&window), None);
    assert_eq!(caption(&transcript), Some(("later", "running")));
}

fn opaque(id: &str, kind: ItemKind, status: &str) -> Item {
    Item {
        id: id.into(),
        turn_id: "turn".into(),
        kind,
        status: status.into(),
        timestamp_ms: None,
    }
}

fn tool() -> ItemKind {
    ItemKind::Tool {
        name: "read_file".into(),
        input: Value::Null,
        output: String::new(),
    }
}

#[test]
fn opaque_upserts_rotations_and_removal_do_not_keep_a_stale_tool() {
    let mut transcript = Transcript::default();
    transcript.external_upsert(opaque("tail", tool(), "inProgress"));
    assert_eq!(caption(&transcript), Some(("tail", "running")));
    transcript.external_prepend(vec![opaque("head", tool(), "inProgress")]);
    assert_eq!(caption(&transcript), Some(("tail", "running")));
    transcript.external_upsert(opaque(
        "tail",
        ItemKind::Assistant {
            text: "replacement".into(),
        },
        "completed",
    ));
    assert_eq!(caption(&transcript), Some(("head", "running")));
    transcript.external_delta("turn", "head", "some output".into(), false, true);
    assert_eq!(caption(&transcript), Some(("head", "running")));
    transcript.external_remove("turn", "head");
    assert_eq!(caption(&transcript), None);
    transcript.external_upsert(opaque("new", tool(), "failed"));
    assert_eq!(caption(&transcript), None);
}
