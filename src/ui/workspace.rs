use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use crate::conversations::ConversationSummary;
use anyhow::Result;
use gpui_kit::*;

use super::chat::Chat;
use super::chats::OpenChat;
use super::chrome::WorkspaceRequest;
use super::extensions::{OpenDocument, SurfaceView};
use super::panels::{Renaming, SessionList};
use super::prefs;
use super::settings::SettingsView;
use super::tabs::{SplitResize, TabDrop, TabMotion};
use crate::api::Api;
use crate::launch::{LaunchOptions, StartupIntent, Target};
use crate::preferences::{SIDEBAR_WIDTH, SidebarPreferences};
use crate::tabs::{ChatSpaces, PaneId, TabLayout};

mod documents;
mod drivers;
mod spaces;
pub(super) mod startup;
mod windows;
use startup::{Boot, boot};
pub(super) use windows::DetachedWorkspace;
use windows::{OpenDetachedWindow, WindowGroup};

impl Workspace {
    pub(in crate::ui) fn profile_path<'a>(&'a self, cx: &'a App) -> Option<&'a str> {
        let loaded = self
            .active_chat_view()
            .and_then(|chat| chat.read(cx).session.config.as_ref())
            .and_then(|config| config.config_path.as_deref());
        loaded.or_else(|| match &self.target {
            Target::Spawn { profile } => Some(profile.as_deref().unwrap_or("config.toml")),
            Target::Attach { .. } => None,
        })
    }

    /// Local management may only address this window's owned server.
    pub(in crate::ui) fn provider_auth_workspace(&self, connection: u64) -> Option<PathBuf> {
        (matches!(self.target, Target::Spawn { .. })
            && self
                .api
                .as_ref()
                .is_some_and(|api| api.connection_id() == connection))
        .then(|| self.workspace_path.clone())
    }
}

pub(super) enum Status {
    Starting,
    Ready,
    Failed(SharedString),
}

impl EventEmitter<WorkspaceRequest> for Workspace {}

/// Payload of the side panel's edge while it is dragged.
#[derive(Clone)]
pub(in crate::ui) struct SidebarDrag;

