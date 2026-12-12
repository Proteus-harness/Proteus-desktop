//! Адаптировано из Zed: crates/workspace/src/workspace.rs (new window),
//! crates/gpui/examples/move_entity_between_windows.rs (entity transfer).
//! Windows share one server lease, but own independent layouts and focus.

use super::drivers::CoreSlot;
use crate::agents::codex::{CatalogEvent, CodexService};
use crate::api::Api;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::*;

use super::{Status, Workspace};
use crate::connection::BackendGuard;
use crate::conversations::{AgentKind, ConversationSummary};
use crate::launch::Target;
use crate::preferences::TabWorkspace;
use crate::tabs::{self, ChatSpaces, TabLayout};
use crate::ui::prefs;

#[cfg(test)]
#[path = "windows/tests.rs"]
mod tests;

/// The launcher opens a native shell. Workspace transfers the tab after the
/// platform has opened the window and the source tab is still present.
pub(in crate::ui) type OpenDetachedWindow =
    fn(DetachedWorkspace, &mut App) -> Task<anyhow::Result<(AnyWindowHandle, Entity<Workspace>)>>;

pub(in crate::ui) struct DetachedWorkspace {
    path: PathBuf,
    api: Option<Api>,
    target: Target,
    spaces: ChatSpaces,
    group: WindowGroup,
    sessions: Vec<ConversationSummary>,
    session_projects: HashMap<PathBuf, PathBuf>,
    codex_models: Arc<[crate::agents::codex::Model]>,
    visual: prefs::WindowVisualPreferences,
}

impl DetachedWorkspace {
    pub(in crate::ui) fn mount(
        self,
        window: &mut Window,
        cx: &mut App,
    ) -> (Entity<Workspace>, Target) {
        let shell_target = self.target.clone();
        prefs::inherit_visual_window(self.visual, cx);
        let view = cx.new(|cx| {
            let mut workspace =
                Workspace::empty(self.path, self.target, self.spaces, self.group, window, cx);
            workspace.api = self.api;
            workspace.sessions = self.sessions;
            workspace.session_projects = self.session_projects;
            workspace.codex_models = self.codex_models;
            workspace.status = Status::Ready;
            workspace
        });
        (view, shell_target)
    }
}

#[derive(Default, Clone)]
pub(in crate::ui) struct WindowGroup(Rc<RefCell<Group>>);

#[derive(Default)]
struct Group {
    new_chat_agent: AgentKind,
    owner: Option<TabWorkspace>,
    open_detached_window: Option<OpenDetachedWindow>,
    core: Arc<CoreSlot>,
    operations: Option<Entity<crate::ui::operations::ExecutionState>>,
    // One ephemeral pairing authority per running Core, shared by detached windows.
    phone: Option<Rc<proteus_remote::Service>>,
    codex: Arc<Mutex<Option<CodexService>>>,
    windows: Vec<(WeakEntity<Workspace>, ChatSpaces)>,
    restarting_core: bool,
    quitting: bool,
}

impl WindowGroup {
    pub(super) fn new(
        workspace: &std::path::Path,
        target: &Target,
        new_chat_agent: AgentKind,
        open_detached_window: OpenDetachedWindow,
    ) -> Self {
        Self(Rc::new(RefCell::new(Group {
            owner: TabWorkspace::new(workspace, target),
            new_chat_agent,
            open_detached_window: Some(open_detached_window),
            ..Group::default()
        })))
    }

    /// An explicit CLI experiment travels only with windows detached from this launch.
    pub(in crate::ui) fn new_chat_agent(&self) -> AgentKind {
        self.0.borrow().new_chat_agent
    }

    fn detached_opener(&self) -> Option<OpenDetachedWindow> {
        self.0.borrow().open_detached_window
    }

    pub(super) fn register(&self, view: WeakEntity<Workspace>, layout: ChatSpaces) {
        self.0.borrow_mut().windows.push((view, layout));
    }

    pub(super) fn set_core(&self, api: Api, backend: Option<BackendGuard>) {
        self.0.borrow().core.install(api, backend);
    }

    pub(in crate::ui) fn phone(&self) -> Option<Rc<proteus_remote::Service>> {
        self.0.borrow().phone.clone()
    }

    pub(in crate::ui) fn disable_phone(&self) {
        self.0.borrow_mut().phone = None;
    }

