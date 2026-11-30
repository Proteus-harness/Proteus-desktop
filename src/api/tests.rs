use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

use proteus_contracts::contracts::{ApprovalCacheScope, UserInputResponse};
use proteus_contracts::domain::new_message_id;

use super::Api;

#[test]
fn commands_without_output_accept_acknowledgements_and_report_rejections() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, error) in [
            ("POST /user-input?", None),
            ("POST /approval?", None),
            ("POST /cancel?", None),
            ("POST /queue/delete ", None),
            ("POST /user-input?", Some("unknown user input request id")),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert!(first.starts_with(path), "{first}");
            let mut size = None;
            loop {
                let mut header = String::new();
                let received = reader.read_line(&mut header).unwrap();
                assert_ne!(received, 0, "incomplete HTTP request");
                if header == "\r\n" {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    size = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; size.unwrap()];
            reader.read_exact(&mut body).unwrap();
            let command: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let response = serde_json::json!({
                "type": "response",
                "id": command["id"],
                "ok": error.is_none(),
                "output": null,
                "error": error,
            })
            .to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
    });

    let api = Api::new(&origin, "synthetic");
    let session = Path::new("/synthetic/session");
    api.answer_user_input(session, "question", UserInputResponse::empty())
        .unwrap();
    api.approve(session, "approval", true, ApprovalCacheScope::ExactCall)
        .unwrap();
    api.cancel(session, "run").unwrap();
    api.delete_queued(session, new_message_id()).unwrap();
    let error = api
        .answer_user_input(session, "missing", UserInputResponse::empty())
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "/user-input: unknown user input request id"
    );
    server.join().unwrap();
}
