use proteus_contracts::domain::{ToolCall, ToolCallSurface};
use serde_json::json;
use uuid::Uuid;

use super::*;

const ROOT: ThreadId = Uuid::from_u128(71);
const CHILD: ThreadId = Uuid::from_u128(72);
const FOREIGN: ThreadId = Uuid::from_u128(74);

fn child_started() -> Event {
    Event::SubagentStarted {
        role: "fixture".into(),
        description: None,
        child_thread_id: CHILD,
    }
}

fn assert_projection(left: &Transcript, right: &Transcript) {
    assert_eq!(left.entries().len(), right.entries().len());
    for (left, right) in left.entries().iter().zip(right.entries()) {
        assert_eq!(
            (
                left.key,
                left.message_id,
                left.role,
                left.text.as_ref(),
                &left.images,
                left.streaming,
                left.time,
            ),
            (
                right.key,
                right.message_id,
                right.role,
                right.text.as_ref(),
                &right.images,
                right.streaming,
                right.time,
            ),
        );
        assert_eq!(
            serde_json::to_value(left.tool.as_deref()).unwrap(),
            serde_json::to_value(right.tool.as_deref()).unwrap(),
        );
        assert_eq!(
            serde_json::to_value(left.subagent.as_deref()).unwrap(),
            serde_json::to_value(right.subagent.as_deref()).unwrap(),
        );
    }
}

fn tool(transcript: &Transcript, nested: bool) -> &AppTranscriptTool {
    if nested {
        &transcript.entries()[0].subagent.as_ref().unwrap().tools[0]
    } else {
        transcript.entries()[0].tool.as_deref().unwrap()
    }
}

#[test]
fn owned_calls_match_borrowed_projection_for_routing_and_arbitrary_arguments() {
    for args in [
        Value::Null,
        json!(false),
        json!(12.5),
        json!("not an argument object {"),
        json!([null, "escaped\"\n🦀", {"nested": [1, 2]}]),
        json!({"body": "content\n🦀".repeat(16_384), "enabled": true}),
    ] {
        let mut borrowed = Transcript::default();
        let mut owned = Transcript::default();
        borrowed.set_root_thread(Some(ROOT));
        owned.set_root_thread(Some(ROOT));
        let call = |id, name| {
            ToolCall::new(id, name, args.clone())
                .with_surface(ToolCallSurface::Freeform)
                .with_raw_arguments("malformed { original provider payload")
        };
        for (thread, event, expected) in [
            (
                ROOT,
                Event::AssistantTextDelta {
                    message_id: Uuid::from_u128(73),
                    offset: 0,
                    phase: None,
                    text: "streaming".into(),
                },
                Change::Pushed,
            ),
            (
                ROOT,
                Event::ToolCallRequested {
                    parent_call_id: None,
                    call: call("same", "root"),
                },
                Change::Pushed,
            ),
            (ROOT, child_started(), Change::Pushed),
            (
                CHILD,
                Event::ToolCallRequested {
                    parent_call_id: None,
                    call: call("same", "child"),
                },
                Change::Updated(2),
            ),
            (
                CHILD,
                Event::ToolCallRequested {
                    parent_call_id: None,
                    call: call("same", "newest_child"),
                },
                Change::Updated(2),
            ),
            // A repeated ID can be resolved independently on each owner thread.
            (
                ROOT,
                Event::ToolCallResolved {
                    call: call("same", "resolved_name"),
                },
                Change::Updated(1),
            ),
            (
                ROOT,
                Event::ToolCallResolved {
                    call: call("missing", "orphan"),
                },
                Change::None,
            ),
            (
                FOREIGN,
                Event::ToolCallRequested {
                    parent_call_id: None,
                    call: call("foreign", "unbound"),
                },
                Change::None,
            ),
            (
                FOREIGN,
                Event::ToolCallResolved {
                    call: call("same", "unbound"),
                },
                Change::None,
            ),
            (
                ROOT,
                Event::SubagentFinished {
                    role: "fixture".into(),
                    status: "completed".into(),
                    iterations: 1,
                    child_thread_id: CHILD,
                },
                Change::Updated(2),
            ),
            // A finished child can resolve an existing call but cannot add one.
            (
                CHILD,
                Event::ToolCallRequested {
                    parent_call_id: None,
                    call: call("late", "finished_child"),
                },
                Change::None,
            ),
            (
                CHILD,
                Event::ToolCallResolved {
                    call: call("same", "still_not_renamed"),
                },
                Change::Updated(2),
            ),
        ] {
            assert_eq!(borrowed.apply_runtime(thread, &event), expected);
            assert_eq!(owned.apply_runtime_owned(thread, event), expected);
            assert_projection(&borrowed, &owned);
        }
        assert!(!owned.entries()[0].streaming);
        let child = owned.entries()[2].subagent.as_ref().unwrap();
        assert!(child.tools[0].effective_args.is_none());
        assert_eq!(child.tools[1].name, "newest_child");
        assert_eq!(child.tools[1].effective_args.as_ref(), Some(&args));
        let root_tool = owned.entries()[1].tool.as_deref().unwrap();
        assert_eq!(root_tool.name, "root");
        assert_eq!(root_tool.effective_args.as_ref(), Some(&args));
        assert_eq!(owned.entries().len(), 3);
    }
}

