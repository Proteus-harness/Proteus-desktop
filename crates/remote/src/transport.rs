use std::{sync::Arc, time::Duration};

use iroh::{
    Endpoint, Watcher,
    endpoint::{Connection, RecvStream, SendStream},
};
use serde::Serialize;
use sha2::Digest;
use tokio::{
    sync::{Semaphore, watch},
    task,
    time::{self, timeout},
};

use crate::{
    ALPN, Ack, Action, Backend, Error, Permit, Phase, Updates,
    access::{Access, Shared},
    protocol::{MAX_FRAME, Reply, Request, valid_id},
};

const HANDSHAKE: Duration = Duration::from_secs(12);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT: Duration = Duration::from_secs(12);
const CONNECTIONS: usize = 16;
const REQUESTS: usize = 8;
const WATCHERS: usize = 6;

pub(crate) async fn serve(
    access: Shared,
    backend: Arc<dyn Backend>,
    mut stop: watch::Receiver<bool>,
    identity: iroh::SecretKey,
) {
    let builder = crate::dns::internet()
        .alpns(vec![ALPN.to_vec()])
        .secret_key(identity);
    let bind = builder.bind();
    let endpoint = tokio::select! {
        _ = stop.changed() => return,
        result = bind => match result {
            Ok(endpoint) => endpoint,
            Err(_) => {
                access.lock().unwrap().close(Phase::Failed);
                return;
            }
        }
    };
    accept(&endpoint, access, backend, stop, false).await;
    endpoint.close().await;
}

#[derive(Clone)]
struct Host {
    access: Shared,
    backend: Arc<dyn Backend>,
    watchers: Arc<Semaphore>,
    uploads: Arc<Semaphore>,
    requests: Arc<Semaphore>,
}

pub(super) async fn accept(
    endpoint: &Endpoint,
    access: Shared,
    backend: Arc<dyn Backend>,
    mut stop: watch::Receiver<bool>,
    direct_test: bool,
) {
    let connections = Arc::new(Semaphore::new(CONNECTIONS));
    let host = Host {
        access,
        backend,
        watchers: Arc::new(Semaphore::new(WATCHERS)),
        uploads: Arc::new(Semaphore::new(2)),
        requests: Arc::new(Semaphore::new(REQUESTS)),
    };
    let mut interval = time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut relays = endpoint.home_relay_status();
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = interval.tick() => {
                let relay = relays.get().iter().find(|item| item.is_connected()).map(|item| item.url().to_string());
                let online = direct_test || relay.is_some();
                host.access.lock().unwrap().update(endpoint.id(), relay, online);
            }
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break; };
                let Ok(slot) = connections.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                let host = host.clone();
                task::spawn(async move {
                    let _slot = slot;
                    if let Ok(Ok(conn)) = timeout(HANDSHAKE, incoming).await {
                        host.connection(conn).await;
                    }
                });
            }
        }
    }
    // A normal shutdown already transitioned to Stopped. An unexpected
    // listener exit offers retry without discarding the saved devices.
    host.access.lock().unwrap().close(Phase::Failed);
}

impl Host {
    async fn connection(self, conn: Connection) {
        let streams = Arc::new(Semaphore::new(6));
        let pair_by = time::Instant::now() + IO_TIMEOUT;
        let paired = || self.access.lock().unwrap().paired(conn.remote_id());
        loop {
            // Leave multiplexed capacity free for Cancel while a phone watches a chat.
            let Ok(slot) = streams.clone().acquire_owned().await else {
                return;
            };
            // A transport handshake alone does not reserve a permanent device
            // slot. The deadline stays fixed across streams sent before pairing.
            let next = if paired() {
                conn.accept_bi().await
            } else {
                match time::timeout_at(pair_by, conn.accept_bi()).await {
                    Ok(result) => result,
                    Err(_) if paired() => continue,
                    Err(_) => {
                        conn.close(0u32.into(), b"pairing timeout");
                        return;
                    }
                }
            };
            let Ok((mut send, mut recv)) = next else {
                return;
            };
            let this = self.clone();
            let peer = conn.clone();
            task::spawn(async move {
                let _slot = slot;
                if let Err(error) = this.rpc(&peer, &mut send, &mut recv).await {
                    let _ = send_frame(&mut send, &error.reply()).await;
                }
                let _ = send.finish();
            });
        }
    }

