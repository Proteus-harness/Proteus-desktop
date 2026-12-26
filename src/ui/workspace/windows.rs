//! Адаптировано из Zed: crates/workspace/src/workspace.rs (new window),
//! crates/gpui/examples/move_entity_between_windows.rs (entity transfer).
//! Windows share one server lease, but own independent layouts and focus.

use super::drivers::CoreSlot;
use crate::agents::codex::{CatalogEvent, CodexService};
use crate::api::Api;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui_kit::*;

use super::{Status, Workspace};
use crate::connection::BackendGuard;
use crate::conversations::{AgentKind, ConversationSummary};
use crate::launch::Target;
use crate::preferences::TabWorkspace;
use crate::tabs::{self, ChatSpaces, TabLayout};
use crate::ui::chat::readonly::Target as SubagentTarget;
use crate::ui::prefs;

mod phone;
pub(in crate::ui) use phone::PhoneChange;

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
            workspace.status = Status::Ready;
            workspace
        });
        (view, shell_target)
    }
}

fn restart_preference<'a>(requested: &'a Path, retained: &HashSet<PathBuf>) -> Option<&'a Path> {
    (requested.is_absolute() && retained.contains(requested)).then_some(requested)
}

#[derive(Default, Clone)]
pub(in crate::ui) struct WindowGroup(Rc<RefCell<Group>>);

#[derive(Default)]
struct Group {
    new_chat_agent: AgentKind,
    owner: Option<TabWorkspace>,
    open_detached_window: Option<OpenDetachedWindow>,
    core: Arc<CoreSlot>,
    activity: crate::attention::Tracker,
    operations: Option<Entity<crate::ui::operations::ExecutionState>>,
    // Detached windows share the same local grants and transport.
    phone: phone::PhoneAccess,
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

    pub(in crate::ui) fn has_core_connection(&self, connection: u64) -> bool {
        self.0.borrow().core.has(connection)
    }

