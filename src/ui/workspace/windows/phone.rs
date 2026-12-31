//! The local desktop owns the pairing lifetime, including the decision to
//! reopen a saved connection. An attached HTTP origin never inherits trust.
use super::*;
use proteus_contracts::app_protocol::AppSessionSummary;
use proteus_remote::{Service, TrustedDevices};
use sha2::{Digest, Sha256};
use std::path::Path;

async fn read_catalog_for(
    api: Api,
    recipients: usize,
) -> Vec<Result<Vec<AppSessionSummary>, Arc<anyhow::Error>>> {
    let sessions = api.sessions().map_err(Arc::new);
    let mut replies = Vec::with_capacity(recipients);
    for _ in 1..recipients {
        replies.push(sessions.clone());
    }
    replies.push(sessions);
    replies
}

#[derive(Default)]
pub(super) struct PhoneAccess {
    service: Option<Rc<Service>>,
    connecting: Option<Rc<()>>,
    starting: Option<u64>,
    scope: Option<PhoneScope>,
    editing: bool,
    error: Option<&'static str>,
}

pub(in crate::ui) enum PhoneChange {
    Revoke(String),
    Disable,
}

const LOCAL_OWNER: &str = "Не удалось подтвердить владельца проекта. Для подключения телефона запустите локальное ядро Proteus без --origin.";
const PROFILE_UNAVAILABLE: &str = "Не удалось определить профиль запущенного ядра. Проверьте настройки Proteus и повторите попытку.";
const CONNECTING: &str = "Дождитесь подключения к Proteus.";

// The bootstrap draft can be closed before the phone settings are opened.
// Only reuse the resolved identity for that very same local Core process.
#[derive(Clone)]
struct PhoneScope {
    connection: u64,
    dir: PathBuf,
    binding: Vec<u8>,
}

struct Startup {
    scope: PhoneScope,
    registry: Result<Option<TrustedDevices>, &'static str>,
}

// A launch alias alone is not enough. Bind the grant to the project, to the
// requested profile, and to the file and profile actually resolved by Core.
fn scope_dir(base: &Path, owner: &TabWorkspace) -> Option<PathBuf> {
    let key = serde_json::to_vec(owner).ok()?;
    Some(
        base.join("phones")
            .join(format!("{:x}", Sha256::digest(key))),
    )
}

impl PhoneScope {
    fn for_connection(
        cached: Option<Self>,
        connection: u64,
        resolve: impl FnOnce() -> Result<Self, &'static str>,
    ) -> Result<Self, &'static str> {
        match cached {
            Some(scope) if scope.connection == connection => Ok(scope),
            _ => resolve(),
        }
    }

    fn resolve(api: &Api, owner: &TabWorkspace) -> Result<Self, &'static str> {
        let base = crate::preferences::config_dir().ok_or(LOCAL_OWNER)?;
        let dir = scope_dir(&base, owner).ok_or(LOCAL_OWNER)?;
        let session = api
            .bootstrap()
            .ok()
            .and_then(|boot| boot.session_dir)
            .ok_or(PROFILE_UNAVAILABLE)?;
        let active = api
            .active_config(&session)
            .map_err(|_| PROFILE_UNAVAILABLE)?;
        let source = active
            .config_path
            .as_deref()
            .and_then(|s| Path::new(s).canonicalize().ok())
            .ok_or(PROFILE_UNAVAILABLE)?;
        // Keep the existing v1 namespace and byte representation for upgrades.
        let binding = serde_json::to_vec(&(
            "proteus-phone-v1",
            source,
            active.profile,
            std::env::var_os("PROTEUS_CONFIG_HOME"),
            std::env::var_os("PROTEUS_HOME"),
        ))
        .map_err(|_| PROFILE_UNAVAILABLE)?;
        Ok(Self {
            connection: api.connection_id(),
            dir,
            binding,
        })
    }
}

