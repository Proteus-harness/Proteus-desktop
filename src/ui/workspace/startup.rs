//! Only displayed chats, their command target and the selected area's owner
//! belong to startup. Inactive chat areas resume lazily on selection.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};

use crate::agents::codex::{CodexService, Model, Opened};
use crate::api::Api;
use crate::connection::{self, BackendGuard};
use crate::conversations::AgentKind;
use crate::launch::{LaunchOptions, StartupIntent};
use crate::tabs::{self, ChatKey, ChatSpaces, TabLayout};

#[cfg(test)]
#[path = "startup/tests.rs"]
mod tests;

/// Start server and session reads before creating the graphics platform. The
/// receiver owns the result; dropping it also drops/stops an unused backend.
pub(crate) struct Preparation {
    workspace: PathBuf,
    result: async_channel::Receiver<Result<Boot>>,
}

/// The pre-graphics worker never reads inactive areas.
#[derive(Default)]
pub(super) struct BootLayout {
    active: Arc<TabLayout>,
    owner: Option<String>,
}

impl BootLayout {
    pub(super) fn from_spaces(spaces: &ChatSpaces) -> Self {
        Self {
            active: spaces.active_layout_snapshot(),
            owner: spaces.active_root().map(str::to_owned),
        }
    }
}

impl Preparation {
    pub(crate) fn launch(
        launch: &crate::launch::Launch,
        preferences: Option<&crate::preferences::Preferences>,
    ) -> Option<Self> {
        let workspace = launch.workspace.clone()?;
        let saved = preferences
            .and_then(|preferences| preferences.saved_spaces_for(&workspace, &launch.target))
            .map(BootLayout::from_spaces)
            .unwrap_or_default();
        let options = LaunchOptions {
            workspace: workspace.clone(),
            target: launch.target.clone(),
            agent: launch.agent,
            startup: StartupIntent::Restore,
        };
        let (send, result) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("proteus-startup".into())
            .spawn(move || {
                let _ = send.send_blocking(boot(&options, saved));
            })
            .ok()?;
        Some(Self { workspace, result })
    }

    pub(super) fn for_workspace(
        self,
        workspace: &Path,
    ) -> Option<async_channel::Receiver<Result<Boot>>> {
        (self.workspace == workspace).then_some(self.result)
    }
}

#[derive(Default)]
pub(super) struct Boot {
    pub api: Option<Api>,
    pub backend: Option<BackendGuard>,
    pub projects: HashMap<PathBuf, PathBuf>,
    pub restored: Vec<PathBuf>,
    pub resumed: Vec<PathBuf>,
    pub startup: Option<PathBuf>,
    pub streams: HashMap<PathBuf, async_channel::Receiver<connection::PumpItem>>,
    pub codex: Option<CodexService>,
    pub codex_opened: Vec<Opened>,
    pub codex_models: Arc<[Model]>,
    pub codex_failed: Vec<(String, String)>,
}

#[cfg(test)]
fn required_chats(saved: &TabLayout) -> Vec<ChatKey> {
    required_chats_with_owner(saved, None)
}

/// The area owner supplies extension context even when its tab is hidden or
/// detached. Focusing a child chat must not replace that context after restart.
fn required_chats_with_owner(saved: &TabLayout, owner: Option<&str>) -> Vec<ChatKey> {
    let command = saved.active_chat(None);
    let mut required = Vec::new();
    // Each tab belongs to one pane. Keep a hidden command chat in reading
    // order rather than appending it after all visible chats.
    for pane in saved.panes() {
        for id in &pane.tabs {
            if (pane.active.as_ref() == Some(id) || command.as_ref() == Some(id))
                && let Some(key) = tabs::chat_key(id)
            {
                required.push(key);
            }
        }
    }
    if let Some(owner) = owner.and_then(tabs::chat_key)
        && !required.contains(&owner)
    {
        required.push(owner);
    }
    required
}

fn needs_core(agent: AgentKind, required: &[ChatKey]) -> bool {
    required
        .iter()
        .any(|key| matches!(key, ChatKey::Proteus(_)))
        || (required.is_empty() && agent == AgentKind::Proteus)
}

