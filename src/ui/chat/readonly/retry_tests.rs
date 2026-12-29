//! A terminal child remains a document even when its saved tail fails to load.
use super::*;
use ::gpui::{TestAppContext, VisualTestContext};
use std::cell::Cell;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;

#[derive(Default)]
struct RetryBounds(Cell<Option<Bounds<Pixels>>>);

impl Global for RetryBounds {}

pub(super) fn capture_retry(bounds: Bounds<Pixels>, _: &mut Window, cx: &mut App) {
    if let Some(retry) = cx.try_global::<RetryBounds>() {
        retry.0.set(Some(bounds));
    }
}

fn serve_tail() -> (Api, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = Api::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
    );
    let server = std::thread::spawn(move || {
        let row = r#"{"revision":"saved","start":0,"total":1,"messages":[{"role":"user","text":"Recovered","images":[],"streaming":false}]}"#;
        for (status, body) in [
            ("503 Unavailable", "temporarily unavailable"),
            ("200 OK", row),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(
                line.replace("%2F", "/"),
                "GET /history/page?session_dir=/saved/child HTTP/1.1\r\n"
            );
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    (api, server)
}

fn open(cx: &mut VisualTestContext, api: Api) -> (Entity<Workspace>, Entity<Chat>, String) {
    let parent = crate::tabs::chat(std::path::Path::new("/saved/parent"));
    let target = Target {
        owner: parent.clone(),
        parent: parent.clone(),
        child_thread_id: Some("finished".into()),
        session: AppSubagentSession {
            session_dir: "/saved/child".into(),
            session_id: uuid::Uuid::from_u128(42),
        },
    };
    // Persisted IDs need not use the current serializer's field layout.
    let id = format!("{PREFIX}{}", serde_json::to_string_pretty(&target).unwrap());
    cx.update(|window, cx| {
        let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
        let chat = workspace.update(cx, |ws, cx| {
            ws.test_set_api(api);
            // A detached document pane owns no parent runtime/catalog requests.
            ws.layout.open(&id, |_| false);
            assert!(ws.spaces.set_active(Some(&parent), ws.layout.clone()));
            ws.ensure_document(&id, window, cx)
                .unwrap()
                .view
                .downcast::<Chat>()
                .ok()
                .unwrap()
        });
        chat.update(cx, |chat, cx| {
            chat.readonly_source_changed(Some("completed".into()), false, false, cx)
        });
        (workspace, chat, id)
    })
}

fn app() -> TestAppContext {
    let cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
        cx.set_global(RetryBounds::default());
    });
    cx
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
}

#[::core::prelude::v1::test]
fn failed_finished_child_retries_in_place_only_on_request() {
    let (api, server) = serve_tail();
    let mut app = app();
    let cx = app.add_empty_window();
    let (_workspace, chat, _id) = open(cx, api);
    cx.update(|window, cx| {
        window.replace_root(cx, |window, cx| {
            gpui_kit::component::Root::new(chat.clone(), window, cx)
        })
    });
    draw(cx);
    cx.executor()
        .advance_clock(crate::ui::motion::SAVED_CHAT_REFRESH * 3);
    draw(cx);
    chat.read_with(cx, |chat, _| {
        let binding = chat.readonly.as_ref().unwrap();
        assert!(binding.error.as_ref().unwrap().contains("503"));
        assert!(!binding.loaded && !binding.refresh_pending && !chat.history.read_in_flight());
    });
    let retry = cx
        .update(|_, cx| cx.global::<RetryBounds>().0.get())
        .expect("in-place retry")
        .center();
    cx.simulate_click(retry, Default::default());
    draw(cx);
    cx.update(|window, cx| {
        // Presence can be recorded on an earlier frame that is reused.
        // Take a fresh measurement only to verify the button disappeared.
        cx.global::<RetryBounds>().0.set(None);
        window.refresh();
    });
    draw(cx);
    assert!(
        cx.update(|_, cx| cx.global::<RetryBounds>().0.get())
            .is_none()
    );
    chat.read_with(cx, |chat, _| {
        assert_eq!(
            chat.display_transcript().entries()[0].text.as_ref(),
            "Recovered"
        );
        let binding = chat.readonly.as_ref().unwrap();
        assert!(binding.loaded && binding.error.is_none() && !binding.refresh_pending);
        assert!(chat._pump.is_none());
    });
    server.join().unwrap();
}