fn prepare(
    api: &Api,
    owner: TabWorkspace,
    cached: Option<PhoneScope>,
    restore: bool,
) -> Result<Startup, &'static str> {
    let scope = PhoneScope::for_connection(cached, api.connection_id(), || {
        PhoneScope::resolve(api, &owner)
    })?;
    let registry = TrustedDevices::open(&scope.dir, &scope.binding, restore).map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            "Другой экземпляр Proteus уже использует эту привязку."
        } else {
            "Не удалось открыть локальные привязки. Проверьте права на папку phones в настройках Proteus."
        }
    });
    Ok(Startup { scope, registry })
}

impl Workspace {
    pub(in crate::ui) fn enable_phone_access(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        // An empty or Codex-only window can start a local backend without
        // creating a chat tab. The backend and its watcher belong to the group.
        let token = Rc::new(());
        {
            let mut group = self.windows.0.borrow_mut();
            if group.owner.is_none() {
                return Err(LOCAL_OWNER);
            }
            if group.restarting_core || group.quitting {
                return Err(CONNECTING);
            }
            if group.phone.connecting.is_some() {
                return Ok(());
            }
            if let Some(api) = group.core.current_api() {
                drop(group);
                return self.windows.start_phone(api, false, cx);
            }
            group.phone.error = None;
            group.phone.connecting = Some(token.clone());
        }
        let weak = Rc::downgrade(&self.windows.0);
        let job = self.core_job(|_| Ok(()), cx);
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let Some(group) = weak.upgrade() else { return };
            if !group
                .borrow()
                .phone
                .connecting
                .as_ref()
                .is_some_and(|active| Rc::ptr_eq(active, &token))
            {
                return;
            }
            let started = this
                .update(cx, |workspace, cx| {
                    workspace
                        .finish_core_job(result, cx)
                        .ok_or("Не удалось запустить локальное ядро Proteus.")?;
                    let api = workspace.api().ok_or(CONNECTING)?;
                    workspace.windows.start_phone(api, false, cx)
                })
                .unwrap_or(Err("Окно закрыто."));
            let mut group = group.borrow_mut();
            group.phone.connecting = None;
            group.phone.error = started.err();
        })
        .detach();
        Ok(())
    }
}

impl WindowGroup {
    pub(in crate::ui) fn phone(&self) -> Option<Rc<Service>> {
        self.0.borrow().phone.service.clone()
    }

    pub(in crate::ui) fn phone_state(&self) -> (bool, Option<&'static str>, bool) {
        let group = self.0.borrow();
        (
            group.phone.editing
                || group.phone.connecting.is_some()
                || group.phone.starting.is_some(),
            group.phone.error,
            group.owner.is_some(),
        )
    }

    pub(super) fn restore_phone(&self, connection: u64, cx: &mut App) {
        let api = {
            let group = self.0.borrow();
            if group.owner.is_none() || group.phone.connecting.is_some() {
                return;
            }
            group.core.current_api()
        };
        if let Some(api) = api.filter(|api| api.connection_id() == connection) {
            let _ = self.start_phone(api, true, cx);
        }
    }

