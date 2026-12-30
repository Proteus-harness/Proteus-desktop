//! Session shutdown is not an app-wide backend failure.
use std::cell::RefCell;
use std::rc::Rc;

use ::gpui::TestAppContext;
use proteus_contracts::app_protocol::{AppPendingRequests, AppRun, AppRunStatus};

use super::*;
use crate::api::Api;
use crate::ui::chat::{ChatState, ComposerExtras, Session};

#[::core::prelude::v1::test]
fn session_shutdown_only_emits_session_state_and_preserves_shared_api_identity() {
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let mut window = cx.add_empty_window().clone();
    let api = Api::new("http://127.0.0.1:1", "synthetic-unused-token");
    let connection = api.connection_id();
    let chat = window.update(|window, cx| {
        cx.new(|cx| {
            let extras: ComposerExtras = Rc::new(|_, _, _| None);
            let mut session = Session::new("synthetic-session".into());
            session.stream_connected();
            session.execution.active = Some(AppRun {
                run_id: "observed-run".into(),
                options: Default::default(),
                status: AppRunStatus::Running,
                error: None,
            });
            session.feedback.execution(&session.execution);
            session.pending = Some(
                AppPendingRequests::new(uuid::Uuid::from_u128(1), "observed-stream".into()).into(),
            );
            Chat::base(
                // Reconnect exercises local state without issuing config HTTP.
                // The shared API identity is attached before session Shutdown.
                None,
                WeakEntity::new_invalid(),
                session,
                extras,
                window,
                cx,
            )
        })
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let _subscription = cx.update(|cx| {
        let events = events.clone();
        cx.subscribe(&chat, move |_, event: &ChatEvent, _| {
            events
                .borrow_mut()
                .push(matches!(event, ChatEvent::SessionStateChanged(_)));
        })
    });
    cx.run_until_parked();

    // A failed connection is uncertain, not a completed/cancelled run.
    chat.update(&mut cx, |chat, cx| {
        chat.projection_supported = true;
        chat.projection.revision = uuid::Uuid::new_v4();
        chat.projection.tools.insert("session-local-id".into());
        let pending = chat.projection_requests.request().unwrap();
        chat.apply(PumpItem::Disconnected("os error 111".into()), cx);
        assert!(!chat.projection_supported && chat.projection.tools.is_empty());
        assert!(!chat.projection_requests.finish(pending).apply);
        assert_eq!(chat.session.state(), ChatState::Trouble("Переподключение…"));
        assert_eq!(
            chat.session.execution.active.as_ref().unwrap().run_id,
            "observed-run"
        );
        assert!(chat.session.pending.is_some());
        assert!(!chat.session.thinking());
        chat.apply(PumpItem::Connected, cx);
        assert_eq!(chat.session.state(), ChatState::Busy("Работает…"));
        assert!(chat.session.link_error.is_none());
    });
    cx.run_until_parked();
    assert_eq!(&*events.borrow(), &[true, true]);
    events.borrow_mut().clear();

    chat.update(&mut cx, |chat, cx| {
        chat.api = Some(api);
        assert!(chat.can_pick_images());
        assert!(chat.apply(PumpItem::Event(Box::new(AppServerEvent::Shutdown)), cx));
        assert_eq!(chat.api.as_ref().unwrap().connection_id(), connection);
        assert_eq!(chat.session.state(), ChatState::Trouble("Сессия закрыта"));
        assert_eq!(chat.session.input_unavailable(), Some("Сессия закрыта"));
        assert!(!chat.session.connected);
        assert!(!chat.session.thinking());
        assert!(chat.session.pending.is_none());
        // Shutdown does not fabricate a canonical outcome for the last run.
        assert_eq!(
            chat.session.execution.active.as_ref().unwrap().run_id,
            "observed-run"
        );
        assert!(chat.session.execution.last.is_none());
    });
    // A still-mounted attachment action must not open a file picker after shutdown.
    window.update(|window, cx| chat.update(cx, |chat, cx| chat.choose_images(window, cx)));
    cx.run_until_parked();
    assert!(!cx.did_prompt_for_paths());
    assert_eq!(
        &*events.borrow(),
        &[true],
        "session Shutdown must not emit an app-wide backend-stopped signal"
    );
}

#[::core::prelude::v1::test]
fn background_child_completion_notifies_saved_document_without_a_live_progress_row() {
    use proteus_contracts::app_protocol::AppSessionSnapshot;
    use proteus_contracts::domain::{EventContext, EventEnvelope};
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let chat = window.update(|window, cx| {
        cx.new(|cx| {
            Chat::base(
                None,
                WeakEntity::new_invalid(),
                Session::new("parent".into()),
                Rc::new(|_, _, _| None),
                window,
                cx,
            )
        })
    });
    let completed = Rc::new(RefCell::new(Vec::new()));
    let _subscription = cx.update(|cx| {
        let completed = completed.clone();
        cx.subscribe(&chat, move |_, event: &ChatEvent, _| {
            if matches!(event, ChatEvent::CatalogUpdated) {
                completed
                    .borrow_mut()
                    .push(("catalog".into(), String::new()));
            }
            if let ChatEvent::SubagentLifecycle {
                child_thread_id,
                status,
            } = event
            {
                completed
                    .borrow_mut()
                    .push((child_thread_id.clone(), status.clone()));
            }
        })
    });
    let session = uuid::Uuid::from_u128(1);
    let root = uuid::Uuid::from_u128(2);
    let child = uuid::Uuid::from_u128(3);
    chat.update(&mut cx, |chat, cx| {
        chat.apply(PumpItem::Connected, cx);
        chat.apply(
            PumpItem::Event(Box::new(AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: session,
                    stream_id: "parent-stream".into(),
                    seq: 0,
                    root_thread_id: Some(root),
                    transcript: Vec::new(),
                    history: None,
                    execution: Default::default(),
                }),
            })),
            cx,
        );
        chat.apply(
            PumpItem::Event(Box::new(AppServerEvent::Runtime {
                envelope: Box::new(EventEnvelope::new(
                    EventContext::new(session, root, None),
                    1,
                    RuntimeEvent::SubagentSessionBound {
                        child_thread_id: child,
                        session_id: uuid::Uuid::from_u128(4),
                        session_dir: "/saved/exact-child".into(),
                    },
                )),
            })),
            cx,
        );
        chat.apply(
            PumpItem::Event(Box::new(AppServerEvent::Runtime {
                envelope: Box::new(EventEnvelope::new(
                    EventContext::new(session, root, None),
                    2,
                    RuntimeEvent::SubagentFinished {
                        role: "explorer".into(),
                        status: "completed".into(),
                        iterations: 2,
                        child_thread_id: child,
                    },
                )),
            })),
            cx,
        );
        assert!(
            chat.session.transcript.entries().is_empty(),
            "completion need not manufacture a progress row"
        );
    });
    cx.run_until_parked();
    assert_eq!(
        &*completed.borrow(),
        &[
            ("catalog".into(), String::new()),
            (child.to_string(), "completed".into())
        ]
    );
}

