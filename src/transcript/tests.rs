use proteus_contracts::domain::{Event, ToolCall, ToolResult};
use uuid::Uuid;

use super::*;

fn message(role: &str, id: Option<MessageId>, text: &str) -> AppTranscriptMessage {
    AppTranscriptMessage {
        timestamp_ms: None,
        message_id: id,
        phase: None,
        role: role.to_owned(),
        text: text.to_owned(),
        images: Vec::new(),
        tool: None,
        subagent: None,
        turn_metrics: None,
        streaming: false,
    }
}

#[test]
fn saved_workflow_failure_is_a_turn_note_and_preserves_the_raw_message() {
    let raw =
        r#"AppServer error: process module "coding.codex_loop": run lost its component: Resource"#;
    let note = Entry::from_wire(1, message("system", None, raw), Role::System, None);
    assert!(note.display_text().starts_with("Ответ прервался"));
    assert_eq!(note.text.as_ref(), raw);
    let user = Entry::from_wire(2, message("user", None, raw), Role::User, None);
    assert_eq!(user.display_text(), raw);
}

#[test]
fn terminal_binding_is_visible_before_completion_and_survives_snapshot() {
    let thread = Uuid::new_v4();
    let mut transcript = Transcript::default();
    transcript.apply_runtime(
        thread,
        &Event::ToolCallRequested {
            parent_call_id: None,
            call: ToolCall::new(
                "exec",
                "exec_command",
                serde_json::json!({"cmd":"synthetic"}),
            ),
        },
    );
    let terminal = proteus_contracts::contracts::ToolTerminalRef {
        id: Uuid::new_v4(),
        title: "synthetic".into(),
        tty: true,
    };
    assert_eq!(
        transcript.apply_runtime(
            thread,
            &Event::ToolTerminalBound {
                call_id: "exec".into(),
                terminal: terminal.clone()
            }
        ),
        Change::Updated(0)
    );
    let live = transcript.entries()[0].tool.as_deref().unwrap();
    assert_eq!(live.status, "running");
    assert!(live.result.is_none());
    assert_eq!(live.terminal.as_ref(), Some(&terminal));
    let mut row = message("system", None, "");
    row.tool = Some(live.clone());
    assert_eq!(transcript.reset(vec![row.clone()]), Change::None);
    row.tool.as_mut().unwrap().terminal = None;
    assert_ne!(
        transcript.reset(vec![row]),
        Change::None,
        "binding affects cached row rendering"
    );
}

#[test]
fn tool_results_preserve_text_precedence_status_and_terminal_metadata() {
    use proteus_contracts::domain::ToolContent;

    let thread = Uuid::from_u128(1);
    let terminal = proteus_contracts::contracts::ToolTerminalRef {
        id: Uuid::from_u128(2),
        title: "synthetic terminal".into(),
        tty: false,
    };
    let mut initial = Transcript::default();
    initial.apply_runtime(
        thread,
        &Event::ToolCallRequested {
            parent_call_id: None,
            call: ToolCall::new(
                "call",
                "exec_command",
                serde_json::json!({"cmd":"synthetic"}),
            ),
        },
    );
    initial.apply_runtime(
        thread,
        &Event::ToolTerminalBound {
            call_id: "call".into(),
            terminal: terminal.clone(),
        },
    );
    let replacement = proteus_contracts::contracts::ToolTerminalRef {
        id: Uuid::from_u128(3),
        title: "replacement 🦀".into(),
        tty: true,
    };
    for ok in [false, true] {
        for error in [None, Some(String::new()), Some("cancelled 🦀".to_owned())] {
            for output in ["", "stdout\nwith output"] {
                for content in [
                    vec![],
                    vec![
                        ToolContent::Text {
                            text: String::new(),
                        },
                        ToolContent::Text {
                            text: "part one".into(),
                        },
                        ToolContent::Json {
                            value: serde_json::json!({"quote": "\"\n🦀"}),
                        },
                        ToolContent::Image {
                            mime_type: "image/png".into(),
                            data: "bytes not displayed".into(),
                        },
                        ToolContent::Binary {
                            mime_type: "application/octet-stream".into(),
                            data: "bytes not displayed".into(),
                        },
                    ],
                ] {
                    for (metadata, expected_terminal) in [
                        (serde_json::Value::Null, &terminal),
                        (
                            serde_json::json!({"tool_terminal": replacement, "other": [1, 2, 3]}),
                            &replacement,
                        ),
                        (
                            serde_json::json!({"tool_terminal": {"invalid": true}}),
                            &terminal,
                        ),
                    ] {
                        let result = ToolResult::new(
                            "call".into(),
                            ok,
                            output.into(),
                            content.clone(),
                            error.clone(),
                            metadata.clone(),
                        );
                        let mut transcript = initial.clone();
                        let expected = result.text_or_status();
                        assert_eq!(
                            transcript.apply_runtime_owned(thread, Event::ToolFinished { result }),
                            Change::Updated(0),
                        );
                        let actual = transcript.entries()[0].tool.as_deref().unwrap();
                        assert_eq!(actual.status, if ok { "done" } else { "failed" });
                        assert_eq!(actual.args, serde_json::json!({"cmd":"synthetic"}));
                        assert_eq!(actual.result.as_deref(), Some(expected.as_str()));
                        assert_eq!(actual.terminal.as_ref(), Some(expected_terminal));
                        assert_eq!(actual.metadata, metadata);
                    }
                }
            }
        }
    }
}

