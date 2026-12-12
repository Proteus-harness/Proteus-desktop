//! The local desktop owns the pairing lifetime, including the decision to
//! reopen a saved connection. An attached HTTP origin never inherits trust.
use super::*;
use proteus_remote::{Service, TrustedDevices};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Default)]
pub(super) struct PhoneAccess {
    service: Option<Rc<Service>>,
    starting: Option<u64>,
    editing: bool,
    error: Option<&'static str>,
}

pub(in crate::ui) enum PhoneChange {
    Remember(String, bool),
    Revoke(String),
    Disable,
}

enum Startup {
    Dormant,
    Start(Option<TrustedDevices>),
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

fn prepare(api: &Api, owner: Option<TabWorkspace>, restore: bool) -> Result<Startup, &'static str> {
    let no_store = if restore {
        Startup::Dormant
    } else {
        Startup::Start(None)
    };
    let Some(dir) = owner.and_then(|owner| scope_dir(&crate::preferences::config_dir()?, &owner))
    else {
        return Ok(no_store);
    };
    if restore && !dir.is_dir() {
        return Ok(Startup::Dormant);
    }
    let Some(session) = api.bootstrap().ok().and_then(|boot| boot.session_dir) else {
        return Ok(no_store);
    };
    let Ok(active) = api.active_config(&session) else {
        return Ok(no_store);
    };
    let Some(source) = active
        .config_path
        .as_deref()
        .and_then(|s| Path::new(s).canonicalize().ok())
    else {
        return Ok(no_store);
    };
    let binding = serde_json::to_vec(&(
        "proteus-phone-v1",
        source,
        active.profile,
        std::env::var_os("PROTEUS_CONFIG_HOME"),
        std::env::var_os("PROTEUS_HOME"),
    ))
    .map_err(|_| "Не удалось определить профиль для подключения.")?;
    match TrustedDevices::open(&dir, &binding, restore) {
        Ok(Some(registry)) => Ok(Startup::Start(Some(registry))),
        Ok(None) => Ok(Startup::Dormant),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            Err("Другой экземпляр Proteus уже использует эту привязку.")
        }
        Err(_) => Err(
            "Не удалось открыть локальные привязки. Проверьте права на папку phones в настройках Proteus.",
        ),
    }
}

impl WindowGroup {
    pub(in crate::ui) fn phone(&self) -> Option<Rc<Service>> {
        self.0.borrow().phone.service.clone()
    }

    pub(in crate::ui) fn phone_state(&self) -> (bool, Option<&'static str>) {
        let group = self.0.borrow();
        (
            group.phone.editing || group.phone.starting.is_some(),
            group.phone.error,
        )
    }

    pub(super) fn restore_phone(&self, connection: u64, cx: &mut App) {
        let (Some(api), Some(project)) = ({
            let group = self.0.borrow();
            (
                group.core.current_api(),
                group.owner.as_ref().map(|owner| owner.workspace.clone()),
            )
        }) else {
            return;
        };
        if api.connection_id() == connection {
            let _ = self.start_phone(api, project, true, cx);
        }
    }

    pub(in crate::ui) fn enable_phone(
        &self,
        api: Api,
        project: PathBuf,
        cx: &mut App,
    ) -> Result<(), &'static str> {
        self.start_phone(api, project, false, cx)
    }

    fn start_phone(
        &self,
        api: Api,
        project: PathBuf,
        restore: bool,
        cx: &mut App,
    ) -> Result<(), &'static str> {
        let connection = api.connection_id();
        let owner = {
            let mut group = self.0.borrow_mut();
            if group.restarting_core || group.quitting || !group.core.has(connection) {
                return Err("Дождитесь подключения к Proteus.");
            }
            if group.phone.service.is_some() || group.phone.starting.is_some() {
                return Ok(());
            }
            group.phone.starting = Some(connection);
            group.phone.error = None;
            group.owner.clone()
        };
        let weak = Rc::downgrade(&self.0);
        let check = api.clone();
        let prepare = cx
            .background_executor()
            .spawn(async move { prepare(&check, owner, restore) });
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
                match result {
                    Ok(Startup::Dormant) => {}
                    Err(message) => group.phone.error = Some(message),
                    Ok(Startup::Start(registry)) => {
                        let (notify, changes) = async_channel::bounded(8);
                        let backend = crate::ui::chat::mobile::Chats::new(
                            api,
                            project,
                            notify,
                            group.owner.is_some(),
                        );
                        match Service::with_registry(Arc::new(backend), registry) {
                            Ok(service) => {
                                group.phone.service = Some(Rc::new(service));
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
                if !group.borrow().core.has(connection) {
                    break;
                }
                let windows: Vec<_> = group
                    .borrow()
                    .windows
                    .iter()
                    .map(|(view, _)| view.clone())
                    .collect();
                for window in windows {
                    let _ = window.update(cx, |workspace, cx| {
                        if let Some(dir) = &change {
                            for open in workspace.chats.values() {
                                if open.view.read(cx).session.dir == *dir
                                    && open.view.read(cx).core_connection() == Some(connection)
                                {
                                    open.view.update(cx, |chat, cx| chat.load_config(cx));
                                }
                            }
                        } else {
                            workspace.refresh_sessions(cx);
                        }
                    });
                }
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
                PhoneChange::Remember(id, enabled) => devices.remember(&id, enabled),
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
                group.phone = PhoneAccess::default();
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