#[::core::prelude::v1::test]
fn first_confirmed_input_titles_an_unlisted_chat_until_the_catalog_catches_up() {
    use super::super::ChatEvent;
    use crate::tabs::ChatKey;
    use crate::ui::{prefs, workspace::Workspace};
    use proteus_contracts::app_protocol::{AppSessionSnapshot, AppSessionSummary};
    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        prefs::init_in_memory(cx);
    });
    let visual = app.add_empty_window();
    let key = ChatKey::Proteus("/fixture/new".into());
    let dir = key.proteus_dir().unwrap().to_path_buf();
    let tab = key.tab_id();
    let id = uuid::Uuid::from_u128(7);
    let (workspace, chat) = visual.update(|window, cx| {
        let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
        let chat = cx.new(|cx| {
            Chat::base(
                None,
                workspace.downgrade(),
                Session::new(dir.clone()),
                Rc::new(|_, _, _| None),
                window,
                cx,
            )
        });
        workspace.update(cx, |ws, cx| {
            ws.select_chat_space(&key, cx);
            ws.update_tabs(cx, |tabs| tabs.open(&tab, |_| false));
            ws.session_projects.insert(dir.clone(), "/fixture".into());
            ws.bind_chat(&tab, chat.clone(), cx);
        });
        (workspace, chat)
    });
    assert!(workspace.read_with(&app, |ws, cx| ws.test_tab_busy(&tab, cx)));
    chat.update(&mut app, |chat, cx| {
        chat.apply(PumpItem::Connected, cx);
        chat.apply_event(
            AppServerEvent::SessionSnapshot {
                snapshot: Box::new(AppSessionSnapshot {
                    session_id: id,
                    stream_id: "first".into(),
                    seq: 1,
                    root_thread_id: None,
                    transcript: vec![],
                    history: None,
                    execution: Default::default(),
                }),
            },
            cx,
        );
        cx.emit(ChatEvent::Sent);
    });
    workspace.read_with(&app, |ws, _| {
        assert!(ws.chats.contains_key(&tab));
        assert!(ws.sessions.is_empty());
    });
    assert!(!workspace.read_with(&app, |ws, cx| ws.test_tab_busy(&tab, cx)));
    let name = "🚀".repeat(80);
    chat.update(&mut app, |chat, cx| {
        for text in [format!("  {name}extra\nline"), "second".into()] {
            chat.apply_event(
                AppServerEvent::UserMessageSubmitted {
                    text,
                    images: vec![],
                },
                cx,
            );
        }
    });
    workspace.update(&mut app, |ws, cx| {
        let row =
            |preview| AppSessionSummary::new(dir.clone(), id, "/fixture".into(), 1, None, preview);
        assert_eq!(ws.test_tab_title(&tab, cx).as_str(), name);
        for rows in [vec![], vec![row(None)]] {
            ws.set_sessions(rows, cx);
            assert_eq!(ws.sessions.len(), 1);
            assert_eq!(ws.sessions[0].preview.as_deref(), Some(name.as_str()));
            assert_eq!(ws.sessions[0].proteus_session_id, Some(id));
        }
        prefs::update(cx, |p| p.sessions.rename(&key, "Моё название"));
        ws.set_sessions(vec![row(Some("Каталог".into()))], cx);
        assert_eq!(ws.test_tab_title(&tab, cx).as_str(), "Моё название");
        prefs::update(cx, |p| p.sessions.rename(&key, ""));
        assert_eq!(ws.test_tab_title(&tab, cx).as_str(), "Каталог");
        let mut reused = row(None);
        reused.session_id = uuid::Uuid::from_u128(8);
        ws.set_sessions(vec![reused], cx);
        assert!(ws.sessions[0].preview.is_none());
    });
    chat.update(&mut app, |_, cx| {
        ChatEvent::first_input("late", Some(id), cx)
    });
    workspace.read_with(&app, |ws, _| assert!(ws.sessions[0].preview.is_none()));
}