#[test]
fn owned_tool_result_moves_direct_text_and_metadata_without_changing_frozen_rows() {
    let thread = Uuid::from_u128(1);
    for use_error in [false, true] {
        let mut transcript = Transcript::default();
        transcript.apply_runtime(
            thread,
            &Event::ToolCallRequested {
                parent_call_id: None,
                call: ToolCall::new("call", "read_file", serde_json::json!({"path":"a"})),
            },
        );
        let frozen = transcript.clone();
        let before = serde_json::to_vec(frozen.entries()[0].tool.as_deref().unwrap()).unwrap();
        let result = if use_error {
            ToolResult::error("call".into(), "failure".repeat(65536))
        } else {
            ToolResult::ok("call".into(), "result".repeat(65536))
        }
        .with_metadata(serde_json::json!({"large": "metadata".repeat(65536)}));
        let text_pointer = if use_error {
            result.error.as_ref().unwrap().as_ptr()
        } else {
            result.output.as_ptr()
        };
        let metadata_pointer = result.metadata["large"].as_str().unwrap().as_ptr();
        assert_eq!(
            transcript.apply_runtime_owned(thread, Event::ToolFinished { result }),
            Change::Updated(0),
        );
        let tool = transcript.entries()[0].tool.as_ref().unwrap();
        assert_eq!(tool.result.as_ref().unwrap().as_ptr(), text_pointer);
        assert_eq!(
            tool.metadata["large"].as_str().unwrap().as_ptr(),
            metadata_pointer
        );
        assert_eq!(
            serde_json::to_vec(frozen.entries()[0].tool.as_deref().unwrap()).unwrap(),
            before
        );
        assert!(!Arc::ptr_eq(
            tool,
            frozen.entries()[0].tool.as_ref().unwrap()
        ));
    }
}

#[test]
fn owned_tool_results_keep_child_routing_and_orphan_behavior() {
    let root = Uuid::from_u128(1);
    let child = Uuid::from_u128(2);
    let mut initial = Transcript::default();
    initial.apply_runtime(
        root,
        &Event::ToolCallRequested {
            parent_call_id: None,
            call: ToolCall::new("same", "root_tool", serde_json::Value::Null),
        },
    );
    initial.apply_runtime(
        root,
        &Event::SubagentStarted {
            role: "explorer".into(),
            description: None,
            child_thread_id: child,
        },
    );
    initial.apply_runtime(
        child,
        &Event::ToolCallRequested {
            parent_call_id: None,
            call: ToolCall::new("same", "child_tool", serde_json::Value::Null),
        },
    );
    let mut owned = initial.clone();
    for (call_id, expected) in [
        ("same", Change::Updated(1)),
        ("orphan", Change::None),
        ("same", Change::Updated(1)),
    ] {
        let event = Event::ToolFinished {
            result: ToolResult::ok(call_id.into(), "complete"),
        };
        assert_eq!(owned.apply_runtime_owned(child, event), expected);
        assert_eq!(owned.entries()[0].tool.as_ref().unwrap().status, "running");
        let tool = &owned.entries()[1].subagent.as_ref().unwrap().tools[0];
        assert_eq!(tool.result.as_deref(), Some("complete"));
        assert_eq!(tool.name, "child_tool");
    }
    assert_eq!(
        initial.entries()[1].subagent.as_ref().unwrap().tools[0].status,
        "running"
    );
    assert_eq!(
        owned.entries()[1].subagent.as_ref().unwrap().tools[0].status,
        "done"
    );

    let output = format!("{}🦀{}", "x".repeat(9_999), "a".repeat(256 * 1024));
    for thread in [child, root] {
        owned.apply_runtime_owned(
            thread,
            Event::ToolFinished {
                result: ToolResult::ok("same".into(), output.clone()),
            },
        );
    }
    let preview = &owned.entries()[1].subagent.as_ref().unwrap().tools[0];
    let preview = preview.result.as_ref().unwrap();
    assert_eq!(preview, &output[..9_999]);
    assert!(preview.capacity() <= MAX_SUBAGENT_TOOL_RESULT_BYTES);
    let full = owned.entries()[0].tool.as_ref().unwrap();
    assert_eq!(full.result.as_ref(), Some(&output));
}

#[test]
fn nested_tool_results_match_snapshot_prefix_for_errors_and_structured_content() {
    use proteus_contracts::domain::ToolContent;

    for result in [
        ToolResult::error("e".into(), "ошибка".repeat(4_096)),
        ToolResult::ok("s".into(), "").with_content(vec![
            ToolContent::Text { text: "a".into() },
            ToolContent::Json {
                value: Value::String("🦀".repeat(8_192)),
            },
        ]),
        ToolResult::ok("t".into(), ""),
    ] {
        let full = result.text_or_status();
        let end = full.floor_char_boundary(MAX_SUBAGENT_TOOL_RESULT_BYTES);
        assert_eq!(child_tool_preview(&result), &full[..end]);
    }
}

fn delta(message_id: MessageId, offset: usize, text: &str) -> Event {
    Event::AssistantTextDelta {
        offset,
        message_id,
        phase: None,
        text: text.to_owned(),
    }
}

#[test]
fn deltas_follow_offsets_and_completion_settles_text() {
    let mut transcript = Transcript::default();
    let thread = Uuid::new_v4();
    let id = Uuid::new_v4();

    assert_eq!(
        transcript.apply_runtime(thread, &delta(id, 0, "Hel")),
        Change::Pushed
    );
    assert_eq!(
        transcript.apply_runtime(thread, &delta(id, 3, "lo")),
        Change::Updated(0)
    );
    // A replayed delta overwrites from its offset instead of duplicating.
    transcript.apply_runtime(thread, &delta(id, 3, "lo"));
    assert_eq!(&*transcript.entries()[0].text, "Hello");
    assert!(transcript.entries()[0].streaming);

    let completed = Event::AssistantMessageCompleted {
        message_id: id,
        phase: None,
        text: "Hello!".to_owned(),
    };
    transcript.apply_runtime(thread, &completed);
    assert_eq!(&*transcript.entries()[0].text, "Hello!");
    assert!(!transcript.entries()[0].streaming);
}

