use std::{sync::Arc, time::Duration};

use iroh::{
    Endpoint, Watcher,
    endpoint::{Connection, RecvStream, SendStream},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Semaphore, watch},
    task,
    time::{self, timeout},
};

use crate::{
    ALPN, Ack, Backend, Error, Permit, Phase, Updates,
    access::Shared,
    protocol::{MAX_FRAME, MAX_REQUEST, Reply, Request, valid_id},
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
    identity: Option<iroh::SecretKey>,
) {
    let mut builder = crate::dns::internet().alpns(vec![ALPN.to_vec()]);
    if let Some(key) = identity {
        builder = builder.secret_key(key);
    }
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
    host.access.lock().unwrap().close(Phase::Stopped);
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
        let raw = timeout(IO_TIMEOUT, recv.read_to_end(MAX_REQUEST))
            .await
            .map_err(|_| Error::Invalid)?
            .map_err(|_| Error::TooLarge)?;
        let request: Request = serde_json::from_slice(&raw).map_err(|_| Error::Invalid)?;
        let peer = conn.remote_id();
        if let Request::Pair { code, name } = request {
            {
                let mut access = self.access.lock().unwrap();
                access.pair(peer, &code, &name)?;
                access.authorize(conn)?;
            }
            return send_frame(send, &Reply::Paired { name: "Proteus" }).await;
        }

        let permit = self.access.lock().unwrap().authorize(conn)?;
        let backend = self.backend.clone();
        match request {
            Request::Watch { chat } if valid_id(&chat) => self.watch(chat, send, permit).await,
            Request::Forget {} => {
                let access = self.access.clone();
                task::spawn_blocking(move || access.lock().unwrap().revoke(peer, false))
                    .await
                    .map_err(|_| Error::Unavailable)??;
                send_frame(send, &Ack::Ok).await
            }
            Request::List {} => {
                let slot = self
                    .requests
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Error::Busy)?;
                let token = permit.clone();
                let chats = task::spawn_blocking(move || {
                    let _slot = slot;
                    token.check()?;
                    backend.list()
                })
                .await
                .map_err(|_| Error::Unavailable)??;
                permit.check()?;
                send_frame(send, &Reply::Chats { chats }).await
            }
            action => {
                let (id, action) = action.action()?;
                let slot = self
                    .requests
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Error::Busy)?;
                let digest = Sha256::digest(&raw).into();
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
                send_frame(send, &ack).await
            }
        }
    }

    async fn watch(
        &self,
        chat: String,
        send: &mut SendStream,
        mut permit: Permit,
    ) -> Result<(), Error> {
        let slot = self
            .watchers
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let (tx, mut rx) = watch::channel(None);
        let updates = Updates {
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

async fn send_frame(send: &mut SendStream, reply: &impl Serialize) -> Result<(), Error> {
    let mut frame = serde_json::to_vec(reply).map_err(|_| Error::Invalid)?;
    if frame.len() >= MAX_FRAME {
        return Err(Error::TooLarge);
    }
    frame.push(b'\n');
    timeout(IO_TIMEOUT, send.write_all(&frame))
        .await
        .map_err(|_| Error::Unavailable)?
        .map_err(|_| Error::Unavailable)
}