    async fn rpc(
        &self,
        conn: &Connection,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<(), Error> {
        let mut header = timeout(IO_TIMEOUT, crate::upload::header(recv))
            .await
            .map_err(|_| Error::Invalid)??;
        let peer = conn.remote_id();
        if let Request::Pair { code, name } = header.request {
            let access = self.access.clone();
            let slot = self
                .requests
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Busy)?;
            task::spawn_blocking(move || {
                let _slot = slot;
                Access::pair(&access, peer, &code, &name)
            })
            .await
            .map_err(|_| Error::Persistence)??;
            self.access.lock().unwrap().authorize(conn)?.check()?;
            return send_frame(send, &Reply::Paired { name: "Proteus" }).await;
        }

        let mut permit = self.access.lock().unwrap().authorize(conn)?;
        let backend = self.backend.clone();
        let mut upload_slot = None;
        let files = if matches!(&header.request, Request::SendFiles { .. }) {
            upload_slot = Some(
                self.uploads
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Error::Busy)?,
            );
            tokio::select! {
                biased;
                _=permit.revoked()=>return Err(Error::Unauthorized),
                payload=timeout(Duration::from_secs(120),header.attachments(recv)) => payload.map_err(|_|Error::Unavailable)??,
            }
        } else {
            Vec::new()
        };
        match header.request {
            Request::Watch { chat, summaries } if valid_id(&chat) => {
                self.watch(chat, send, permit, summaries).await
            }
            Request::Forget {} => {
                let access = self.access.clone();
                let slot = self
                    .requests
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Error::Busy)?;
                task::spawn_blocking(move || {
                    let _slot = slot;
                    Access::revoke(&access, peer, false)
                })
                .await
                .map_err(|_| Error::Persistence)??;
                send_frame(send, &Ack::Ok).await
            }
            Request::List {} => {
                self.query(send, &permit, |backend| {
                    Ok(Reply::Chats {
                        chats: backend.list()?,
                        folders: backend.supports_folders(),
                        create_project: backend.supports_create_project(),
                        summaries: true,
                    })
                })
                .await
            }
            Request::Folders { parent } if parent.is_none_or(|id| !id.is_nil()) => {
                self.query(send, &permit, move |backend| {
                    backend.folders(parent).map(Reply::Folders)
                })
                .await
            }
            Request::History { chat, cursor }
                if valid_id(&chat)
                    && !cursor.watch.is_nil()
                    && !cursor.epoch.is_nil()
                    && cursor.before > 0 =>
            {
                self.query(send, &permit, move |backend| {
                    let page = backend.history(&chat, cursor)?;
                    Ok(Reply::History { chat, cursor, page })
                })
                .await
            }
            Request::Child {
                chat,
                watch,
                id,
                before,
            } if valid_id(&chat) && !watch.is_nil() && !id.is_nil() && before != Some(0) => {
                self.query(send, &permit, move |backend| {
                    let page = backend.child(&chat, watch, id, before)?;
                    Ok(Reply::Child {
                        chat,
                        watch,
                        id,
                        before,
                        page,
                    })
                })
                .await
            }
            Request::ToolDetail { chat, watch, row }
                if valid_id(&chat) && valid_id(&row) && !watch.is_nil() =>
            {
                self.query(send, &permit, move |backend| {
                    let detail = backend.tool_detail(&chat, watch, &row)?;
                    Ok(Reply::ToolDetail {
                        chat,
                        watch,
                        row,
                        detail,
                    })
                })
                .await
            }
            Request::Providers { chat } if valid_id(&chat) => {
                self.providers(chat, send, &permit).await
            }
            Request::Options { chat } if valid_id(&chat) => self.options(chat, send, &permit).await,
            action => {
                let (id, action) = action.action(files)?;
                let refresh = match &action {
                    Action::SetOption { chat, .. } => Some((chat.clone(), false)),
                    Action::SetPicker { chat, .. } => Some((chat.clone(), true)),
                    _ => None,
                };
                let slot = self
                    .requests
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Error::Busy)?;
                let digest = header.digest.finalize().into();
                let known = self.access.lock().unwrap().begin(peer, id, digest)?;
                let ack = if let Some(ack) = known {
                    ack
                } else {
                    let access = self.access.clone();
                    let token = permit.clone();
                    // The desktop may have already admitted the turn when an
                    // Android network handover drops the stream. Finish and
                    // memoize it independently of ACK delivery.
                    task::spawn_blocking(move || {
                        let _slot = slot;
                        let _upload = upload_slot;
                        token.check()?;
                        let result = backend.execute(&token, id, action);
                        let mut access = access.lock().unwrap();
                        token.check()?;
                        access.complete(peer, id, result.clone());
                        result
                    })
                    .await
                    .map_err(|_| Error::Unavailable)??
                };
                permit.check()?;
                match refresh {
                    Some((chat, true)) => self.providers(chat, send, &permit).await,
                    Some((chat, false)) => self.options(chat, send, &permit).await,
                    None => send_frame(send, &ack).await,
                }
            }
        }
    }

    async fn options(
        &self,
        chat: String,
        send: &mut SendStream,
        permit: &Permit,
    ) -> Result<(), Error> {
        self.query(send, permit, move |backend| {
            let (settings, blocked, picker_supported) = backend.phone_options(&chat)?;
            Ok(Reply::Options {
                chat,
                settings,
                blocked,
                picker_supported,
            })
        })
        .await
    }

    async fn providers(
        &self,
        chat: String,
        send: &mut SendStream,
        permit: &Permit,
    ) -> Result<(), Error> {
        self.query(send, permit, move |backend| {
            let (catalog, settings, blocked) = backend.providers(&chat)?;
            Ok(Reply::Providers {
                chat,
                catalog,
                settings,
                blocked,
            })
        })
        .await
    }

    async fn query(
        &self,
        send: &mut SendStream,
        permit: &Permit,
        read: impl FnOnce(&dyn Backend) -> Result<Reply<'static>, Error> + Send + 'static,
    ) -> Result<(), Error> {
        let slot = self
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let backend = self.backend.clone();
        let token = permit.clone();
        let reply = task::spawn_blocking(move || {
            let _slot = slot;
            token.check()?;
            read(backend.as_ref())
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        permit.check()?;
        send_frame(send, &reply).await
    }

    async fn watch(
        &self,
        chat: String,
        send: &mut SendStream,
        mut permit: Permit,
        summaries: bool,
    ) -> Result<(), Error> {
        let slot = self
            .watchers
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let (tx, mut rx) = watch::channel(None);
        let updates = Updates {
            summaries,
            tx: tx.clone(),
            permit: permit.clone(),
        };
        let backend = self.backend.clone();
        task::spawn_blocking(move || {
            let _slot = slot;
            if updates.active()
                && let Err(error) = backend.watch(chat, updates)
            {
                let _ = tx.send(Some(Err(error)));
            }
        });
        loop {
            let state = tokio::select! {
                biased;
                _ = permit.revoked() => return Err(Error::Unauthorized),
                _ = send.stopped() => return Ok(()),
                changed = rx.changed() => {
                    if changed.is_err() { return Ok(()); }
                    rx.borrow_and_update().clone().transpose()?
                }
                _ = time::sleep(HEARTBEAT) => None,
            };
            permit.check()?;
            let frame = state.as_deref().map(Reply::State).unwrap_or(Reply::Ping);
            tokio::select! {
                biased;
                _ = permit.revoked() => return Ok(()),
                result = send_frame(send, &frame) => result?,
            }
        }
    }
}

/// Stop oversized replies during serialization, before allocating or sending
/// the remainder. The wire limit includes the trailing newline.
fn encode_frame(reply: &impl Serialize) -> Result<Vec<u8>, Error> {
    use std::io;

    struct Frame(Vec<u8>);
    impl io::Write for Frame {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() >= MAX_FRAME - self.0.len() {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            // A large string followed by punctuation can otherwise double
            // an already multi-MiB allocation, even for valid frames.
            let required = self.0.len() + bytes.len() + 1;
            if required > self.0.capacity() && self.0.capacity() > MAX_FRAME / 2 {
                self.0.reserve_exact(MAX_FRAME - self.0.len());
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut frame = Frame(Vec::with_capacity(128));
    serde_json::to_writer(&mut frame, reply).map_err(|error| match error.io_error_kind() {
        Some(io::ErrorKind::FileTooLarge) => Error::TooLarge,
        _ => Error::Invalid,
    })?;
    frame.0.push(b'\n');
    Ok(frame.0)
}

async fn send_frame(send: &mut SendStream, reply: &impl Serialize) -> Result<(), Error> {
    let frame = encode_frame(reply)?;
    timeout(IO_TIMEOUT, send.write_all(&frame))
        .await
        .map_err(|_| Error::Unavailable)?
        .map_err(|_| Error::Unavailable)
}

#[test]
fn frame_limit_includes_escaped_bytes_and_delimiter() {
    let text = "я\n".repeat((MAX_FRAME - 4) / 4);
    let full = format!("{text}x");
    let encoded = encode_frame(&full).unwrap();
    assert_eq!(encoded.len(), MAX_FRAME);
    assert_eq!(encoded.last(), Some(&b'\n'));
    assert_eq!(encoded[..MAX_FRAME - 1], serde_json::to_vec(&full).unwrap());
    assert_eq!(encode_frame(&format!("{full}x")), Err(Error::TooLarge));
    let malformed = std::collections::BTreeMap::from([((0, 1), false)]);
    assert_eq!(encode_frame(&malformed), Err(Error::Invalid));
}