#[test]
fn utf8_text_edit_keeps_the_frozen_row_and_the_new_shared_owner() {
    let thread = Uuid::from_u128(1);
    let id = Uuid::from_u128(2);
    let mut transcript = Transcript::default();
    let prefix = "Ё🌿\0\r\n".repeat(42_001);
    transcript.apply_runtime_owned(thread, delta(id, 0, &prefix));
    let previous = transcript.entries()[0].text.clone();
    let previous_key = transcript.entries()[0].key;
    // This starts inside the last UTF-8 scalar, so the ordinary rule appends
    // instead of cutting an invalid prefix. A later valid splice replaces it.
    let cut = prefix.len() - "\0\r\n".len() - 1;
    assert_eq!(
        transcript.apply_runtime_owned(thread, delta(id, cut, "ж 🧪")),
        Change::Updated(0)
    );
    assert_eq!(
        transcript.entries()[0].text.as_ref(),
        format!("{prefix}ж 🧪")
    );
    assert_eq!(
        transcript.apply_runtime_owned(thread, delta(id, prefix.len(), "✅")),
        Change::Updated(0)
    );
    assert_eq!(transcript.entries()[0].key, previous_key);
    assert_eq!(previous.as_ref(), prefix);
    let current = transcript.entries()[0].text.clone();
    let weak = Arc::downgrade(&current);
    drop(transcript);
    assert_eq!(current.as_ref(), format!("{prefix}✅"));
    assert!(Arc::ptr_eq(&current, &weak.upgrade().unwrap()));
    drop(current);
    assert!(weak.upgrade().is_none());
}

#[test]
fn foreign_thread_text_stays_out_of_the_turn() {
    let mut transcript = Transcript::default();
    let turn = Uuid::new_v4();
    let child = Uuid::new_v4();
    transcript.apply_runtime(
        turn,
        &Event::TurnStarted {
            session_id: Uuid::new_v4(),
            thread_id: turn,
            turn_id: Uuid::new_v4(),
        },
    );
    assert_eq!(
        transcript.apply_runtime(child, &delta(Uuid::new_v4(), 0, "x")),
        Change::None
    );
    assert!(transcript.entries().is_empty());
}

#[test]
fn subagent_tools_group_under_the_card() {
    let mut transcript = Transcript::default();
    let turn = Uuid::new_v4();
    let child = Uuid::new_v4();
    transcript.apply_runtime(
        turn,
        &Event::SubagentStarted {
            role: "explore".to_owned(),
            description: None,
            child_thread_id: child,
        },
    );
    let call = ToolCall::new("c1", "read", serde_json::json!({"path": "a"}));
    assert_eq!(
        transcript.apply_runtime(
            child,
            &Event::ToolCallRequested {
                call,
                parent_call_id: None
            }
        ),
        Change::Updated(0)
    );
    let result = ToolResult::ok("c1".to_owned(), "body");
    assert_eq!(
        transcript.apply_runtime(child, &Event::ToolFinished { result }),
        Change::Updated(0)
    );
    let subagent = transcript.entries()[0].subagent.as_ref().unwrap();
    assert_eq!(subagent.tools.len(), 1);
    assert_eq!(subagent.tools[0].status, "done");
    assert_eq!(transcript.entries().len(), 1);
}

#[test]
fn child_session_binding_uses_exact_task_and_survives_lifecycle_completion() {
    let parent = Uuid::from_u128(1);
    let child = Uuid::from_u128(2);
    let session = Uuid::from_u128(3);
    let mut transcript = Transcript::default();
    transcript.set_root_thread(Some(parent));
    transcript.apply_runtime(
        parent,
        &Event::SubagentStarted {
            role: "explorer".into(),
            description: Some("saved child".into()),
            child_thread_id: child,
        },
    );
    assert!(
        transcript.entries()[0]
            .subagent
            .as_ref()
            .unwrap()
            .session
            .is_none()
    );
    assert_eq!(
        transcript.apply_runtime(
            parent,
            &Event::SubagentSessionBound {
                child_thread_id: Uuid::from_u128(99),
                session_id: session,
                session_dir: "/wrong".into(),
            }
        ),
        Change::None
    );
    assert_eq!(
        transcript.apply_runtime(
            parent,
            &Event::SubagentSessionBound {
                child_thread_id: child,
                session_id: session,
                session_dir: "/saved/actual-peer-session".into(),
            }
        ),
        Change::Updated(0)
    );
    transcript.apply_runtime(
        parent,
        &Event::SubagentFinished {
            role: "explorer".into(),
            status: "completed".into(),
            iterations: 4,
            child_thread_id: child,
        },
    );
    let agent = transcript.entries()[0].subagent.as_ref().unwrap();
    assert_eq!(agent.status, "completed");
    assert_eq!(agent.session.as_ref().unwrap().session_id, session);
    assert_eq!(
        agent.session.as_ref().unwrap().session_dir,
        std::path::Path::new("/saved/actual-peer-session")
    );
}