    pub(in crate::ui) fn enable_phone(
        &self,
        api: Api,
        project: PathBuf,
        cx: &mut App,
    ) -> Result<(), &'static str> {
        let mut group = self.0.borrow_mut();
        if group.restarting_core || group.quitting || !group.core.has(api.connection_id()) {
            return Err("Дождитесь подключения к Proteus.");
        }
        if group.phone.is_some() {
            return Ok(());
        }
        let (notify, changes) = async_channel::bounded(1);
        let backend = crate::ui::chat::mobile::Chats::new(api, project, notify);
        let service = proteus_remote::Service::start(Arc::new(backend))
            .map_err(|_| "Не удалось запустить подключение.")?;
        group.phone = Some(Rc::new(service));
        let weak = Rc::downgrade(&self.0);
        cx.spawn(async move |cx| {
            while changes.recv().await.is_ok() {
                let Some(group) = weak.upgrade() else {
                    break;
                };
                let windows: Vec<_> = group
                    .borrow()
                    .windows
                    .iter()
                    .map(|(view, _)| view.clone())
                    .collect();
                for window in windows {
                    let _ = window.update(cx, |workspace, cx| workspace.refresh_sessions(cx));
                }
            }
        })
        .detach();
        Ok(())
    }

    pub(in crate::ui) fn has_core_connection(&self, connection: u64) -> bool {
        self.0.borrow().core.has(connection)
    }

    pub(in crate::ui) fn operations(
        &self,
        cx: &mut App,
    ) -> Entity<crate::ui::operations::ExecutionState> {
        if let Some(state) = &self.0.borrow().operations {
            return state.clone();
        }
        let state = cx.new(|_| crate::ui::operations::ExecutionState::default());
        self.0.borrow_mut().operations = Some(state.clone());
        state
    }

    pub(super) fn core_slot(&self) -> Arc<CoreSlot> {
        self.0.borrow().core.clone()
    }

    pub(in crate::ui) fn codex_slot(&self) -> Arc<Mutex<Option<CodexService>>> {
        self.0.borrow().codex.clone()
    }

    pub(super) fn set_codex(&self, service: CodexService, cx: &mut Context<Workspace>) {
        self.watch_codex(&service, cx);
        *self.0.borrow().codex.lock().unwrap() = Some(service);
    }

    /// One catalog consumer per server, independent of any open chat. Native
    /// deletion notifications also cover descendants and chats in other windows.
    pub(in crate::ui) fn watch_codex(&self, service: &CodexService, cx: &mut Context<Workspace>) {
        let Some(events) = service.take_catalog_events() else {
            return;
        };
        let weak = Rc::downgrade(&self.0);
        cx.spawn(async move |_, cx| {
            while let Ok(first) = events.recv().await {
                let mut deleted = std::collections::HashSet::new();
                let CatalogEvent::ThreadDeleted { id } = first;
                deleted.insert(crate::tabs::ChatKey::Codex(id));
                for _ in 1..256 {
                    let Ok(CatalogEvent::ThreadDeleted { id }) = events.try_recv() else {
                        break;
                    };
                    deleted.insert(crate::tabs::ChatKey::Codex(id));
                }
                let Some(group) = weak.upgrade() else {
                    return;
                };
                cx.update(|cx| {
                    let views: Vec<_> = group
                        .borrow()
                        .windows
                        .iter()
                        .map(|(view, _)| view.clone())
                        .collect();
                    // Store removal once, rather than once per native window.
                    prefs::update(cx, |prefs| {
                        for key in &deleted {
                            prefs.sessions.forget(key);
                        }
                    });
                    for view in views {
                        let Ok(handle) = view.read_with(cx, |this, _| this.window_handle) else {
                            continue;
                        };
                        handle
                            .update(cx, |_, window, cx| {
                                view.update(cx, |this, cx| this.forget_chats(&deleted, window, cx))
                                    .ok();
                            })
                            .ok();
                    }
                });
                super::super::chat::yield_after_batch().await;
            }
        })
        .detach();
    }

    pub(super) fn take_backend(&self) -> Option<BackendGuard> {
        let mut group = self.0.borrow_mut();
        group.quitting = true;
        group.phone = None;
        group.core.close()
    }

    /// A successful Core delete addresses the same retained root in every
    /// native window, including document-only detached fragments.
    pub(in crate::ui) fn forget_elsewhere(
        &self,
        source: EntityId,
        keys: &std::collections::HashSet<crate::tabs::ChatKey>,
        cx: &mut App,
    ) {
        let views: Vec<_> = self
            .0
            .borrow()
            .windows
            .iter()
            .filter(|(view, _)| view.entity_id() != source)
            .map(|(view, _)| view.clone())
            .collect();
        for view in views {
            let Ok(handle) = view.read_with(cx, |this, _| this.window_handle) else {
                continue;
            };
            handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |this, cx| this.forget_chats(keys, window, cx))
                        .ok();
                })
                .ok();
        }
    }

    /// The largest numeric tab suffix across saved spaces in every window.
    pub(in crate::ui) fn max_tab_suffix(&self, prefix: &str) -> Option<u32> {
        self.0
            .borrow()
            .windows
            .iter()
            .flat_map(|(_, spaces)| spaces.all_tabs())
            .filter_map(|tab| tab.strip_prefix(prefix)?.parse::<u32>().ok())
            .max()
    }

    pub(in crate::ui) fn watch_backend(&self, connection: u64, cx: &mut App) {
        let Some(exited) = self.0.borrow().core.take_exit_events(connection) else {
            return;
        };
        // The waiting task must not retain the server it is waiting for:
        // the last window dropping its lease still stops the backend.
        let weak = Rc::downgrade(&self.0);
        cx.spawn(async move |cx| {
            let Ok(report) = exited.recv().await else {
                return;
            };
            if let Some(group) = weak.upgrade() {
                cx.update(|cx| WindowGroup(group).server_stopped(connection, &report, cx));
            }
        })
        .detach();
    }

    fn other_tab(
        &self,
        source: EntityId,
        id: &str,
        root: Option<&str>,
    ) -> Option<WeakEntity<Workspace>> {
        self.0
            .borrow()
            .windows
            .iter()
            .find(|(view, spaces)| {
                view.entity_id() != source
                    && if tabs::is_chat(id) {
                        spaces.contains(id)
                    } else if let Some(root) = root {
                        spaces.contains_in_root(root, id)
                    } else {
                        spaces.active_root().is_none() && spaces.active_layout().contains(id)
                    }
            })
            .map(|(view, _)| view.clone())
    }

    // Only the owned process watcher may retire an app-wide Core lease.
    // Session stream shutdown is local to its chat.
    fn server_stopped(&self, connection: u64, report: &str, cx: &mut App) {
        if !self.0.borrow().core.retire(connection) {
            return;
        }
        self.disable_phone();
        let views: Vec<_> = self
            .0
            .borrow()
            .windows
            .iter()
            .map(|(view, _)| view.clone())
            .collect();
        for view in views {
            view.update(cx, |this, cx| {
                for chat in this.chats.values() {
                    chat.view
                        .update(cx, |chat, cx| chat.core_stopped(connection, report, cx));
                }
                if this
                    .api
                    .as_ref()
                    .is_none_or(|api| api.connection_id() != connection)
                {
                    return;
                }
                this.api = None;
                this.sessions_loading = false;
                this.sessions_stale = false;
                this.fail_openings(crate::conversations::AgentKind::Proteus, cx);
                this.notice = Some("Нет связи с агентом".into());
                // A Core failure cannot hide another driver's running turn or Stop.
                this.status = Status::Ready;
                cx.notify();
            })
            .ok();
        }
    }

    /// Reconnect the retained chats in every window without replacing their drafts.
    pub(in crate::ui) fn restart_core(
        &self,
        source: &Workspace,
        connection: u64,
        cx: &mut Context<Workspace>,
    ) {
        {
            let mut group = self.0.borrow_mut();
            if group.restarting_core || group.quitting {
                return;
            }
            group.phone = None;
            group.restarting_core = true;
        }
        let mut chats = Vec::new();
        let mut collect = |view: &Workspace, cx: &mut App| {
            for chat in view.chats.values() {
                if chat.view.read(cx).core_connection() == Some(connection) {
                    let dir = chat.view.read(cx).session.dir.clone();
                    chat.view
                        .update(cx, |chat, cx| chat.set_restarting_backend(true, cx));
                    chats.push((dir, chat.view.downgrade()));
                }
            }
        };
        collect(source, cx);
        for (view, _) in &self.0.borrow().windows {
            if view.entity_id() != cx.entity_id() {
                view.update(cx, |workspace, cx| collect(workspace, cx)).ok();
            }
        }
        let dirs: std::collections::HashSet<_> = chats.iter().map(|(dir, _)| dir.clone()).collect();
        let group = self.clone();
        let core = self.core_slot();
        let options = source.core_options();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let api = core.connect(&options)?;
                    let resumed: std::collections::HashMap<_, _> = dirs
                        .into_iter()
                        .map(|dir| {
                            let result = api
                                .resume(&dir)
                                .map(|_| ())
                                .map_err(|error| format!("{error:#}"));
                            (dir, result)
                        })
                        .collect();
                    Ok::<_, anyhow::Error>((api, resumed))
                })
                .await;
            group.0.borrow_mut().restarting_core = false;
            let result = result.and_then(|(api, resumed)| {
                anyhow::ensure!(
                    group.has_core_connection(api.connection_id()),
                    "Core connection closed during restart"
                );
                Ok((api, resumed))
            });
            cx.update(|cx| match result {
                Ok((api, resumed)) => {
                    let views: Vec<_> = group
                        .0
                        .borrow()
                        .windows
                        .iter()
                        .map(|(view, _)| view.clone())
                        .collect();
                    for view in views {
                        view.update(cx, |view, cx| {
                            group.watch_backend(api.connection_id(), cx);
                            view.api = Some(api.clone());
                            view.notice = None;
                            cx.notify();
                        })
                        .ok();
                    }
                    for (dir, chat) in chats {
                        let result = resumed[&dir].clone().map_err(anyhow::Error::msg);
                        chat.update(cx, |chat, cx| {
                            chat.finish_backend_restart(api.clone(), result, cx)
                        })
                        .ok();
                    }
                }
                Err(error) => {
                    for (_, chat) in chats {
                        chat.update(cx, |chat, cx| {
                            chat.backend_restart_failed(&format!("{error:#}"), cx);
                        })
                        .ok();
                    }
                }
            });
        })
        .detach();
    }

    /// A deletion broadcast can change nothing in this window. Its cleanup
    /// still reconciles pane state, so compare the final value, not tab IDs.
    pub(super) fn reuse_unchanged_layout(&self, id: EntityId, layout: &mut ChatSpaces) {
        if layout.roots().next().is_none() {
            return;
        }
        let group = self.0.borrow();
        if let Some((_, saved)) = group
            .windows
            .iter()
            .find(|(view, _)| view.entity_id() == id)
            && saved == layout
        {
            *layout = saved.clone();
        }
    }

    pub(in crate::ui) fn persist(&self, id: EntityId, layout: &ChatSpaces, cx: &mut App) {
        let saved = {
            let mut group = self.0.borrow_mut();
            if let Some((_, saved)) = group
                .windows
                .iter_mut()
                .find(|(view, _)| view.entity_id() == id)
            {
                *saved = layout.clone();
            }
            group.saved_layout().zip(group.owner.clone())
        };
        if let Some((saved, owner)) = saved {
            prefs::update(cx, |prefs| {
                prefs.tabs = saved;
                prefs.tabs_workspace = Some(owner);
            });
        }
    }

    pub(super) fn release(&self, id: EntityId, cx: &mut App) {
        let saved = {
            let mut group = self.0.borrow_mut();
            group.windows.retain(|(view, _)| view.entity_id() != id);
            if group.windows.is_empty() {
                group.phone = None;
                drop(group.core.close());
            }
            if group.quitting {
                None
            } else {
                group.saved_layout().zip(group.owner.clone())
            }
        };
        // Keep the last window's saved tabs for restart. Closing one window
        // removes only its tabs while the remaining windows keep their server.
        if let Some((saved, owner)) = saved {
            prefs::update(cx, |prefs| {
                prefs.tabs = saved;
                prefs.tabs_workspace = Some(owner);
            });
        }
    }
}