/// The owned Core can preload one saved session before it answers HTTP.
/// Use the window's command chat, but keep tab restoration in reading order.
fn preferred_core_session<'a>(saved: &TabLayout, required: &'a [ChatKey]) -> Option<&'a Path> {
    let command = saved.active_chat(None);
    let mut candidates = required.iter().filter_map(|key| match key {
        ChatKey::Proteus(dir) if dir.is_absolute() => Some(dir.as_path()),
        _ => None,
    });
    if let Some(command) = command.as_deref().and_then(tabs::chat_dir)
        && let Some(exact) = candidates.clone().find(|dir| *dir == command)
    {
        return Some(exact);
    }
    candidates.next()
}

pub(super) fn boot(options: &LaunchOptions, saved: BootLayout) -> Result<Boot> {
    boot_with_owner(
        options,
        &saved.active,
        saved.owner.as_deref(),
        connection::connect_with_preference,
        |cwd| Ok(CodexService::spawn_installed(cwd)?),
    )
}

#[cfg(test)]
fn boot_spaces_with(
    options: &LaunchOptions,
    saved: ChatSpaces,
    connect: impl FnOnce(&LaunchOptions, Option<&Path>) -> Result<(Api, Option<BackendGuard>)>,
    spawn_codex: impl FnOnce(PathBuf) -> Result<CodexService>,
) -> Result<Boot> {
    let saved = BootLayout::from_spaces(&saved);
    boot_with_owner(
        options,
        &saved.active,
        saved.owner.as_deref(),
        connect,
        spawn_codex,
    )
}

#[cfg(test)]
fn boot_with(
    options: &LaunchOptions,
    saved: TabLayout,
    connect: impl FnOnce(&LaunchOptions, Option<&Path>) -> Result<(Api, Option<BackendGuard>)>,
    spawn_codex: impl FnOnce(PathBuf) -> Result<CodexService>,
) -> Result<Boot> {
    boot_with_owner(options, &saved, None, connect, spawn_codex)
}

fn boot_with_owner(
    options: &LaunchOptions,
    saved: &TabLayout,
    owner: Option<&str>,
    connect: impl FnOnce(&LaunchOptions, Option<&Path>) -> Result<(Api, Option<BackendGuard>)>,
    spawn_codex: impl FnOnce(PathBuf) -> Result<CodexService>,
) -> Result<Boot> {
    let _trace = crate::startup_trace::span("workspace.boot");
    // A config picked by the user must never acquire an old chat merely
    // because its history is the newest one in the shared session store.
    let fresh = options.startup == StartupIntent::Fresh;
    let empty;
    let saved = if fresh {
        empty = TabLayout::default();
        &empty
    } else {
        saved
    };
    let owner = if fresh { None } else { owner };
    let required = required_chats_with_owner(saved, owner);
    let codex_ids: Vec<_> = required
        .iter()
        .filter_map(|key| match key {
            ChatKey::Codex(id) => Some(id.as_str()),
            ChatKey::Proteus(_) => None,
        })
        .collect();
    let mut boot = if needs_core(options.agent, &required) {
        let preferred = preferred_core_session(saved, &required);
        let (api, backend) = connect(options, preferred)?;
        crate::startup_trace::mark("backend.ready");
        if fresh {
            fresh_core(api, backend, &options.workspace)?
        } else {
            restore_core(api, backend, saved, codex_ids.is_empty(), &required)?
        }
    } else {
        Boot {
            restored: saved
                .chats()
                .filter_map(tabs::chat_dir)
                .map(Path::to_path_buf)
                .collect(),
            ..Boot::default()
        }
    };
    // Subscribe while graphics is still being created. A ready snapshot can
    // then populate the first chat frame, without a second HTTP subscription.
    if let Some(api) = &boot.api {
        for dir in boot.resumed.iter().chain(boot.startup.iter()) {
            boot.streams.insert(
                dir.clone(),
                connection::spawn_pump(api.clone(), dir.clone()),
            );
        }
    }
    if !codex_ids.is_empty() || (required.is_empty() && options.agent == AgentKind::Codex) {
        let service =
            spawn_codex(options.workspace.clone()).context("Starting Codex app-server")?;
        restore_codex(&mut boot, service, &codex_ids, &options.workspace)?;
        crate::startup_trace::mark("codex.ready");
    }
    Ok(boot)
}

