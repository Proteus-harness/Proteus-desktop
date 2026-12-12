//! Only the authenticated peer key can use a grant. Invitations, open streams
//! and in-flight calls are always transient, even for a remembered device.
use iroh::{EndpointId, endpoint::Connection};
use qrcode::{Color, QrCode};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use url::Url;
use uuid::Uuid;

use crate::{Ack, Error, TrustedDevices};

const PAIR_LIFETIME: Duration = Duration::from_secs(5 * 60);
pub(super) const DEVICE_LIMIT: usize = 8;
const RETAINED_ACTIONS: usize = 128;

pub struct Invitation {
    pub link: String,
    pub qr_width: usize,
    pub dark: Vec<bool>,
    expires: Instant,
    code: String,
}

impl Invitation {
    fn create(endpoint: EndpointId, relay: Option<&str>) -> Result<Self, Error> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
        let mut code = String::with_capacity(64);
        for byte in random {
            use std::fmt::Write;
            write!(code, "{byte:02x}").unwrap();
        }
        let mut link = Url::parse("proteus://pair").unwrap();
        link.query_pairs_mut()
            .append_pair("v", "1")
            .append_pair("peer", &endpoint.to_string())
            .append_pair("code", &code);
        if let Some(relay) = relay {
            link.query_pairs_mut().append_pair("relay", relay);
        }
        let qr = QrCode::new(link.as_str()).map_err(|_| Error::Unavailable)?;
        Ok(Self {
            link: link.into(),
            qr_width: qr.width(),
            dark: qr
                .to_colors()
                .into_iter()
                .map(|c| c == Color::Dark)
                .collect(),
            expires: Instant::now() + PAIR_LIFETIME,
            code,
        })
    }
    pub fn remaining(&self) -> Duration {
        self.expires.saturating_duration_since(Instant::now())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    Offline,
    Direct,
    Relay,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub route: Route,
    pub remembered: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Phase {
    #[default]
    Starting,
    Online,
    Reconnecting,
    Failed,
    Stopped,
}

pub struct Status {
    pub host: Option<String>,
    pub phase: Phase,
    pub invitation: Option<Arc<Invitation>>,
    pub devices: Vec<Device>,
    pub can_remember: bool,
}

/// Live authorization shared with work queued on a blocking executor.
#[derive(Clone)]
pub struct Permit(watch::Receiver<bool>);

impl Permit {
    pub fn check(&self) -> Result<(), Error> {
        if *self.0.borrow() && self.0.has_changed().is_ok() {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    pub(crate) async fn revoked(&mut self) {
        let _ = self.0.wait_for(|enabled| !*enabled).await;
    }
}

struct Grant {
    name: String,
    live: watch::Sender<bool>,
    calls: VecDeque<Memo>,
    link: Option<Connection>,
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name == name.trim()
        && name.chars().count() <= 64
        && !name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl Grant {
    fn new(name: String) -> Self {
        Self {
            name,
            live: watch::channel(true).0,
            calls: VecDeque::new(),
            link: None,
        }
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.live.send_replace(false);
    }
}

struct Memo {
    id: Uuid,
    digest: [u8; 32],
    result: Option<Result<Ack, Error>>,
}

#[derive(Default)]
pub(crate) struct Access {
    phase: Phase,
    host: Option<EndpointId>,
    relay: Option<String>,
    invitation: Option<Arc<Invitation>>,
    grants: HashMap<EndpointId, Grant>,
    offered: bool,
    registry: Option<TrustedDevices>,
}

pub(crate) type Shared = Arc<Mutex<Access>>;

impl Access {
    pub(super) fn restored(registry: Option<TrustedDevices>) -> Self {
        let grants: HashMap<_, _> = registry
            .iter()
            .flat_map(|store| store.phones().iter())
            .map(|(key, name)| (*key, Grant::new(name.clone())))
            .collect();
        Self {
            offered: !grants.is_empty(),
            grants,
            registry,
            ..Self::default()
        }
    }

    pub(super) fn remember(&mut self, peer: EndpointId, remember: bool) -> Result<(), Error> {
        let grant = self.grants.get(&peer).ok_or(Error::NotFound)?;
        let registry = self.registry.as_mut().ok_or(Error::Unsupported)?;
        registry
            .update(peer, remember.then(|| grant.name.clone()))
            .map_err(|_| Error::Unavailable)
    }

    pub(super) fn clear_trust(&mut self) -> Result<(), Error> {
        if let Some(registry) = self.registry.as_mut() {
            registry.clear().map_err(|_| Error::Unavailable)?;
        }
        self.close(Phase::Stopped);
        Ok(())
    }

    pub fn status(&mut self) -> Status {
        self.expire();
        let mut devices = self
            .grants
            .iter()
            .map(|(id, grant)| {
                let route = grant
                    .link
                    .as_ref()
                    .filter(|conn| conn.close_reason().is_none())
                    .and_then(|conn| {
                        conn.paths()
                            .iter()
                            .find(|path| path.is_selected())
                            .map(|path| {
                                if path.is_relay() {
                                    Route::Relay
                                } else {
                                    Route::Direct
                                }
                            })
                    })
                    .unwrap_or(Route::Offline);
                Device {
                    id: id.to_string(),
                    name: grant.name.clone(),
                    route,
                    remembered: self
                        .registry
                        .as_ref()
                        .is_some_and(|r| r.phones().contains_key(id)),
                }
            })
            .collect::<Vec<_>>();
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        Status {
            host: self.host.map(|id| id.to_string()),
            phase: self.phase,
            invitation: self.invitation.clone(),
            devices,
            can_remember: self.registry.is_some(),
        }
    }

    pub fn update(&mut self, host: EndpointId, relay: Option<String>, online: bool) {
        if matches!(self.phase, Phase::Stopped | Phase::Failed) {
            return;
        }
        self.host = Some(host);
        self.relay = relay;
        self.phase = if online {
            Phase::Online
        } else {
            Phase::Reconnecting
        };
        self.expire();
        if online && !self.offered {
            self.offered = true;
            if self.issue().is_err() {
                self.close(Phase::Failed);
            }
        }
    }

    pub fn close(&mut self, phase: Phase) {
        self.phase = phase;
        if phase == Phase::Stopped {
            self.registry = None;
        }
        self.host = None;
        self.invitation = None;
        for (_, mut grant) in self.grants.drain() {
            if let Some(link) = grant.link.take() {
                link.close(0u32.into(), b"stopped");
            }
        }
    }

    pub fn issue(&mut self) -> Result<(), Error> {
        if self.phase != Phase::Online {
            return Err(Error::Unavailable);
        }
        if self.grants.len() >= DEVICE_LIMIT {
            return Err(Error::Busy);
        }
        let host = self.host.ok_or(Error::Unavailable)?;
        self.invitation = Some(Arc::new(Invitation::create(host, self.relay.as_deref())?));
        Ok(())
    }

    pub fn hide(&mut self) {
        self.invitation = None;
    }

    fn expire(&mut self) {
        if self
            .invitation
            .as_ref()
            .is_some_and(|invite| invite.remaining().is_zero())
        {
            self.invitation = None;
        }
    }

    pub fn pair(&mut self, peer: EndpointId, code: &str, name: &str) -> Result<(), Error> {
        self.expire();
        let invite = self.invitation.as_ref().ok_or(Error::Expired)?;
        if !bool::from(invite.code.as_bytes().ct_eq(code.as_bytes())) {
            return Err(Error::Unauthorized);
        }
        if self.grants.len() >= DEVICE_LIMIT {
            return Err(Error::Busy);
        }
        let name = name.trim();
        if !valid_name(name) {
            return Err(Error::Invalid);
        }
        self.invitation = None;
        self.grants
            .entry(peer)
            .or_insert_with(|| Grant::new(name.to_owned()));
        Ok(())
    }

    pub fn revoke(&mut self, peer: EndpointId, disconnect: bool) -> Result<(), Error> {
        if let Some(registry) = self.registry.as_mut() {
            registry
                .update(peer, None)
                .map_err(|_| Error::Unavailable)?;
        }
        let mut grant = self.grants.remove(&peer).ok_or(Error::NotFound)?;
        if disconnect && let Some(link) = grant.link.take() {
            link.close(0u32.into(), b"revoked");
        }
        Ok(())
    }

    pub fn paired(&self, peer: EndpointId) -> bool {
        self.grants.contains_key(&peer)
    }

    pub fn authorize(&mut self, connection: &Connection) -> Result<Permit, Error> {
        let grant = self
            .grants
            .get_mut(&connection.remote_id())
            .ok_or(Error::Unauthorized)?;
        grant.link = Some(connection.clone());
        Ok(Permit(grant.live.subscribe()))
    }

    pub fn begin(
        &mut self,
        peer: EndpointId,
        id: Uuid,
        digest: [u8; 32],
    ) -> Result<Option<Ack>, Error> {
        let calls = &mut self.grants.get_mut(&peer).ok_or(Error::Unauthorized)?.calls;
        if let Some(memo) = calls.iter().find(|m| m.id == id) {
            if memo.digest != digest {
                return Err(Error::Invalid);
            }
            return memo.result.clone().ok_or(Error::Busy)?.map(Some);
        }
        if calls.len() == RETAINED_ACTIONS {
            let position = calls
                .iter()
                .position(|m| m.result.is_some())
                .ok_or(Error::Busy)?;
            calls.remove(position);
        }
        calls.push_back(Memo {
            id,
            digest,
            result: None,
        });
        Ok(None)
    }

    pub fn complete(&mut self, peer: EndpointId, id: Uuid, ack: Result<Ack, Error>) {
        if let Some(entry) = self
            .grants
            .get_mut(&peer)
            .and_then(|grant| grant.calls.iter_mut().find(|m| m.id == id))
        {
            entry.result = Some(ack);
        }
    }
}