impl Group {
    fn saved_layout(&self) -> Option<ChatSpaces> {
        let mut windows = self.windows.iter();
        let mut saved = windows.next()?.1.clone();
        for (_, layout) in windows {
            saved.include_window(layout);
        }
        if let Some(api) = self.core.current_api() {
            let drafts = api
                .session_drafts()
                .iter()
                .map(|dir| tabs::chat(dir))
                .collect();
            saved.omit_drafts(&drafts);
        }
        Some(saved)
    }
}

impl Workspace {
    /// Selecting a transferred session activates its existing window instead
    /// of retaining a second transcript and event stream for the same chat.
    pub(in crate::ui) fn show_external_tab(&self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(view) = self
            .windows
            .other_tab(cx.entity_id(), id, self.spaces.active_root())
            .and_then(|view| view.upgrade())
        else {
            return false;
        };
        let handle = view.read(cx).window_handle;
        let requested_root = self.spaces.active_root().map(str::to_owned);
        handle
            .update(cx, |_, window, cx| {
                view.update(cx, |this, cx| {
                    let root = if tabs::is_chat(id) {
                        tabs::chat_key(id).map(|key| this.chat_space_root(&key))
                    } else {
                        requested_root
                    };
                    if let Some(root) = root {
                        this.select_space_root(&root, cx);
                    }
                    this.show_tab_in(id, None, window, cx);
                });
                window.activate_window();
            })
            .is_ok()
    }