fn restore_codex(boot: &mut Boot, service: CodexService, ids: &[&str], cwd: &Path) -> Result<()> {
    if ids.is_empty() {
        // A new app target owns its own thread. Never pick an arbitrary thread
        // from another Codex client merely because it is the latest one.
        boot.codex_opened.push(service.new_thread(cwd)?);
    } else {
        for id in ids {
            match service.resume(id) {
                Ok(opened) => boot.codex_opened.push(opened),
                // A rejected saved ID belongs to that tab. A broken transport
                // still fails startup, because the remaining replies are unknown.
                Err(crate::agents::codex::Error::Remote(error)) if service.is_connected() => {
                    boot.codex_failed.push((
                        tabs::ChatKey::Codex((*id).to_owned()).tab_id(),
                        format!("Не удалось восстановить чат Codex {id}: {}", error.message),
                    ));
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("Restoring Codex thread {id}"));
                }
            }
        }
    }
    if boot.codex_opened.is_empty() {
        // All requested tabs were definitively rejected. Keep their errors
        // and the live service; there is no chat to consume a model catalog.
        anyhow::ensure!(service.is_connected(), "Codex disconnected during startup");
    } else {
        boot.codex_models = service.models().context("Reading Codex model catalog")?;
    }
    boot.codex = Some(service);
    Ok(())
}

fn fresh_core(api: Api, backend: Option<BackendGuard>, workspace: &Path) -> Result<Boot> {
    let opened = api.new_session(None, Some(workspace))?;
    let mut projects = HashMap::new();
    projects.insert(opened.session_dir.clone(), opened.workspace_path);
    Ok(Boot {
        api: Some(api),
        backend,
        projects,
        startup: Some(opened.session_dir),
        ..Boot::default()
    })
}

#[cfg(test)]
fn restore(api: Api, backend: Option<BackendGuard>, saved: TabLayout) -> Result<Boot> {
    let required = required_chats(&saved);
    restore_core(api, backend, &saved, true, &required)
}

fn restore_core(
    api: Api,
    backend: Option<BackendGuard>,
    saved: &TabLayout,
    fallback: bool,
    required: &[ChatKey],
) -> Result<Boot> {
    let mut projects = HashMap::new();
    let resumed: Vec<PathBuf> = required
        .iter()
        .filter_map(|key| match key {
            ChatKey::Proteus(dir) => Some(dir.as_path()),
            ChatKey::Codex(_) => None,
        })
        .filter_map(|dir| {
            let opened = api.resume(dir).ok()?;
            if opened.session_dir != dir {
                return None;
            }
            projects.insert(opened.session_dir.clone(), opened.workspace_path);
            Some(opened.session_dir)
        })
        .collect();
    let restored = saved
        .chats()
        .filter_map(tabs::chat_dir)
        .map(Path::to_path_buf)
        .collect();
    let startup = if resumed.is_empty() && fallback {
        let bootstrap = api.bootstrap()?;
        let opened = match bootstrap.session_dir {
            Some(dir) => {
                if backend.is_some() && matches!(dir.try_exists(), Ok(false)) {
                    // An owned Core can suggest its fresh live session before the
                    // first write. Keep the composer without adding a history row.
                    api.mark_session_draft(dir.clone());
                }
                api.resume(&dir)?
            }
            None => api.new_session(None, None)?,
        };
        projects.insert(opened.session_dir.clone(), opened.workspace_path);
        Some(opened.session_dir)
    } else {
        None
    };
    Ok(Boot {
        api: Some(api),
        backend,
        projects,
        restored,
        resumed,
        startup,
        ..Boot::default()
    })
}