#[test]
fn late_binding_changes_snapshot_rows_even_when_tool_status_and_result_are_unchanged() {
    let mut transcript = Transcript::default();
    let mut row = message("system", None, "");
    row.tool = Some(AppTranscriptTool {
        parent_call_id: None,
        terminal: None,
        call_id: "spawn".into(),
        name: "spawn_agent".into(),
        args: serde_json::Value::Null,
        effective_args: None,
        status: "done".into(),
        result: Some("started".into()),
        metadata: serde_json::json!({"tool":"spawn_agent","child_thread_id":"child"}),
    });
    transcript.reset(vec![row.clone()]);
    let key = transcript.entries()[0].key;
    row.tool.as_mut().unwrap().metadata["subagent_session"] =
        serde_json::json!({"session_id":Uuid::from_u128(3),"session_dir":"/saved/exact-child"});
    assert_ne!(transcript.reset(vec![row.clone()]), Change::None);
    assert_eq!(transcript.entries()[0].key, key);
    assert_eq!(transcript.reset(vec![row]), Change::None);
}

#[test]
fn tool_rename_remeasures_the_row_without_changing_its_identity() {
    let mut transcript = Transcript::default();
    let prefix = message("user", Some(Uuid::from_u128(1)), "next");
    let mut row = message("system", None, "");
    row.tool = Some(AppTranscriptTool {
        parent_call_id: None,
        terminal: None,
        call_id: "same-call".into(),
        name: "read_file".into(),
        args: serde_json::Value::Null,
        effective_args: None,
        status: "done".into(),
        result: Some("same result".into()),
        metadata: serde_json::Value::Null,
    });
    transcript.reset(vec![prefix.clone(), row.clone()]);
    let key = transcript.entries()[1].key;
    row.tool.as_mut().unwrap().name = "apply_patch".into();
    assert_eq!(
        transcript.reset(vec![prefix.clone(), row.clone()]),
        Change::Spliced {
            start: 1,
            removed: 1,
            inserted: 1,
        }
    );
    assert_eq!(transcript.entries()[1].key, key);
    assert_eq!(transcript.reset(vec![prefix, row]), Change::None);
}

#[test]
fn snapshot_tool_argument_corrections_repaint_the_existing_row() {
    let mut transcript = Transcript::default();
    let mut row = message("system", None, "");
    row.tool = Some(AppTranscriptTool {
        parent_call_id: None,
        terminal: None,
        call_id: "same-call".into(),
        name: "read_file".into(),
        args: serde_json::json!({"path": "old.txt"}),
        effective_args: None,
        status: "done".into(),
        result: Some("same result".into()),
        metadata: serde_json::Value::Null,
    });
    transcript.reset(vec![row.clone()]);
    let key = transcript.entries()[0].key;
    for (path, resolved) in [
        ("new.txt", false),
        ("active.txt", true),
        ("corrected.txt", true),
    ] {
        let tool = row.tool.as_mut().unwrap();
        if resolved {
            tool.effective_args = Some(serde_json::json!({"path": path}));
        } else {
            tool.args = serde_json::json!({"path": path});
        }
        let frozen = transcript.clone();
        let (_, display, _) = transcript.reset_with_display_changes(vec![row.clone()], true);
        assert_eq!(display, [Change::Updated(0)], "{path}");
        assert_eq!(
            window_changes(frozen.entries(), transcript.entries()),
            [Change::Updated(0)]
        );
        assert_eq!(transcript.entries()[0].key, key);
    }

    // After resolution the raw input is no longer displayed.
    row.tool.as_mut().unwrap().args = serde_json::json!({"path": "historical.txt"});
    assert_eq!(transcript.reset(vec![row]), Change::None);
}

#[test]
fn rootless_snapshot_keeps_turn_started_bootstrap_and_later_turn_switching() {
    let mut transcript = Transcript::default();
    transcript.set_root_thread(Some(Uuid::from_u128(99)));
    transcript.set_root_thread(None);
    for thread in [Uuid::from_u128(10), Uuid::from_u128(20)] {
        assert_eq!(
            transcript.apply_runtime(
                thread,
                &Event::TurnStarted {
                    session_id: Uuid::from_u128(1),
                    thread_id: thread,
                    turn_id: Uuid::new_v4(),
                }
            ),
            Change::None
        );
        assert_eq!(transcript.turn_thread, Some(thread));
        assert!(!transcript.snapshot_root_known);
        assert_eq!(
            transcript.apply_runtime(thread, &delta(Uuid::new_v4(), 0, "current turn")),
            Change::Pushed
        );
        assert_eq!(
            transcript.apply_runtime(Uuid::from_u128(30), &delta(Uuid::new_v4(), 0, "foreign")),
            Change::None
        );
    }
    assert_eq!(transcript.entries().len(), 2);
}

#[test]
fn snapshot_reuses_keys_and_text_of_known_messages() {
    let mut transcript = Transcript::default();
    let id = Uuid::new_v4();
    transcript.reset(vec![
        message("user", None, "hi"),
        message("assistant", Some(id), "answer"),
    ]);
    let key = transcript.entries()[1].key;
    let text = transcript.entries()[1].text.clone();

    let same = vec![
        message("user", None, "hi"),
        message("assistant", Some(id), "answer"),
    ];
    assert_eq!(transcript.reset(same), Change::None);

    let change = transcript.reset(vec![message("assistant", Some(id), "answer")]);
    assert_eq!(
        change,
        Change::Spliced {
            start: 0,
            removed: 2,
            inserted: 1
        }
    );
    assert_eq!(transcript.entries()[0].key, key);
    assert!(Arc::ptr_eq(&transcript.entries()[0].text, &text));
}