    /// Move the existing entity only after the platform created a new window.
    /// No boot, session writer or additional transcript cache is created.
    pub(in crate::ui) fn detach_tab(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.layout.contains(id) {
            return;
        }
        if !tabs::is_chat(id) && self.ensure_document(id, window, cx).is_none() {
            return;
        }
        // Do not hold the group borrow while the new workspace registers.
        let Some(open_window) = self.windows.detached_opener() else {
            return;
        };
        let mut spaces = ChatSpaces::default();
        spaces.set_active(self.spaces.active_root(), TabLayout::default());
        let seed = DetachedWorkspace {
            path: self.workspace_path.clone(),
            api: self.api.clone(),
            target: self.target.clone(),
            spaces,
            group: self.windows.clone(),
            sessions: self.sessions.clone(),
            session_projects: self.session_projects.clone(),
            codex_models: self.codex_models.clone(),
            visual: prefs::visual_snapshot(cx),
        };
        let opening = open_window(seed, cx);
        let root = self.spaces.active_root().map(str::to_owned);
        let connection = self.api.as_ref().map(Api::connection_id);
        let id = id.to_owned();
        cx.spawn_in(window, async move |source, cx| {
            let (handle, destination) = match opening.await {
                Ok(opened) => opened,
                Err(error) => {
                    source
                        .update(cx, |workspace, cx| {
                            workspace.report(format!("Не удалось открыть окно: {error:#}"), cx)
                        })
                        .ok();
                    return;
                }
            };
            let moved = source.update_in(cx, |workspace, window, cx| {
                if workspace.spaces.active_root() != root.as_deref()
                    || workspace.api.as_ref().map(Api::connection_id) != connection
                    || !workspace.layout.contains(&id)
                    || handle.update(cx, |_, _, _| ()).is_err()
                {
                    return false;
                }
                workspace.transfer_tab(&id, handle, destination, window, cx);
                true
            });
            if !matches!(moved, Ok(true)) {
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            }
        })
        .detach();
    }