    fn start_phone(&self, api: Api, restore: bool, cx: &mut App) -> Result<(), &'static str> {
        let connection = api.connection_id();
        let (owner, cached) = {
            let mut group = self.0.borrow_mut();
            if group.restarting_core || group.quitting || !group.core.has(connection) {
                return Err(CONNECTING);
            }
            if group.phone.starting.is_some() || group.phone.editing {
                return Ok(());
            }
            if let Some(service) = &group.phone.service {
                if restore || service.status().phase != proteus_remote::Phase::Failed {
                    return Ok(());
                }
                // Release the failed listener's lease, retaining all device keys.
                group.phone.service = None;
            }
            let owner = group.owner.clone().ok_or(LOCAL_OWNER)?;
            group.phone.starting = Some(connection);
            group.phone.error = None;
            (owner, group.phone.scope.clone())
        };
        let project = owner.workspace.clone();
        let weak = Rc::downgrade(&self.0);
        let check = api.clone();
        let prepare = cx
            .background_executor()
            .spawn(async move { prepare(&check, owner, cached, restore) });
        cx.spawn(async move |cx| {
            let result = prepare.await;
            let Some(group) = weak.upgrade() else {
                return;
            };
            let windows = WindowGroup(group);
            cx.update(|cx| {
                let mut group = windows.0.borrow_mut();
                if group.phone.starting != Some(connection) {
                    return;
                }
                group.phone.starting = None;
                if group.quitting || group.restarting_core || !group.core.has(connection) {
                    return;
                }
                let registry = result.and_then(|ready| {
                    let profile = Sha256::digest(&ready.scope.binding).into();
                    group.phone.scope = Some(ready.scope);
                    ready
                        .registry
                        .map(|registry| registry.map(|registry| (registry, profile)))
                });
                match registry {
                    Ok(None) => {}
                    Err(message) => group.phone.error = Some(message),
                    Ok(Some((registry, profile))) => {
                        let (notify, changes) = async_channel::bounded(8);
                        let mut backend = crate::ui::chat::mobile::Chats::new(
                            api, project, notify, true, profile,
                        )
                        .bind_titles(cx);
                        let picker = backend.bind_picker();
                        match Service::with_registry(Arc::new(backend), registry) {
                            Ok(service) => {
                                group.phone.service = Some(Rc::new(service));
                                windows.watch_phone_picker(connection, picker, cx);
                                windows.watch_phone_changes(connection, changes, cx);
                            }
                            Err(_) => group.phone.error = Some("Не удалось запустить подключение."),
                        }
                    }
                }
            });
        })
        .detach();
        Ok(())
    }

    // Use the window that owns the chat. A phone-only chat follows the
    // group's first living workspace, never another project's focused window.
    fn watch_phone_picker(
        &self,
        connection: u64,
        requests: async_channel::Receiver<crate::ui::chat::mobile::PickerRequest>,
        cx: &mut App,
    ) {
        let weak = Rc::downgrade(&self.0);
        cx.spawn(async move |cx| {
            while let Ok(request) = requests.recv().await {
                let Some(group) = weak.upgrade() else { break };
                if !group.borrow().core.has(connection) {
                    break;
                }
                cx.update(|cx| {
                    let mut handle = None;
                    for (view, _) in &group.borrow().windows {
                        let Some(view) = view.upgrade() else { continue };
                        let workspace = view.read(cx);
                        handle.get_or_insert(workspace.window_handle);
                        if workspace.chats.values().any(|chat| {
                            let view = chat.view.read(cx);
                            view.session.dir() == request.dir.as_path()
                                && view.core_connection() == Some(connection)
                        }) {
                            handle = Some(workspace.window_handle);
                            break;
                        }
                    }
                    request.handle(handle, cx);
                });
            }
        })
        .detach();
    }

    fn watch_phone_changes(
        &self,
        connection: u64,
        changes: async_channel::Receiver<Option<PathBuf>>,
        cx: &mut App,
    ) {
        let weak = Rc::downgrade(&self.0);
        cx.spawn(async move |cx| {
            while let Ok(change) = changes.recv().await {
                let Some(group) = weak.upgrade() else {
                    break;
                };
                let Some(api) = group
                    .borrow()
                    .core
                    .current_api()
                    .filter(|api| api.connection_id() == connection)
                else {
                    break;
                };
                let windows: Vec<_> = group
                    .borrow()
                    .windows
                    .iter()
                    .map(|(view, _)| view.clone())
                    .collect();
                if let Some(dir) = change {
                    for window in windows {
                        let _ = window.update(cx, |workspace, cx| {
                            for open in workspace.chats.values() {
                                if open.view.read(cx).session.dir() == dir.as_path()
                                    && open.view.read(cx).core_connection() == Some(connection)
                                {
                                    open.view.update(cx, |chat, cx| chat.load_config(cx));
                                }
                            }
                        });
                    }
                    continue;
                }
                let mut readers = Vec::new();
                for window in windows {
                    let admitted = window.update(cx, |workspace, _| {
                        workspace.begin_session_catalog_refresh(Some(connection))
                    });
                    if let Ok(Some((_, receipt))) = admitted {
                        readers.push((window, receipt));
                    }
                }
                if readers.is_empty() {
                    continue;
                }
                let mut read = cx
                    .background_executor()
                    .spawn(read_catalog_for(api.clone(), readers.len()));
                cx.update(|cx| {
                    cx.spawn(async move |cx| {
                        loop {
                            let replies = read.await;
                            let mut trailing = Vec::new();
                            for ((view, receipt), sessions) in readers.into_iter().zip(replies) {
                                let admitted = view.update(cx, |workspace, cx| {
                                    if workspace.finish_session_catalog_refresh(
                                        api.clone(),
                                        receipt,
                                        sessions,
                                        cx,
                                    ) {
                                        workspace.begin_session_catalog_refresh(Some(connection))
                                    } else {
                                        None
                                    }
                                });
                                if let Ok(Some((_, receipt))) = admitted {
                                    trailing.push((view, receipt));
                                }
                            }
                            // Only recipients of the just-completed request
                            // can enroll in its follow-up; no late joins.
                            if trailing.is_empty() {
                                break;
                            }
                            read = cx
                                .background_executor()
                                .spawn(read_catalog_for(api.clone(), trailing.len()));
                            readers = trailing;
                        }
                    })
                    .detach();
                });
            }
        })
        .detach();
    }

    pub(in crate::ui) fn change_phone(&self, action: PhoneChange, cx: &mut App) {
        let (service, devices) = {
            let mut group = self.0.borrow_mut();
            if group.phone.editing {
                return;
            }
            let Some(service) = group.phone.service.as_ref() else {
                return;
            };
            let devices = service.devices();
            let service = Rc::downgrade(service);
            group.phone.editing = true;
            group.phone.error = None;
            (service, devices)
        };
        let weak = Rc::downgrade(&self.0);
        let disable = matches!(action, PhoneChange::Disable);
        let work = cx.background_executor().spawn(async move {
            match action {
                PhoneChange::Revoke(id) => devices.revoke(&id),
                PhoneChange::Disable => devices.clear(),
            }
        });
        cx.spawn(async move |_| {
            let result = work.await;
            let (Some(group), Some(service)) = (weak.upgrade(), service.upgrade()) else {
                return;
            };
            let mut group = group.borrow_mut();
            if !group
                .phone
                .service
                .as_ref()
                .is_some_and(|live| Rc::ptr_eq(live, &service))
            {
                return;
            }
            group.phone.editing = false;
            if result.is_err() {
                group.phone.error = Some(
                    "Не удалось изменить привязку. Проверьте права на локальную папку phones.",
                );
            } else if disable {
                group.phone.service = None;
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn resolved_profile_survives_a_closed_draft_but_never_a_new_core() {
        let cached = PhoneScope {
            connection: 7,
            dir: PathBuf::from("/private/project"),
            binding: b"profile-a".to_vec(),
        };
        let same =
            PhoneScope::for_connection(Some(cached), 7, || Err(PROFILE_UNAVAILABLE)).unwrap();
        assert_eq!(same.binding, b"profile-a");
        assert!(PhoneScope::for_connection(Some(same), 8, || Err(PROFILE_UNAVAILABLE)).is_err());
    }

    #[::core::prelude::v1::test]
    fn local_pairing_isolated_by_profile_and_canonical_workspace_not_attach_origin() {
        let base = Path::new("/private");
        let scope = |workspace: &str, profile: Option<&str>| {
            scope_dir(
                base,
                &TabWorkspace {
                    workspace: workspace.into(),
                    profile: profile.map(String::from),
                },
            )
            .unwrap()
        };
        let chosen = scope("/a/one", Some("owner"));
        assert_ne!(chosen, scope("/b/one", Some("owner")));
        assert_ne!(chosen, scope("/a/one", None));
        assert_ne!(chosen, scope("/a/one", Some("guest")));
        assert_eq!(chosen, scope("/a/one", Some("owner")));
        assert!(!chosen.to_string_lossy().contains("owner"));
        assert!(
            TabWorkspace::new(
                base,
                &Target::Attach {
                    origin: "local".into(),
                    token: "synthetic".into()
                }
            )
            .is_none()
        );
    }
}
