use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

use proteus_contracts::contracts::{ApprovalCacheScope, UserInputResponse};
use proteus_contracts::domain::new_message_id;

use super::Api;

#[test]
fn resume_preview_arrives_while_the_final_ack_is_still_pending() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (page_received, release) = std::sync::mpsc::sync_channel(0);
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("POST /resume/stream "), "{line}");
        let mut size = 0;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                size = value.trim().parse().unwrap();
            }
        }
        let mut request = vec![0; size];
        reader.read_exact(&mut request).unwrap();
        let page = r#"{"type":"history","session_dir":"/synthetic/resume","page":{"revision":"view","start":0,"total":0,"messages":[],"base":null}}"#;
        let final_reply = r#"{"type":"finished","response":{"type":"response","id":null,"ok":false,"error":"catalog unavailable"}}"#;
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}\n", page.len() + final_reply.len() + 2).unwrap();
        release.recv_timeout(Duration::from_secs(3)).unwrap();
        writeln!(socket, "{final_reply}").unwrap();
    });
    let api = Api::new(&origin, "synthetic");
    let session = Path::new("/synthetic/resume");
    let error = api
        .resume_with_preview(session, |dir, page| {
            assert_eq!(dir, session);
            assert_eq!(page.revision, "view");
            page_received.send(()).unwrap();
        })
        .unwrap_err();
    assert!(error.to_string().contains("catalog unavailable"), "{error}");
    server.join().unwrap();
}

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

#[test]
fn stream_accepts_partial_next_record_and_falls_back_for_multiline_data() {
    use super::{EventStream, StreamItem};
    use proteus_contracts::app_protocol::AppServerEvent;

    let first = "event: output\ndata: {\"type\":\"event\",\"event\":{\"type\":\"user_message_submitted\",\"text\":\"я\",\"images\":[]}}\n\n";
    let rest = ": heartbeat\r\n\r\ndata: {\"type\":\"event\",\r\ndata: \"event\":{\"type\":\"user_message_submitted\",\"text\":\"b\",\"images\":[]}}\r\n\r\n";
    let wire = format!("{first}{rest}");
    assert_eq!(
        EventStream::buffered_output(&wire.as_bytes()[..first.len() + 3])
            .unwrap()
            .0,
        first.len()
    );
    assert!(EventStream::buffered_output(&first.as_bytes()[..first.len() - 1]).is_none());
    for capacity in [1, 7, first.len() + 3, wire.len()] {
        let mut stream = EventStream {
            reader: BufReader::with_capacity(
                capacity,
                Box::new(std::io::Cursor::new(wire.as_bytes().to_vec())),
            ),
        };
        for text in ["я", "b"] {
            let Some(Ok(StreamItem::Event(event))) = stream.next() else {
                panic!("missing event");
            };
            assert!(
                matches!(*event, AppServerEvent::UserMessageSubmitted { text: actual, .. } if actual == text)
            );
            if text == "я" {
                assert!(matches!(stream.next(), Some(Ok(StreamItem::Heartbeat))));
            }
        }
        assert!(stream.next().is_none());
    }
}

#[test]
fn transport_timeout_is_not_a_remote_rejection() {
    let wrapped = ureq::Error::Timeout(ureq::Timeout::Global).into_io();
    assert!(super::is_timeout(&wrapped.into()));
    assert!(super::is_timeout(
        &anyhow::Error::new(ureq::Error::Timeout(ureq::Timeout::Global)).context("send")
    ));
    assert!(super::is_timeout(
        &std::io::Error::from(std::io::ErrorKind::TimedOut).into()
    ));
    assert!(!super::is_timeout(&anyhow::anyhow!(
        "/send-async: timeout: global"
    )));
}