    fn transfer_tab(
        &mut self,
        id: &str,
        handle: AnyWindowHandle,
        destination: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pinned = self.layout.is_pinned(id);
        let chat = self.chats.remove(id);
        let document = self.documents.remove(id);
        let title = self.document_titles.remove(id);
        let stream = tabs::chat_dir(id).and_then(|dir| self.startup_streams.remove(dir));
        self.opening.remove(id);
        self.update_tabs(cx, |layout| layout.extract(id));
        self.focus_active(window, cx);
        // Both windows were checked in this event turn. Move the entity before
        // either window can render it again.
        handle
            .update(cx, |_, window, cx| {
                destination.update(cx, |this, cx| {
                    if let Some(chat) = chat {
                        this.adopt_chat(id, chat.view, window, cx);
                    }
                    if let Some(document) = document {
                        document.rehost(cx.weak_entity(), window, cx);
                        this.documents.insert(id.to_owned(), document);
                    }
                    if let Some(title) = title {
                        this.document_titles.insert(id.to_owned(), title);
                    }
                    if let Some(stream) = stream
                        && let Some(dir) = tabs::chat_dir(id)
                    {
                        this.startup_streams.insert(dir.to_path_buf(), stream);
                    }
                    this.update_tabs(cx, |layout| {
                        layout.open(id, |_| false);
                        layout.keep(id);
                        layout.set_pinned(id, pinned);
                    });
                    if let Some(key) = tabs::chat_key(id)
                        && !this.chats.contains_key(id)
                    {
                        this.ensure_chat(key, window, cx);
                    }
                    this.focus_active(window, cx);
                    window.activate_window();
                });
            })
            .expect("newly created tab window is live");
    }
}