#[test]
fn canonical_dates_survive_serialization_and_a_fresh_transcript() {
    let id = Uuid::new_v4();
    let mut row = message("assistant", Some(id), "answer");
    row.timestamp_ms = Some(1_793_295_600_000);
    let wire = serde_json::to_vec(&row).unwrap();
    let decoded: AppTranscriptMessage = serde_json::from_slice(&wire).unwrap();
    let mut reopened = Transcript::default();
    reopened.reset(vec![decoded]);
    assert_eq!(reopened.entries()[0].time, row.timestamp_ms);
    let key = reopened.entries()[0].key;
    let text = reopened.entries()[0].text.clone();
    assert_eq!(reopened.reset(vec![row.clone()]), Change::None);
    row.timestamp_ms = Some(1_793_209_200_000);
    assert_eq!(
        reopened.reset(vec![row.clone()]),
        Change::Spliced {
            start: 0,
            removed: 1,
            inserted: 1
        }
    );
    assert_eq!(reopened.entries()[0].time, row.timestamp_ms);
    assert_eq!(reopened.entries()[0].key, key);
    assert!(Arc::ptr_eq(&reopened.entries()[0].text, &text));
}

#[test]
fn canonical_page_dates_override_live_fallback_but_unknown_dates_stay_unknown() {
    let id = Uuid::new_v4();
    let mut known = Transcript::default();
    let change = known.apply_runtime(Uuid::new_v4(), &delta(id, 0, "answer"));
    known.stamp(change, 42);
    let mut row = message("assistant", Some(id), "answer");
    row.timestamp_ms = Some(17);
    let mut page = Transcript::default();
    page.append_page(vec![row.clone()], &known);
    assert_eq!(page.entries()[0].time, Some(17));
    assert_eq!(page.entries()[0].key, known.entries()[0].key);
    known.reset(vec![row]);
    assert_eq!(known.entries()[0].time, Some(17));
    // Missing canonical source can retain a provisional live date. A fresh
    // history-only transcript must never invent the reopen date.
    let unknown = message("assistant", Some(id), "answer");
    let mut fallback = Transcript::default();
    fallback.append_page(vec![unknown.clone()], &known);
    assert_eq!(fallback.entries()[0].time, Some(17));
    let mut fresh = Transcript::default();
    fresh.reset(vec![unknown]);
    assert_eq!(fresh.entries()[0].time, None);
}

#[test]
fn many_untimed_snapshot_rows_keep_only_matching_provisional_clocks() {
    let mut transcript = Transcript::default();
    let mut old: Vec<_> = (1..=1_000)
        .map(|row| message("assistant", Some(Uuid::from_u128(row)), "settled"))
        .collect();
    for time in [17, 42] {
        let mut provisional = message("user", None, "same draft");
        provisional.timestamp_ms = Some(time);
        old.push(provisional);
    }
    // The old suffix is settled too; no canonical row is a local fallback.
    let mut settled = message("assistant", Some(Uuid::from_u128(1_001)), "missing");
    settled.timestamp_ms = Some(53);
    old.push(settled);
    transcript.reset(old);
    let mut incoming: Vec<_> = (2_000..2_020)
        .map(|row| message("assistant", Some(Uuid::from_u128(row)), "missing"))
        .collect();
    incoming.push(message("user", Some(Uuid::from_u128(2_021)), "same draft"));
    let mut dated = message("user", Some(Uuid::from_u128(2_022)), "same draft");
    dated.timestamp_ms = Some(71);
    incoming.push(dated);
    transcript.reset(incoming);
    let rows = transcript.entries();
    assert!(rows[..20].iter().all(|row| row.time.is_none()));
    assert_eq!(rows[20].time, Some(42), "newest matching optimistic clock");
    assert_eq!(rows[21].time, Some(71), "server timestamp wins");
}

#[test]
fn interleaved_provisional_clocks_survive_sparse_and_dense_imports() {
    for count in [0, 2, 16, 17, 40] {
        let mut transcript = Transcript::default();
        let mut old: Vec<_> = (1..=2_048)
            .map(|i| {
                let mut row = message("user", Some(Uuid::from_u128(i)), "draft");
                row.timestamp_ms = Some(99_000); // Not a provisional clock.
                row
            })
            .collect();
        for i in 0..count {
            let mut row = message("user", None, "draft");
            row.timestamp_ms = Some(i as i64 + 1);
            old[i * 50 + usize::from(i != 0) * 20] = row;
        }
        transcript.reset(old);
        let mut incoming: Vec<_> = (3_000..3_032)
            .map(|i| message("assistant", Some(Uuid::from_u128(i)), "draft"))
            .collect();
        incoming.push(message("user", Some(Uuid::from_u128(4_000)), "draft"));
        incoming.push(message("user", Some(Uuid::from_u128(4_001)), "draft"));
        transcript.reset(incoming);
        let rows = transcript.entries();
        assert!(rows[..32].iter().all(|entry| entry.time.is_none()));
        let latest = (count != 0).then_some(count as i64);
        assert_eq!(rows[32].time, latest);
        assert_eq!(rows[33].time, latest);
    }
}

