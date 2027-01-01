use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use crate::conversations::CatalogRows;
use anyhow::Result;
use gpui_kit::*;

use super::chat::Chat;
use super::chats::{OpenChat, ParkedReplies};
use super::chrome::WorkspaceRequest;
use super::extensions::{OpenDocument, SurfaceView};
use super::panels::{Renaming, SessionList};
use super::settings::SettingsView;
use super::tabs::{SplitResize, TabDrop, TabMotion};
use super::{divider, drag, prefs};
use crate::api::Api;
use crate::launch::{LaunchOptions, StartupIntent, Target};
use crate::preferences::{SIDEBAR_WIDTH, SidebarPreferences};
use crate::tabs::{ChatSpaces, PaneId, TabLayout};

mod documents;
mod drivers;
mod spaces;
pub(super) mod startup;
mod windows;
use startup::{Boot, BootLayout, boot};
pub(super) use windows::DetachedWorkspace;
pub(in crate::ui) use windows::PhoneChange;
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

impl SidebarDrag {
    pub(super) fn grip<T: 'static>(
        seam: divider::ResizeSeam,
        name: &'static str,
        cx: &Context<T>,
        reset: impl Fn(&mut T, &mut Context<T>) + 'static,
    ) -> Stateful<Div> {
        let name = SharedString::from(name);
        seam.grip(name.clone(), cx)
            .on_drag(Self, move |drag, _, _, cx| {
                drag::start(name.clone(), cx);
                cx.new(|_| drag.clone())
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    reset(this, cx);
                }
            }))
    }
}

impl Render for SidebarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Rendered index and stable id of the active tab in a pane's strip.
type ShownTab = (usize, String);

pub struct Workspace {
    pub(super) workspace_path: PathBuf,
    pub(super) status: Status,
    api: Option<Api>,
    target: Target,
    pub(super) codex_catalog_loading: bool,
    pub(super) codex_catalogs: HashMap<PathBuf, super::chats::CodexCatalog>,
    pub(super) layout: TabLayout,
    pub(super) spaces: ChatSpaces,
    parked_spaces: HashMap<Option<String>, spaces::SpaceViews>,
    pub(super) windows: WindowGroup,
    pub(super) sessions: CatalogRows,
    /// Prevent duplicate deletes and cancel opens until the driver acknowledges them.
    pub(super) deleting_sessions: super::chats::PendingDeletes,
    /// Catalog responses from before a delete may not resurrect its row.
    pub(super) session_catalog_epoch: u64,
    /// Exact lifecycle acknowledgements, available before catalog discovery.
    /// Entries leave this map once the summary catalog knows their workspace.
    pub(super) session_projects: HashMap<PathBuf, PathBuf>,
    /// When the session list first arrived, so its rows can enter in turn.
    pub(super) sessions_arrived: Option<Instant>,
    pub(super) session_catalog: super::chats::SessionCatalogRead,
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
    pub(super) parked_replies: ParkedReplies,
    pub(super) parked_child_replies: ParkedReplies,
    pub(super) startup_streams:
        HashMap<PathBuf, async_channel::Receiver<crate::connection::PumpItem>>,
    /// Chats being resumed, and how they open.
    pub(super) opening: HashMap<String, Rc<Cell<Option<OpenDocument>>>>,
    /// Saved tails visible before their live session is available.
    pub(super) opening_views: HashMap<String, Entity<Chat>>,
    /// Only the latest explicit new-chat request may select its result.
    pub(super) creating_chat: Option<super::chats::CreationTicket>,
    /// Tab id of the chat that commands and extensions address.
    pub(super) active_chat: Option<String>,
    pub(super) window_title: String,
    pub(super) session_pulse: Entity<super::chrome::SessionPulse>,
    pub(super) settings: Option<Entity<SettingsView>>,
    pub(super) settings_subscription: Option<Subscription>,
    /// Latest explicit destination; async project discovery may only apply
    /// navigation while this generation is still current.
    pub(super) navigation_generation: u64,
    /// Extension panels, document tabs and icons built so far; the tab
    /// layout and the side panel themselves are client preferences.
    pub(super) panels: HashMap<SharedString, SurfaceView>,
    pub(super) space_views: spaces::SpaceViews,
    pub(super) extension_processes: HashMap<SharedString, AnyEntity>,
    pub(super) badges: HashMap<SharedString, AnyView>,
    pub(super) badge_strips: Rc<super::badges::BadgeStrips>,
    /// Horizontal space outside the workspace, measured inside the window frame.
    pub(super) workspace_insets: Rc<Cell<Pixels>>,
    pub(super) badge_arrangement: super::badges::BadgeArrangement,
    /// Size of the split whose divider is being dragged.
    pub(super) split_drag: Option<SplitResize>,
    /// Width of the side panel while its edge is dragged.
    pub(super) sidebar_drag: Option<f32>,
    /// The panel still visible during its exit.
    pub(super) sidebar_last: Option<SharedString>,
    pub(super) rendered_panel: Option<SharedString>,
    /// A tab is being dragged, so panes show where it can go.
    pub(super) tab_drag: bool,
    pub(super) tab_arrangement: super::tabs::TabArrangement,
    /// Where the dragged tab would land when dropped onto a pane.
    pub(super) tab_drop: Option<TabDrop>,
    /// Tabs opening and closing, panes moving to new places.
    pub(super) tab_motion: TabMotion,
    /// Size of the tab area at the last paint.
    pub(super) tab_area: Rc<Cell<Option<Size<Pixels>>>>,
    /// Chat and file panes sharing a single visible area at narrow widths.
    pub(super) compact_split: Option<(PaneId, PaneId)>,
    pub(super) focus_handle: FocusHandle,
    _startup: Option<Task<()>>,
    _quit_subscription: Subscription,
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