    /// The shared Core lease, not its address or an individual window,
    /// owns the deduplication baseline for background notifications.
    pub(in crate::ui) fn with_current_activity<R>(
        &self,
        connection: u64,
        observe: impl FnOnce(&mut crate::attention::Tracker) -> R,
    ) -> Option<R> {
        let mut group = self.0.borrow_mut();
        if !group.core.has(connection) {
            return None;
        }
        Some(observe(group.activity.on_connection(connection)))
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
                    let views = group.borrow().view_snapshot(None);
                    // Store removal once, rather than once per native window.
                    prefs::update(cx, |prefs| {
                        for key in &deleted {
                            prefs.forget_deleted_session(key);
                        }
                    });
                    Self::forget_in_views(views, &deleted, cx);
                });
                super::super::chat::yield_after_batch().await;
            }
        })
        .detach();
    }

    pub(super) fn take_backend(&self) -> Option<BackendGuard> {
        let mut group = self.0.borrow_mut();
        group.quitting = true;
        group.phone = Default::default();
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
        let views = {
            let mut group = self.0.borrow_mut();
            for dir in keys.iter().filter_map(crate::tabs::ChatKey::proteus_dir) {
                group.activity.forget_deleted(dir);
            }
            group.view_snapshot(Some(source))
        };
        Self::forget_in_views(views, keys, cx);
    }

    fn forget_in_views(
        views: Vec<WeakEntity<Workspace>>,
        keys: &std::collections::HashSet<crate::tabs::ChatKey>,
        cx: &mut App,
    ) {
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

    /// Applies a standalone operation's reply only to the Core lease that started it.
    pub(in crate::ui) fn finish_operation<R>(
        &self,
        result: anyhow::Result<(Api, anyhow::Result<R>)>,
        cx: &mut App,
    ) -> anyhow::Result<R> {
        let (api, result) = result?;
        let connection = api.connection_id();
        anyhow::ensure!(
            self.has_core_connection(connection),
            "Подключение к Core сменилось"
        );
        self.watch_backend(connection, cx);
        result
    }

    pub(in crate::ui) fn watch_backend(&self, connection: u64, cx: &mut App) {
        let Some(exited) = self.0.borrow().core.take_exit_events(connection) else {
            return;
        };
        self.restore_phone(connection, cx);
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
                view.entity_id() != source && external_tab_area(spaces, id, root).is_some()
            })
            .map(|(view, _)| view.clone())
    }

    fn other_subagent_tab(
        &self,
        source: EntityId,
        target: &SubagentTarget,
        cx: &App,
    ) -> Option<(Entity<Workspace>, String)> {
        self.0
            .borrow()
            .windows
            .iter()
            .filter(|(view, _)| view.entity_id() != source)
            .find_map(|(view, spaces)| {
                let (_, layout) = spaces
                    .root_layouts()
                    .find(|(root, _)| *root == target.owner)?;
                let retained = target.retained_id(layout)?;
                // A checkpoint can outlive the actual tab or even its window.
                let view = view.upgrade()?;
                let contains = view
                    .read(cx)
                    .spaces
                    .contains_in_root(&target.owner, retained);
                contains.then(|| (view, retained.to_owned()))
            })
    }

    // Only the owned process watcher may retire an app-wide Core lease.
    // Session stream shutdown is local to its chat.
    fn server_stopped(&self, connection: u64, report: &str, cx: &mut App) {
        if !self.0.borrow().core.retire(connection) {
            return;
        }
        {
            let mut group = self.0.borrow_mut();
            group.phone = Default::default();
            group.activity = Default::default();
        }
        let views = self.0.borrow().view_snapshot(None);
        for view in views {
            view.update(cx, |this, cx| {
                for chat in this.chats.values() {
                    chat.view
                        .update(cx, |chat, cx| chat.core_stopped(connection, report, cx));
                }
                this.session_catalog.stop(connection);
                if this
                    .api
                    .as_ref()
                    .is_none_or(|api| api.connection_id() != connection)
                {
                    return;
                }
                this.api = None;
                // In-flight jobs settle their own receipts against the retired
                // lease. A queued job may already be using its replacement.
                this.space_views.notice = Some("Нет связи с агентом".into());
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
        session: &Path,
        cx: &mut Context<Workspace>,
    ) {
        {
            let mut group = self.0.borrow_mut();
            if group.restarting_core || group.quitting {
                return;
            }
            group.phone = Default::default();
            group.restarting_core = true;
        }
        let mut chats = Vec::new();
        let mut collect = |view: &Workspace, cx: &mut App| {
            for chat in view.chats.values() {
                if chat.view.read(cx).core_connection() == Some(connection) {
                    let dir = chat.view.read(cx).session.dir().to_path_buf();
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
        let dirs: HashSet<_> = chats.iter().map(|(dir, _)| dir.clone()).collect();
        // Core can restore one selected chat before READY. Otherwise it may
        // build an unrelated runtime that this restart will not display.
        let preferred = restart_preference(session, &dirs).map(Path::to_owned);
        let group = self.clone();
        let core = self.core_slot();
        let options = source.core_options();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let api = core.connect(&options, preferred.as_deref())?;
                    // The startup hint is optional, not an acknowledgement.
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
                    let views = group.0.borrow().view_snapshot(None);
                    for view in views {
                        view.update(cx, |view, cx| {
                            group.watch_backend(api.connection_id(), cx);
                            view.api = Some(api.clone());
                            view.rebind_saved_subagents(connection, &api, cx);
                            view.space_views.notice = None;
                            view.refresh_sessions_after_rebind(cx);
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
        if let Some((_, saved)) = self
            .0
            .borrow_mut()
            .windows
            .iter_mut()
            .find(|(view, _)| view.entity_id() == id)
        {
            *saved = layout.clone();
        }
        self.save_layout(cx);
    }

    pub(super) fn release(&self, id: EntityId, cx: &mut App) {
        {
            let mut group = self.0.borrow_mut();
            group.windows.retain(|(view, _)| view.entity_id() != id);
            if group.windows.is_empty() {
                group.phone = Default::default();
                group.activity = Default::default();
                drop(group.core.close());
            }
            if group.quitting {
                return;
            }
        }
        // Keep the last window's saved tabs for restart. Closing one window
        // removes only its tabs while the remaining windows keep their server.
        self.save_layout(cx);
    }

    fn save_layout(&self, cx: &mut App) {
        let saved = {
            let group = self.0.borrow();
            group.saved_layout().zip(group.owner.clone())
        };
        if let Some((saved, owner)) = saved {
            prefs::update(cx, |prefs| {
                prefs.tabs = saved;
                prefs.tabs_workspace = Some(owner);
            });
        }
    }
}

impl Group {
    /// Snapshot weak handles before callbacks can change the window list.
    fn view_snapshot(&self, except: Option<EntityId>) -> Vec<WeakEntity<Workspace>> {
        let views = self.windows.iter().map(|(view, _)| view);
        match except {
            Some(id) => views
                .filter(|view| view.entity_id() != id)
                .cloned()
                .collect(),
            None => views.cloned().collect(),
        }
    }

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

/// Resolve the pane tree which actually owns a tab, independent of catalog
/// ancestry. Documents keep their existing source-area scoping.
fn external_tab_area<'a>(
    spaces: &'a ChatSpaces,
    id: &str,
    requested_root: Option<&'a str>,
) -> Option<Option<&'a str>> {
    if !tabs::is_chat(id) {
        return match requested_root {
            Some(root) => spaces.contains_in_root(root, id).then_some(Some(root)),
            None => (spaces.active_root().is_none() && spaces.active_layout().contains(id))
                .then_some(None),
        };
    }
    if spaces.active_layout().contains(id) {
        return Some(spaces.active_root());
    }
    spaces
        .root_layouts()
        .find_map(|(root, layout)| layout.contains(id).then_some(Some(root)))
        .or_else(|| spaces.unbound_layout().contains(id).then_some(None))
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
                let shown = view.update(cx, |this, cx| {
                    let Some(root) = external_tab_area(&this.spaces, id, requested_root.as_deref())
                        .map(|root| root.map(str::to_owned))
                    else {
                        // The group read is a checkpoint, not permission to
                        // recreate a tab which is absent from the live view.
                        return false;
                    };
                    this.select_tab_area(root.as_deref(), cx);
                    this.show_tab_in(id, None, window, cx);
                    true
                });
                if shown {
                    window.activate_window();
                }
                shown
            })
            .unwrap_or(false)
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
        let document = if tabs::is_chat(id) {
            None
        } else {
            let Some(surface) = self.ensure_document(id, window, cx) else {
                return;
            };
            Some(surface.view.entity_id())
        };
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
                    || document.is_some_and(|owner| {
                        // Closing and reopening the same address can mount a
                        // different view while the native window is opening.
                        workspace
                            .space_views
                            .documents
                            .get(&id)
                            .is_none_or(|surface| surface.view.entity_id() != owner)
                    })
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
        let document = self.space_views.documents.remove(id);
        let title = self.space_views.titles.remove(id);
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
                        this.space_views.documents.insert(id.to_owned(), document);
                    }
                    if let Some(title) = title {
                        this.space_views.titles.insert(id.to_owned(), title);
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

    /// Activate the exact live destination, not another window with the same
    /// document ID in a stale checkpoint.
    pub(in crate::ui) fn show_external_subagent_tab(
        &self,
        target: &SubagentTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.spaces.active_root() != Some(target.owner.as_str()) {
            return false;
        }
        let Some((view, id)) = self.windows.other_subagent_tab(cx.entity_id(), target, cx) else {
            return false;
        };
        let handle = view.read(cx).window_handle;
        handle
            .update(cx, |_, window, cx| {
                let shown = view.update(cx, |this, cx| {
                    if !this.spaces.contains_in_root(&target.owner, &id) {
                        return false;
                    }
                    this.select_space_root(&target.owner, cx);
                    this.show_tab_in(&id, None, window, cx);
                    true
                });
                if shown {
                    window.activate_window();
                }
                shown
            })
            .unwrap_or(false)
    }
}
