use super::Session;
use crate::declarative::{protocol::Outgoing, session::Update};
use crate::transcript::{Change, Role};
use crate::ui::chats::session_projection;
use proteus_contracts::app_protocol::{AppTranscriptSubagent, AppTranscriptTool};
use proteus_contracts::domain::{Event, ToolCall, ToolResult};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

/// The public JSON shape before payloads became shared. Borrowing here keeps
/// the oracle independent of the new serializer without copying test data.
#[derive(Serialize)]
struct LegacyEntry<'a> {
    role: &'static str,
    tool: Option<&'a AppTranscriptTool>,
    subagent: Option<&'a AppTranscriptSubagent>,
}

fn legacy_entries(session: &Session) -> Vec<LegacyEntry<'_>> {
    session
        .transcript
        .entries()
        .iter()
        .map(|entry| LegacyEntry {
            role: match entry.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Reasoning => "reasoning",
                Role::System => "system",
            },
            tool: entry.tool.as_deref(),
            subagent: entry.subagent.as_deref(),
        })
        .collect()
}

#[test]
fn session_projection_shares_tool_payloads_and_preserves_wire_bytes() {
    let root = Uuid::from_u128(1);
    let mut session = Session::new("synthetic".into());
    session
        .transcript
        .push_user(None, "not part of projection", vec![]);
    session.transcript.apply_runtime(
        root,
        &Event::ToolCallRequested {
            parent_call_id: None,
            call: ToolCall::new(
                "call",
                "read_many_files",
                json!({"paths": ["/папка/quoted\"\n.txt"], "large": "args 🦀".repeat(32768)}),
            ),
        },
    );
    session.transcript.apply_runtime(
        root,
        &Event::ToolFinished {
            result: ToolResult::ok("call".into(), "output\n\t🦀".repeat(32768))
                .with_metadata(json!({"nested": [{"field": "metadata".repeat(32768)}]})),
        },
    );
    let projected = session_projection::entries(&session, 0..2);
    assert_eq!(
        serde_json::to_vec(&projected).unwrap(),
        serde_json::to_vec(&legacy_entries(&session)).unwrap(),
    );
    assert!(projected[0].tool.is_none());
    assert!(Arc::ptr_eq(
        projected[1].tool.as_ref().unwrap(),
        session.transcript.entries()[1].tool.as_ref().unwrap(),
    ));

    let update = session_projection::changed(&session, Change::Updated(1)).unwrap();
    let session_dir = std::path::Path::new("synthetic");
    let wire = Outgoing::SessionUpdate {
        context: "window",
        session_dir,
        update: &update,
    };
    let before = serde_json::to_vec(&wire).unwrap();
    for index in 0..8 {
        let subscriber = wire.clone();
        let Outgoing::SessionUpdate {
            context,
            session_dir: directory,
            update: shared,
        } = &subscriber
        else {
            panic!("expected session update");
        };
        assert_eq!(*context, "window");
        assert!(std::ptr::eq(*directory, session_dir));
        assert!(std::ptr::eq(*shared, &update));
        let Update::Entries { entries, .. } = shared else {
            panic!("expected entries update");
        };
        assert!(Arc::ptr_eq(
            entries[0].tool.as_ref().unwrap(),
            session.transcript.entries()[1].tool.as_ref().unwrap(),
        ));
        // The other clones borrow the same complete serialization input.
        if index == 0 {
            assert_eq!(serde_json::to_vec(&subscriber).unwrap(), before);
        }
    }
}

#[test]
fn selected_tool_projection_preserves_indices_without_unrelated_payloads() {
    let root = Uuid::from_u128(1);
    let mut session = Session::new("synthetic".into());
    session.transcript.push_user(None, "First turn", vec![]);
    for (id, name) in [("other", "tools/update_plan"), ("plan", "update_plan")] {
        session.transcript.apply_runtime(
            root,
            &Event::ToolCallRequested {
                parent_call_id: None,
                call: ToolCall::new(id, name, json!({"plan": []})),
            },
        );
        session.transcript.apply_runtime(
            root,
            &Event::ToolFinished {
                result: ToolResult::ok(id.into(), "large output".repeat(1024))
                    .with_metadata(json!({"large": "metadata".repeat(1024)})),
            },
        );
    }
    session.transcript.push_user(None, "Next turn", vec![]);
    let names = vec!["update_plan".into()];
    let expected_input = proteus_contracts::app_protocol::AppToolState::from(
        session.transcript.entries()[2].tool.as_deref().unwrap(),
    );
    let entries = serde_json::to_value(session_projection::tool_entries(&session, &names)).unwrap();
    let expected = json!([
        {"role": "user"},
        null,
        {"role": "system", "tool": expected_input},
        {"role": "user"}
    ]);
    assert_eq!(entries, expected);

    let update = session_projection::changed(
        &session,
        Change::Spliced {
            start: 1,
            removed: 4,
            inserted: 2,
        },
    )
    .unwrap();
    for index in [1, 2] {
        let single = session_projection::changed(&session, Change::Updated(index)).unwrap();
        assert_eq!(
            serde_json::to_value(single.only_tools(&names).unwrap()).unwrap(),
            json!({"type": "entries", "start": index, "removed": 1,
                   "entries": [expected[index]]})
        );
    }
    let wire = serde_json::to_value(update.only_tools(&names).unwrap()).unwrap();
    assert_eq!(
        wire,
        json!({"type": "entries", "start": 1, "removed": 4,
        "entries": [null, expected[2]]})
    );
}

