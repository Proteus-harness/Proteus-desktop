//! A temporary Desktop viewer. No listener, persisted keys or arbitrary RPCs.
//! A single worker owns the endpoint and the last verified chat selection.
mod rpc;

use crate::{ALPN, Chat, Error, State};
use iroh::{Endpoint, EndpointAddr, endpoint::Connection};
use std::{collections::BTreeMap, thread, time::Duration};
use tokio::{
    runtime,
    sync::{mpsc, oneshot},
    time::timeout,
};
use url::Url;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Invitation,
    Link,
    Protocol,
    Host(Error),
}

type Result<T> = std::result::Result<T, Failure>;

pub enum Query {
    List,
    Read(String),
    Send { chat: String, text: String },
}

pub enum Reply {
    Chats(Vec<Chat>),
    Snapshot(Box<State>),
    Sent,
}

/// Same invitation grammar and relay allowlist as the GPUI Android client.
/// Keep the clipboard value out of editor history, Debug and error messages.
pub struct Ticket {
    address: EndpointAddr,
    code: Zeroizing<String>,
}

fn hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn relay(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| Failure::Invitation)?;
    if url.scheme() == "https"
        && !raw.contains(['@', '\\'])
        && !raw.chars().any(char::is_control)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.domain().is_some_and(|host| {
            [".iroh.network", ".iroh.link", ".iroh.computer"]
                .iter()
                .any(|zone| host.trim_end_matches('.').ends_with(zone))
        })
    {
        Ok(url)
    } else {
        Err(Failure::Invitation)
    }
}

impl Ticket {
    pub fn parse(clipboard: String) -> Result<Self> {
        use Failure::Invitation;
        let text = Zeroizing::new(clipboard);
        if text.len() > 2048 {
            return Err(Invitation);
        }
        let query = text
            .trim()
            .strip_prefix("proteus://pair?")
            .ok_or(Invitation)?;
        if query.contains('#') || query.chars().any(char::is_control) {
            return Err(Invitation);
        }
        let mut fields = BTreeMap::new();
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=').ok_or(Invitation)?;
            if !matches!(name, "v" | "peer" | "code" | "relay")
                || value.is_empty()
                || fields.insert(name, value).is_some()
            {
                return Err(Invitation);
            }
        }
        if fields.get("v") != Some(&"1") {
            return Err(Invitation);
        }
        let code = fields.get("code").filter(|c| hex(c)).ok_or(Invitation)?;
        let peer = fields.get("peer").filter(|p| hex(p)).ok_or(Invitation)?;
        let mut address = EndpointAddr::new(peer.parse().map_err(|_| Invitation)?);
        if let Some((_, raw)) =
            url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == "relay")
        {
            address = address.with_relay_url(relay(&raw)?.into());
        }
        Ok(Self {
            address,
            code: Zeroizing::new(code.to_string()),
        })
    }

    pub fn host(&self) -> String {
        self.address.id.to_string()
    }

    pub async fn connect(self) -> Result<Client> {
        self.start(crate::dns::internet).await
    }

    #[cfg(test)]
    pub(crate) async fn loopback(mut self, addr: std::net::SocketAddr) -> Result<Client> {
        assert!(addr.ip().is_loopback());
        self.address = self.address.with_ip_addr(addr);
        self.start(|| {
            Endpoint::builder(iroh::endpoint::presets::Minimal)
                .relay_mode(iroh::RelayMode::Disabled)
                .bind_addr("127.0.0.1:0")
                .unwrap()
        })
        .await
    }

    async fn start(self, builder: fn() -> iroh::endpoint::Builder) -> Result<Client> {
        let (ready, paired) = oneshot::channel();
        let (tx, rx) = mpsc::channel(1);
        thread::Builder::new()
            .name("proteus-viewer".into())
            .spawn(move || {
                let Ok(rt) = runtime::Builder::new_current_thread().enable_all().build() else {
                    return;
                };
                rt.block_on(async { self.run(builder(), ready, rx).await });
                rt.shutdown_timeout(Duration::from_secs(2));
            })
            .map_err(|_| Failure::Link)?;
        paired.await.map_err(|_| Failure::Link)??;
        Ok(Client(tx))
    }

    async fn run(
        self,
        builder: iroh::endpoint::Builder,
        mut ready: oneshot::Sender<Result<()>>,
        mut rx: mpsc::Receiver<Job>,
    ) {
        let Self { address, code } = self;
        // Bind with a fresh iroh identity and no incoming ALPNs. Cancelling
        // before the handshake must not redeem the code in the background.
        let dial = async {
            let endpoint = builder.bind().await.map_err(|_| Failure::Link)?;
            let connection = connect(&endpoint, &address).await?;
            Ok::<_, Failure>((endpoint, connection))
        };
        let (endpoint, mut connection) = tokio::select! {
            biased;
            _ = ready.closed() => return,
            result = timeout(Duration::from_secs(25), dial) => match result {
                Ok(Ok(pair)) => pair,
                _ => return,
            }
        };
        let paired = rpc::pair(&connection, code).await;
        let accepted = paired.is_ok();
        let _ = ready.send(paired);
        if accepted {
            let mut selection = rpc::Selection::default();
            while let Some((query, mut reply)) = rx.recv().await {
                let run = async {
                    // Redial only on explicit use, never replay an interrupted send.
                    if connection.close_reason().is_some() {
                        connection = connect(&endpoint, &address).await?;
                    }
                    selection.query(&connection, query).await
                };
                tokio::select! {
                    biased;
                    _ = reply.closed() => (),
                    result = timeout(Duration::from_secs(30), run) => {
                        let _ = reply.send(result.unwrap_or(Err(Failure::Link)));
                    }
                }
            }
            // The normal host persists every pair. Release this temporary
            // device on panel close, including a cancelled pairing completion.
            let _ = timeout(Duration::from_secs(5), async {
                if connection.close_reason().is_some() {
                    connection = connect(&endpoint, &address).await?;
                }
                rpc::forget(&connection).await
            })
            .await;
        }
        endpoint.close().await;
    }
}

async fn connect(endpoint: &Endpoint, address: &EndpointAddr) -> Result<Connection> {
    let link = endpoint
        .connect(address.clone(), ALPN)
        .await
        .map_err(|_| Failure::Link)?;
    if link.remote_id() != address.id || link.alpn() != ALPN {
        return Err(Failure::Protocol);
    }
    Ok(link)
}

type Job = (Query, oneshot::Sender<Result<Reply>>);

/// Drop to disconnect. Neither starting nor awaiting a request needs a Tokio
/// runtime on the window thread. Dropping the future abandons the stream.
pub struct Client(mpsc::Sender<Job>);

impl Client {
    pub fn query(&self, query: Query) -> impl Future<Output = Result<Reply>> + use<> {
        let (reply, result) = oneshot::channel();
        let queued = self
            .0
            .try_send((query, reply))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => Failure::Host(Error::Busy),
                mpsc::error::TrySendError::Closed(_) => Failure::Link,
            });
        async move {
            queued?;
            result.await.map_err(|_| Failure::Link)?
        }
    }
}
