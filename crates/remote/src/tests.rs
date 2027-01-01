//! The normal suite only uses two local iroh endpoints. Network interoperability
//! is explicit, opt-in, and always talks to this in-memory backend.
use super::*;
use iroh::{
    Endpoint, EndpointAddr, RelayMode,
    endpoint::{Connection, presets},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::time::{sleep, timeout};
use url::Url;

mod desktop;
mod parity;

const CHAT: &str = "synthetic";

#[derive(Clone, Copy, Default)]
struct Turn {
    other_model: bool,
    hidden_atlas: bool,
    file_seen: bool,
    image_seen: bool,
    sent: bool,
    approved: bool,
    answered: bool,
    stopped: bool,
    queued: bool,
    edited: bool,
}

struct Fixture {
    calls: AtomicUsize,
    viewers: AtomicUsize,
    created_project: Mutex<Option<String>>,
    turn: watch::Sender<Turn>,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            calls: 0.into(),
            viewers: 0.into(),
            created_project: Mutex::default(),
            turn: watch::channel(Turn::default()).0,
        }
    }
}

impl Turn {
    fn state(self) -> State {
        let active = self.sent && !self.stopped;
        let mut requests = Vec::new();
        if active && !self.approved {
            requests.push(Prompt::Approval {
                id: "a".into(),
                title: "Подтверждение".into(),
                detail: "Разрешить один раз?".into(),
            });
        }
        if active && !self.answered {
            requests.push(Prompt::Input {
                id: "q".into(),
                title: "Выбор".into(),
                questions: vec![Question {
                    id: "color".into(),
                    question: "Какой цвет?".into(),
                    header: "Цвет".into(),
                    is_other: false,
                    multi_select: false,
                    options: vec![Choice {
                        label: "Синий".into(),
                        description: String::new(),
                    }],
                }],
            });
        }
        let mut messages = Vec::new();
        if self.sent {
            messages.push(Message {
                id: "1".into(),
                role: Role::User,
                text: "Проба".into(),
                outside_context: false,
                timestamp_ms: None,
                tool_name: None,
                tool_status: None,
                tool_span: None,
                tool_layout: None,
                turn: None,
                prefix: None,
                child: None,
                streaming: false,
            });
            messages.push(Message {
                id: "2".into(),
                role: Role::Assistant,
                outside_context: !active,
                timestamp_ms: None,
                tool_name: None,
                tool_status: None,
                tool_span: None,
                tool_layout: None,
                turn: (!active).then(|| TurnInfo {
                    input_tokens: Some(200),
                    cached_input_tokens: Some(189),
                    output_tokens: Some(124),
                    tps: Some(24.8),
                    model: "Orion".into(),
                }),
                prefix: None,
                child: None,
                streaming: active,
                text: if active {
                    "Отвечаю…"
                } else {
                    "Остановлено"
                }
                .into(),
            });
        }
        if self.queued {
            messages.push(Message {
                id: format!("queued-{}", Uuid::from_u128(3)),
                outside_context: false,
                role: Role::User,
                text: if active {
                    "В очереди · Далее"
                } else {
                    "Черновик · Далее"
                }
                .into(),
                timestamp_ms: None,
                tool_name: None,
                tool_status: None,
                tool_span: None,
                tool_layout: None,
                turn: None,
                prefix: None,
                child: None,
                streaming: false,
            });
        }
        State {
            chat: CHAT.into(),
            title: "Привет".into(),
            context: Some(ContextUsage {
                used: 1200,
                max: Some(8000),
                trigger: Some(7200),
                breakdown: Some(ContextBreakdown {
                    estimated: false,
                    categories: vec![ContextCategory {
                        name: "messages".into(),
                        tokens: 1200,
                    }],
                }),
            }),
            session_usage: Some(TurnInfo {
                input_tokens: Some(3200), cached_input_tokens: Some(200), output_tokens: Some(190),
                tps: None, model: String::new(),
            }),
            cache: Some(crate::CacheStats {
                requests: 2, input: 1200, hits: 200, unmeasured: 1,
                mean: Some(1. / 6.), recent: Some(1. / 6.), last: None,
            }),
            live_usage: active.then(|| TurnInfo {
                input_tokens: Some(1200),
                cached_input_tokens: Some(200),
                output_tokens: Some(80),
                model: "Orion".into(),
                tps: None,
            }),
            quota: active.then(|| Quota {
                observed_at: 1_803_978_000,
                plan: Some("Pro".into()),
                credits: None,
                buckets: vec![QuotaBucket {
                    id: "shared".into(),
                    name: Some("Общий лимит".into()),
                    allowed: Some(true),
                    limit_reached: Some(false),
                    informational: false,
                    windows: vec![
                        QuotaWindow {
                            id: "rolling".into(),
                            used_percent: 58.0,
                            duration_seconds: Some(18_000),
                            resets_at: Some(1_803_981_600),
                            amount: None,
                        },
                        QuotaWindow {
                            id: "weekly".into(),
                            used_percent: 32.0,
                            duration_seconds: Some(604_800),
                            resets_at: Some(1_804_582_800),
                            amount: None,
                        },
                    ],
                }],
            }),
            run_id: active.then(|| "turn".into()),
            model_wait_ms: None,
            messages,
            requests,
            queue_controls: if self.queued {
                [(
                    Uuid::from_u128(3),
                    QueueControl {
                        editable: true,
                        retained: !active,
                    },
                )]
                .into()
            } else {
                Default::default()
            },
            older: Some(parity::cursor()),
            truncated: true,
        }
    }
}

