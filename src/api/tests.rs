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
fn typed_sse_envelope_preserves_fragmented_snapshot_and_response_errors() {
    use proteus_contracts::app_protocol::{
        AppServerEvent, AppSessionSnapshot, AppTranscriptMessage, AppTranscriptTool, StdioOutput,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let tool = |row| AppTranscriptTool {
        parent_call_id: None,
        terminal: None,
        call_id: format!("tool-{row}"),
        name: "read_file".into(),
        args: serde_json::json!({"path": "synthetic.txt"}),
        effective_args: None,
        status: "done".into(),
        result: Some("Ж\n界\t\"".repeat(512)),
        metadata: serde_json::json!({
            "parts": (0..16).map(|part| serde_json::json!({"part": part, "flags": [true, false, true]})).collect::<Vec<_>>(),
        }),
    };
    let snapshot = AppSessionSnapshot {
        session_id: uuid::Uuid::from_u128(42),
        stream_id: "synthetic".into(),
        seq: 19,
        root_thread_id: None,
        transcript: (0..50)
            .map(|row| AppTranscriptMessage {
                message_id: None,
                timestamp_ms: Some(row),
                phase: None,
                role: "system".into(),
                text: String::new(),
                images: Vec::new(),
                tool: Some(tool(row)),
                subagent: None,
                streaming: false,
                turn_metrics: None,
            })
            .collect(),
        history: None,
        execution: Default::default(),
    };
    let original = serde_json::to_string(&StdioOutput::Event {
        event: Box::new(AppServerEvent::SessionSnapshot {
            snapshot: Box::new(snapshot),
        }),
    })
    .unwrap();
    assert!(original.len() > 256 * 1024);
    let wire = format!(
        "event: output\ndata: {original}\n\n: heartbeat\n\n{}",
        concat!(
            "data: {\"type\":\"response\",\"id\":null,\"ok\":false,",
            "\"output\":null,\"error\":\"fixture error\"}\n\n",
            "data: {\"event\":{\"type\":\"user_message_submitted\",\"text\":\"next\",",
            "\"images\":[]},\"type\":\"event\"}\n\n",
        )
    );
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.starts_with("GET /events?"), "{line}");
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", wire.len()).unwrap();
        for part in wire.as_bytes().chunks(1801) {
            socket.write_all(part).unwrap();
        }
    });
    let api = Api::new(&origin, "synthetic");
    let mut stream = api.events(Path::new("/synthetic/session")).unwrap();
    let Some(Ok(super::StreamItem::Event(event))) = stream.next() else {
        panic!("missing snapshot");
    };
    assert!(matches!(*event, AppServerEvent::SessionSnapshot { .. }));
    assert_eq!(
        serde_json::to_string(&StdioOutput::Event { event }).unwrap(),
        original
    );
    assert!(matches!(
        stream.next(),
        Some(Ok(super::StreamItem::Heartbeat))
    ));
    let Some(Err(error)) = stream.next() else {
        panic!("missing response error");
    };
    assert_eq!(error.to_string(), "event stream failed: fixture error");
    assert!(matches!(
        stream.next(),
        Some(Ok(super::StreamItem::Event(event)))
            if matches!(event.as_ref(), AppServerEvent::UserMessageSubmitted { text, .. } if text == "next")
    ));
    assert!(stream.next().is_none());
    server.join().unwrap();
}