#[test]
fn repeated_snapshots_reuse_metrics_and_remeasure_only_changed_footers() {
    use proteus_contracts::domain::ModelRef;

    let mut transcript = Transcript::default();
    let mut rows = vec![
        message("assistant", Some(Uuid::from_u128(1)), "first"),
        message("user", None, "next"),
        message("assistant", Some(Uuid::from_u128(2)), "second"),
    ];
    transcript.reset(rows.clone());
    let before = transcript.entries().to_vec();
    for index in [0, 2] {
        rows[index].turn_metrics = Some(Box::new(AppTurnMetrics {
            input_tokens: None,
            cached_input_tokens: None,
            models: vec![ModelRef::new("provider", "model")],
            output_tokens: Some(300),
            elapsed_ms: Some(700),
        }));
    }
    let (change, display, structural) = transcript.reset_with_display_changes(rows.clone(), true);
    assert_eq!(structural, None);
    assert_ne!(change, Change::None);
    assert_eq!(display, [Change::Updated(0), Change::Updated(2)]);
    let with_metrics = transcript.entries().to_vec();
    for (before, after) in before.iter().zip(&with_metrics) {
        assert_eq!(before.key, after.key);
        assert!(Arc::ptr_eq(&before.text, &after.text));
    }
    assert_eq!(transcript.reset(rows.clone()), Change::None);
    for index in [0, 2] {
        assert!(Arc::ptr_eq(
            with_metrics[index].turn_metrics.as_ref().unwrap(),
            transcript.entries()[index].turn_metrics.as_ref().unwrap(),
        ));
    }
    rows[0].turn_metrics = None;
    assert_eq!(transcript.reset(rows), Change::Updated(0));
    assert!(transcript.entries()[0].turn_metrics.is_none());
}

#[test]
fn archived_snapshot_does_not_construct_visible_footer_edits() {
    let mut transcript = Transcript::default();
    let mut rows: Vec<_> = (1..=100)
        .map(|id| message("assistant", Some(Uuid::from_u128(id)), "text"))
        .collect();
    transcript.reset(rows.clone());
    for row in &mut rows {
        row.turn_metrics = Some(Box::new(AppTurnMetrics {
            models: Vec::new(),
            input_tokens: None,
            cached_input_tokens: None,
            output_tokens: Some(12),
            elapsed_ms: None,
        }));
    }
    let (logical, edits, structural) = transcript.reset_with_display_changes(rows, false);
    assert_eq!(
        logical,
        Change::Spliced {
            start: 0,
            removed: 100,
            inserted: 100,
        }
    );
    assert_eq!(edits.capacity(), 0);
    assert_eq!(structural, None);
}

#[test]
fn known_prefix_footers_are_updated_after_visible_splices() {
    let mut transcript = Transcript::default();
    let mut rows: Vec<_> = (1..=6)
        .map(|id| message("assistant", Some(Uuid::from_u128(id)), "text"))
        .collect();
    transcript.reset(rows.clone());
    let previous = transcript.entries().to_vec();
    rows[0].turn_metrics = Some(Box::new(AppTurnMetrics {
        input_tokens: None,
        cached_input_tokens: None,
        models: Vec::new(),
        output_tokens: Some(12),
        elapsed_ms: None,
    }));
    rows[2].message_id = Some(Uuid::from_u128(50));
    rows[3].message_id = Some(Uuid::from_u128(51));
    rows[5].text = "revised tail".into();
    let (logical, visible, structural) = transcript.reset_with_display_changes(rows, true);
    assert_eq!(
        structural,
        Some(Change::Spliced {
            start: 2,
            removed: 4,
            inserted: 4,
        })
    );
    assert_eq!(
        logical,
        Change::Spliced {
            start: 0,
            removed: 6,
            inserted: 6,
        }
    );
    assert_eq!(
        visible,
        [
            Change::Spliced {
                start: 2,
                removed: 2,
                inserted: 0,
            },
            Change::Spliced {
                start: 2,
                removed: 0,
                inserted: 2,
            },
            Change::Updated(0),
            Change::Updated(5),
        ]
    );
    assert_eq!(visible, window_changes(&previous, transcript.entries()));
}

#[test]
fn canonical_user_date_overrides_the_optimistic_send_time() {
    let mut transcript = Transcript::default();
    let change = transcript.push_user(None, "sent", vec![]);
    transcript.stamp(change, 42);
    let mut accepted = message("user", Some(Uuid::new_v4()), "sent");
    accepted.timestamp_ms = Some(17);
    transcript.reset(vec![accepted]);
    assert_eq!(transcript.entries()[0].time, Some(17));
}

#[test]
fn snapshot_takes_the_last_duplicate_only_once_and_matches_the_message_role() {
    let mut transcript = Transcript::default();
    let id = Uuid::from_u128(1);
    let first = message("assistant", Some(id), "duplicate");
    let mut last = first.clone();
    last.timestamp_ms = Some(23);
    let mut role_peer = message("user", Some(id), "previous");
    role_peer.timestamp_ms = Some(43);
    transcript.reset(vec![first.clone(), last, role_peer.clone()]);
    let old = transcript.entries().to_vec();

    role_peer.text = "changed".into();
    role_peer.timestamp_ms = None;
    assert_eq!(
        transcript.reset(vec![first.clone(), first, role_peer]),
        Change::Spliced {
            start: 0,
            removed: 3,
            inserted: 3,
        }
    );
    let rows = transcript.entries();
    assert_eq!(rows[0].key, old[1].key);
    assert_eq!(rows[0].time, Some(23));
    assert!(Arc::ptr_eq(&rows[0].text, &old[1].text));
    assert_eq!(rows[1].key, 5);
    assert_eq!(rows[1].time, None);
    assert!(!Arc::ptr_eq(&rows[1].text, &old[1].text));
    assert_eq!(rows[2].key, old[2].key);
    assert_eq!(rows[2].time, Some(43));
    assert_eq!(rows[2].text.as_ref(), "changed");
    assert!(!Arc::ptr_eq(&rows[2].text, &old[2].text));
}