#[test]
fn queue_requests_require_both_identities_and_a_valid_chat() {
    let id = Uuid::from_u128(7);
    let message = Uuid::from_u128(3);
    for (action_id, chat, row, valid) in [
        (id, CHAT, message, true),
        (id, "", message, false),
        (id, CHAT, Uuid::nil(), false),
        (Uuid::nil(), CHAT, message, false),
    ] {
        let request: crate::protocol::Request = serde_json::from_value(json!({
            "op":"queue", "id":action_id, "chat":chat, "message_id":row, "command":"discard"
        }))
        .unwrap();
        assert_eq!(
            matches!(
                request.action(vec![]),
                Ok((
                    _,
                    Action::Queue {
                        command: QueueOp::Discard,
                        ..
                    }
                ))
            ),
            valid
        );
    }
}

#[test]
fn quota_is_optional_on_old_frames_and_round_trips_spent_windows() {
    let old = serde_json::to_value(Turn::default().state()).unwrap();
    assert!(old.get("quota").is_none());
    assert!(
        serde_json::from_value::<State>(old)
            .unwrap()
            .quota
            .is_none()
    );
    let active = Turn {
        sent: true,
        ..Turn::default()
    }
    .state();
    let encoded = serde_json::to_value(&active).unwrap();
    let bucket = &encoded["quota"]["buckets"][0];
    assert!(bucket.get("informational").is_none());
    assert!(bucket["windows"][0].get("amount").is_none());
    assert_eq!(
        serde_json::from_value::<State>(encoded).unwrap().quota,
        active.quota
    );
}

impl Backend for Fixture {
    fn history(&self, chat: &str, cursor: HistoryCursor) -> Result<HistoryPage, Error> {
        parity::history(chat, cursor)
    }
    fn child(
        &self,
        chat: &str,
        watch: Uuid,
        id: Uuid,
        before: Option<usize>,
    ) -> Result<ChildPage, Error> {
        if chat != CHAT
            || watch != Uuid::from_u128(15)
            || id != Uuid::from_u128(17)
            || !matches!(before, None | Some(1))
        {
            return Err(Error::Stale);
        }
        let mut messages = Turn {
            sent: true,
            stopped: true,
            ..Default::default()
        }
        .state()
        .messages;
        if before.is_none() {
            messages.remove(0);
        } else {
            messages.pop();
        }
        Ok(ChildPage {
            messages,
            older: before.is_none().then_some(1),
            active: false,
            clipped: false,
        })
    }
    fn tool_detail(&self, chat: &str, watch: Uuid, row: &str) -> Result<ToolDetail, Error> {
        if chat != CHAT || watch != Uuid::from_u128(15) || row != "row-5" {
            return Err(Error::NotFound);
        }
        Ok(ToolDetail {
            subject: "echo demo".into(),
            output: "demo".into(),
            truncated: false,
        })
    }

    fn supports_folders(&self) -> bool {
        true
    }

    fn supports_create_project(&self) -> bool {
        true
    }

    fn folders(&self, parent: Option<Uuid>) -> Result<Folders, Error> {
        let project = Folder {
            id: Uuid::from_u128(42),
            name: "Proteus".into(),
            subtitle: None,
        };
        let child = self
            .created_project
            .lock()
            .unwrap()
            .clone()
            .map(|name| Folder {
                id: Uuid::from_u128(43),
                name,
                subtitle: None,
            });
        let (current, folders) = match parent {
            None => (None, vec![project]),
            Some(id) if id == project.id => (Some(project), child.into_iter().collect()),
            Some(id) if child.as_ref().is_some_and(|folder| id == folder.id) => (child, vec![]),
            _ => return Err(Error::NotFound),
        };
        Ok(Folders {
            current,
            folders,
            truncated: false,
        })
    }

    fn list(&self) -> Result<Vec<Chat>, Error> {
        Ok(vec![Chat {
            id: CHAT.into(),
            title: "Привет".into(),
            workspace: "Proteus".into(),
            project: Uuid::from_u128(42),
            updated_at_ms: 1,
            archived: true,
            running: false,
            pending: 0,
        }])
    }

    fn options(&self, chat: &str) -> Result<Vec<Setting>, Error> {
        if chat != CHAT {
            return Err(Error::NotFound);
        }
        Ok(vec![Setting {
            id: "model".into(),
            name: "Модель".into(),
            value: if self.turn.borrow().other_model {
                "Orion"
            } else {
                "Atlas"
            }
            .into(),
            options: ["Atlas", "Orion"]
                .into_iter()
                .map(|name| SettingChoice {
                    group: Some("Demo".into()),
                    value: name.into(),
                    name: name.into(),
                    description: None,
                })
                .collect(),
        }])
    }

    fn phone_options(&self, chat: &str) -> Result<(Vec<Setting>, bool, bool), Error> {
        let mut fields = self.options(chat)?;
        let turn = *self.turn.borrow();
        let blocked = turn.hidden_atlas && !turn.other_model;
        if turn.hidden_atlas {
            fields[0].options.remove(0);
            if blocked { fields[0].value.clear(); }
        }
        Ok((fields, blocked, true))
    }

    fn providers(&self, chat: &str) -> Result<(PickerCatalog, Vec<Setting>, bool), Error> {
        let (fields, blocked, _) = self.phone_options(chat)?;
        let hidden = self.turn.borrow().hidden_atlas;
        let models = ["Atlas", "Orion"].into_iter().map(|id| PickerModel {
            id: id.into(), visible: !hidden || id != "Atlas", efforts: vec![],
        }).collect();
        let catalog = PickerCatalog {
            revision: if hidden { "b" } else { "a" }.repeat(64),
            providers: vec![PickerProvider { name: "Demo".into(), models }],
        };
        Ok((catalog, fields, blocked))
    }