#[test]
fn sse_fast_envelope_does_not_relax_or_replace_the_canonical_decoder() {
    let snapshot = r#"{"session_id":"00000000-0000-0000-0000-00000000002a","stream_id":"fixture","seq":1,"transcript":[],"history":null,"execution":{"active":null,"last":null}}"#;
    let event = format!(r#"{{"type":"session_snapshot","snapshot":{snapshot}}}"#);
    for wire in [
        format!(r#"{{"type":"event","event":{event}}}"#),
        format!(r#"{{"event":{event},"type":"event"}}"#),
        format!(
            r#"{{"type":"event","event":{{"snapshot":{snapshot},"type":"session_snapshot"}}}}"#
        ),
        format!(r#"{{"type":"event","event":{event},"extra":true}}"#),
        format!(
            r#"{{"type":"event","event":{{"type":"session_snapshot","snapshot":{snapshot},"snapshot":{snapshot}}}}}"#
        ),
        format!(r#"{{"type":"event","event":{event}}} 0"#),
        r#"{"type":"event","event":{"type":"session_snapshot","snapshot":null}}"#.into(),
    ] {
        assert_canonical(&wire);
    }
}

fn assert_canonical(wire: &str) {
    use proteus_contracts::app_protocol::StdioOutput;
    let expected = match serde_json::from_str::<StdioOutput>(wire) {
        Ok(StdioOutput::Event { event }) => Ok(serde_json::to_value(event).unwrap()),
        Ok(_) => Err("unexpected response on the event stream".to_owned()),
        Err(error) => Err(error.to_string()),
    };
    let actual = super::parse_output(wire)
        .map(|event| serde_json::to_value(event).unwrap())
        .map_err(|error| error.to_string());
    assert_eq!(actual, expected, "{wire}");
}

#[test]
fn runtime_records_keep_envelopes_across_fragmentation_and_heartbeat() {
    use super::{EventStream, StreamItem};
    use proteus_contracts::app_protocol::{AppServerEvent, StdioOutput};
    use proteus_contracts::domain::{Event, EventContext, EventEnvelope, ToolResult};
    use uuid::Uuid;

    let message_id = new_message_id();
    let context = EventContext::new(Uuid::from_u128(1), Uuid::from_u128(2), None);
    let events = [
        Event::AssistantTextDelta {
            message_id,
            phase: None,
            offset: 0,
            text: "я\n界".into(),
        },
        Event::AssistantReasoningTextDelta {
            message_id,
            offset: 8,
            text: "ещё".into(),
        },
        Event::ToolFinished {
            result: ToolResult::ok("call".into(), "Ж\n\t".repeat(4096))
                .with_metadata(serde_json::json!({"nested":[1, false, null, {"type":"response"}]})),
        },
    ];
    let mut records = String::new();
    let mut expected = Vec::new();
    for (i, event) in events.into_iter().enumerate() {
        let envelope = EventEnvelope::new(context.clone(), i as u64, event);
        let wire = serde_json::to_string(&StdioOutput::Event {
            event: Box::new(AppServerEvent::Runtime {
                envelope: Box::new(envelope.clone()),
            }),
        })
        .unwrap();
        assert_canonical(&wire);
        records.push_str(&format!("event: output\ndata: {wire}\n\n: heartbeat\n\n"));
        expected.push(envelope);
    }
    for size in [1, 127, records.len()] {
        let mut stream = EventStream {
            reader: BufReader::with_capacity(
                size,
                Box::new(std::io::Cursor::new(records.as_bytes().to_vec())),
            ),
        };
        for original in &expected {
            let Some(Ok(StreamItem::Event(event))) = stream.next() else {
                panic!("missing runtime record");
            };
            let AppServerEvent::Runtime { envelope } = *event else {
                panic!("wrong event");
            };
            assert_eq!(envelope.as_ref(), original);
            assert!(matches!(stream.next(), Some(Ok(StreamItem::Heartbeat))));
        }
        assert!(stream.next().is_none());
    }
}

#[test]
fn runtime_records_do_not_relax_validation_or_change_errors() {
    use proteus_contracts::domain::{Event, EventContext, EventEnvelope};
    use uuid::Uuid;
    let envelope = serde_json::to_string(&EventEnvelope::new(
        EventContext::new(Uuid::from_u128(1), Uuid::from_u128(2), None),
        7,
        Event::AssistantTextDelta {
            message_id: new_message_id(),
            offset: 0,
            text: "chunk".into(),
            phase: None,
        },
    ))
    .unwrap();
    let event = format!(r#"{{"type":"runtime","envelope":{envelope}}}"#);
    let wire = format!(r#"{{"type":"event","event":{event}}}"#);
    for input in [
        format!("  {wire}"),
        format!(r#"{{"event":{event},"type":"event"}}"#),
        format!(r#"{{"type":"event","event":{{"envelope":{envelope},"type":"runtime"}}}}"#),
        format!(r#"{{"type":"event","event":{event},"extra":0}}"#),
        wire.replace(
            r#""envelope":"#,
            &format!(r#""envelope":{envelope},"envelope":"#),
        ),
        wire.replace(r#""seq":7"#, r#""seq":7,"seq":8"#),
        wire.replace(r#""seq":7"#, r#""seq":-1"#),
        wire.replace("AssistantTextDelta", "UnknownEvent"),
        wire.replace(&envelope, "null"),
        format!("{wire} 0"),
    ] {
        assert_canonical(&input);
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

#[test]
fn send_releases_only_encoded_images_after_serializing_the_exact_request() {
    use proteus_contracts::{app_protocol::http::SendRequest, domain::ImageAttachment};

    for (status, reply, accepted, size, release) in [
        (
            200,
            r#"{"type":"response","id":"synthetic","ok":true,"output":{"accepted":true},"error":null}"#,
            true,
            196605,
            false,
        ),
        (
            200,
            r#"{"type":"response","id":"synthetic","ok":true,"output":{"accepted":true},"error":null}"#,
            true,
            196606,
            true,
        ),
        (
            200,
            r#"{"type":"response","id":"synthetic","ok":false,"error":"synthetic rejection"}"#,
            false,
            196609,
            true,
        ),
        (500, "not-json", false, 256 * 1024, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(size, 48);
        let mut request = SendRequest {
            id: Some("synthetic".into()),
            text: "text\n🦀".into(),
            images: vec![ImageAttachment::from_bytes("synthetic.png".into(), &bytes).unwrap()],
            options: Default::default(),
            session_dir: "/synthetic/session".into(),
        };
        let expected = serde_json::to_vec_pretty(&request).unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /send-async HTTP/1.1\r\n");
            let (mut length, mut content_type) = (None, false);
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = Some(value.trim().parse::<usize>().unwrap());
                    } else if name.eq_ignore_ascii_case("content-type") {
                        content_type = value.trim() == "application/json; charset=utf-8";
                    }
                }
            }
            assert!(content_type);
            assert_eq!(length, Some(expected.len()));
            let mut body = vec![0; expected.len()];
            reader.read_exact(&mut body).unwrap();
            assert_eq!(body, expected);
            write!(socket, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        });
        let api = Api::new(&origin, "synthetic");
        let result = api.send_releasing_large_images(&mut request);
        assert_eq!(result.is_ok(), accepted);
        if accepted {
            assert_eq!(result.unwrap()["accepted"], true);
        }
        if release {
            assert!(request.images.is_empty());
            assert_eq!(request.images.capacity(), 0);
        } else {
            assert_eq!(request.images.len(), 1);
            assert_eq!(request.images[0].decode().unwrap(), bytes);
        }
        assert_eq!(request.text, "text\n🦀");
        assert_eq!(request.id.as_deref(), Some("synthetic"));
        assert_eq!(request.session_dir, Path::new("/synthetic/session"));
        server.join().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn failed_image_request_serialization_does_not_consume_the_encoded_images() {
    use proteus_contracts::{app_protocol::http::SendRequest, domain::ImageAttachment};
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.resize(256 * 1024, 48);
    let mut request = SendRequest {
        id: Some("synthetic".into()),
        text: String::new(),
        images: vec![ImageAttachment::from_bytes("synthetic.png".into(), &bytes).unwrap()],
        options: Default::default(),
        session_dir: OsString::from_vec(vec![255]).into(),
    };
    // Non-UTF8 paths cannot be serialized; fail before sending any HTTP.
    let api = Api::new("http://127.0.0.1:1", "synthetic");
    let old = api.send(&request).unwrap_err().to_string();
    let new = api
        .send_releasing_large_images(&mut request)
        .unwrap_err()
        .to_string();
    assert_eq!(new, old);
    assert_eq!(request.images.len(), 1);
}