#[test]
fn owned_calls_move_nested_payloads_and_detach_only_changed_frozen_rows() {
    for nested in [false, true] {
        let mut transcript = Transcript::default();
        if nested {
            transcript.apply_runtime(ROOT, &child_started());
        }
        let before_request = transcript.clone();
        let mut args = json!({"body": null, "parts": [{"text": null}]});
        args["body"] = Value::String("body🦀".repeat(65_536));
        args["parts"][0]["text"] = Value::String("part".repeat(16_384));
        let call = ToolCall::new("call", "write_file", args);
        let id_pointer = call.id.as_ptr();
        let name_pointer = call.name.as_ptr();
        let body_pointer = call.args["body"].as_str().unwrap().as_ptr();
        let part_pointer = call.args["parts"][0]["text"].as_str().unwrap().as_ptr();
        let thread = if nested { CHILD } else { ROOT };
        assert_eq!(
            transcript.apply_runtime_owned(
                thread,
                Event::ToolCallRequested {
                    call,
                    parent_call_id: None
                }
            ),
            if nested {
                Change::Updated(0)
            } else {
                Change::Pushed
            },
        );
        assert_eq!(tool(&transcript, nested).call_id.as_ptr(), id_pointer);
        assert_eq!(tool(&transcript, nested).name.as_ptr(), name_pointer);
        assert_eq!(
            tool(&transcript, nested).args["body"]
                .as_str()
                .unwrap()
                .as_ptr(),
            body_pointer
        );
        assert_eq!(
            tool(&transcript, nested).args["parts"][0]["text"]
                .as_str()
                .unwrap()
                .as_ptr(),
            part_pointer,
        );
        if nested {
            assert!(
                before_request.entries()[0]
                    .subagent
                    .as_ref()
                    .unwrap()
                    .tools
                    .is_empty()
            );
            assert!(!Arc::ptr_eq(
                transcript.entries()[0].subagent.as_ref().unwrap(),
                before_request.entries()[0].subagent.as_ref().unwrap(),
            ));
        }

        let frozen = transcript.clone();
        let frozen_wire = serde_json::to_vec(tool(&frozen, nested)).unwrap();
        let mut args = json!({"body": null});
        args["body"] = Value::String("resolved".repeat(65_536));
        let call = ToolCall::new("call", "ignored_resolved_name", args);
        let resolved_pointer = call.args["body"].as_str().unwrap().as_ptr();
        assert_eq!(
            transcript.apply_runtime_owned(thread, Event::ToolCallResolved { call }),
            Change::Updated(0),
        );
        assert_eq!(
            tool(&transcript, nested).effective_args.as_ref().unwrap()["body"]
                .as_str()
                .unwrap()
                .as_ptr(),
            resolved_pointer,
        );
        assert_eq!(
            serde_json::to_vec(tool(&frozen, nested)).unwrap(),
            frozen_wire
        );
        assert_eq!(tool(&transcript, nested).name, "write_file");
        assert!(tool(&frozen, nested).effective_args.is_none());
        if nested {
            assert!(!Arc::ptr_eq(
                transcript.entries()[0].subagent.as_ref().unwrap(),
                frozen.entries()[0].subagent.as_ref().unwrap(),
            ));
        } else {
            assert!(!Arc::ptr_eq(
                transcript.entries()[0].tool.as_ref().unwrap(),
                frozen.entries()[0].tool.as_ref().unwrap(),
            ));
        }
    }
}

#[test]
fn capped_child_and_unmatched_resolution_do_not_detach_shared_payloads() {
    let mut transcript = Transcript::default();
    transcript.apply_runtime(ROOT, &child_started());
    for index in 0..MAX_SUBAGENT_TOOLS {
        transcript.apply_runtime_owned(
            CHILD,
            Event::ToolCallRequested {
                parent_call_id: None,
                call: ToolCall::new(format!("call-{index}"), "fixture", json!({"index": index})),
            },
        );
    }
    let frozen = transcript.entries()[0].subagent.as_ref().unwrap().clone();
    assert_eq!(
        transcript.apply_runtime_owned(
            CHILD,
            Event::ToolCallRequested {
                parent_call_id: None,
                call: ToolCall::new("over-cap", "fixture", json!({"body": "x".repeat(262_144)})),
            }
        ),
        Change::Updated(0),
    );
    assert_eq!(transcript.entries().len(), 1);
    assert!(Arc::ptr_eq(
        transcript.entries()[0].subagent.as_ref().unwrap(),
        &frozen
    ));
    // Reaching the cap must not even construct the new projected tool.
    assert_eq!(
        transcript.request_tool(CHILD, || panic!("capped child materialized a tool")),
        Change::Updated(0),
    );
    assert_eq!(
        transcript.apply_runtime_owned(
            ROOT,
            Event::ToolCallResolved {
                call: ToolCall::new("missing", "fixture", json!({"body": "x".repeat(262_144)})),
            }
        ),
        Change::None,
    );
    assert!(Arc::ptr_eq(
        transcript.entries()[0].subagent.as_ref().unwrap(),
        &frozen
    ));
    assert_eq!(frozen.tools.len(), MAX_SUBAGENT_TOOLS);
}