    fn watch(&self, chat: String, updates: Updates) -> Result<(), Error> {
        if chat != CHAT {
            return Err(Error::NotFound);
        }
        let mut rx = self.turn.subscribe();
        self.viewers.fetch_add(1, Ordering::SeqCst);
        loop {
            let mut state = rx.borrow_and_update().state();
            state.messages.insert(0, parity::live_tool());
            if !updates.publish(state) {
                break;
            }
            if !matches!(updates.wait(rx.changed()), Some(Ok(()))) {
                break;
            }
        }
        self.viewers.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }

    fn execute(&self, permit: &Permit, _: ActionId, action: Action) -> Result<Ack, Error> {
        permit.check()?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut turn = *self.turn.borrow();
        match action {
            Action::New { .. } => return Ok(Ack::Created { chat: CHAT.into() }),
            Action::CreateProject { parent, name } => {
                if parent != Uuid::from_u128(42) {
                    return Err(Error::NotFound);
                }
                let mut created = self.created_project.lock().unwrap();
                if created.is_some() {
                    return Err(Error::FolderExists);
                }
                *created = Some(name);
                return Ok(Ack::Created { chat: CHAT.into() });
            }
            Action::SetPicker { chat, edit } if chat == CHAT => {
                if edit.provider != 0 || edit.model != 0 || turn.hidden_atlas
                    || edit.revision != "a".repeat(64)
                    || !matches!(edit.change, PickerChange::Visible { visible: false }) {
                    return Err(Error::Stale);
                }
                turn.hidden_atlas = true;
            }
            Action::SetOption {
                chat,
                setting,
                value,
            } if chat == CHAT && setting == "model" && value == "Orion" => {
                turn.other_model = true;
            }
            Action::Send { chat, text, files } if chat == CHAT && text == "Проба" => {
                // Check kind, order and the exact boundary between the two
                // bodies on the real mobile transport, not just the encoder.
                let files = match files.as_slice() {
                    [image, tail @ ..] if image.kind == AttachmentKind::Image
                        && image.name == "logo.png"
                        && image.bytes == include_bytes!("../../../assets/icon.png") => {
                        turn.image_seen = true;
                        tail
                    }
                    rest => rest,
                };
                turn.file_seen = match files {
                    [] => false,
                    [file]
                        if file.name == "test.bin"
                            && file.kind == AttachmentKind::File
                            && file.bytes.len() == 137_123
                            && file
                                .bytes
                                .iter()
                                .enumerate()
                                .all(|(i, byte)| *byte == i as u8) =>
                    {
                        true
                    }
                    _ => return Err(Error::Invalid),
                };
                turn.sent = true
            }
            Action::Send { chat, text, files }
                if chat == CHAT
                    && text == "Далее"
                    && files.is_empty()
                    && turn.sent
                    && turn.answered
                    && turn.approved
                    && !turn.stopped =>
            {
                turn.queued = true
            }
            Action::Queue {
                chat,
                message_id,
                command: QueueOp::Edit { bytes },
            } if chat == CHAT
                && message_id == Uuid::from_u128(3)
                && turn.queued
                && bytes == "Далее".len() =>
            {
                turn.queued = false;
                turn.edited = true;
            }
            Action::Cancel { chat, run_id } if chat == CHAT && run_id == "turn" => {
                turn.stopped = true
            }
            Action::Approve {
                chat,
                request_id,
                approved: true,
            } if chat == CHAT && request_id == "a" => turn.approved = true,
            Action::Answer {
                chat,
                request_id,
                answers,
            } if chat == CHAT
                && request_id == "q"
                && answers == BTreeMap::from([("color".into(), vec!["Синий".into()])]) =>
            {
                turn.answered = true
            }
            _ => return Err(Error::Stale),
        }
        self.turn.send_replace(turn);
        Ok(Ack::Ok)
    }
}

fn local_builder() -> iroh::endpoint::Builder {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind_addr("127.0.0.1:0")
        .unwrap()
}

async fn local() -> Endpoint {
    local_builder().bind().await.unwrap()
}

async fn revoke(service: &Service, device: &Endpoint) {
    let devices = service.devices();
    let id = device.id().to_string();
    tokio::task::spawn_blocking(move || devices.revoke(&id))
        .await
        .unwrap()
        .unwrap();
}

async fn start(backend: Arc<Fixture>, direct: bool) -> (tempfile::TempDir, Endpoint, Service) {
    let base = tempfile::tempdir().unwrap();
    let registry = TrustedDevices::open(&base.path().join("devices"), b"test-profile", false)
        .unwrap()
        .unwrap();
    let (endpoint, service) = listener(backend, direct, registry).await;
    (base, endpoint, service)
}