#[test]
fn session_projection_keeps_a_captured_tool_unchanged_after_live_completion() {
    let root = Uuid::from_u128(1);
    let mut session = Session::new("synthetic".into());
    session.transcript.apply_runtime(
        root,
        &Event::ToolCallRequested {
            parent_call_id: None,
            call: ToolCall::new("call", "read_file", json!({"path": "a"})),
        },
    );
    let captured = session_projection::entries(&session, 0..1);
    let before = serde_json::to_vec(&captured).unwrap();
    assert_eq!(
        session.transcript.apply_runtime(
            root,
            &Event::ToolCallResolved {
                call: ToolCall::new("call", "read_file", json!({"path": "/resolved/a"})),
            },
        ),
        Change::Updated(0),
    );
    let resolved = session_projection::entries(&session, 0..1);
    session.transcript.apply_runtime(
        root,
        &Event::ToolFinished {
            result: ToolResult::error("call".into(), "failed result")
                .with_metadata(json!({"reason": "synthetic"})),
        },
    );
    let live = session_projection::entries(&session, 0..1);
    assert_eq!(serde_json::to_vec(&captured).unwrap(), before);
    assert!(captured[0].tool.as_ref().unwrap().effective_args.is_none());
    assert!(captured[0].tool.as_ref().unwrap().result.is_none());
    assert_eq!(resolved[0].tool.as_ref().unwrap().status, "running");
    assert_eq!(
        resolved[0].tool.as_ref().unwrap().effective_args,
        Some(json!({"path": "/resolved/a"})),
    );
    let final_tool = live[0].tool.as_ref().unwrap();
    assert_eq!(final_tool.status, "failed");
    assert_eq!(final_tool.result.as_deref(), Some("failed result"));
    assert!(!Arc::ptr_eq(captured[0].tool.as_ref().unwrap(), final_tool));
    assert!(!Arc::ptr_eq(resolved[0].tool.as_ref().unwrap(), final_tool));
    assert_eq!(
        serde_json::to_vec(&live).unwrap(),
        serde_json::to_vec(&legacy_entries(&session)).unwrap(),
    );
}

#[test]
fn session_projection_keeps_nested_child_tools_and_text_updates_separate() {
    let root = Uuid::from_u128(1);
    let child = Uuid::from_u128(2);
    let mut session = Session::new("synthetic".into());
    session.transcript.apply_runtime(
        root,
        &Event::SubagentStarted {
            role: "explorer".into(),
            description: Some("synthetic child".into()),
            child_thread_id: child,
        },
    );
    for n in 0..64 {
        session.transcript.apply_runtime(
            child,
            &Event::ToolCallRequested {
                parent_call_id: None,
                call: ToolCall::new(format!("child-{n}"), "read_file", json!({"path": n})),
            },
        );
    }
    let captured = session_projection::entries(&session, 0..1);
    let captured_child = captured[0].subagent.as_ref().unwrap();
    assert!(Arc::ptr_eq(
        captured_child,
        session.transcript.entries()[0].subagent.as_ref().unwrap(),
    ));
    let before = serde_json::to_vec(&captured).unwrap();
    assert_eq!(
        before,
        serde_json::to_vec(&legacy_entries(&session)).unwrap()
    );
    let subscriber = captured.clone();
    assert!(Arc::ptr_eq(
        captured_child,
        subscriber[0].subagent.as_ref().unwrap(),
    ));
    session.transcript.apply_runtime(
        child,
        &Event::ToolFinished {
            result: ToolResult::ok("child-63".into(), "complete child output"),
        },
    );
    assert_eq!(serde_json::to_vec(&captured).unwrap(), before);
    assert_eq!(captured_child.tools[63].status, "running");
    let current = session_projection::entries(&session, 0..1);
    assert_eq!(
        current[0].subagent.as_ref().unwrap().tools[63].status,
        "done"
    );
    assert!(!Arc::ptr_eq(
        captured_child,
        current[0].subagent.as_ref().unwrap(),
    ));
    assert!(session_projection::changed(&session, Change::None).is_none());
    session.transcript.push_user(None, "plain text", vec![]);
    assert!(session_projection::changed(&session, Change::Updated(1)).is_none());
    session.key = proteus_tabs::ChatKey::Codex("foreign".into());
    assert!(
        session_projection::entries(&session, 0..session.transcript.entries().len()).is_empty()
    );
    assert!(session_projection::changed(&session, Change::Updated(0)).is_none());
}