    #[cfg(test)]
    pub(in crate::ui) fn test_set_core(&self, api: Api) {
        self.windows.set_core(api, None);
    }

    /// Chat panels and Settings occupy the same slot beside the rail and
    /// share both its transient drag and its persisted logical width.
    pub(in crate::ui) fn sidebar_width(&self, cx: &App) -> Rems {
        let dragged = cx.has_active_drag().then_some(self.sidebar_drag).flatten();
        prefs::scaled(dragged.unwrap_or(prefs::visual(cx).sidebar.width))
    }

    pub(in crate::ui) fn move_sidebar_resize(&mut self, offset: Pixels, cx: &mut Context<Self>) {
        let width = offset.as_f32() / prefs::scale(cx);
        let width = Some(width.clamp(*SIDEBAR_WIDTH.start(), *SIDEBAR_WIDTH.end()));
        if self.sidebar_drag != width {
            self.sidebar_drag = width;
            cx.notify();
        }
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
    /// Keep every visible split pane live, not just the focused composer.
    pub(super) fn sync_chat_visibility(&self, layout: &TabLayout, cx: &mut App) {
        for (id, chat) in &self.chats {
            let visible = self.settings.is_none() && layout.is_visible(id);
            chat.view
                .update(cx, |chat, cx| chat.set_tab_visible(visible, cx));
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
        let windows = WindowGroup::new(
            &workspace_path,
            &options.target,
            options.agent,
            open_detached_window,
        );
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
            let saved = prepared
                .is_none()
                .then(|| BootLayout::from_spaces(&workspace.spaces));
            Some(cx.spawn_in(window, async move |this, cx| {
                let result = if let Some(prepared) = prepared {
                    prepared
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("startup preparation stopped")))
                } else {
                    cx.background_executor()
                        .spawn(async move { boot(&options, saved.unwrap_or_default()) })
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
        let quit_subscription = cx.on_app_quit(move |_, _| {
            let backend = shutdown.take_backend();
            async move {
                if let Some(backend) = backend {
                    backend.shutdown();
                }
            }
        });
        let session_list = SessionList::new(window, cx);
        Self {
            workspace_path,
            status: Status::Starting,
            api: None,
            target,
            codex_catalog_loading: false,
            codex_catalogs: HashMap::new(),
            layout,
            spaces,
            parked_spaces: HashMap::new(),
            windows,
            sessions: CatalogRows::default(),
            deleting_sessions: Default::default(),
            session_catalog_epoch: 0,
            session_projects: HashMap::new(),
            session_catalog: Default::default(),
            window_handle: window.window_handle(),
            show_archived: false,
            renaming: None,
            session_list,
            chats: HashMap::new(),
            parked_replies: ParkedReplies::default(),
            parked_child_replies: ParkedReplies::default(),
            startup_streams: HashMap::new(),
            opening: HashMap::new(),
            opening_views: HashMap::new(),
            creating_chat: None,
            active_chat: None,
            window_title: String::new(),
            session_pulse: cx.new(|_| super::chrome::SessionPulse),
            settings: None,
            settings_subscription: None,
            navigation_generation: 0,
            panels: HashMap::new(),
            space_views: Default::default(),
            extension_processes: HashMap::new(),
            badges: HashMap::new(),
            badge_strips: Default::default(),
            workspace_insets: Rc::default(),
            badge_arrangement: Default::default(),
            split_drag: None,
            sidebar_drag: None,
            sidebar_last: None,
            rendered_panel: None,
            tab_drag: false,
            tab_arrangement: Default::default(),
            tab_drop: None,
            sessions_arrived: None,
            tab_motion: TabMotion::default(),
            tab_area: Rc::default(),
            compact_split: None,
            focus_handle: cx.focus_handle(),
            _startup: None,
            _quit_subscription: quit_subscription,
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
                if let Some(api) = boot.api {
                    let connection = api.connection_id();
                    self.windows.set_core(api, boot.backend);
                    self.windows.watch_backend(connection, cx);
                }
                if let Some(service) = boot.codex {
                    self.windows.set_codex(service, cx);
                }
                self.startup_streams = boot.streams;
                self.sessions = CatalogRows::default();
                self.session_projects = boot.projects;
                self.sessions_arrived = None;
                self.status = Status::Ready;
                self.restore_chats(boot.restored, boot.resumed, window, cx);
                for opened in boot.codex_opened {
                    let is_new = self.spaces.active_root().is_none();
                    if is_new {
                        let key = crate::tabs::ChatKey::Codex(opened.handle.thread_id().to_owned());
                        self.select_chat_space(&key, cx);
                    }
                    self.insert_codex_chat(opened, boot.codex_models.clone(), is_new, window, cx);
                }
                for (id, message) in boot.codex_failed {
                    self.fail_chat_resume(&id, message.clone(), cx);
                    // Empty panes already show the failed resume. A surviving
                    // tab should not display it as an action in that chat.
                    if let Some(view) = self.active_chat_view() {
                        view.update(cx, |chat, cx| chat.restore_problem(message, cx));
                    }
                }
                let layout = self.tab_layout(cx);
                self.sync_chats(Some(&layout), cx);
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

    pub(super) fn current_catalog_api(&self) -> Option<Api> {
        self.api.as_ref()?;
        self.windows.core_slot().current_api()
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

    pub(super) fn core_job<R: Send + 'static>(
        &self,
        job: impl FnOnce(&Api) -> Result<R> + Send + 'static,
        cx: &App,
    ) -> Task<Result<(Api, Result<R>)>> {
        let core = self.windows.core_slot();
        let options = self.core_options();
        cx.background_executor().spawn(async move {
            let api = core.connect(&options, None)?;
            let value = job(&api);
            Ok((api, value))
        })
    }

    /// None means the lease was replaced. Operations with pending UI state
    /// still have to settle their own receipt, even in that case.
    pub(super) fn core_job_result<R>(
        &mut self,
        result: Result<(Api, Result<R>)>,
        cx: &mut Context<Self>,
    ) -> Option<Result<R>> {
        Some(match result {
            Ok((api, value)) => {
                if !self.has_core_connection(api.connection_id()) {
                    return None;
                }
                self.windows.watch_backend(api.connection_id(), cx);
                self.api = Some(api);
                self.refresh_sessions_after_rebind(cx);
                value
            }
            Err(error) => Err(error),
        })
    }

    pub(super) fn finish_core_job<R>(
        &mut self,
        result: Result<(Api, Result<R>)>,
        cx: &mut Context<Self>,
    ) -> Option<R> {
        match self.core_job_result(result, cx)? {
            Ok(value) => Some(value),
            Err(error) => {
                self.report(format!("{error:#}"), cx);
                None
            }
        }
    }

    /// Runs a blocking server call off the UI thread.
    pub(super) fn call<R: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Api) -> Result<R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let task = self.core_job(job, cx);
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if let Some(value) = this.finish_core_job(result, cx) {
                    done(this, value, cx);
                    cx.notify();
                }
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
        let task = self.core_job(job, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                if let Some(value) = this.finish_core_job(result, cx) {
                    done(this, value, window, cx);
                    cx.notify();
                }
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

                for (offset, limit) in [(0., *SIDEBAR_WIDTH.start()), (2000., *SIDEBAR_WIDTH.end())]
                {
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