#[::core::prelude::v1::test]
fn paused_reader_keeps_streamed_text_events_and_can_jump_to_the_latest_tail() {
    use proteus_contracts::app_protocol::{AppSessionSnapshot, AppTranscriptMessage};
    use proteus_contracts::domain::{EventContext, EventEnvelope};
    use uuid::Uuid;

    let mut app = TestAppContext::single();
    app.disable_accessibility();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
        crate::ui::prefs::update_visual(cx, |prefs| {
            for extension in crate::ui::extensions::catalog() {
                if extension.manifest.surfaces.content.is_some() {
                    prefs.extensions.set_enabled(extension.id(), false);
                }
            }
        });
        cx.set_reduce_motion(true);
    });
    let visual = app.add_empty_window();
    visual.simulate_resize(size(px(920.), px(620.)));
    let id = Uuid::from_u128;
    let composer_builds = Rc::new(std::cell::Cell::new(0));
    let chat = visual.update(|window, cx| {
        window.set_view_retention(true);
        let builds = composer_builds.clone();
        let mut session = Session::new("/synthetic/paused-stream".into());
        session.stream_connected();
        let baseline = AppServerEvent::SessionSnapshot {
            snapshot: Box::new(AppSessionSnapshot {
                session_id: id(1),
                stream_id: "paused".into(),
                seq: 1,
                root_thread_id: Some(id(10)),
                transcript: Vec::new(),
                history: None,
                execution: Default::default(),
            }),
        };
        assert!(session.cursor.accept(&baseline));
        session.root_thread = Some(id(10));
        session.transcript.set_root_thread(session.root_thread);
        let messages = (0..60)
            .map(|i| AppTranscriptMessage {
                message_id: Some(id(100 + i)),
                timestamp_ms: None,
                role: "assistant".into(),
                phase: None,
                text: "start".into(),
                turn_metrics: None,
                streaming: i == 59,
                images: vec![],
                subagent: None,
                tool: None,
            })
            .collect();
        let change = session.transcript.reset(messages);
        let chat = cx.new(|cx| {
            let mut chat = Chat::base(
                None,
                WeakEntity::new_invalid(),
                session,
                Rc::new(move |_, slot, _| {
                    if slot == crate::ui::chat::ComposerSlot::ControlsStart {
                        builds.set(builds.get() + 1);
                    }
                    None
                }),
                window,
                cx,
            );
            chat.apply_change(change, cx);
            chat
        });
        window.replace_root(cx, |window, cx| {
            gpui_kit::component::Root::new(chat.clone(), window, cx)
        });
        chat
    });
    let scroller = visual.update(|_, cx| chat.read(cx).scroller.clone());
    let settle = |visual: &mut ::gpui::VisualTestContext| {
        for _ in 0..6 {
            visual.update(|window, cx| window.simulate_next_frame(cx));
            visual.run_until_parked();
        }
    };
    settle(visual);
    let events = Rc::new(RefCell::new(Vec::new()));
    let _subscription = visual.update(|_, cx| {
        let events = events.clone();
        cx.subscribe(&chat, move |_, event: &ChatEvent, _| {
            if let ChatEvent::SessionEntriesChanged { change, .. } = event {
                events.borrow_mut().push(*change);
            }
        })
    });
    let list_changed = Rc::new(std::cell::Cell::new(false));
    let _scroll = visual.update(|_, cx| {
        let changed = list_changed.clone();
        cx.observe(&scroller, move |_, _| changed.set(true))
    });
    let send = |visual: &mut ::gpui::VisualTestContext, number, message, offset, text: &str| {
        list_changed.set(false);
        chat.update(visual, |chat, cx| {
            let envelope = EventEnvelope::new(
                EventContext::new(id(1), id(10), Some(id(3))),
                number,
                RuntimeEvent::AssistantTextDelta {
                    message_id: id(message),
                    offset,
                    phase: None,
                    text: text.into(),
                },
            );
            let notify_chat = chat.apply_batch(
                ReadyBatch::One(PumpItem::Event(Box::new(AppServerEvent::Runtime {
                    envelope: Box::new(envelope),
                }))),
                cx,
            );
            if notify_chat {
                cx.notify();
            }
            notify_chat
        })
    };
    assert!(send(visual, 2, 159, 5, "…"));
    scroller.update(visual, |state, cx| state.jump_to_loaded_row(5, None, cx));
    settle(visual);
    let anchor = visual.update(|_, cx| scroller.read(cx).visible_rows());
    assert!(anchor.contains(&5) && !anchor.contains(&59));
    assert!(!send(visual, 3, 159, 8, " старый ответ"));
    assert!(!list_changed.get());
    assert!(!send(visual, 4, 159, 8, " новый"));
    assert!(!list_changed.get());
    assert_eq!(
        visual.update(|_, cx| scroller.read(cx).visible_rows()),
        anchor
    );
    scroller.update(visual, |state, cx| state.scroll_to_end_immediately(cx));
    settle(visual);
    assert!(visual.update(|_, cx| scroller.read(cx).visible_rows().contains(&59)));
    // The tail is visible again. Measure and paint the reply immediately,
    // without re-rendering the composer or dropping a projection event.
    let settled = composer_builds.get();
    assert_ne!(settled, 0);
    assert!(!send(visual, 5, 159, "start… новый".len(), " ответ"));
    assert!(list_changed.get());
    settle(visual);
    visual.update(|_, cx| {
        let entries = chat.read(cx).session.transcript.entries();
        assert_eq!(entries.len(), 60);
        assert_eq!(&*entries[59].text, "start… новый ответ");
    });
    assert_eq!(composer_builds.get(), settled);
    assert_eq!(&*events.borrow(), &[Change::Updated(59); 4]);

    // Emptying or restarting the answer changes the activity footer, even
    // if the run is still in the writing phase. Both require the whole chat.
    assert!(send(visual, 6, 159, 0, ""));
    assert!(send(visual, 7, 159, 0, "Снова"));
    assert!(composer_builds.get() > settled);

    // A fresh row at the visible edge need not wait for its opacity to rise.
    assert!(send(visual, 8, 160, 0, "Сразу"));
    chat.read_with(visual, |chat, _| {
        let first = chat.session.transcript.entries().last().unwrap();
        assert_eq!(first.text.as_ref(), "Сразу");
        assert_eq!(chat.row_of(first.key), Some(60));
        assert!(!chat.fresh_rows.is_fresh(first.key));
    });

    // A tab parked while following the tail still has valid (old) bounds.
    // Its list stays quiet, even across repeated layout changes in sibling
    // tabs. Every delta must still reach observers, including corrections.
    settle(visual);
    let before = events.borrow().len();
    chat.update(visual, |chat, cx| chat.set_tab_visible(false, cx));
    let mut expected = String::from("Сразу");
    for i in 0..100 {
        if i == 50 {
            chat.update(visual, |chat, cx| chat.set_tab_visible(false, cx));
            expected.truncate("Сразу".len());
        }
        assert!(!send(visual, 9 + i, 160, expected.len(), " ещё"));
        assert!(!list_changed.get());
        expected.push_str(" ещё");
    }
    assert_eq!(events.borrow().len(), before + 100);
    chat.read_with(visual, |chat, _| {
        let entries = chat.session.transcript.entries();
        assert_eq!(&*entries[60].text, expected);
    });
    chat.update(visual, |chat, cx| chat.set_tab_visible(true, cx));
    assert!(list_changed.replace(false));
    chat.update(visual, |chat, cx| chat.set_tab_visible(true, cx));
    assert!(!list_changed.get());
    settle(visual);
    assert!(!send(visual, 109, 160, expected.len(), "!"));
    assert!(list_changed.get());
}

