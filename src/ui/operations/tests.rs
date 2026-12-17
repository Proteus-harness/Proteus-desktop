use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpListener,
    time::Duration,
};

use super::*;
use crate::api::Api;

#[::core::prelude::v1::test]
fn closing_the_document_keeps_the_request_and_reopening_can_read_the_result() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let expected_id = ExecutionId::from_uuid(Uuid::from_u128(1729));
    let (closed, wait_until_closed) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        for submission in [true, false] {
            let (mut request, _) = server.accept().unwrap();
            request
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&request);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if submission {
                assert_eq!(line, "POST /executions/aggregate HTTP/1.1\r\n");
            } else {
                assert_eq!(line, format!("GET /executions/{expected_id} HTTP/1.1\r\n"));
            }
            let mut authenticated = false;
            let mut size = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("authorization") {
                        authenticated = value.trim() == "Bearer standalone-fixture";
                    } else if name.eq_ignore_ascii_case("content-length") {
                        size = value.trim().parse().unwrap();
                    }
                }
            }
            assert!(authenticated);
            if submission {
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                let body: SubmitAggregateExecution = serde_json::from_slice(&body).unwrap();
                assert_eq!(body.values, [3, -1, 7]);
                assert!(!body.submission_id.is_nil());
                wait_until_closed
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
            } else {
                assert_eq!(size, 0);
            }
            let response = serde_json::json!({
                "state": "completed",
                "execution_id": expected_id,
                "result": { "count": 3, "sum": 9, "min": -1, "max": 7 }
            });
            let response = response.to_string();
            write!(
                request,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len(),
            ).unwrap();
        }
    });

    let mut cx = ::gpui::TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::prefs::init_in_memory(cx);
    });
    let window = cx.add_empty_window();
    let workspace = window.update(|window, cx| cx.new(|cx| Workspace::test_empty(window, cx)));
    let state = window.update(|window, cx| {
        let view = workspace.update(cx, |workspace, cx| {
            workspace.test_set_core(Api::new(&origin, "standalone-fixture"));
            workspace.open_operations(window, cx);
            workspace.space_views.documents[TAB]
                .view
                .clone()
                .downcast::<Operations>()
                .unwrap()
        });
        let state = view.update(cx, |view, cx| {
            view.values
                .update(cx, |input, cx| input.set_value("3, −1, 7", window, cx));
            view.submit(cx);
            assert!(view.state.read(cx).running);
            view.state.clone()
        });
        workspace.update(cx, |workspace, cx| {
            workspace.close_tab(TAB, window, cx);
            assert!(!workspace.space_views.documents.contains_key(TAB));
            assert!(!workspace.layout.contains(TAB));
            assert!(workspace.chats.is_empty());
        });
        state
    });
    closed.send(()).unwrap();
    window.run_until_parked();
    state.read_with(&*window, |state, _| {
        assert!(!state.running);
        assert!(state.error.is_none(), "{:?}", state.error);
        let result = state.result.as_ref().unwrap();
        assert_eq!(execution_id(result), expected_id);
        assert_eq!(
            result_text(result),
            "Чисел: 3 · Сумма: 9 · Минимум: -1 · Максимум: 7"
        );
    });

    window.update(|window, cx| {
        let view = workspace.update(cx, |workspace, cx| {
            workspace.open_operations(window, cx);
            workspace.space_views.documents[TAB]
                .view
                .clone()
                .downcast::<Operations>()
                .unwrap()
        });
        view.update(cx, |view, cx| {
            view.saved_id.update(cx, |input, cx| {
                input.set_value(expected_id.to_string(), window, cx)
            });
            view.read_saved(cx);
            assert!(state.read(cx).running);
        });
    });
    window.run_until_parked();
    worker.join().unwrap();
    state.read_with(&*window, |state, _| {
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(state.result.as_ref().map(execution_id), Some(expected_id));
    });
}

#[::core::prelude::v1::test]
fn bounded_numbers_and_retry_key_match_the_same_submission() {
    assert_eq!(
        parse_values(" -4, 3, −2 1000000 ").unwrap(),
        [-4, 3, -2, 1_000_000]
    );
    for input in ["", "−1000001", "1.5", "1e3"] {
        assert!(parse_values(input).is_err());
    }
    assert!(parse_values(&"1 ".repeat(64)).is_ok());
    assert!(parse_values(&"1 ".repeat(65)).is_err());

    let mut state = ExecutionState::default();
    let first = state.submission_for(vec![1, 2]);
    assert_eq!(
        first.submission_id,
        state.submission_for(vec![1, 2]).submission_id
    );
    let execution_id = ExecutionId::from_uuid(Uuid::from_u128(1));
    state.accept_result(true, ExecutionResult::Pending { execution_id });
    assert_eq!(
        first.submission_id,
        state.submission_for(vec![1, 2]).submission_id
    );
    let result = proteus_contracts::record_store::AggregateResult {
        count: 2,
        sum: 3,
        min: 1,
        max: 2,
    };
    state.accept_result(
        false,
        ExecutionResult::Completed {
            execution_id: ExecutionId::from_uuid(Uuid::from_u128(2)),
            result: result.clone(),
        },
    );
    assert_eq!(
        first.submission_id,
        state.submission_for(vec![1, 2]).submission_id
    );
    state.accept_result(
        false,
        ExecutionResult::Completed {
            execution_id,
            result,
        },
    );
    assert_ne!(
        first.submission_id,
        state.submission_for(vec![1, 2]).submission_id
    );
}