#[::core::prelude::v1::test]
fn failed_finished_child_retry_cannot_apply_after_close_or_revision_change() {
    for close in [true, false] {
        let (api, server) = serve_tail();
        let mut app = app();
        let cx = app.add_empty_window();
        let (ws, chat, id) = open(cx, api);
        cx.update(|_, cx| chat.update(cx, |chat, cx| chat.ensure_readonly_history(cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            chat.update(cx, |chat, cx| {
                assert!(chat.readonly.as_ref().unwrap().error.is_some());
                if close {
                    chat.retry_failed_readonly_history(cx);
                    chat.ensure_readonly_history(cx);
                } else {
                    // A lifecycle read can start before the old error button is repainted.
                    chat.readonly_source_changed(Some("failed".into()), false, true, cx);
                }
                let admitted = chat.history.saved_tail_read().unwrap();
                chat.retry_failed_readonly_history(cx);
                chat.ensure_readonly_history(cx);
                assert_eq!(chat.history.saved_tail_read(), Some(admitted));
                assert!(!chat.readonly.as_ref().unwrap().dirty, "no trailing retry");
                if !close {
                    chat.show_latest(cx);
                }
            });
            if close {
                ws.update(cx, |ws, cx| ws.close_tab(&id, window, cx));
            }
        });
        cx.run_until_parked();
        let entity = chat.entity_id();
        chat.read_with(cx, |chat, cx| {
            let binding = chat.readonly.as_ref().unwrap();
            assert!(!binding.loaded && !chat.history.read_in_flight());
            assert!(chat.display_transcript().entries().is_empty());
            assert_eq!(ws.read(cx).document_current(&id, entity), !close);
        });
        server.join().unwrap();
    }
}

#[::core::prelude::v1::test]
fn folded_saved_tail_loads_its_prompt_without_a_live_session_or_permanent_header() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = Api::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
    );
    let server = std::thread::spawn(move || {
        let tools: Vec<_> = (1..=50).map(|id| serde_json::json!({
            "role":"system", "text":"", "images":[], "streaming":false,
            "tool":{"call_id":id.to_string(), "name":"shell", "args":{}, "status":"done", "result":"ok", "metadata":{}}
        })).collect();
        for (start, messages) in [
            (1, tools),
            (
                0,
                vec![
                    serde_json::json!({"role":"user","text":"Original prompt","images":[],"streaming":false}),
                ],
            ),
        ] {
            // The timeline may request its turn index before the older page.
            loop {
                let (mut socket, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&socket).lines();
                let request = lines.next().unwrap().unwrap();
                for line in lines {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let timeline = request.starts_with("GET /history/turns?");
                let body = if timeline {
                    serde_json::json!({"revision":"saved", "total":51, "user_rows":[0]})
                } else {
                    assert!(request.starts_with("GET /history/page?"), "{request}");
                    if start == 0 {
                        assert!(request.contains("before=1&") && request.contains("revision=saved"),"{request}");
                    }
                    serde_json::json!({"revision":"saved", "total":51, "start":start, "messages":messages})
                }.to_string();
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                if !timeline {
                    break;
                }
            }
        }
    });
    let mut app = app();
    let cx = app.add_empty_window();
    let (_workspace, chat, _id) = open(cx, api);
    cx.update(|window, cx| {
        window.replace_root(cx, |window, cx| {
            gpui_kit::component::Root::new(chat.clone(), window, cx)
        })
    });
    for _ in 0..5 {
        draw(cx);
    }
    cx.update(|_, cx| {
        chat.update(cx, |chat, cx| {
            assert!(chat.render_readonly_header(cx).is_none());
            let entries = chat.display_transcript().entries();
            assert_eq!(entries.len(), 51);
            assert_eq!(entries[0].text.as_ref(), "Original prompt");
            assert!(chat._pump.is_none() && chat.session.durable_id().is_none());
        })
    });
    server.join().unwrap();
}
