use super::*;
use crate::ui::chat::Session;
use gpui_kit::{AppContext as _, Context, WeakEntity};
use proteus_contracts::app_protocol::{
    AppServerEvent, AppSessionSnapshot, AppTranscriptMessage, AppTranscriptTool,
};
use std::sync::Arc;

fn with_chat(test: impl FnOnce(&mut Chat, &mut Context<Chat>)) {
    let mut app = ::gpui::TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
        cx.set_reduce_motion(true);
    });
    let window = app.add_empty_window();
    window.update(|window, cx| {
        let chat = cx.new(|cx| {
            Chat::transcript_view(
                None,
                WeakEntity::new_invalid(),
                Session::new("/synthetic/disclosures".into()),
                window,
                cx,
            )
        });
        chat.update(cx, test);
    });
}

fn rows(range: Range<usize>) -> Vec<AppTranscriptMessage> {
    range
        .map(|row| {
            let call = (461..465).contains(&row) || (496..505).contains(&row);
            AppTranscriptMessage {
                // Deliberately give the unrelated run the same enclosing message.
                message_id: Some(Uuid::from_u128(if call { 1 } else { row as u128 + 2 })),
                timestamp_ms: None,
                role: if call { "system" } else { "user" }.into(),
                phase: None,
                text: String::new(),
                images: Vec::new(),
                subagent: None,
                turn_metrics: None,
                streaming: false,
                tool: call.then(|| AppTranscriptTool {
                    call_id: format!("call-{row}"),
                    name: "shell".into(),
                    parent_call_id: None,
                    terminal: None,
                    args: serde_json::Value::Null,
                    effective_args: None,
                    status: "done".into(),
                    result: Some("same body".into()),
                    metadata: serde_json::Value::Null,
                }),
            }
        })
        .collect()
}

#[test]
fn scroll_out_every_open_call_then_reload_with_new_keys_and_close_a_clipped_header() {
    with_chat(|chat, cx| {
        let change = chat.session.transcript.reset(rows(500..700));
        chat.apply_history_changes(vec![change], cx);
        let head = chat.display_transcript().entries()[0].key;
        let body = Arc::downgrade(
            chat.display_transcript().entries()[0]
                .tool
                .as_ref()
                .unwrap(),
        );
        chat.toggle_chain(head, cx);
        assert_eq!(chat.open_chains.len(), 5);

        // Feed the list the two edits of each rolling 200-row history window.
        // There is no live overlap to lend the reloaded pages their old keys.
        let live = chat.session.transcript.empty_window();
        for close in [false, true] {
            for start in (200..500).step_by(50).rev() {
                let window = &mut chat.session.transcript;
                let up = window.prepend_archive_page(rows(start..start + 50));
                let trim = window.remove(200..250);
                chat.apply_history_changes(vec![up, trim], cx);
                if start == 300 {
                    assert!(!chat.chain_open(head));
                    assert_eq!(chat.open_chains.len(), 4, "only the newly learned prefix");
                }
                if start < 300 {
                    assert!(chat.open_chains.is_empty());
                    assert!(chat.row_of(head).is_none());
                    assert!(body.upgrade().is_none());
                }
            }
            for start in (250..=500).step_by(50) {
                let window = &mut chat.session.transcript;
                let down = window.append_page(rows(start + 150..start + 200), &live);
                let trim = window.remove(0..50);
                chat.apply_history_changes(vec![down, trim], cx);
                let entries = chat.display_transcript().entries();
                if start == 300 {
                    let clipped = entries[196].key;
                    assert!(
                        chat.chain_open(clipped),
                        "no original member has returned yet"
                    );
                    assert!(!chat.chain_open(entries[161].key));
                    if close {
                        chat.toggle_chain(clipped, cx);
                    }
                } else if start == 500 {
                    assert_ne!(entries[0].key, head);
                    assert_eq!(chat.chain_open(entries[0].key), !close);
                }
                if close && start >= 300 {
                    assert!(
                        chat.open_chains.is_empty(),
                        "absent suffix reopened the run"
                    );
                }
            }
        }
    });
}

#[test]
fn inspected_single_learns_live_calls_but_not_a_different_session_with_identical_rows() {
    use proteus_contracts::domain::{Event, ToolCall};
    with_chat(|chat, cx| {
        let bind = |chat: &mut Chat, id, stream: &str| {
            chat.session.cursor.begin_connection();
            assert!(
                chat.session
                    .cursor
                    .accept(&AppServerEvent::SessionSnapshot {
                        snapshot: Box::new(AppSessionSnapshot {
                            session_id: Uuid::from_u128(id),
                            stream_id: stream.into(),
                            seq: 1,
                            root_thread_id: None,
                            transcript: vec![],
                            history: None,
                            execution: Default::default(),
                        }),
                    })
            );
        };
        bind(chat, 1, "first");
        let change = chat.session.transcript.reset(rows(500..501));
        chat.apply_change(change, cx);
        chat.toggle_expanded(chat.display_transcript().entries()[0].key, cx);
        for id in ["call-501", "call-502"] {
            let change = chat.session.transcript.apply_runtime_owned(
                Uuid::nil(),
                Event::ToolCallRequested {
                    call: ToolCall::new(id, "shell", serde_json::Value::Null),
                    parent_call_id: None,
                },
            );
            chat.apply_change(change, cx);
        }
        assert_eq!(chat.open_chains.len(), 3);
        let gone = chat.session.transcript.remove(0..3);
        chat.apply_change(gone, cx);
        assert!(chat.open_chains.is_empty());
        bind(chat, 1, "reconnected");
        let returned = chat.session.transcript.prepend(rows(501..503));
        chat.apply_change(returned, cx);
        assert_eq!(chat.open_chains.len(), 2);
        bind(chat, 2, "replacement");
        chat.apply_changes([], cx); // An identical baseline needs no list edits.
        assert!(chat.open_chains.is_empty());
        assert!(chat.chain_memory.runs.is_empty());
    });
}

#[test]
fn disclosure_budget_limits_both_the_number_and_length_of_remembered_runs() {
    let mut runs = VecDeque::new();
    for id in 0..=MAX_RUNS as u64 {
        update(&mut runs, &[id], Some(true));
    }
    assert_eq!(runs.len(), MAX_RUNS);
    assert!(!update(&mut runs, &[0], None));
    for id in 100..100 + 2 * MAX_CALLS as u64 {
        assert!(update(&mut runs, &[1, id], None));
    }
    assert_eq!(runs.back().unwrap().calls.len(), MAX_CALLS);
    assert_eq!(runs.back().unwrap().order.len(), MAX_CALLS);
    assert!(!update(&mut runs, &[1], Some(false)));
    assert_eq!(runs.len(), MAX_RUNS - 1);
}

#[test]
fn missing_call_ids_require_a_real_message_identity_not_a_matching_body() {
    let mut messages = rows(500..504);
    for message in &mut messages {
        message.tool.as_mut().unwrap().call_id.clear();
    }
    messages[1].message_id = Some(Uuid::from_u128(2));
    messages[2].message_id = None;
    messages[3].message_id = Some(Uuid::nil());
    let mut transcript = Transcript::default();
    transcript.reset(messages);
    let hash = RandomState::new();
    let ids: Vec<_> = transcript
        .entries()
        .iter()
        .map(identities(&hash, &transcript, false))
        .collect();
    assert!(ids[0].is_some() && ids[1].is_some());
    assert_ne!(ids[0], ids[1]);
    assert_eq!(ids[2..], [None, None]);
}