async fn listener(
    backend: Arc<Fixture>,
    direct: bool,
    registry: TrustedDevices,
) -> (Endpoint, Service) {
    let builder = if direct {
        local_builder()
    } else {
        crate::dns::internet()
            .alpns(vec![ALPN.to_vec()])
            .clear_ip_transports()
    };
    let server = builder
        .secret_key(registry.identity())
        .bind()
        .await
        .unwrap();
    let (stop, signal) = watch::channel(false);
    let access = Arc::new(Mutex::new(Access::restored(registry)));
    let shared = access.clone();
    let endpoint = server.clone();
    tokio::spawn(async move {
        transport::accept(&endpoint, shared, backend, signal, direct).await;
    });
    let service = Service { access, stop };
    timeout(Duration::from_secs(if direct { 5 } else { 40 }), async {
        while service.status().phase != Phase::Online {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        use iroh::Watcher;
        for item in server.home_relay_status().get() {
            eprintln!(
                "Relay {} online={} error={:?}",
                item.url(),
                item.is_connected(),
                item.last_error()
            );
        }
        panic!("no available route");
    });
    (server, service)
}

fn invitation(service: &Service) -> Value {
    let invite = service.status().invitation.unwrap();
    assert_eq!(invite.qr_width.pow(2), invite.dark.len());
    let uri = Url::parse(&invite.link).unwrap();
    let fields: BTreeMap<_, _> = uri.query_pairs().collect();
    assert_eq!(fields["v"], "1");
    assert_eq!(fields["peer"].len(), 64);
    assert_eq!(fields["code"].len(), 64);
    json!({"op":"pair","code":fields["code"],"name":"Fixture"})
}

async fn open(peer: &Connection, request: Value) -> iroh::endpoint::RecvStream {
    let (mut send, recv) = peer.open_bi().await.unwrap();
    send.write_all(&serde_json::to_vec(&request).unwrap())
        .await
        .unwrap();
    send.finish().unwrap();
    recv
}
async fn rpc(peer: &Connection, request: Value) -> Value {
    timeout(Duration::from_secs(10), async {
        let response = open(peer, request)
            .await
            .read_to_end(1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&response).unwrap()
    })
    .await
    .unwrap()
}

async fn next_state(recv: &mut iroh::endpoint::RecvStream) -> Value {
    timeout(Duration::from_secs(5), async {
        let mut buf = Vec::new();
        while !buf.ends_with(b"\n") {
            let chunk = recv.read_chunk(32_768).await.unwrap().unwrap();
            buf.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&buf).unwrap()
    })
    .await
    .unwrap()
}

async fn viewer_count(fixture: &Fixture, expected: usize) {
    timeout(Duration::from_secs(3), async {
        while fixture.viewers.load(Ordering::SeqCst) != expected {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn outside_context_is_an_optional_display_hint() {
    let legacy = json!({"id":"1", "role":"assistant", "text":"answer", "streaming":false});
    let mut message: Message = serde_json::from_value(legacy.clone()).unwrap();
    assert!(!message.outside_context);
    assert_eq!(serde_json::to_value(&message).unwrap(), legacy);
    message.outside_context = true;
    let marked = serde_json::to_value(&message).unwrap();
    assert_eq!(marked["outside_context"], true);
    assert!(
        serde_json::from_value::<Message>(marked)
            .unwrap()
            .outside_context
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_paired_key_can_watch_mutate_and_reconnect_until_revoked() {
    let client = local().await;
    let other = local().await;
    let fixture = Arc::new(Fixture::default());
    let (_base, server, service) = start(fixture.clone(), true).await;
    let target = server.addr();
    let peer = client.connect(target.clone(), ALPN).await.unwrap();
    let stranger = other.connect(target.clone(), ALPN).await.unwrap();
    let list = json!({"op":"list"});
    assert_eq!(rpc(&peer, list.clone()).await["code"], "unauthorized");
    let old = invitation(&service);
    service.issue_invitation().unwrap();
    assert_eq!(rpc(&peer, old).await["code"], "unauthorized");
    let pair = invitation(&service);
    assert_eq!(rpc(&peer, pair.clone()).await["type"], "paired");
    assert!(service.status().invitation.is_none());
    assert_eq!(rpc(&stranger, pair).await["code"], "expired");
    assert_eq!(rpc(&stranger, list.clone()).await["code"], "unauthorized");
    let listed = rpc(&peer, list.clone()).await;
    assert_eq!(listed["summaries"], true);
    let chat = &listed["chats"][0];
    assert_eq!(chat["id"], CHAT);
    assert_eq!(chat["project"], json!(Uuid::from_u128(42)));
    assert!(chat.get("hue").is_none());
    assert_eq!(
        rpc(&peer, json!({"op":"list","path":"/"})).await["code"],
        "invalid"
    );
    assert_eq!(
        rpc(&peer, json!({"op":"watch","chat":"missing"})).await["code"],
        "not_found"
    );
    let mut stream = open(&peer, json!({"op":"watch","chat":CHAT})).await;
    let initial = next_state(&mut stream).await;
    assert_eq!(initial["messages"].as_array().unwrap().len(), 1);
    assert_eq!(initial["messages"][0]["id"], "row-5");
    let mut task =
        json!({"op":"send","id":"038edb7e-78ba-42e3-8774-d63d583ebf95","chat":CHAT,"text":"Проба"});
    assert_eq!(rpc(&peer, task.clone()).await["type"], "ok");
    let state = next_state(&mut stream).await;
    assert_eq!(state["requests"].as_array().unwrap().len(), 2);
    assert_eq!(
        state["context"],
        json!({"used":1200,"max":8000,"trigger":7200,"breakdown":{
            "estimated":false,"categories":[{"name":"messages","tokens":1200}]
        }})
    );
    let windows = state["quota"]["buckets"][0]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0]["used_percent"], 58.0);
    assert_eq!(windows[1]["used_percent"], 32.0);
    assert_eq!(state["live_usage"]["output_tokens"], 80);
    assert!(state["live_usage"].get("tps").is_none());
    assert_eq!(state["messages"][2]["streaming"], true);
    assert!(state["messages"][2].get("outside_context").is_none());
    let history = rpc(
        &peer,
        json!({"op":"history", "chat":CHAT, "cursor":state["older"]}),
    )
    .await;
    assert_eq!(history["page"]["messages"][0]["outside_context"], true);
    let link = &history["page"]["messages"][0]["child"];
    let mut request = json!({"op":"child", "chat":CHAT,"watch":link["watch"], "id":link["id"]});
    assert_eq!(
        rpc(&stranger, request.clone()).await["code"],
        "unauthorized"
    );
    let latest = rpc(&peer, request.clone()).await;
    assert_eq!(latest["type"], "child");
    for key in ["chat", "watch", "id"] {
        assert_eq!(latest[key], request[key]);
    }
    assert_eq!(latest.get("before"), Some(&Value::Null));
    assert_eq!(latest["page"]["messages"][0]["role"], "assistant");
    request["before"] = latest["page"]["older"].clone();
    let older = rpc(&peer, request.clone()).await;
    assert_eq!(older["before"], 1);
    assert_eq!(older["page"]["messages"][0]["role"], "user");
    assert!(older["page"].get("older").is_none());
    for (key, value) in [
        ("id", json!(Uuid::nil())),
        ("watch", json!(Uuid::nil())),
        ("before", json!(0)),
        ("session_dir", json!("/")),
        ("child_thread_id", json!("private")),
    ] {
        let mut bad = request.clone();
        bad[key] = value;
        assert_eq!(rpc(&peer, bad).await["code"], "invalid");
    }
    request["chat"] = json!("other");
    assert_eq!(rpc(&peer, request).await["code"], "stale");
    assert!(
        history["page"]["messages"][1]
            .get("outside_context")
            .is_none()
    );
    assert_eq!(rpc(&peer, task.clone()).await["type"], "ok");
    task["text"] = "Другое".into();
    assert_eq!(rpc(&peer, task).await["code"], "invalid");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    assert_eq!(rpc(&peer, json!({"op":"cancel","id":"a771666e-8157-4458-9cfb-68d127a18545","chat":CHAT,"run_id":"turn"})).await["type"], "ok");
    let stopped = next_state(&mut stream).await;
    assert_eq!(stopped["messages"][2]["text"], "Остановлено");
    assert!(stopped.get("live_usage").is_none());
    assert!(stopped.get("quota").is_none());
    assert_eq!(stopped["messages"][2]["outside_context"], true);
    stream.stop(0u32.into()).unwrap();
    viewer_count(&fixture, 0).await;
    assert_eq!(service.status().devices[0].route, Route::Direct);
    peer.close(0u32.into(), b"reconnect");
    let reconnected = client.connect(target.clone(), ALPN).await.unwrap();
    assert_eq!(rpc(&reconnected, list.clone()).await["type"], "chats");
    let mut watch = open(&reconnected, json!({"op":"watch","chat":CHAT})).await;
    next_state(&mut watch).await;
    revoke(&service, &client).await;
    viewer_count(&fixture, 0).await;
    assert!(service.status().devices.is_empty());
    let denied = client.connect(target, ALPN).await.unwrap();
    assert_eq!(rpc(&denied, list).await["code"], "unauthorized");
    drop(service);
    tokio::join!(client.close(), other.close(), server.close());
}

#[test]
fn project_names_are_single_visible_components_within_both_limits() {
    for invalid in [
        "",
        " ",
        " leading",
        "trailing ",
        ".",
        "..",
        ".hidden",
        "/tmp",
        "../sibling",
        "nested/child",
        "nested\\child",
        "tab\tname",
        "nul\0name",
        "x\u{202e}y",
        "x\u{2069}y",
        &"a".repeat(129),
        &"я".repeat(128),
    ] {
        assert!(!valid_folder_name(invalid), "{invalid:?}");
    }
    assert!(valid_folder_name("Проект 2.0"));
    assert!(valid_folder_name(&"a".repeat(128)));
    assert!(valid_folder_name(&format!("{}x", "я".repeat(127))));
}

#[tokio::test]
async fn only_paired_clients_can_browse_folders_by_id_and_create_a_chat() {
    let phone = local().await;
    let fixture = Arc::new(Fixture::default());
    let (_base, server, service) = start(fixture.clone(), true).await;
    let peer = phone.connect(server.addr(), ALPN).await.unwrap();
    let folders = json!({"op":"folders"});
    assert_eq!(rpc(&peer, folders.clone()).await["code"], "unauthorized");
    assert_eq!(rpc(&peer, invitation(&service)).await["type"], "paired");
    let list = rpc(&peer, json!({"op":"list"})).await;
    assert_eq!(list["folders"], true);
    assert_eq!(list["create_project"], true);
    let root = rpc(&peer, folders.clone()).await;
    let project = json!({"id":Uuid::from_u128(42), "name":"Proteus"});
    assert_eq!(
        root,
        json!({"type":"folders", "current":null,"folders":[project],"truncated":false})
    );
    let nested = rpc(&peer, json!({"op":"folders","parent":project["id"]})).await;
    assert_eq!(
        nested,
        json!({"type":"folders","current":project,"folders":[],"truncated":false})
    );
    for invalid in [
        json!({"op":"folders","path":"/home"}),
        json!({"op":"folders","parent":".."}),
        json!({"op":"folders","parent":Uuid::nil()}),
        json!({"op":"new","id":Uuid::from_u128(1),"project":"/tmp"}),
        json!({"op":"create_project","id":Uuid::from_u128(3),"name":"test"}),
        json!({"op":"create_project","id":Uuid::from_u128(3),"parent":Uuid::nil(),"name":"test"}),
        json!({"op":"create_project","id":Uuid::from_u128(3),"parent":"/tmp","name":"test"}),
        json!({"op":"create_project","id":Uuid::nil(),"parent":project["id"],"name":"test"}),
        json!({"op":"create_project","id":Uuid::from_u128(3),"parent":project["id"],"name":"test","path":"/tmp"}),
    ] {
        assert_eq!(rpc(&peer, invalid).await["code"], "invalid");
    }
    let mut mkdir = json!({"op":"create_project","id":Uuid::from_u128(3),"parent":project["id"],"name":"../tmp"});
    assert_eq!(
        rpc(&peer, mkdir.clone()).await["code"],
        "invalid_folder_name"
    );
    let unknown = json!({"op":"folders","parent":Uuid::from_u128(43)});
    assert_eq!(rpc(&peer, unknown).await["code"], "not_found");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let create = json!({"op":"new","id":Uuid::from_u128(2),"project":project["id"]});
    assert_eq!(
        rpc(&peer, create).await,
        json!({"type":"created","chat":CHAT})
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    mkdir["name"] = json!("Новый проект");
    let ack = json!({"type":"created","chat":CHAT});
    assert_eq!(rpc(&peer, mkdir.clone()).await, ack);
    assert_eq!(rpc(&peer, mkdir.clone()).await, ack);
    let nested = rpc(&peer, json!({"op":"folders","parent":project["id"]})).await;
    assert_eq!(nested["folders"][0]["name"], "Новый проект");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    mkdir["name"] = json!("Другое имя");
    assert_eq!(rpc(&peer, mkdir.clone()).await["code"], "invalid");
    mkdir["id"] = json!(Uuid::from_u128(4));
    mkdir["name"] = json!("Новый проект");
    assert_eq!(rpc(&peer, mkdir.clone()).await["code"], "folder_exists");
    revoke(&service, &phone).await;
    let peer = phone.connect(server.addr(), ALPN).await.unwrap();
    assert_eq!(rpc(&peer, folders).await["code"], "unauthorized");
    assert_eq!(rpc(&peer, mkdir).await["code"], "unauthorized");
    drop(service);
    tokio::join!(phone.close(), server.close());
}

#[tokio::test]
async fn settings_and_uploads_respect_limits_and_deduplicate_the_entire_body() {
    async fn upload(peer: &Connection, header: &Value, bytes: &[u8]) -> Value {
        timeout(Duration::from_secs(10), async {
            let (mut send, mut recv) = peer.open_bi().await.unwrap();
            send.write_all(&serde_json::to_vec(header).unwrap())
                .await
                .unwrap();
            send.write_all(b"\n").await.unwrap();
            for bytes in bytes.chunks(4_001) {
                send.write_all(bytes).await.unwrap();
            }
            send.finish().unwrap();
            serde_json::from_slice(&recv.read_to_end(8192).await.unwrap()).unwrap()
        })
        .await
        .unwrap()
    }
    let client = local().await;
    let fixture = Arc::new(Fixture::default());
    let (_base, server, service) = start(fixture.clone(), true).await;
    let peer = client.connect(server.addr(), ALPN).await.unwrap();
    let options = json!({"op":"options","chat":CHAT});
    let mut change = json!({"op":"set_option","chat":CHAT,"setting":"server","value":"Orion","id":Uuid::from_u128(1)});
    let header = json!({"op":"send_files","chat":CHAT,"text":"Проба","id":Uuid::from_u128(2),
        "files":[{"name":"test.bin","kind":"file","size":137_123}]});
    let providers = json!({"op":"providers", "chat":CHAT});
    let edit = json!({"op":"set_picker", "id":Uuid::from_u128(39),"chat":CHAT,"edit":{
        "revision":"a".repeat(64), "provider":0, "model":0, "change":{"kind":"visible", "visible":false}}});
    assert_eq!(rpc(&peer, providers.clone()).await["code"], "unauthorized");
    assert_eq!(rpc(&peer, edit.clone()).await["code"], "unauthorized");
    assert_eq!(rpc(&peer, options.clone()).await["code"], "unauthorized");
    assert_eq!(upload(&peer, &header, &[]).await["code"], "unauthorized");
    assert_eq!(rpc(&peer, invitation(&service)).await["type"], "paired");
    let response = rpc(&peer, options.clone()).await;
    assert_eq!(response["settings"][0]["value"], "Atlas");
    assert_eq!(response["settings"][0]["options"][1]["group"], "Demo");
    assert_eq!(response["picker_supported"],true);
    assert_eq!(rpc(&peer, providers).await["catalog"]["providers"][0]["models"][0]["id"], "Atlas");
    for (key, value) in [("revision", json!("?")), ("model", json!(9999999)), ("path", json!("not-an-option"))] {
        let mut bad = edit.clone();
        bad["edit"][key] = value;
        assert_eq!(rpc(&peer, bad).await["code"], "invalid");
    }
    let hidden = rpc(&peer, edit.clone()).await;
    assert_eq!(hidden["blocked"], true);
    assert_eq!(hidden["settings"][0]["options"].as_array().unwrap().len(), 1);
    assert_eq!(rpc(&peer, edit).await, hidden); // same action ID, no second mutation
    assert_eq!(rpc(&peer, change.clone()).await["code"], "invalid");
    change["setting"] = "model".into();
    assert_eq!(rpc(&peer, change).await["settings"][0]["value"], "Orion");
    assert_eq!(rpc(&peer, options).await["settings"][0]["value"], "Orion");
    let mut body: Vec<_> = (0..137_124).map(|i| i as u8).collect();
    assert_eq!(
        upload(&peer, &header, &body[..100]).await["code"],
        "invalid"
    );
    assert_eq!(upload(&peer, &header, &body).await["code"], "invalid");
    body.pop();
    assert_eq!(upload(&peer, &header, &body).await["type"], "ok");
    assert_eq!(upload(&peer, &header, &body).await["type"], "ok");
    body[130_000] ^= 1;
    assert_eq!(upload(&peer, &header, &body).await["code"], "invalid");
    // Exactly one of each: visibility change, model switch, file send.
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 3);
    assert!(fixture.turn.borrow().file_seen);
    drop(service);
    tokio::join!(client.close(), server.close());
}

#[tokio::test]
async fn cancel_invitation_and_forget_are_immediate() {
    let client = local().await;
    let (_base, server, service) = start(Arc::default(), true).await;
    let peer = client.connect(server.addr(), ALPN).await.unwrap();
    let pair = invitation(&service);
    service.cancel_invitation();
    assert_eq!(rpc(&peer, pair).await["code"], "expired");
    service.issue_invitation().unwrap();
    assert_eq!(rpc(&peer, invitation(&service)).await["type"], "paired");
    assert_eq!(rpc(&peer, json!({"op":"forget"})).await["type"], "ok");
    assert_eq!(
        rpc(&peer, json!({"op":"list"})).await["code"],
        "unauthorized"
    );
    assert!(service.status().devices.is_empty());
    drop(service);
    tokio::join!(client.close(), server.close());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Requires the public iroh relay. Only the synthetic fixture is exposed."]
async fn public_relay_without_direct_transport() {
    let (_base, server, service) = start(Arc::default(), false).await;
    let client = crate::dns::internet()
        .clear_ip_transports()
        .bind()
        .await
        .unwrap();
    let address = EndpointAddr::new(server.id())
        .with_relay_url(server.addr().relay_urls().next().unwrap().clone());
    let peer = timeout(Duration::from_secs(40), client.connect(address, ALPN))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rpc(&peer, invitation(&service)).await["type"], "paired");
    assert_eq!(
        rpc(&peer, json!({"op":"list"})).await["chats"][0]["id"],
        CHAT
    );
    assert_eq!(service.status().devices[0].route, Route::Relay);
    drop(service);
    tokio::join!(client.close(), server.close());
}

/// Localhost: unset PROTEUS_TEST_USE_RELAY and export PROTEUS_TEST_PAIRING_FILE
/// as an absolute path to a new `ticket` in an empty private directory.
/// `cargo test --locked -p proteus-remote --lib tests::android_interop -- --ignored --exact`
/// Then run Android remote::tests::desktop_interop with the same ticket.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Start explicitly with the Android interop harness and a private temporary directory"]
async fn android_interop() {
    use std::{
        fs::{self, OpenOptions},
        io::Write,
        os::unix::fs::OpenOptionsExt,
        path::PathBuf,
    };
    let path = PathBuf::from(
        std::env::var_os("PROTEUS_TEST_PAIRING_FILE").expect("set a private fixture path"),
    );
    assert!(path.is_absolute());
    let direct = std::env::var_os("PROTEUS_TEST_USE_RELAY").is_none();
    let fixture = Arc::new(Fixture::default());
    let (_base, server, service) = start(fixture.clone(), direct).await;
    let address = server.addr();
    let invite = service.status().invitation.unwrap();
    if direct {
        let local = address
            .ip_addrs()
            .find(|ip| ip.ip().is_loopback())
            .expect("loopback");
        let mut addr = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.with_extension("addr"))
            .unwrap();
        writeln!(addr, "{local}").unwrap();
    }
    // An optional second listener exercises the two-host phone flow. Same
    // chat ids, separate keys, permissions and synthetic backends.
    let second = if let Some(p) = std::env::var_os("PROTEUS_TEST_SECOND_FILE") {
        let path = PathBuf::from(p);
        assert!(direct && path.is_absolute());
        let (base, server, service) = start(Arc::default(), true).await;
        let local = *server
            .addr()
            .ip_addrs()
            .find(|ip| ip.ip().is_loopback())
            .unwrap();
        let write = |path: &std::path::Path, value: &str| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .unwrap();
            writeln!(file, "{value}").unwrap();
        };
        write(&path.with_extension("addr"), &local.to_string());
        write(&path, &service.status().invitation.unwrap().link);
        Some((base, server, service, path))
    } else {
        None
    };
    let mut ticket = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    writeln!(ticket, "{}", invite.link).unwrap();
    drop(ticket);
    let done = timeout(Duration::from_secs(225), async {
        while !fixture.turn.borrow().stopped || !service.status().devices.is_empty() {
            sleep(Duration::from_millis(100)).await;
        }
        sleep(Duration::from_millis(300)).await;
    })
    .await;
    let _ = fs::remove_file(path);
    drop(service);
    server.close().await;
    if let Some((_base, server, service, path)) = second {
        let _ = fs::remove_file(path);
        assert!(service.status().invitation.is_none() && service.status().devices.is_empty());
        drop(service);
        server.close().await;
    }
    done.expect("Android peer did not finish");
    let turn = *fixture.turn.borrow();
    assert!(turn.sent && turn.answered && turn.approved && turn.stopped);
    assert!(turn.other_model && turn.image_seen && turn.file_seen && !turn.queued && turn.edited);
    let created = fixture.created_project.lock().unwrap().is_some();
    assert_eq!(
        fixture.calls.load(Ordering::SeqCst),
        7 + usize::from(created) + 2 * usize::from(turn.hidden_atlas)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_peer_reconnects_to_same_identity_without_reopening_pairing() {
    let (base, server, service) = start(Arc::default(), true).await;
    let directory = base.path().join("devices");
    let load = |restore| TrustedDevices::open(&directory, b"test-profile", restore).unwrap();
    let id = server.id();
    let phone = local().await;
    let guest = local().await;
    let peer = phone.connect(server.addr(), ALPN).await.unwrap();
    assert_eq!(rpc(&peer, invitation(&service)).await["type"], "paired");
    // The registry must already be physically published on receiving the ACK.
    let saved = std::fs::read_dir(&directory)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let record: Value = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
    assert_eq!(record["phones"][phone.id().to_string()], "Fixture");
    service.issue_invitation().unwrap();
    let other = guest.connect(server.addr(), ALPN).await.unwrap();
    assert_eq!(rpc(&other, invitation(&service)).await["type"], "paired");
    let stale = service.devices();
    drop(service);
    server.close().await;
    assert!(stale.revoke(&phone.id().to_string()).is_err());
    assert!(stale.clear().is_err());
    let (server, service) = listener(Arc::default(), true, load(true).unwrap()).await;
    assert_eq!(server.id(), id);
    assert!(service.status().invitation.is_none());
    assert_eq!(service.status().devices.len(), 2);
    let peer = phone.connect(server.addr(), ALPN).await.unwrap();
    let other = guest.connect(server.addr(), ALPN).await.unwrap();
    assert_eq!(rpc(&peer, json!({"op":"list"})).await["type"], "chats");
    assert_eq!(rpc(&other, json!({"op":"list"})).await["type"], "chats");
    revoke(&service, &phone).await;
    drop(service);
    server.close().await;

    let (server, service) = listener(Arc::default(), true, load(true).unwrap()).await;
    assert_eq!(server.id(), id);
    assert!(service.status().invitation.is_none());
    assert_eq!(service.status().devices.len(), 1);
    let peer = phone.connect(server.addr(), ALPN).await.unwrap();
    let other = guest.connect(server.addr(), ALPN).await.unwrap();
    assert_eq!(
        rpc(&peer, json!({"op":"list"})).await["code"],
        "unauthorized"
    );
    assert_eq!(rpc(&other, json!({"op":"list"})).await["type"], "chats");
    assert_eq!(rpc(&other, json!({"op":"forget"})).await["type"], "ok");
    assert!(!saved.exists());
    drop(service);
    server.close().await;
    assert!(load(true).is_none());
    assert_ne!(load(false).unwrap().identity().public(), id);
    tokio::join!(phone.close(), guest.close());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vault_failure_never_acknowledges_a_temporary_pairing_or_forgets_existing_grants() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let (base, server, service) = start(Arc::default(), true).await;
    let directory = base.path().join("devices");
    let phone = local().await;
    let peer = phone.connect(server.addr(), ALPN).await.unwrap();
    let ticket = invitation(&service);
    let mode = |bits| fs::set_permissions(&directory, fs::Permissions::from_mode(bits)).unwrap();
    mode(0o755);
    assert_eq!(rpc(&peer, ticket.clone()).await["code"], "persistence");
    assert!(service.status().persistence_error);
    assert!(service.status().devices.is_empty());
    assert_eq!(
        rpc(&peer, json!({"op":"list"})).await["code"],
        "unauthorized"
    );
    mode(0o700);
    assert_eq!(rpc(&peer, ticket).await["type"], "paired");
    assert!(!service.status().persistence_error);
    mode(0o755);
    assert_eq!(
        rpc(&peer, json!({"op":"forget"})).await["code"],
        "persistence"
    );
    assert_eq!(service.devices().clear(), Err(Error::Persistence));
    assert_eq!(
        service.devices().revoke(&phone.id().to_string()),
        Err(Error::Persistence)
    );
    assert_eq!(rpc(&peer, json!({"op":"list"})).await["type"], "chats");
    mode(0o700);
    drop(service);
    server.close().await;
    let registry = TrustedDevices::open(&directory, b"test-profile", true)
        .unwrap()
        .unwrap();
    let (server, service) = listener(Arc::default(), true, registry).await;
    let peer = phone.connect(server.addr(), ALPN).await.unwrap();
    assert_eq!(rpc(&peer, json!({"op":"list"})).await["type"], "chats");
    service.devices().clear().unwrap();
    assert_eq!(service.status().phase, Phase::Stopped);
    assert!(
        TrustedDevices::open(&directory, b"test-profile", true)
            .unwrap()
            .is_none()
    );
    drop(service);
    tokio::join!(server.close(), phone.close());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_invitation_accepts_only_one_concurrent_device() {
    let (base, server, service) = start(Arc::default(), true).await;
    let one = local().await;
    let two = local().await;
    let a = one.connect(server.addr(), ALPN).await.unwrap();
    let b = two.connect(server.addr(), ALPN).await.unwrap();
    let ticket = invitation(&service);
    let (left, right) = tokio::join!(rpc(&a, ticket.clone()), rpc(&b, ticket));
    let owner = if left["type"] == "paired" {
        assert_eq!(right["code"], "expired");
        one.id()
    } else {
        assert_eq!(right["type"], "paired");
        assert_eq!(left["code"], "expired");
        two.id()
    };
    assert_eq!(service.status().devices[0].id, owner.to_string());
    drop(service);
    tokio::join!(server.close(), one.close(), two.close());
    let registry = TrustedDevices::open(&base.path().join("devices"), b"test-profile", true)
        .unwrap()
        .unwrap();
    assert_eq!(registry.phones().len(), 1);
    assert!(registry.phones().contains_key(&owner));
}