#[test]
fn snapshot_matches_anonymous_text_in_place_and_preserves_local_date_on_acceptance() {
    let mut transcript = Transcript::default();
    let notice = message("unknown", None, "notice");
    transcript.reset(vec![notice.clone()]);
    let sent = transcript.push_user(None, "sent", vec![]);
    transcript.stamp(sent, 42);
    let old = transcript.entries().to_vec();
    let user = message("user", Some(Uuid::from_u128(2)), "sent");

    assert_eq!(
        transcript.reset(vec![notice, user]),
        Change::Spliced {
            start: 1,
            removed: 1,
            inserted: 1,
        }
    );
    let rows = transcript.entries();
    assert_eq!(rows[0].role, Role::System);
    assert_eq!(rows[0].key, old[0].key);
    assert!(Arc::ptr_eq(&rows[0].text, &old[0].text));
    assert_eq!(rows[1].time, Some(42));
    assert_ne!(rows[1].key, old[1].key);
    assert!(!Arc::ptr_eq(&rows[1].text, &old[1].text));
}

#[test]
fn full_child_request_does_not_become_a_standalone_tool_or_touch_shared_progress() {
    let mut transcript = Transcript::default();
    let root = Uuid::from_u128(10_661);
    let child = Uuid::from_u128(10_662);
    transcript.set_root_thread(Some(root));
    transcript.apply_runtime(
        root,
        &Event::SubagentStarted {
            role: "fixture".into(),
            description: None,
            child_thread_id: child,
        },
    );
    let tool = |id| Event::ToolCallRequested {
        parent_call_id: None,
        call: ToolCall::new(id, "fixture", serde_json::json!({})),
    };
    for index in 0..MAX_SUBAGENT_TOOLS {
        assert_eq!(
            transcript.apply_runtime(child, &tool(format!("fixture-{index}"))),
            Change::Updated(0)
        );
    }
    let original = transcript.entries()[0].subagent.as_ref().unwrap().clone();
    assert_eq!(
        transcript.apply_runtime(child, &tool("not-visible-above-cap".to_owned())),
        Change::Updated(0)
    );
    assert_eq!(transcript.entries().len(), 1);
    let crowd = transcript.entries()[0].subagent.as_ref().unwrap();
    assert!(Arc::ptr_eq(crowd, &original));
    assert_eq!(crowd.tools.len(), MAX_SUBAGENT_TOOLS);

    assert_eq!(
        transcript.apply_runtime(root, &tool("still-standalone".to_owned())),
        Change::Pushed
    );
    let standalone = transcript.entries()[1].tool.as_deref().unwrap();
    assert_eq!(standalone.call_id, "still-standalone");
    let finish = |id| Event::ToolFinished {
        result: ToolResult::ok(id, "done"),
    };
    assert_eq!(
        transcript.apply_runtime_owned(child, finish("still-standalone".to_owned())),
        Change::None
    );
    assert_eq!(
        transcript.entries()[1].tool.as_ref().unwrap().status,
        "running"
    );
    transcript.apply_runtime(
        root,
        &Event::SubagentFinished {
            role: "fixture".into(),
            status: "done".into(),
            iterations: 1,
            child_thread_id: child,
        },
    );
    assert_eq!(
        transcript.apply_runtime_owned(child, finish("fixture-0".to_owned())),
        Change::Updated(0)
    );
}

#[test]
fn every_tool_update_is_scoped_to_the_emitting_thread() {
    let root = Uuid::from_u128(1);
    let child_a = Uuid::from_u128(2);
    let child_b = Uuid::from_u128(3);
    let id = "same";
    let mut initial = Transcript::default();
    initial.set_root_thread(Some(root));
    let ask = |name| Event::ToolCallRequested {
        parent_call_id: None,
        call: ToolCall::new(id, name, serde_json::json!({})),
    };
    initial.apply_runtime(root, &ask("root"));
    for child in [child_a, child_b] {
        initial.apply_runtime(
            root,
            &Event::SubagentStarted {
                role: "test".into(),
                description: None,
                child_thread_id: child,
            },
        );
        initial.apply_runtime(child, &ask("child"));
    }
    for order in [[root, child_a, child_b], [child_b, root, child_a]] {
        let mut transcript = initial.clone();
        for thread in order {
            let key = u64::try_from(thread.as_u128()).unwrap();
            let terminal = proteus_contracts::contracts::ToolTerminalRef {
                id: thread,
                title: key.to_string(),
                tty: true,
            };
            let index = key as usize - 1;
            for event in [
                Event::ToolCallResolved {
                    call: ToolCall::new(id, "fixture", serde_json::json!({"owner": key})),
                },
                Event::ToolTerminalBound {
                    call_id: id.into(),
                    terminal: terminal.clone(),
                },
                Event::ApprovalRequested {
                    call_id: id.into(),
                    reason: "fixture".into(),
                },
                Event::ApprovalResolved {
                    call_id: id.into(),
                    approved: thread != child_a,
                },
                Event::ToolFinished {
                    result: ToolResult::ok(id.into(), key.to_string()),
                },
            ] {
                assert_eq!(
                    transcript.apply_runtime_owned(thread, event),
                    Change::Updated(index)
                );
            }
            let row = &transcript.entries()[index];
            let tool = row
                .tool
                .as_deref()
                .unwrap_or_else(|| &row.subagent.as_ref().unwrap().tools[0]);
            assert_eq!(tool.result, Some(key.to_string()));
            assert_eq!(tool.effective_args, Some(serde_json::json!({"owner": key})));
            assert_eq!(tool.terminal.as_ref(), Some(&terminal));
        }
        // An update with no visible owning row does not find another thread's card.
        let missing = Uuid::from_u128(4);
        let event = Event::ToolFinished {
            result: ToolResult::ok(id.into(), "must not attach"),
        };
        assert_eq!(transcript.apply_runtime_owned(missing, event), Change::None);
    }
}
#[test]
fn successful_root_compaction_is_a_standalone_row_replaced_by_snapshot() {
    use proteus_contracts::domain::HistoryCompactionReport;

    let mut transcript = Transcript::default();
    let root = uuid::Uuid::from_u128(1);
    let child = uuid::Uuid::from_u128(2);
    transcript.set_root_thread(Some(root));
    let mut report = HistoryCompactionReport::unchanged(4, Some("auto".into()));
    let event = |report| Event::HistoryCompactionCompleted { report };
    assert_eq!(
        transcript.apply_runtime_owned(root, event(report.clone())),
        Change::None
    );
    report.changed = true;
    assert_eq!(
        transcript.apply_runtime_owned(child, event(report.clone())),
        Change::None
    );
    let change = transcript.apply_runtime_owned(root, event(report.clone()));
    assert_eq!(change, Change::Pushed);
    transcript.stamp(change, 42);
    assert_eq!(transcript.entries()[0].role, Role::System);
    assert_eq!(
        transcript.entries()[0].text.as_ref(),
        "Контекст автоматически сжат"
    );
    let durable = AppTranscriptMessage::compaction_notice(&report, Some(43)).unwrap();
    transcript.reset(vec![durable]);
    assert_eq!(transcript.entries().len(), 1);
    assert_eq!(transcript.entries()[0].time, Some(43));
    assert!(
        transcript.entries()[0]
            .compaction()
            .unwrap()
            .summary
            .is_none()
    );
}

