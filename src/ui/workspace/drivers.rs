//! Blocking driver creation runs outside GPUI. Detached windows share leases.
use std::{path::Path, sync::Mutex};

use anyhow::{Result, bail};
use gpui_kit::*;

use super::Workspace;
use crate::agents::codex::CodexService;
use crate::api::Api;
use crate::connection::{self, BackendGuard};
use crate::conversations::AgentKind;
use crate::launch::LaunchOptions;

struct CoreConnection {
    api: Api,
    backend: Option<BackendGuard>,
}

#[derive(Default)]
pub(super) struct CoreSlot {
    state: Mutex<CoreState>,
    // Only background launchers acquire this lock. Window callbacks can still
    // read, retire or close the slot while Core waits for its readiness probe.
    launching: Mutex<()>,
}

#[derive(Default)]
enum CoreState {
    #[default]
    Vacant,
    Ready(CoreConnection),
    Closed,
}

impl CoreState {
    fn api(&self) -> Result<Option<Api>> {
        match self {
            Self::Vacant => Ok(None),
            Self::Ready(core) => Ok(Some(core.api.clone())),
            Self::Closed => bail!("Core connection is closed"),
        }
    }
}

impl CoreSlot {
    pub(super) fn current_api(&self) -> Option<Api> {
        self.state.lock().unwrap().api().ok().flatten()
    }

    pub(super) fn connect(&self, options: &LaunchOptions, preferred: Option<&Path>) -> Result<Api> {
        self.connect_with(|| connection::connect_with_preference(options, preferred))
    }

    fn connect_with(
        &self,
        launch: impl FnOnce() -> Result<(Api, Option<BackendGuard>)>,
    ) -> Result<Api> {
        if let Some(api) = self.state.lock().unwrap().api()? {
            return Ok(api);
        }
        let _launching = self.launching.lock().unwrap();
        if let Some(api) = self.state.lock().unwrap().api()? {
            return Ok(api);
        }
        let opened = launch();
        let mut state = self.state.lock().unwrap();
        // Startup may have installed a connection or the window may have
        // closed while this launch was in progress. Drop the unused backend.
        if let Some(current) = state.api()? {
            return Ok(current);
        }
        let (api, backend) = opened?;
        *state = CoreState::Ready(CoreConnection {
            api: api.clone(),
            backend,
        });
        Ok(api)
    }

    pub(super) fn install(&self, api: Api, backend: Option<BackendGuard>) {
        let mut state = self.state.lock().unwrap();
        if !matches!(*state, CoreState::Closed) {
            *state = CoreState::Ready(CoreConnection { api, backend });
        }
    }

    pub(super) fn has(&self, connection: u64) -> bool {
        matches!(&*self.state.lock().unwrap(), CoreState::Ready(core)
            if core.api.connection_id() == connection)
    }

    pub(super) fn take_exit_events(
        &self,
        connection: u64,
    ) -> Option<async_channel::Receiver<String>> {
        match &mut *self.state.lock().unwrap() {
            CoreState::Ready(core) if core.api.connection_id() == connection => {
                core.backend.as_mut()?.take_exit_events()
            }
            _ => None,
        }
    }

    pub(super) fn retire(&self, connection: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        if matches!(&*state, CoreState::Ready(core) if core.api.connection_id() == connection) {
            *state = CoreState::Vacant;
            true
        } else {
            false
        }
    }

    pub(super) fn close(&self) -> Option<BackendGuard> {
        match std::mem::replace(&mut *self.state.lock().unwrap(), CoreState::Closed) {
            CoreState::Ready(core) => core.backend,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };

    #[::core::prelude::v1::test]
    fn closing_the_core_slot_does_not_wait_for_or_publish_a_pending_launch() {
        let slot = Arc::new(CoreSlot::default());
        let opening = slot.clone();
        let (starting, started) = mpsc::channel();
        let (ready, wait) = mpsc::channel();
        let worker = thread::spawn(move || {
            opening.connect_with(|| {
                starting.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok((Api::new("http://127.0.0.1:1", "synthetic"), None))
            })
        });
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(slot.close().is_none());
        ready.send(()).unwrap();
        assert!(worker.join().unwrap().is_err());
        assert!(
            slot.connect_with(|| panic!("closed slot relaunched"))
                .is_err()
        );
    }

    #[::core::prelude::v1::test]
    fn startup_connection_takes_precedence_over_a_competing_launch_error() {
        let slot = CoreSlot::default();
        let api = Api::new("http://127.0.0.1:1", "synthetic-startup");
        let connected = slot
            .connect_with(|| {
                slot.install(api.clone(), None);
                bail!("competing launch failed");
            })
            .unwrap();
        assert_eq!(connected.connection_id(), api.connection_id());
    }
}

impl Workspace {
    pub(in crate::ui) fn can_restart_core(&self) -> bool {
        matches!(self.target, crate::launch::Target::Spawn { .. })
    }

    pub(in crate::ui) fn restart_core(
        &self,
        connection: u64,
        session: &Path,
        cx: &mut Context<Self>,
    ) {
        if self.can_restart_core() {
            self.windows.restart_core(self, connection, session, cx);
        }
    }

    pub(in crate::ui) fn core_context(&self) -> bool {
        !matches!(self.space_root_key(), Some(crate::tabs::ChatKey::Codex(_)))
    }

    pub(super) fn fail_openings(&mut self, agent: AgentKind, cx: &mut Context<Self>) {
        let failed: Vec<_> = self
            .opening
            .iter()
            .filter(|(id, _)| {
                crate::tabs::chat_key(id).is_some_and(|key| AgentKind::for_key(&key) == agent)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in failed {
            self.opening.remove(&id);
            self.fail_chat_resume(&id, "Подключение к агенту недоступно".into(), cx);
        }
        let deleting = self.deleting_sessions.len();
        self.deleting_sessions
            .retain(|key| AgentKind::for_key(key) != agent);
        if deleting != self.deleting_sessions.len() {
            self.session_catalog_epoch = self.session_catalog_epoch.wrapping_add(1);
        }
    }

    pub(super) fn core_options(&self) -> LaunchOptions {
        LaunchOptions {
            workspace: self.workspace_path.clone(),
            target: self.target.clone(),
            agent: AgentKind::Proteus,
            startup: crate::launch::StartupIntent::Restore,
        }
    }

    /// Only explicit actions may start a server. Concurrent callers share the
    /// slot and recheck it under the lock before replacing a dead connection.
    pub(in crate::ui) fn connect_codex(
        slot: &Mutex<Option<CodexService>>,
        launch: impl FnOnce() -> Result<CodexService, crate::agents::codex::Error>,
    ) -> Result<CodexService, crate::agents::codex::Error> {
        let mut slot = slot.lock().unwrap();
        if slot.as_ref().is_none_or(|service| !service.is_connected()) {
            *slot = Some(launch()?);
        }
        Ok(slot.as_ref().unwrap().clone())
    }

    pub(in crate::ui) fn call_codex_in<R: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(&CodexService) -> Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let slot = self.windows.codex_slot();
        let cwd = self.workspace_path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let service =
                        Self::connect_codex(&slot, || CodexService::spawn_installed(cwd))?;
                    let result = job(&service);
                    Ok::<_, anyhow::Error>((service, result))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((service, result)) => {
                        this.windows.watch_codex(&service, cx);
                        match result {
                            Ok(value) => done(this, value, window, cx),
                            Err(error) => this.report(format!("Codex: {error:#}"), cx),
                        }
                    }
                    Err(error) => {
                        this.fail_openings(AgentKind::Codex, cx);
                        this.report(format!("Codex: {error:#}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