impl Render for SidebarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct Workspace {
    pub(super) workspace_path: PathBuf,
    pub(super) status: Status,
    api: Option<Api>,
    target: Target,
    pub(super) codex_catalog_loading: bool,
    pub(super) codex_catalogs: HashMap<PathBuf, crate::agents::codex::CatalogCursor>,
    pub(super) codex_models: Arc<[crate::agents::codex::Model]>,
    pub(super) layout: TabLayout,
    pub(super) spaces: ChatSpaces,
    parked_spaces: HashMap<Option<String>, spaces::SpaceViews>,
    pub(super) windows: WindowGroup,
    pub(super) sessions: Vec<ConversationSummary>,
    /// Prevent duplicate deletes and cancel opens until the driver acknowledges them.
    pub(super) deleting_sessions: HashSet<crate::tabs::ChatKey>,
    /// Catalog responses from before a delete may not resurrect its row.
    pub(super) session_catalog_epoch: u64,
    /// Exact lifecycle acknowledgements, available before catalog discovery.
    /// Entries leave this map once the summary catalog knows their workspace.
    pub(super) session_projects: HashMap<PathBuf, PathBuf>,
    /// When the session list first arrived, so its rows can enter in turn.
    pub(super) sessions_arrived: Option<Instant>,
    /// A session list request is running; `sessions_stale` asks for
    /// another one when it ends.
    pub(super) sessions_loading: bool,
    pub(super) sessions_stale: bool,
    /// Activity news of every session, for system notifications.
    pub(super) window_handle: AnyWindowHandle,
    /// Archived sessions are listed.
    pub(super) show_archived: bool,
    /// A session name being edited in the list.
    pub(super) renaming: Option<Renaming>,
    /// Search and keyboard cursor of the session list.
    pub(super) session_list: SessionList,
    /// Open chat tabs by tab id.
    pub(super) chats: HashMap<String, OpenChat>,
    pub(super) startup_streams:
        HashMap<PathBuf, async_channel::Receiver<crate::connection::PumpItem>>,
    /// Chats being resumed, and how they open.
    pub(super) opening: HashMap<String, Rc<Cell<Option<OpenDocument>>>>,
    /// Saved tails visible before their live session is available.
    pub(super) opening_views: HashMap<String, Entity<Chat>>,
    /// Only the latest explicit new-chat request may select its result.
    pub(super) creating_chat: Option<Rc<()>>,
    /// Tab id of the chat that commands and extensions address.
    pub(super) active_chat: Option<String>,
    /// Error of a workspace call while no chat is open.
    pub(super) notice: Option<SharedString>,
    pub(super) window_title: String,
    pub(super) settings: Option<Entity<SettingsView>>,
    pub(super) settings_subscription: Option<Subscription>,
    pub(super) navigation: crate::navigation::History<super::navigation::Destination>,
    /// Latest explicit destination; async project discovery may only apply
    /// navigation while this generation is still current.
    pub(super) navigation_generation: u64,
    /// Extension panels, document tabs and icons built so far; the tab
    /// layout and the side panel themselves are client preferences.
    pub(super) panels: HashMap<&'static str, SurfaceView>,
    pub(super) documents: HashMap<String, SurfaceView>,
    pub(super) document_titles: HashMap<String, SharedString>,
    pub(super) extension_processes: HashMap<&'static str, AnyEntity>,
    pub(super) badges: HashMap<&'static str, AnyView>,
    pub(super) badge_strips: super::badges::BadgeStrips,
    pub(super) header_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) rail_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Horizontal space outside the workspace, measured inside the window frame.
    pub(super) workspace_insets: Rc<Cell<Pixels>>,
    pub(super) badge_arrangement: super::badges::BadgeArrangement,
    /// Size of the split whose divider is being dragged.
    pub(super) split_drag: Option<SplitResize>,
    /// Width of the side panel while its edge is dragged.
    pub(super) sidebar_drag: Option<f32>,
    /// The panel still visible during its exit.
    pub(super) sidebar_last: Option<&'static str>,
    /// A tab is being dragged, so panes show where it can go.
    pub(super) tab_drag: bool,
    pub(super) tab_arrangement: super::tabs::TabArrangement,
    /// Where the dragged tab would land when dropped onto a pane.
    pub(super) tab_drop: Option<TabDrop>,
    /// Scroll of each pane's tab strip and the active tab it last showed,
    /// so a newly active tab is scrolled into view.
    pub(super) tab_strips: HashMap<PaneId, (ScrollHandle, Option<String>)>,
    /// Tabs opening and closing, panes moving to new places.
    pub(super) tab_motion: TabMotion,
    /// Size of the tab area at the last paint.
    pub(super) tab_area: Rc<Cell<Option<Size<Pixels>>>>,
    /// Chat and file panes sharing a single visible area at narrow widths.
    pub(super) compact_split: Option<(PaneId, PaneId)>,
    pub(super) focus_handle: FocusHandle,
    _startup: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    #[cfg(test)]
    pub(in crate::ui) fn test_empty(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut workspace = Self::empty(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            Target::Spawn { profile: None },
            ChatSpaces::default(),
            WindowGroup::default(),
            window,
            cx,
        );
        workspace.status = Status::Ready;
        workspace
    }
    #[cfg(test)]
    pub(in crate::ui) fn test_set_api(&mut self, api: Api) {
        self.api = Some(api);
    }

    /// Chat panels and Settings occupy the same slot beside the rail and
    /// share both its transient drag and its persisted logical width.
    pub(in crate::ui) fn sidebar_width(&self, cx: &App) -> Rems {
        let dragged = cx.has_active_drag().then_some(self.sidebar_drag).flatten();
        prefs::scaled(dragged.unwrap_or(prefs::visual(cx).sidebar.width))
    }

    pub(in crate::ui) fn move_sidebar_resize(&mut self, offset: Pixels, cx: &mut Context<Self>) {
        let width = offset.as_f32() / prefs::scale(cx);
        self.sidebar_drag = Some(width.clamp(*SIDEBAR_WIDTH.start(), *SIDEBAR_WIDTH.end()));
        cx.notify();
    }

    pub(in crate::ui) fn reset_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        self.sidebar_drag = None;
        prefs::update_visual(cx, |prefs| {
            prefs.sidebar.width = SidebarPreferences::default().width
        });
    }

    /// Stores the width the side panel's edge was released at.
    pub(in crate::ui) fn finish_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        if let Some(width) = self.sidebar_drag.take() {
            prefs::update_visual(cx, |prefs| prefs.sidebar.width = width);
        }
    }

    /// Hidden tabs and the chat area covered by Settings keep no composer
    /// contribution views or chat-owned extension processes.
    pub(super) fn release_hidden_chat_activities(&self, layout: &TabLayout, cx: &mut App) {
        for (id, chat) in &self.chats {
            if self.settings.is_some() || !layout.visible().any(|visible| visible == id.as_str()) {
                chat.view
                    .update(cx, |chat, cx| chat.release_extension_activities(cx));
            }
        }
    }

    pub(super) fn new(
        options: LaunchOptions,
        preparation: Option<startup::Preparation>,
        open_detached_window: OpenDetachedWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let workspace_path = options.workspace.clone();
        let spaces = if options.startup == StartupIntent::Fresh {
            ChatSpaces::default()
        } else {
            super::prefs::current(cx).spaces_for(&workspace_path, &options.target)
        };
        let windows = WindowGroup::new(&workspace_path, &options.target, open_detached_window);
        let mut workspace = Self::empty(
            workspace_path.clone(),
            options.target.clone(),
            spaces,
            windows,
            window,
            cx,
        );
        let prepared =
            preparation.and_then(|preparation| preparation.for_workspace(&workspace_path));
        let ready = prepared
            .as_ref()
            .and_then(|prepared| prepared.try_recv().ok());
        let startup = if let Some(ready) = ready {
            // Deferred entity update runs before its first paint, rather than
            // awaiting a task after drawing an empty workspace first.
            cx.defer_in(window, move |this, window, cx| {
                this.finish_startup(ready, window, cx)
            });
            None
        } else {
            // Only an unprepared startup needs its own layout snapshot.
            let saved = if prepared.is_none() {
                workspace.spaces.clone()
            } else {
                ChatSpaces::default()
            };
            Some(cx.spawn_in(window, async move |this, cx| {
                let result = if let Some(prepared) = prepared {
                    prepared
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("startup preparation stopped")))
                } else {
                    cx.background_executor()
                        .spawn(async move { boot(&options, saved) })
                        .await
                };
                this.update_in(cx, |this, window, cx| {
                    this.finish_startup(result, window, cx)
                })
                .ok();
            }))
        };

        workspace._startup = startup;
        workspace
    }

    /// An empty window-local workspace. Detached tabs use the existing API
    /// and server lease; constructing a window never boots another server.
    fn empty(
        workspace_path: PathBuf,
        target: Target,
        spaces: ChatSpaces,
        windows: WindowGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let layout = spaces.active_layout().clone();
        windows.register(cx.weak_entity(), spaces.clone());
        let released = windows.clone();
        let id = cx.entity_id();
        cx.on_release(move |_, cx| released.release(id, cx))
            .detach();
        let shutdown = windows.clone();
        let mut subscriptions = vec![cx.on_app_quit(move |_, _| {
            let backend = shutdown.take_backend();
            async move {
                if let Some(backend) = backend {
                    backend.shutdown();
                }
            }
        })];
        let (session_list, list_events) = SessionList::new(window, cx);
        subscriptions.push(list_events);
        Self {
            workspace_path,
            status: Status::Starting,
            api: None,
            target,
            codex_catalog_loading: false,
            codex_catalogs: HashMap::new(),
            codex_models: Default::default(),
            layout,
            spaces,
            parked_spaces: HashMap::new(),
            windows,
            sessions: Vec::new(),
            deleting_sessions: HashSet::new(),
            session_catalog_epoch: 0,
            session_projects: HashMap::new(),
            sessions_loading: false,
            sessions_stale: false,
            window_handle: window.window_handle(),
            show_archived: false,
            renaming: None,
            session_list,
            chats: HashMap::new(),
            startup_streams: HashMap::new(),
            opening: HashMap::new(),
            opening_views: HashMap::new(),
            creating_chat: None,
            active_chat: None,
            notice: None,
            window_title: String::new(),
            settings: None,
            settings_subscription: None,
            navigation: crate::navigation::History::default(),
            navigation_generation: 0,
            panels: HashMap::new(),
            documents: HashMap::new(),
            document_titles: HashMap::new(),
            extension_processes: HashMap::new(),
            badges: HashMap::new(),
            badge_strips: Default::default(),
            header_bounds: Rc::default(),
            rail_bounds: Rc::default(),
            workspace_insets: Rc::default(),
            badge_arrangement: Default::default(),
            split_drag: None,
            sidebar_drag: None,
            sidebar_last: None,
            tab_drag: false,
            tab_arrangement: Default::default(),
            tab_drop: None,
            tab_strips: HashMap::new(),
            sessions_arrived: None,
            tab_motion: TabMotion::default(),
            tab_area: Rc::default(),
            compact_split: None,
            focus_handle: cx.focus_handle(),
            _startup: None,
            _subscriptions: subscriptions,
        }
    }

    fn finish_startup(
        &mut self,
        result: Result<Boot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::startup_trace::mark("workspace.boot.applied");
        match result {
            Ok(boot) => {
                self.api = boot.api.clone();
                if let Some(exited) = boot.backend.as_ref().map(|guard| guard.exited.clone()) {
                    self.windows.watch_backend(
                        self.api.as_ref().unwrap().connection_id(),
                        exited,
                        cx,
                    );
                }
                if let Some(api) = boot.api {
                    self.windows.set_core(api, boot.backend);
                }
                if let Some(service) = boot.codex {
                    self.windows.set_codex(service, cx);
                }
                self.replace_codex_models(boot.codex_models);
                self.startup_streams = boot.streams;
                self.sessions = boot.sessions;
                self.session_projects = boot.projects;
                self.sessions_arrived = (!self.sessions.is_empty()).then(Instant::now);
                self.status = Status::Ready;
                self.restore_chats(boot.restored, boot.resumed, window, cx);
                for opened in boot.codex_opened {
                    let is_new = self.spaces.active_root().is_none();
                    if is_new {
                        let key = crate::tabs::ChatKey::Codex(opened.handle.thread_id().to_owned());
                        self.select_chat_space(&key, cx);
                    }
                    self.insert_codex_chat(opened, is_new, window, cx);
                }
                for (id, message) in boot.codex_failed {
                    self.fail_chat_resume(&id, message.clone(), cx);
                    self.report(message, cx);
                }
                let layout = self.tab_layout(cx);
                self.sync_chats(&layout, cx);
                if let Some(dir) = boot.startup {
                    self.add_chat(dir, None, window, cx);
                } else {
                    self.focus_active_chat(window, cx);
                }
                self.refresh_sessions(cx);
                self.refresh_codex_sessions(cx);
            }
            Err(error) => self.status = Status::Failed(format!("{error:#}").into()),
        }
        cx.notify();
    }

    pub(super) fn api(&self) -> Option<Api> {
        self.api.clone()
    }

    pub(super) fn has_core_connection(&self, connection: u64) -> bool {
        self.windows.has_core_connection(connection)
    }

    /// Chats whose agent run is still going; closing the server ends them.
    pub(super) fn running_chats(&self, cx: &App) -> usize {
        self.chats
            .values()
            .filter(|chat| chat.view.read(cx).session.running())
            .count()
    }

    /// Runs a blocking server call off the UI thread.
    pub(super) fn call<R: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Api) -> Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let core = self.windows.core_slot();
        let options = self.core_options();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (api, exited) = drivers::core(&core, &options)?;
                    Ok::<_, anyhow::Error>((api.clone(), exited, job(&api)))
                })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((api, exited, value)) => {
                        if !this.has_core_connection(api.connection_id()) {
                            return;
                        }
                        this.api = Some(api);
                        if let Some(exited) = exited {
                            this.windows.watch_backend(
                                this.api.as_ref().unwrap().connection_id(),
                                exited,
                                cx,
                            );
                        }
                        match value {
                            Ok(value) => done(this, value, cx),
                            Err(error) => {
                                this.fail_openings(crate::conversations::AgentKind::Proteus, cx);
                                this.report(format!("{error:#}"), cx);
                            }
                        }
                    }
                    Err(error) => {
                        this.fail_openings(crate::conversations::AgentKind::Proteus, cx);
                        this.report(format!("{error:#}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Like [`Self::call`], for results that need the window.
    pub(super) fn call_in<R: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Api) -> Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let core = self.windows.core_slot();
        let options = self.core_options();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (api, exited) = drivers::core(&core, &options)?;
                    Ok::<_, anyhow::Error>((api.clone(), exited, job(&api)))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((api, exited, value)) => {
                        if !this.has_core_connection(api.connection_id()) {
                            return;
                        }
                        this.api = Some(api);
                        if let Some(exited) = exited {
                            this.windows.watch_backend(
                                this.api.as_ref().unwrap().connection_id(),
                                exited,
                                cx,
                            );
                        }
                        match value {
                            Ok(value) => done(this, value, window, cx),
                            Err(error) => {
                                this.fail_openings(crate::conversations::AgentKind::Proteus, cx);
                                this.report(format!("{error:#}"), cx);
                            }
                        }
                    }
                    Err(error) => {
                        this.fail_openings(crate::conversations::AgentKind::Proteus, cx);
                        this.report(format!("{error:#}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn sidebar_resize_commits_logical_width_only_on_finish() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::init(cx);
            prefs::init_in_memory(cx);
        });
        let other_handle = app.add_empty_window().window_handle();
        let mut other = ::gpui::VisualTestContext::from_window(other_handle, &app);
        let initial = other.update(|_, cx| prefs::visual(cx).sidebar.width);
        app.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                prefs::update_visual(cx, |prefs| prefs.view.scale = 200);
                let scale = prefs::scale(cx);
                assert_ne!(scale, 1.);

                workspace.move_sidebar_resize(px(350. * scale), cx);
                assert_eq!(workspace.sidebar_drag, Some(350.));
                assert_eq!(workspace.sidebar_width(cx), prefs::scaled(initial));
                assert_eq!(prefs::visual(cx).sidebar.width, initial);
                workspace.finish_sidebar_resize(cx);
                assert_eq!(workspace.sidebar_drag, None);
                assert_eq!(workspace.sidebar_width(cx), prefs::scaled(350.));
                assert_eq!(prefs::visual(cx).sidebar.width, 350.);

                for (offset, limit) in [(0., *SIDEBAR_WIDTH.start()), (2000., *SIDEBAR_WIDTH.end())] {
                    workspace.move_sidebar_resize(px(offset * scale), cx);
                    assert_eq!(workspace.sidebar_drag, Some(limit));
                    workspace.finish_sidebar_resize(cx);
                    assert_eq!(prefs::visual(cx).sidebar.width, limit);
                }
                workspace.move_sidebar_resize(px(360. * scale), cx);
                workspace.reset_sidebar_resize(cx);
                assert_eq!(workspace.sidebar_drag, None);
                workspace.finish_sidebar_resize(cx);
                assert_eq!(prefs::visual(cx).sidebar.width, initial);
            });
        });
        other.update(|_, cx| assert_eq!(prefs::visual(cx).sidebar.width, initial));
    }
}