#[::core::prelude::v1::test]
fn question_submission_keeps_draft_on_error_and_blocks_repeats_until_snapshot() {
    use crate::ui::chat::actions::AnswerAction;
    use proteus_contracts::contracts::{UserInputQuestion, UserInputRequest};
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = Api::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
    );
    let server = std::thread::spawn(move || {
        for ok in [false, true] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut size = None;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':')
                    && key.eq_ignore_ascii_case("content-length")
                {
                    size = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; size.unwrap()];
            reader.read_exact(&mut body).unwrap();
            let command: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(command["request_id"], "request");
            assert_eq!(command["response"]["answers"].get("q").is_some(), ok);
            let reply = serde_json::json!({
                "type": "response", "id": command["id"], "ok": ok,
                "error": (!ok).then_some("try again"), "output": null,
            })
            .to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        }
    });

    let mut app = TestAppContext::single();
    app.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let cx = app.add_empty_window();
    let mut pending = AppPendingRequests::new(uuid::Uuid::from_u128(1), "stream".into());
    pending.user_inputs.push(UserInputRequest::new(
        "request",
        "/synthetic".into(),
        vec![UserInputQuestion::new("q", "", "Choose", vec![])],
    ));
    let chat = cx.update(|window, cx| {
        let mut session = Session::new("/synthetic".into());
        session.stream_connected();
        session.pending = Some(pending.clone().into());
        cx.new(|cx| {
            Chat::base(
                Some(api),
                WeakEntity::new_invalid(),
                session,
                Rc::new(|_, _, _| None),
                window,
                cx,
            )
        })
    });

    chat.update(cx, |chat, cx| {
        chat.user_input.toggle("request", "q", "choice", false);
        chat.submit_user_input("request", AnswerAction::Skip("q"), cx);
        chat.submit_user_input("request", AnswerAction::Dismiss, cx);
        assert!(chat.user_input_request("request").is_none());
    });
    cx.run_until_parked();
    chat.update(cx, |chat, cx| {
        assert!(chat.user_input_request("request").is_some());
        assert!(chat.user_input.is_selected("request", "q", "choice"));
        chat.submit_user_input("request", AnswerAction::Send, cx);
    });
    cx.run_until_parked();
    server.join().unwrap();
    chat.update(cx, |chat, cx| {
        assert!(chat.answers_in_flight.contains("request"));
        chat.submit_user_input("request", AnswerAction::Dismiss, cx);
        for (seq, accepted) in [(1, true), (1, false), (0, false), (2, true)] {
            pending.seq = seq;
            let shown = chat.apply(
                PumpItem::Event(Box::new(AppServerEvent::PendingRequestsUpdated {
                    snapshot: Box::new(pending.clone()),
                })),
                cx,
            );
            assert_eq!(shown, accepted);
            let waiting = seq != 2;
            assert_eq!(chat.answers_in_flight.contains("request"), waiting);
            assert_eq!(
                chat.user_input.is_selected("request", "q", "choice"),
                waiting
            );
            // Only the next accepted revision may remove the question.
            pending.user_inputs.clear();
        }
    });
}
