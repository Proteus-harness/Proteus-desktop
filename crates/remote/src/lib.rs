//! Opt-in iroh transport. No HTTP forwarding or general-purpose desktop control.
//! Networking starts only for a host service or an explicit outbound connection.
mod access;
mod dns;
pub mod outbound;
mod protocol;
mod remember;
mod transport;
mod upload;
mod wire;

use std::{
    future::Future,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{runtime, sync::watch};
use uuid::Uuid;

use access::{Access, Shared};
pub use access::{Device, Invitation, Permit, Phase, Route, Status};
pub use protocol::{
    Ack, Action, Chat, Choice, Error, Folder, Folders, MAX_TEXT, Message, Prompt, Question,
    QueueControl, QueueOp, Role, State, valid_folder_name,
};
pub use protocol::{
    ChildLink, ChildPage, ContextBreakdown, ContextCategory, ContextUsage, HistoryCursor,
    HistoryPage, Quota, QuotaAmount, QuotaBucket, QuotaCredits, QuotaWindow, Setting,
    SettingChoice, ToolDetail, ToolLayout, TurnInfo,
};
pub use remember::TrustedDevices;
pub use upload::{Attachment, AttachmentKind};
pub use uuid::Uuid as ActionId;
pub use wire::{
    CacheStats, PickerCatalog, PickerChange, PickerEdit, PickerEffort, PickerModel, PickerProvider,
};

pub const ALPN: &[u8] = b"proteus/remote/1";

/// All calls run off both the GPUI thread and the QUIC event loop. Backends
/// supply only the narrow chat operations and recheck the permit before writes.
pub trait Backend: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<Chat>, Error>;
    fn supports_folders(&self) -> bool {
        false
    }
    fn supports_create_project(&self) -> bool {
        false
    }
    fn folders(&self, _parent: Option<Uuid>) -> Result<Folders, Error> {
        Err(Error::Unsupported)
    }
    fn history(&self, _chat: &str, _cursor: HistoryCursor) -> Result<HistoryPage, Error> {
        Err(Error::Unsupported)
    }
    fn child(
        &self,
        _chat: &str,
        _watch: Uuid,
        _id: Uuid,
        _before: Option<usize>,
    ) -> Result<ChildPage, Error> {
        Err(Error::Unsupported)
    }
    fn tool_detail(&self, _chat: &str, _watch: Uuid, _row: &str) -> Result<ToolDetail, Error> {
        Err(Error::Unsupported)
    }
    fn options(&self, _chat: &str) -> Result<Vec<Setting>, Error> {
        Err(Error::Unsupported)
    }
    /// Settings, whether the active route is blocked, and editor availability.
    fn phone_options(&self, chat: &str) -> Result<(Vec<Setting>, bool, bool), Error> {
        self.options(chat).map(|rows| (rows, false, false))
    }
    fn providers(&self, _chat: &str) -> Result<(PickerCatalog, Vec<Setting>, bool), Error> {
        Err(Error::Unsupported)
    }
    fn watch(&self, chat: String, updates: Updates) -> Result<(), Error>;
    fn execute(&self, permit: &Permit, id: Uuid, action: Action) -> Result<Ack, Error>;
}

/// One latest state per viewer. A slow mobile link never owns a token backlog.
pub struct Updates {
    summaries: bool,
    tx: watch::Sender<Option<Result<Arc<State>, Error>>>,
    permit: Permit,
}

impl Updates {
    /// Old clients reject unknown transcript roles. All pages of a watch
    /// must use the same projection as its initial snapshot.
    pub fn summaries(&self) -> bool {
        self.summaries
    }

    pub fn active(&self) -> bool {
        !self.tx.is_closed() && self.permit.check().is_ok()
    }

    pub fn publish(&self, state: State) -> bool {
        self.active() && self.tx.send(Some(Ok(Arc::new(state)))).is_ok()
    }

    /// Used on a blocking backend worker to wait for a Core stream item. The
    /// viewer disappearing or losing its grant also drops the pending read.
    pub fn wait<T>(&self, event: impl Future<Output = T>) -> Option<T> {
        let mut permit = self.permit.clone();
        runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                _ = self.tx.closed() => None,
                _ = permit.revoked() => None,
                value = event => Some(value),
            }
        })
    }

    pub fn pause(&self, time: Duration) -> bool {
        self.wait(async { tokio::time::sleep(time).await })
            .is_some()
    }
}

/// Dropping the controller immediately invalidates grants. The background
/// thread drains the endpoint without blocking an application window.
pub struct Service {
    access: Shared,
    stop: watch::Sender<bool>,
}

impl Service {
    pub fn with_registry(
        backend: Arc<dyn Backend>,
        registry: TrustedDevices,
    ) -> std::io::Result<Self> {
        let identity = registry.identity();
        let access = Arc::new(Mutex::new(Access::restored(registry)));
        let (stop, signal) = watch::channel(false);
        let shared = access.clone();
        thread::Builder::new()
            .name("proteus-pairing".into())
            .spawn(move || {
                let Ok(rt) = runtime::Builder::new_multi_thread()
                    .enable_all()
                    .thread_name("proteus-p2p")
                    .worker_threads(2)
                    .max_blocking_threads(16)
                    .build()
                else {
                    shared.lock().unwrap().close(Phase::Failed);
                    return;
                };
                rt.block_on(transport::serve(shared, backend, signal, identity));
                rt.shutdown_timeout(Duration::from_secs(2));
            })?;
        Ok(Self { access, stop })
    }

    pub fn status(&self) -> Status {
        self.access.lock().unwrap().status()
    }

    pub fn issue_invitation(&self) -> Result<(), Error> {
        self.access.lock().unwrap().issue()
    }

    pub fn cancel_invitation(&self) {
        self.access.lock().unwrap().hide();
    }

    pub fn devices(&self) -> Devices {
        Devices(self.access.clone())
    }
}

/// This handle can perform disk work off the UI thread. It cannot keep the
/// server alive or revive a device after its window group has shut down.
#[derive(Clone)]
pub struct Devices(Shared);

impl Devices {
    pub fn revoke(&self, id: &str) -> Result<(), Error> {
        let peer = id.parse().map_err(|_| Error::Invalid)?;
        Access::revoke(&self.0, peer, true)
    }

    pub fn clear(&self) -> Result<(), Error> {
        Access::clear_trust(&self.0)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.access.lock().unwrap().close(Phase::Stopped);
        self.stop.send_replace(true);
    }
}

#[cfg(test)]
mod tests;