#[test]
fn only_the_explicit_compaction_summary_is_disclosed_and_survives_reload() {
    use proteus_contracts::domain::HistoryCompactionReport;
    let mut transcript = Transcript::default();
    let root = uuid::Uuid::new_v4();
    transcript.set_root_thread(Some(root));
    let mut report = HistoryCompactionReport::unchanged(8, Some("manual".into()));
    report.changed = true;
    report.summary = Some("сводка\n2".into());
    report.metadata = serde_json::json!({"body":"opaque"});
    transcript.apply_runtime_owned(root, Event::HistoryCompactionCompleted { report });
    for _ in 0..2 {
        let row = &transcript.entries()[0];
        let notice = row.compaction().unwrap();
        assert_eq!(notice.title, "Контекст сжат");
        assert_eq!(notice.summary, Some("сводка\n2"));
        assert_eq!(row.display_text(), "Контекст сжат");
        transcript.reset(vec![message("system", None, "Контекст сжат\nсводка\n2")]);
    }
    transcript.reset(vec![
        message("user", None, "Контекст сжат\nсводка"),
        message("system", None, "ошибка\nдетали"),
    ]);
    assert!(
        transcript
            .entries()
            .iter()
            .all(|e| e.compaction().is_none())
    );
}

#[test]
fn snapshot_updates_visible_subagent_caption_without_changing_the_row_key() {
    let mut transcript = Transcript::default();
    let mut row = message("system", None, "");
    row.subagent = Some(proteus_contracts::app_protocol::AppTranscriptSubagent {
        child_thread_id: "same-child".into(),
        session: None,
        role: "reviewer".into(),
        description: None,
        status: "running".into(),
        iterations: None,
        tools: vec![],
    });
    transcript.reset(vec![row.clone()]);
    let key = transcript.entries()[0].key;
    let splice = Change::Spliced {
        start: 0,
        removed: 1,
        inserted: 1,
    };
    for change_role in [true, false] {
        let frozen = transcript.clone();
        let agent = row.subagent.as_mut().unwrap();
        if change_role {
            agent.role = "developer".into();
        } else {
            agent.description = Some("Check stale search results".into());
        }
        let (change, display, _) = transcript.reset_with_display_changes(vec![row.clone()], true);
        assert_eq!((change, display), (splice, vec![Change::Updated(0)]));
        assert_eq!(
            window_changes(frozen.entries(), transcript.entries()),
            [Change::Updated(0)]
        );
        assert_eq!(transcript.entries()[0].key, key);
        assert_eq!(transcript.reset(vec![row.clone()]), Change::None);
    }
}

#[test]
fn large_identified_snapshot_preserves_duplicate_precedence_and_frozen_rows() {
    let known = |slot, body: &str| message("assistant", Some(Uuid::from_u128(slot)), body);
    let mut transcript = Transcript::default();
    let before: Vec<_> = (0..50)
        .map(|i| {
            known(
                if i == 49 { 1 } else { i },
                if i == 49 { "last copy" } else { "row" },
            )
        })
        .collect();
    transcript.reset(before.clone());
    let frozen = transcript.entries[49].text.clone();
    let retained = transcript.entries[45].text.clone();
    let old_key = transcript.entries[49].key;
    let earlier_key = transcript.entries[1].key;
    let mut update = before;
    update[1].text = "last copy".into();
    update[49].text = "later duplicate".into();
    let (_logical, display, _structural) = transcript.reset_window(update, true, None);

    assert_eq!(transcript.entries[1].key, old_key);
    assert_ne!(transcript.entries[49].key, earlier_key);
    assert_ne!(transcript.entries[49].key, old_key);
    assert!(Arc::ptr_eq(&transcript.entries[1].text, &frozen));
    assert!(Arc::ptr_eq(&transcript.entries[45].text, &retained));
    assert_eq!(&*transcript.entries[49].text, "later duplicate");
    assert_eq!(&*frozen, "last copy");
    assert!(!display.is_empty());
}
