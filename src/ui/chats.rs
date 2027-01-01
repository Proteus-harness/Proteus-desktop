//! Open chats of the workspace: one [`Chat`] per chat tab, the active chat
//! that commands and extensions address, and the session list around them.

use std::borrow::Borrow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::*;
use proteus_contracts::app_protocol::http::SessionOpened;
use proteus_contracts::app_protocol::{AppSessionActivity, AppSessionSummary, AppTranscriptPage};

use super::chat::{Chat, ChatEvent, ComposerExtras, ComposerSlot};
use super::extensions::{HostEvent, OpenDocument};
use super::format;
use super::workspace::Workspace;
use crate::api::Api;
use crate::conversations::{AgentKind, ConversationSummary};
use crate::preferences::BadgePlace;
use crate::tabs::{self, ChatKey, PaneId, TabLayout};
mod codex;
mod pending;
pub(super) use codex::CodexCatalog;
pub(super) use pending::{CreationTicket, PendingDeletes};
mod child_labels;
pub(in crate::ui) mod session_projection;
mod subagent;

/// A chat view and the subscription to its events.
pub(super) struct OpenChat {
    pub view: Entity<Chat>,
    /// Only until this chat's first nonempty catalog preview arrives.
    initial_title: Option<InitialTitle>,
    children: child_labels::ChildLabels,
    _events: Subscription,
}

struct InitialTitle {
    session_id: Option<uuid::Uuid>,
    text: String,
}

impl InitialTitle {
    /// Catalogs can be in flight before the first send. Only fill a blank;
    /// manual names still take precedence over the entire preview layer.
    fn can_fill(&self, preview: Option<&str>, session_id: Option<uuid::Uuid>) -> bool {
        self.session_id == session_id && preview.is_none_or(|s| s.trim().is_empty())
    }
}

const RECENT_PARKED_CHATS: usize = 4;

/// Hidden transcript views for which replies still hold the full visited cache.
/// Main chats and saved children have separate recent windows using this policy.
/// Weak references let navigation close chats and move them across windows.
#[derive(Default)]
pub(super) struct ParkedReplies {
    visible: Vec<WeakEntity<Chat>>,
    hidden: Vec<WeakEntity<Chat>>,
    // Selection can defer disposal until a later render with the same panes.
    trim_pending: bool,
}

impl ParkedReplies {
    fn show<C: Borrow<Entity<Chat>>>(&mut self, visible: impl Iterator<Item = C> + Clone) {
        if visible
            .clone()
            .map(|chat| chat.borrow().entity_id())
            .eq(self.visible.iter().map(|chat| chat.entity_id()))
        {
            return;
        }
        let visible: Vec<_> = visible.map(|chat| chat.borrow().downgrade()).collect();
        self.hidden
            .retain(|chat| chat.is_upgradable() && !visible.contains(chat));
        self.hidden.extend(
            std::mem::replace(&mut self.visible, visible)
                .into_iter()
                .filter(|chat| chat.is_upgradable() && !self.visible.contains(chat)),
        );
        self.request_trim();
    }

    fn request_trim(&mut self) {
        self.trim_pending = self.hidden.len() > RECENT_PARKED_CHATS;
    }

    fn trim(&mut self, owner: EntityId, protected: &[EntityId], cx: &mut App) {
        self.trim_pending = false;
        let older = self.hidden.len().saturating_sub(RECENT_PARKED_CHATS);
        let mut index = 0;
        self.hidden.retain(|chat| {
            let is_recent = index >= older;
            index += 1;
            is_recent
                || protected.contains(&chat.entity_id())
                || chat.upgrade().is_some_and(|view| {
                    !view.update(cx, |chat, cx| chat.trim_parked_replies(owner, cx))
                })
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SessionCatalogReceipt {
    serial: u64,
    connection: u64,
    epoch: u64,
}

#[derive(Default)]
pub(super) struct SessionCatalogRead {
    child_reads: child_labels::ChildReads,
    serial: u64,
    pending: Option<PendingCatalog>,
    // A metadata read belongs to the panel, not the currently focused chat.
    failure: Option<(u64, SharedString)>,
}

struct PendingCatalog {
    receipt: SessionCatalogReceipt,
    stale: bool,
    // A switch starts a metadata read while the active stream keeps delivering
    // run edges. Only retain changes for the lifetime of that specific read.
    live: HashMap<uuid::Uuid, AppSessionActivity>,
}

impl PendingCatalog {
    fn reconcile(mut self, rows: &mut [AppSessionSummary]) -> bool {
        for row in rows {
            if self.live.is_empty() {
                break;
            }
            if let Some(activity) = self.live.remove(&row.session_id)
                && row.activity.as_ref() != Some(&activity)
            {
                row.activity = Some(activity);
                // Stream and snapshot have no shared sequence number. Keep the
                // visible edge and confirm with one coalesced read, never a pin.
                self.stale = true;
            }
        }
        self.stale
    }
}

enum CatalogAdmission {
    Unavailable,
    Coalesced,
    Started(Api, SessionCatalogReceipt),
}

enum CatalogReceipt {
    Ignore,
    Retry,
    Apply(PendingCatalog),
}

impl SessionCatalogRead {
    pub(super) fn failure(&self) -> Option<&SharedString> {
        self.failure.as_ref().map(|(_, detail)| detail)
    }

    fn begin(&mut self, connection: u64, epoch: u64) -> Option<SessionCatalogReceipt> {
        if let Some(read) = &mut self.pending
            && read.receipt.connection == connection
        {
            read.stale = true;
            return None;
        }
        self.failure.take_if(|(id, _)| *id != connection);
        self.serial = self.serial.checked_add(1).expect("session catalog request");
        let receipt = SessionCatalogReceipt {
            serial: self.serial,
            connection,
            epoch,
        };
        self.pending = Some(PendingCatalog {
            receipt,
            stale: false,
            live: HashMap::new(),
        });
        Some(receipt)
    }

    fn observe(&mut self, connection: u64, id: uuid::Uuid, activity: &AppSessionActivity) {
        if let Some(read) = &mut self.pending
            && read.receipt.connection == connection
        {
            read.live.insert(id, activity.clone());
        }
    }

    fn complete(
        &mut self,
        receipt: SessionCatalogReceipt,
        current: Option<u64>,
        epoch: u64,
    ) -> CatalogReceipt {
        if current.is_some_and(|connection| connection != receipt.connection) {
            // Preserve demand until the new lease is bound. Its own read
            // will replace the old receipt; this reply never retargets it.
            return CatalogReceipt::Ignore;
        }
        let Some(read) = self.pending.take_if(|read| read.receipt == receipt) else {
            return CatalogReceipt::Ignore;
        };
        match current {
            None => CatalogReceipt::Ignore,
            Some(_) if epoch != receipt.epoch => CatalogReceipt::Retry,
            Some(_) => CatalogReceipt::Apply(read),
        }
    }

    pub(super) fn stop(&mut self, connection: u64) {
        self.failure.take_if(|(id, _)| *id == connection);
        self.pending
            .take_if(|read| read.receipt.connection == connection);
    }

    fn pending_on_other_connection(&self, connection: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|read| read.receipt.connection != connection)
    }
}

impl Workspace {
    pub(in crate::ui) fn trim_parked_chat_replies(
        &mut self,
        panes: &[&tabs::Pane],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible = panes
            .iter()
            .filter_map(|pane| self.chats.get(pane.active.as_ref()?).map(|chat| &chat.view));
        self.parked_replies.show(visible);
        if !self.parked_replies.trim_pending
            || gpui_kit::base::TextSelection::has_selection(window, cx)
        {
            return;
        }
        // Drop the old views after the new panes paint. Their cache reads
        // and invalidations are independent of the workspace's render pass.
        let workspace = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            if gpui_kit::base::TextSelection::has_selection(window, cx) {
                return;
            }
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.parked_replies.trim(cx.entity_id(), &[], cx);
            });
        });
    }

    fn note_visible_child_replies(&mut self, panes: &[&tabs::Pane], cx: &App) {
        // With no active documents or formerly visible children, parked weak
        // handles require no per-frame traversal at all.
        if self.space_views.documents.is_empty() && self.parked_child_replies.visible.is_empty() {
            return;
        }
        let documents = &self.space_views.documents;
        let visible = panes.iter().filter_map(|pane| {
            let surface = documents.get(pane.active.as_ref()?)?;
            if surface.view.entity_type() != std::any::TypeId::of::<Chat>() {
                return None;
            }
            let chat = surface.view.clone().downcast::<Chat>().ok()?;
            chat.read(cx).readonly_target().is_some().then_some(chat)
        });
        self.parked_child_replies.show(visible);
    }

    fn trim_hidden_child_replies(&mut self, cx: &mut Context<Self>) {
        if self.settings.is_some() || !self.parked_child_replies.trim_pending {
            return;
        }
        // A navigation deferred during the paint can run before this callback.
        // Keep both the last painted set (excluded by show) and every active
        // entity in the current layout, including a not-yet-painted child.
        // Filtering an unavailable active extension can select a surviving
        // child before the next paint. Use that exact display projection too.
        let filtered = self.tab_layout(cx);
        let protected: Vec<_> = self
            .layout
            .panes()
            .into_iter()
            .chain(filtered.panes())
            .filter_map(|pane| {
                let id = pane.active.as_ref()?;
                self.chats
                    .get(id)
                    .map(|chat| chat.view.entity_id())
                    .or_else(|| {
                        self.space_views
                            .documents
                            .get(id)
                            .map(|surface| surface.view.entity_id())
                    })
            })
            .collect();
        self.parked_child_replies
            .trim(cx.entity_id(), &protected, cx);
    }

    pub(in crate::ui) fn trim_parked_child_replies(
        &mut self,
        panes: &[&tabs::Pane],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Saved child views may first be built while rendering these panes.
        // Observe them afterwards, separately from the main-chat recent set.
        self.note_visible_child_replies(panes, cx);
        if !self.parked_child_replies.trim_pending
            || gpui_kit::base::TextSelection::has_selection(window, cx)
        {
            return;
        }
        // Drop the old views after the new panes paint. Their cache reads
        // and invalidations are independent of the workspace's render pass.
        let workspace = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            if gpui_kit::base::TextSelection::has_selection(window, cx) {
                return;
            }
            let _ = workspace.update(cx, Workspace::trim_hidden_child_replies);
        });
    }

    pub(super) fn active_chat_view(&self) -> Option<&Entity<Chat>> {
        self.chats
            .get(self.active_chat.as_ref()?)
            .map(|chat| &chat.view)
    }

    pub(super) fn active_chat_dir(&self) -> Option<&Path> {
        tabs::chat_dir(self.active_chat.as_deref()?)
    }

    pub(super) fn active_chat_key(&self) -> Option<ChatKey> {
        tabs::chat_key(self.active_chat.as_deref()?)
    }

    /// Title for a widget or dialog that owns its text.
    pub(super) fn session_title(&self, dir: &ChatKey, cx: &App) -> String {
        self.session_title_text(dir, cx).to_owned()
    }

    /// The name the user gave it, else what the session list knows.
    pub(super) fn session_title_text<'a>(&'a self, dir: &ChatKey, cx: &'a App) -> &'a str {
        self.session_title_from(dir, cx, || {
            self.sessions.iter().find(|summary| &summary.key == dir)
        })
    }

    pub(super) fn session_title_from<'a>(
        &self,
        dir: &ChatKey,
        cx: &'a App,
        lookup: impl FnOnce() -> Option<&'a ConversationSummary>,
    ) -> &'a str {
        if let Some(title) = super::prefs::current(cx).sessions.title(dir) {
            return title;
        }
        lookup()
            .map(format::session_title_text)
            .unwrap_or(crate::sessions::UNTITLED_SESSION)
    }

    /// Builds the chats of the saved layout and closes chat tabs whose
    /// sessions are gone.
    pub(super) fn restore_chats(
        &mut self,
        dirs: Vec<PathBuf>,
        resumed: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for dir in resumed {
            self.insert_chat(dir, window, cx);
        }
        let stale = stale_catalog_tabs(&self.layout, dirs.iter().map(PathBuf::as_path), |_| false);
        self.update_tabs(cx, |layout| retain_catalog_tabs(layout, &stale));
    }

    /// Opens a resumed or new session as a regular tab with the keyboard in
    /// its composer.
    pub(super) fn add_chat(
        &mut self,
        dir: PathBuf,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = ChatKey::Proteus(dir.clone());
        self.select_chat_space(&key, cx);
        let id = self.insert_chat(dir, window, cx);
        self.show_tab_in(&id, pane, window, cx);
    }

    /// Shows the chat of a session, resuming the session first when its tab
    /// is not open. A preview chat is replaced by the next preview.
    pub(super) fn open_chat(
        &mut self,
        key: ChatKey,
        open: OpenDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        if self.deleting_sessions.contains(&key) {
            return;
        }
        if self.open_catalog_subagent(&key, window, cx) {
            return;
        }
        self.creating_chat = None;
        let id = key.tab_id();
        if self.show_external_tab(&id, cx) {
            return;
        }
        let switched = self.select_chat_space(&key, cx);
        if let Some(root) = self.spaces.active_root().and_then(tabs::chat_key)
            && root != key
            && !self.chats.contains_key(&root.tab_id())
        {
            self.ensure_chat(root, window, cx);
        }
        // Re-entering an area restores its document/pane focus. A click on
        // the already displayed root still returns directly to that chat.
        if switched && self.spaces.active_root() == Some(id.as_str()) {
            if !self.layout.contains(&id) {
                self.show_tab(
                    &id,
                    OpenDocument {
                        preview: false,
                        focus: open.focus,
                    },
                    window,
                    cx,
                );
            }
            // A single click previews the space without taking keyboard
            // focus from the sidebar, including after a delayed resume.
            if !self.chats.contains_key(&id) {
                self.resume_key(key, Some(open), window, cx);
            }
            if open.focus {
                self.focus_active(window, cx);
            }
            return;
        }
        if self.chats.contains_key(&id) {
            self.show_tab(&id, open, window, cx);
            return;
        }
        // Selection belongs to the click, never to the order of RPC replies.
        // The shared pane already renders an unloaded chat as a loading page.
        self.show_tab(&id, open, window, cx);
        self.resume_key(key, Some(open), window, cx);
    }

    /// Route an existing tab to its own space. Return the key for local handling
    /// only when that space is already active.
    pub(super) fn open_chat_in_other_space(
        &mut self,
        key: ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ChatKey> {
        if self.spaces.active_root() == Some(self.chat_space_root(&key).as_str()) {
            return Some(key);
        }
        self.open_chat(
            key,
            OpenDocument {
                preview: false,
                focus: true,
            },
            window,
            cx,
        );
        None
    }

    /// Resume a saved tab without moving it or changing the user's selection.
    pub(super) fn ensure_chat(
        &mut self,
        key: ChatKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resume_key(key, None, window, cx);
    }

    fn resume_key(
        &mut self,
        key: ChatKey,
        open: Option<OpenDocument>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.deleting_sessions.contains(&key) {
            return;
        }
        if self.open_catalog_subagent(&key, window, cx) {
            return;
        }
        match key {
            ChatKey::Proteus(dir) => self.resume_chat(dir, open, window, cx),
            ChatKey::Codex(id) => self.resume_codex(id, open, window, cx),
        }
    }

    fn resume_chat(
        &mut self,
        dir: PathBuf,
        open: Option<OpenDocument>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = tabs::chat(&dir);
        let Some(pending) = pending::claim(&mut self.opening, &id, open) else {
            return;
        };
        let (preview, first_page) = async_channel::bounded(1);
        let task = self.core_job(
            move |api| {
                api.resume_with_preview(&dir, |dir, page| {
                    let _ = preview.try_send((api.connection_id(), dir, page));
                })
            },
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            // Consume the preview first so a quick failure cannot remove the
            // tab before its history arrives.
            if let Ok(preview) = first_page.recv().await {
                this.update_in(cx, |this, window, cx| {
                    this.apply_opening_tail(&id, &pending, preview, window, cx);
                })
                .ok();
            }
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                let Some((open, opened)) = this.finish_core_resume(&id, &pending, result, cx)
                else {
                    return;
                };
                if tabs::chat_dir(&id) != Some(opened.session_dir.as_path()) {
                    this.opening_views.remove(&id);
                }
                this.session_projects
                    .insert(opened.session_dir.clone(), opened.workspace_path);
                let id = this.insert_chat(opened.session_dir, window, cx);
                this.finish_chat_resume(&id, open, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_core_resume<R>(
        &mut self,
        id: &str,
        pending: &Rc<Cell<Option<OpenDocument>>>,
        result: anyhow::Result<(Api, anyhow::Result<R>)>,
        cx: &mut Context<Self>,
    ) -> Option<(Option<OpenDocument>, R)> {
        let open = pending::take(&mut self.opening, id, pending, &self.spaces)?;
        let message = match self.core_job_result(result, cx) {
            Some(Ok(opened)) => return Some((open, opened)),
            Some(Err(error)) if crate::api::is_timeout(&error) => {
                "Core не ответил вовремя. Откройте чат ещё раз.".into()
            }
            Some(Err(error)) => format!("{error:#}"),
            None => "Соединение с Core изменилось. Откройте чат ещё раз.".into(),
        };
        self.fail_chat_resume(id, message, cx);
        None
    }

    /// An early page belongs to the pending tab, not to the focused pane.
    pub(in crate::ui) fn apply_opening_tail(
        &mut self,
        id: &str,
        pending: &Rc<Cell<Option<OpenDocument>>>,
        (connection, dir, page): (u64, PathBuf, AppTranscriptPage),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_core_connection(connection)
            || tabs::chat_dir(id) != Some(&dir)
            || !self
                .opening
                .get(id)
                .is_some_and(|active| Rc::ptr_eq(active, pending))
            || !self.spaces.contains(id)
            || self.chats.contains_key(id)
            || page.messages.is_empty()
            || page.start.checked_add(page.messages.len()) != Some(page.total)
        {
            return;
        }
        if let Some(view) = self.opening_views.get(id) {
            view.update(cx, |chat, cx| chat.apply_saved_tail(page, cx));
        } else {
            let workspace = cx.weak_entity();
            let extras = self.composer_extras(cx);
            let view = cx.new(|cx| Chat::from_saved_tail(workspace, dir, page, extras, window, cx));
            self.opening_views.insert(id.to_owned(), view);
        }
        crate::startup_trace::mark("chat.saved_tail.applied");
        cx.notify();
    }

    /// Restores a closed tab immediately, then fills its loading page.
    /// Closing the UI tab never deleted the session.
    pub(super) fn restore_closed_chat(
        &mut self,
        closed: tabs::ClosedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = tabs::chat_key(&closed.id) else {
            return;
        };
        if self.deleting_sessions.contains(&key) {
            return;
        }
        if self.open_catalog_subagent(&key, window, cx) {
            return;
        }
        let Some(key) = self.open_chat_in_other_space(key, window, cx) else {
            return;
        };
        self.update_tabs(cx, |tabs| tabs.restore_closed(&closed));
        if self.chats.contains_key(&closed.id) {
            self.focus_active(window, cx);
        } else {
            self.resume_key(
                key,
                Some(OpenDocument {
                    preview: false,
                    focus: true,
                }),
                window,
                cx,
            );
        }
    }

    /// A delayed load only fills its existing tab. It never reopens a closed
    /// preview, changes selection, or focuses a chat behind Settings.
    fn finish_chat_resume(
        &mut self,
        id: &str,
        open: Option<OpenDocument>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout = self.tab_layout(cx);
        self.sync_chats(Some(&layout), cx);
        cx.emit(HostEvent::ContextChanged);
        if pending::may_focus(
            &layout,
            id,
            self.settings.is_some(),
            open.is_none_or(|open| open.focus),
        ) {
            self.focus_active_chat(window, cx);
        }
        cx.notify();
    }

    /// Click on the session list: one click previews the chat, a double
    /// click keeps it and moves the keyboard there.
    pub(super) fn select_session(
        &mut self,
        key: ChatKey,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keep = clicks > 1;
        let open = OpenDocument {
            preview: !keep,
            focus: keep,
        };
        self.open_chat(key, open, window, cx);
    }

    /// Starts a session; its chat opens in `pane` when the user chose one.
    pub(super) fn new_session(
        &mut self,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        if self.windows.new_chat_agent() == AgentKind::Codex {
            return self.new_codex(self.active_project_path().to_path_buf(), pane, window, cx);
        }
        self.create_proteus_chat(pane, window, cx);
    }

    pub(super) fn open_proteus_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.begin_navigation(cx) {
            self.create_proteus_chat(None, window, cx);
        }
    }

    fn create_proteus_chat(
        &mut self,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let creation = self.begin_chat_creation();
        let source = self.active_chat_dir().map(Path::to_path_buf);
        let project = self.active_project_path().to_path_buf();
        self.call_in(
            window,
            cx,
            move |api| api.new_session(source.as_deref(), Some(&project)),
            move |this, opened, window, cx| {
                this.accept_created_chat(&creation, opened, pane, window, cx);
            },
        );
    }

    /// Even a superseded request creates a session. Remember its project,
    /// but only switch tabs if this is still the requested destination.
    pub(super) fn accept_created_chat(
        &mut self,
        creation: &CreationTicket,
        opened: SessionOpened,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_projects
            .insert(opened.session_dir.clone(), opened.workspace_path);
        if self.finish_chat_creation(creation) {
            self.add_chat(opened.session_dir, pane, window, cx);
        }
    }

    pub(super) fn begin_chat_creation(&mut self) -> CreationTicket {
        CreationTicket::begin(&mut self.creating_chat, &self.layout)
    }

    pub(super) fn finish_chat_creation(&mut self, ticket: &CreationTicket) -> bool {
        ticket
            .take(&mut self.creating_chat)
            .is_some_and(|requested| self.settings.is_none() && self.layout == requested)
    }

    /// Builds the chat of a session unless it exists; returns its tab id.
    fn insert_chat(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> String {
        let id = tabs::chat(&dir);
        if self.chats.contains_key(&id) {
            return id;
        }
        let Some(api) = self.api() else {
            return id;
        };
        let stream = self.startup_streams.remove(&dir);
        if let Some(view) = self.opening_views.remove(&id) {
            view.update(cx, |chat, cx| chat.attach_core(api, stream, cx));
            self.bind_chat(&id, view, cx);
            return id;
        }
        let extras = self.composer_extras(cx);
        let workspace = cx.weak_entity();
        let view = cx.new(|cx| Chat::new(api, workspace, dir, stream, extras, window, cx));
        self.bind_chat(&id, view, cx);
        id
    }

    /// Rebind an existing chat to its destination window without replacing
    /// its session, pending run, composer or rendered transcript caches.
    pub(super) fn adopt_chat(
        &mut self,
        id: &str,
        view: Entity<Chat>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        let extras = self.composer_extras(cx);
        view.update(cx, |chat, cx| chat.rehost(workspace, extras, window, cx));
        self.bind_chat(id, view, cx);
    }

    pub(super) fn bind_chat(&mut self, id: &str, view: Entity<Chat>, cx: &mut Context<Self>) {
        // A resume can complete after the user has already changed tabs.
        let visible = self.settings.is_none() && self.layout.is_visible(id);
        view.update(cx, |chat, cx| chat.set_tab_visible(visible, cx));
        let tab = id.to_owned();
        // State events include usage samples. Refresh the strip and rail on
        // actual status transitions, even without a catalog activity event.
        let status = |view: &Entity<Chat>, cx: &App| {
            let session = &view.read(cx).session;
            (session.state(), session.running())
        };
        let mut previous = status(&view, cx);
        let events = cx.subscribe(&view, move |this, chat, event: &ChatEvent, cx| {
            if matches!(event, ChatEvent::SessionStateChanged(_)) {
                let next = status(&chat, cx);
                if next != previous {
                    previous = next;
                    cx.notify();
                }
            }
            this.on_chat_event(&tab, &chat, event, cx)
        });
        self.chats.insert(
            id.to_owned(),
            OpenChat {
                children: child_labels::ChildLabels::read(view.read(cx)),
                view,
                initial_title: None,
                _events: events,
            },
        );
        self.fill_child_titles(None);
        if self.active_chat.as_deref() == Some(id) {
            self.defer_visual_agent(cx);
        }
    }

    fn defer_visual_agent(&self, cx: &mut Context<Self>) {
        let handle = self.window_handle;
        let workspace = cx.weak_entity();
        cx.defer(move |cx| {
            // Read the selected chat at delivery, not the tab which caused
            // the callback. Another tab may have been selected or detached.
            let Ok(Some(path)) = workspace.read_with(cx, |this, cx| {
                this.active_chat_view()
                    .and_then(|chat| chat.read(cx).session.config.as_ref())
                    .and_then(|config| config.config_path.as_deref())
                    .map(PathBuf::from)
            }) else {
                return;
            };
            handle
                .update(cx, |_, window, cx| {
                    crate::ui::prefs::set_visual_agent(&path, window, cx)
                })
                .ok();
        });
    }

    /// Retained composer widgets belong to the active chat.
    pub(super) fn composer_extras(&self, cx: &Context<Self>) -> ComposerExtras {
        let workspace = cx.weak_entity();
        Rc::new(move |chat, slot, cx| {
            let workspace = workspace.upgrade()?.read(cx);
            let place = match slot {
                ComposerSlot::Start => BadgePlace::ComposerStart,
                ComposerSlot::End => BadgePlace::ComposerEnd,
                ComposerSlot::ControlsStart => BadgePlace::ComposerControlsStart,
                ComposerSlot::ControlsEnd => BadgePlace::ComposerControlsEnd,
            };
            (workspace.active_chat_view()?.entity_id() == chat)
                .then(|| workspace.render_badge_strip(place, cx))
                .flatten()
        })
    }

    fn on_chat_event(
        &mut self,
        tab: &str,
        chat: &Entity<Chat>,
        event: &ChatEvent,
        cx: &mut Context<Self>,
    ) {
        self.refresh_child_labels(tab, chat, event, cx);
        match event {
            ChatEvent::ProfileChanged => {
                if self.active_chat_view() == Some(chat) {
                    self.defer_visual_agent(cx);
                }
                return;
            }
            ChatEvent::OpenSubagent {
                child_thread_id,
                session,
            } => {
                let owner = self.spaces.owner_of_chat(tab).unwrap_or(tab).to_owned();
                self.defer_open_subagent(
                    owner,
                    tab.to_owned(),
                    child_thread_id.clone(),
                    session.clone(),
                    cx,
                );
            }
            ChatEvent::SubagentLifecycle {
                child_thread_id,
                status,
            } => self.refresh_subagent_lifecycle(tab, child_thread_id, status, cx),
            ChatEvent::SessionStateChanged(event_id)
            | ChatEvent::SessionEntriesChanged { event_id, .. } => {
                if !matches!(
                    event,
                    ChatEvent::SessionEntriesChanged {
                        refresh_saved_children: false,
                        ..
                    }
                ) {
                    self.refresh_subagent_documents(tab, false, cx);
                }
                if self.active_chat_view() != Some(chat)
                    && self.space_root_chat_view() != Some(chat)
                    && !self.spaces.roots().any(|root| root == tab)
                {
                    return;
                }
                if !chat.read(cx).supports_core() {
                    return;
                }
                let session = &chat.read(cx).session;
                let update = match event {
                    ChatEvent::SessionEntriesChanged { change, .. } => {
                        session_projection::changed(session, *change)
                    }
                    _ => Some(crate::declarative::session::Update::State {
                        state: Box::new(session_projection::state(
                            session,
                            session.execution.clone(),
                            self.sessions
                                .iter()
                                .find(|summary| summary.key == session.key)
                                .and_then(|summary| summary.activity.clone()),
                        )),
                    }),
                };
                if let Some(update) = update {
                    cx.emit(session_projection::SessionChanged {
                        event_id: *event_id,
                        session_dir: session.dir().to_path_buf(),
                        update,
                    });
                }
                return;
            }
            ChatEvent::RunSettled => {
                Chat::retry_model_catalog(chat, cx);
                // A streaming tab skipped by trim stays in the older prefix.
                // Retry at the next paint, never on individual text deltas.
                self.parked_replies.request_trim();
                self.parked_child_replies.request_trim();
                self.refresh_subagent_documents(tab, true, cx);
                self.refresh_sessions(cx);
                let key = &chat.read(cx).session.key;
                if matches!(key, ChatKey::Codex(_))
                    && let Some(project) = self.known_project(Some(key)).map(Path::to_path_buf)
                {
                    self.refresh_codex_project(project, cx);
                }
                if self.active_chat_view() == Some(chat)
                    || self.space_root_chat_view() == Some(chat)
                {
                    cx.emit(HostEvent::RunSettled);
                }
                if !self.spaces.needs_chat(tab) && !chat.read(cx).has_unfinished_work(cx) {
                    self.chats.remove(tab);
                }
            }
            ChatEvent::CatalogUpdated => {
                // A duplicate signal only marks the same read stale. Pending
                // receipts are not rendered, and child labels notify on change.
                // Keep the ordinary admission/unavailable notification.
                if self.refresh_catalog_for(None, cx) {
                    return;
                }
            }
            ChatEvent::FirstInput {
                session_id,
                title: text,
            } => {
                let Some(open) = self.chats.get_mut(tab).filter(|open| open.view == *chat) else {
                    return;
                };
                let session = &chat.read(cx).session;
                let session_id = *session_id;
                if session_id != session.durable_id()
                    || (session_id.is_none() && matches!(session.key, ChatKey::Proteus(_)))
                {
                    return;
                }
                if open
                    .initial_title
                    .as_ref()
                    .is_some_and(|title| title.session_id == session_id)
                {
                    return;
                }
                open.initial_title = Some(InitialTitle {
                    session_id,
                    text: text.clone(),
                });
                Self::apply_initial_title(open, &mut self.sessions, &self.session_projects, cx);
            }
            ChatEvent::DraftSubmitted => {
                self.windows.persist(cx.entity_id(), &self.spaces, cx);
                self.refresh_sessions(cx);
            }
            ChatEvent::Activity {
                connection,
                session_dir,
                activity,
            } => {
                // Repeated copies from detached windows share this baseline.
                // A retired lease must not update either notifications or badges.
                let Some(attention) = self.windows.with_current_activity(*connection, |tracker| {
                    tracker.observe(session_dir, activity.status)
                }) else {
                    return;
                };
                if let Some(attention) = attention {
                    self.attend(*connection, session_dir, attention, cx);
                }
                self.refresh_subagent_activity(session_dir, activity.status, cx);
                // Every session stream carries every update; only the active
                // chat's copy counts, and a switch reloads the list anyway.
                if self.active_chat.as_deref() != Some(tab) {
                    return;
                }
                match self
                    .sessions
                    .iter()
                    .position(|summary| summary.key.proteus_dir() == Some(session_dir.as_path()))
                {
                    Some(index) if self.sessions[index].activity.as_ref() != Some(activity) => {
                        if let Some(id) = self.sessions[index].proteus_session_id {
                            self.session_catalog.observe(*connection, id, activity);
                        }
                        self.sessions.make_mut()[index].activity = Some(activity.clone());
                    }
                    // A repeated stream baseline is not a UI change. Child
                    // documents and attention have already been updated above.
                    Some(_) => return,
                    None => self.refresh_sessions(cx),
                }
            }
            ChatEvent::Sent => self.keep_tab(tab, cx),
        }
        cx.notify();
    }

    fn apply_initial_title(
        open: &mut OpenChat,
        rows: &mut crate::conversations::CatalogRows,
        projects: &HashMap<PathBuf, PathBuf>,
        cx: &App,
    ) {
        let Some(title) = &open.initial_title else {
            return;
        };
        let session = &open.view.read(cx).session;
        if title.session_id != session.durable_id() {
            open.initial_title = None;
            return;
        }
        if let Some(index) = rows.iter().position(|row| row.key == session.key) {
            let row = &rows[index];
            if !title.can_fill(row.preview.as_deref(), row.proteus_session_id) {
                open.initial_title = None;
            } else {
                rows.make_mut()[index].preview = Some(title.text.clone());
            }
        } else if let ChatKey::Proteus(dir) = &session.key
            && let Some(path) = projects.get(dir)
        {
            // Fresh sessions are deliberately omitted until the first input.
            // The open receipt supplies the project, the stream the real UUID.
            rows.make_mut().insert(
                0,
                ConversationSummary {
                    key: session.key.clone(),
                    proteus_session_id: title.session_id,
                    workspace_path: path.clone(),
                    parent: None,
                    message_count: session.transcript.entries().len(),
                    updated_at_ms: None,
                    preview: Some(title.text.clone()),
                    activity: None,
                },
            );
        }
    }

    /// Replace catalog metadata without pretending a session opened again.
    /// Existing scopes compare their resolved folder before sending anything.
    pub(super) fn set_sessions(
        &mut self,
        mut sessions: Vec<AppSessionSummary>,
        cx: &mut Context<Self>,
    ) {
        forget_catalogued_projects(&mut self.session_projects, &sessions);
        self.retain_child_titles(&mut sessions);
        self.sessions.refresh_core(sessions);
        self.fill_child_titles(None);
        for open in self.chats.values_mut() {
            if open
                .initial_title
                .as_ref()
                .is_some_and(|t| t.session_id.is_some())
            {
                Self::apply_initial_title(open, &mut self.sessions, &self.session_projects, cx);
            }
        }
        cx.emit(HostEvent::ContextChanged);
    }

    pub(super) fn refresh_sessions_after_rebind(&mut self, cx: &mut Context<Self>) {
        if let Some(api) = self.api()
            && self
                .session_catalog
                .pending_on_other_connection(api.connection_id())
        {
            self.refresh_sessions(cx);
        }
    }

    pub(super) fn refresh_sessions(&mut self, cx: &mut Context<Self>) {
        self.refresh_sessions_for(None, cx);
    }

    pub(super) fn begin_session_catalog_refresh(
        &mut self,
        connection: Option<u64>,
    ) -> Option<(Api, SessionCatalogReceipt)> {
        match self.admit_catalog_refresh(connection) {
            CatalogAdmission::Started(api, receipt) => Some((api, receipt)),
            CatalogAdmission::Unavailable | CatalogAdmission::Coalesced => None,
        }
    }

    fn admit_catalog_refresh(&mut self, connection: Option<u64>) -> CatalogAdmission {
        // A metadata refresh borrows an existing lease, never creates one.
        let Some(api) = self.current_catalog_api() else {
            return CatalogAdmission::Unavailable;
        };
        if connection.is_some_and(|connection| connection != api.connection_id()) {
            return CatalogAdmission::Unavailable;
        }
        match self
            .session_catalog
            .begin(api.connection_id(), self.session_catalog_epoch)
        {
            Some(receipt) => CatalogAdmission::Started(api, receipt),
            None => CatalogAdmission::Coalesced,
        }
    }

    pub(super) fn refresh_sessions_for(&mut self, connection: Option<u64>, cx: &mut Context<Self>) {
        self.refresh_catalog_for(connection, cx);
    }

    /// True only when an existing read on the current lease was marked stale.
    fn refresh_catalog_for(&mut self, connection: Option<u64>, cx: &mut Context<Self>) -> bool {
        let (api, receipt) = match self.admit_catalog_refresh(connection) {
            CatalogAdmission::Started(api, receipt) => (api, receipt),
            CatalogAdmission::Coalesced => return true,
            CatalogAdmission::Unavailable => return false,
        };
        let read = cx.background_executor().spawn(async move {
            let sessions = api.sessions().map_err(Arc::new);
            (api, sessions)
        });
        cx.spawn(async move |this, cx| {
            let (api, sessions) = read.await;
            this.update(cx, |this, cx| {
                if this.finish_session_catalog_refresh(api, receipt, sessions, cx) {
                    this.refresh_sessions_for(Some(receipt.connection), cx);
                }
            })
            .ok();
        })
        .detach();
        false
    }

    /// Returns whether this same connection needs a fresh admission.
    pub(super) fn finish_session_catalog_refresh(
        &mut self,
        api: Api,
        receipt: SessionCatalogReceipt,
        sessions: Result<Vec<AppSessionSummary>, Arc<anyhow::Error>>,
        cx: &mut Context<Self>,
    ) -> bool {
        if api.connection_id() != receipt.connection {
            return false;
        }
        let current = self.current_catalog_api().map(|api| api.connection_id());
        let read = match self
            .session_catalog
            .complete(receipt, current, self.session_catalog_epoch)
        {
            CatalogReceipt::Ignore => return false,
            CatalogReceipt::Retry => {
                cx.notify();
                return true;
            }
            CatalogReceipt::Apply(read) => read,
        };
        let Some(sessions) = self.finish_core_job(Ok((api, Ok(sessions))), cx) else {
            return false;
        };
        let stale = match sessions {
            Ok(mut sessions) => {
                self.session_catalog.failure = None;
                let stale = read.reconcile(&mut sessions);
                let _ = self
                    .windows
                    .with_current_activity(receipt.connection, |tracker| {
                        for summary in &sessions {
                            if let Some(activity) = &summary.activity {
                                tracker.baseline(&summary.session_dir, activity.status);
                            }
                        }
                    });
                // Catalog omission does not prove deletion. A metadata read
                // must not clone and persist the workspace, or send a navigation
                // event to every extension, unless a document actually vanished.
                if self.layout.panes().into_iter().any(|pane| {
                    pane.tabs
                        .iter()
                        .any(|id| !super::tabs::tab_available(id, cx))
                }) {
                    self.update_tabs(cx, |_| ());
                }
                self.sessions_arrived
                    .get_or_insert_with(std::time::Instant::now);
                self.set_sessions(sessions, cx);
                stale
            }
            Err(error) => {
                self.session_catalog.failure =
                    Some((receipt.connection, format!("{error:#}").into()));
                read.stale
            }
        };
        cx.notify();
        stale
    }

    /// Drops chats whose tabs closed and follows the layout to the active
    /// chat; extensions reread the session when it changes.
    /// Use the installed layout unless the caller has a filtered view or
    /// a pending edit. Returns whether this already emitted SessionOpened.
    pub(super) fn sync_chats(
        &mut self,
        layout_override: Option<&TabLayout>,
        cx: &mut Context<Self>,
    ) -> bool {
        {
            let membership = self
                .spaces
                .membership(self.chats.len().saturating_add(self.opening_views.len()));
            self.chats.retain(|id, chat| {
                membership.needs_chat(id)
                    || (membership.owns_root(id) && chat.view.read(cx).has_unfinished_work(cx))
            });
            self.opening_views.retain(|id, _| membership.contains(id));
        }
        let layout = layout_override.unwrap_or(&self.layout);
        self.sync_chat_visibility(layout, cx);
        // A load owns its subscription until its acknowledgement arrives.
        // A quick reopen must reuse it instead of registering the same thread
        // twice while the first result is still queued for the UI.
        let active = layout.active_chat(self.active_chat.as_deref());
        if active != self.active_chat {
            // Activity updates are taken from the active chat's stream; a
            // reload covers what arrived elsewhere meanwhile.
            if active.is_some() {
                self.space_views.notice = None;
                self.refresh_sessions(cx);
            }
            // Chats draw from their own cache; the composer icons move to
            // the new active one.
            for id in [&self.active_chat, &active].into_iter().flatten() {
                if let Some(chat) = self.chats.get(id) {
                    chat.view.update(cx, |_, cx| cx.notify());
                }
            }
            self.active_chat = active;
            self.defer_visual_agent(cx);
            cx.emit(HostEvent::SessionOpened);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn focus_active_chat(&self, window: &mut Window, cx: &mut App) {
        if let Some(chat) = self.active_chat_view() {
            chat.update(cx, |chat, cx| chat.focus(window, cx));
        }
    }

    /// Shows a failed call in the active chat, or in the empty area.
    pub(super) fn report(&mut self, message: String, cx: &mut Context<Self>) {
        match self.active_chat_view() {
            Some(chat) => chat.update(cx, |chat, cx| chat.show_notice(message, cx)),
            None => self.space_views.notice = Some(message.into()),
        }
        cx.notify();
    }

    /// Profile settings changed; every chat rereads its session config.
    pub(super) fn reload_chat_configs(&self, cx: &mut Context<Self>) {
        for chat in self.chats.values() {
            chat.view.update(cx, |chat, cx| chat.load_config(cx));
        }
    }
}

/// Catalog membership only matters for tabs without a loaded chat. Match the
/// exact lossy text in the tab ID, not Path equality (which normalizes separators).
fn stale_catalog_tabs<'a>(
    layout: &TabLayout,
    dirs: impl IntoIterator<Item = &'a Path>,
    mut loaded: impl FnMut(&str) -> bool,
) -> HashSet<String> {
    let mut missing: HashSet<_> = layout
        .panes()
        .into_iter()
        .flat_map(|pane| pane.tabs.iter())
        .filter_map(|id| {
            tabs::chat_dir(id)
                .and_then(Path::to_str)
                .filter(|_| !loaded(id))
        })
        .collect();
    if !missing.is_empty() {
        for dir in dirs {
            missing.remove(dir.to_string_lossy().as_ref());
            if missing.is_empty() {
                break;
            }
        }
    }
    missing.into_iter().map(str::to_owned).collect()
}

fn retain_catalog_tabs(layout: &mut TabLayout, stale: &HashSet<String>) {
    layout.retain(|id| {
        tabs::chat_dir(id)
            .and_then(Path::to_str)
            .is_none_or(|dir| !stale.contains(dir))
    });
}

/// The catalogue owns listed workspaces; keep overrides for unlisted live chats.
fn forget_catalogued_projects(
    projects: &mut HashMap<PathBuf, PathBuf>,
    sessions: &[AppSessionSummary],
) {
    for summary in sessions {
        if projects.is_empty() {
            break;
        }
        projects.remove(&summary.session_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::{AppSessionSummary, HashMap, PathBuf, forget_catalogued_projects};
    use proteus_contracts::domain::new_session_id;

    #[test]
    fn a_delayed_trim_survives_redraws_and_can_be_requested_after_settle() {
        use super::{
            AppTranscriptPage, Chat, ChatEvent, ParkedReplies, RECENT_PARKED_CHATS, Workspace,
        };
        use gpui_kit::AppContext;
        use std::{rc::Rc, sync::Arc};

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        let (parked, _tabs, active, closed) = visual.update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            let mut parked = ParkedReplies::default();
            let mut tabs = Vec::new();
            for index in 0..RECENT_PARKED_CHATS + 2 {
                let tab = cx.new(|cx| {
                    let mut chat = Chat::from_saved_tail(
                        workspace.downgrade(),
                        format!("/synthetic/tab-{index}").into(),
                        AppTranscriptPage {
                            revision: "r".into(),
                            start: 0,
                            total: 0,
                            messages: Vec::new(),
                            base: None,
                        },
                        Rc::new(|_, _, _| None),
                        window,
                        cx,
                    );
                    chat.session
                        .transcript
                        .push_user(None, &format!("tab {index}"), vec![]);
                    chat
                });
                parked.show(std::iter::once(&tab));
                assert_eq!(parked.trim_pending, index > RECENT_PARKED_CHATS);
                tabs.push(tab);
            }
            // Selection skipped the first opportunity. An unchanged pane must
            // not consume the request, even if no further tabs are opened.
            parked.show(tabs.last().into_iter());
            assert!(parked.trim_pending);
            // The oldest chat became visible before the deferred callback ran.
            // Its successor is now the only chat outside the recent window.
            parked.show(std::iter::once(&tabs[0]));
            let active = Arc::downgrade(&tabs[0].read(cx).session.transcript.entries()[0].text);
            let mut parked = workspace.update(cx, |state, cx| {
                state.parked_replies = parked;
                // Simulate a previous pass that skipped a running hidden tab.
                state.parked_replies.trim_pending = false;
                state.on_chat_event("tab-1", &tabs[1], &ChatEvent::RunSettled, cx);
                std::mem::take(&mut state.parked_replies)
            });
            assert!(parked.trim_pending);
            parked.trim(workspace.entity_id(), &[], cx);
            assert_eq!(parked.visible, [tabs[0].downgrade()]);
            assert!(
                parked
                    .hidden
                    .iter()
                    .map(|tab| tab.entity_id())
                    .eq(tabs[2..].iter().map(|tab| tab.entity_id()))
            );
            parked.request_trim();
            assert!(!parked.trim_pending);
            // A recent hidden tab can close while the parking list still exists.
            let closed = Arc::downgrade(&tabs[2].read(cx).session.transcript.entries()[0].text);
            drop(tabs.remove(2));
            (parked, tabs, active, closed)
        });
        assert_eq!(active.upgrade().as_deref(), Some("tab 0"));
        assert!(parked.hidden[0].upgrade().is_none());
        assert!(closed.upgrade().is_none());
    }

    #[::core::prelude::v1::test]
    fn saved_child_parking_releases_old_native_prose_but_protects_a_deferred_navigation() {
        use super::{Chat, RECENT_PARKED_CHATS, Workspace};
        use crate::ui::chat::readonly::Target;
        use gpui_kit::*;
        use proteus_contracts::app_protocol::AppSubagentSession;

        struct FixtureRows(ListState);

        impl Render for FixtureRows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                list(self.0.clone(), |_, _, _| {
                    div().h(px(800.)).into_any_element()
                })
                .size_full()
            }
        }

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        let root = crate::tabs::chat(std::path::Path::new("/fixture/root"));
        let workspace = visual.update(|window, cx| {
            cx.new(|cx| {
                let mut workspace = Workspace::test_empty(window, cx);
                workspace.test_set_api(crate::api::Api::new("http://127.0.0.1:1", "synthetic"));
                workspace
            })
        });
        let mut docs = Vec::new();
        let mut heavy = Vec::new();
        // Seven children: six hidden, so two are outside the four-recent
        // window. The two old children own thirty-KiB real accepted HTML roots.
        for index in 0..RECENT_PARKED_CHATS + 3 {
            let (id, chat, fixture) = visual.update(|window, cx| {
                let target = Target {
                    owner: root.clone(),
                    parent: root.clone(),
                    child_thread_id: None,
                    session: AppSubagentSession {
                        session_id: uuid::Uuid::from_u128(index as u128 + 1),
                        session_dir: format!("/fixture/child-{index}").into(),
                    },
                };
                let id = target.id();
                let chat = workspace.update(cx, |ws, cx| {
                    ws.layout.open(&id, |_| false);
                    assert!(ws.spaces.set_active(Some(&root), ws.layout.clone()));
                    let chat = ws
                        .ensure_document(&id, window, cx)
                        .unwrap()
                        .view
                        .downcast::<Chat>()
                        .ok()
                        .unwrap();
                    let layout = ws.layout.clone();
                    ws.trim_parked_chat_replies(&layout.panes(), window, cx);
                    ws.note_visible_child_replies(&layout.panes(), cx);
                    chat
                });
                let fixture = (index < 2).then(|| {
                    chat.update(cx, |chat, cx| chat.test_seed_parked_child_prose(window, cx))
                });
                (id, chat, fixture)
            });
            if let Some((list_state, witnesses)) = fixture {
                let rows = visual.update(|_, cx| cx.new(|_| FixtureRows(list_state)));
                visual.draw(point(px(0.), px(0.)), size(px(400.), px(400.)), |_, _| {
                    rows.clone().into_any_element()
                });
                visual.run_until_parked();
                visual.update(|_, cx| {
                    assert_eq!(chat.read(cx).test_parked_child_viewport(cx), Some(49..50));
                    for (_, view, html) in &witnesses {
                        let view = view.upgrade().unwrap();
                        assert!(view.read(cx).test_parked_rich_ready(cx));
                        assert!(view.read(cx).can_rebuild_body(cx));
                        assert!(html.upgrade().unwrap().len() > 30 * 1024);
                    }
                });
                heavy.push(witnesses);
            }
            docs.push((id, chat));
        }
        let html_bytes = "ordinary words ".len() * 2048 + "finish".len() + "<p></p>".len();
        let resident_html = |rows: &Vec<(
            u64,
            WeakEntity<crate::ui::extensions::content::ContentView>,
            std::sync::Weak<String>,
        )>| {
            rows.iter()
                .filter_map(|(_, _, html)| html.upgrade())
                .fold((0, 0), |(count, bytes), html| {
                    (count + 1, bytes + html.len())
                })
        };
        assert_eq!(resident_html(&heavy[0]), (50, 50 * html_bytes));
        assert_eq!(resident_html(&heavy[1]), (50, 50 * html_bytes));
        visual.update(|_, cx| {
            workspace.update(cx, |ws, cx| {
                assert_eq!(ws.parked_child_replies.hidden.len(), 6);
                assert!(ws.parked_child_replies.trim_pending);
                assert!(
                    ws.parked_replies.visible.is_empty() && ws.parked_replies.hidden.is_empty()
                );
                // A stale unavailable extension is now active in the live
                // layout. Filtering it will restore the older child, but the
                // parked list still describes the last paint. Protect that
                // exact fallback as well as raw active entities.
                ws.layout.activate(ws.layout.focused, &docs[0].0);
                let unavailable = "parking-fixture-missing-extension:document";
                assert!(!crate::ui::tabs::tab_available(unavailable, cx));
                ws.layout.open(unavailable, |_| false);
                assert_eq!(ws.layout.active(ws.layout.focused), Some(unavailable));
                let filtered = ws.tab_layout(cx);
                assert_eq!(filtered.active(filtered.focused), Some(docs[0].0.as_str()));
                ws.trim_hidden_child_replies(cx);
            })
        });
        visual.run_until_parked();
        assert_eq!(resident_html(&heavy[0]), (50, 50 * html_bytes));
        assert_eq!(resident_html(&heavy[1]), (25, 25 * html_bytes));
        visual.update(|window, cx| {
            for (_, view, html) in &heavy[0] {
                assert!(view.upgrade().is_some() && html.upgrade().is_some());
            }
            for (index, (_, view, html)) in heavy[1].iter().enumerate() {
                assert_eq!(view.upgrade().is_some(), index >= 25);
                assert_eq!(html.upgrade().is_some(), index >= 25);
            }
            assert_eq!(
                docs[1].1.read(cx).test_parked_child_viewport(cx),
                Some(49..50)
            );
            let source = docs[1].1.update(cx, |chat, cx| {
                chat.test_reopen_parked_child_source(heavy[1][0].0, window, cx)
            });
            assert_eq!(
                source.as_ref(),
                format!("{}finish", "ordinary words ".repeat(2048))
            );
        });
    }

    #[test]
    fn catalog_keeps_loaded_tabs_and_matches_saved_tab_text_exactly() {
        use super::{Path, TabLayout, retain_catalog_tabs, stale_catalog_tabs, tabs};

        let listed = tabs::chat(Path::new("/s//listed"));
        let different = tabs::chat(Path::new("/s/listed"));
        let loaded = tabs::chat(Path::new("/s/unlisted-live"));
        let mut layout = TabLayout::default();
        for id in [
            &listed,
            &different,
            &loaded,
            "codex:existing",
            "files:project",
        ] {
            layout.open(id, |_| false);
        }
        let stale = stale_catalog_tabs(&layout, [Path::new("/s//listed")], |id| id == loaded);
        retain_catalog_tabs(&mut layout, &stale);
        assert!(!layout.contains(&different));
        for id in [&listed, &loaded, "codex:existing", "files:project"] {
            assert!(layout.contains(id));
        }
        assert!(layout.validate().is_ok());
    }

    #[test]
    fn duplicate_catalog_signals_do_not_redraw_until_catalog_settles() {
        use super::{Api, AppTranscriptPage, Chat, ChatEvent, Workspace};
        use gpui_kit::AppContext;
        use std::{cell::Cell, rc::Rc, sync::Arc};

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        let (workspace, chats, api, receipt) = visual.update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            let api = Api::new("http://127.0.0.1:1", "synthetic");
            let mut chats = Vec::new();
            for n in 0..6 {
                let dir = PathBuf::from(format!("/synthetic/catalog-{n}"));
                let chat = cx.new(|cx| {
                    Chat::from_saved_tail(
                        workspace.downgrade(),
                        dir.clone(),
                        AppTranscriptPage {
                            revision: "r".into(),
                            start: 0,
                            total: 0,
                            messages: Vec::new(),
                            base: None,
                        },
                        Rc::new(|_, _, _| None),
                        window,
                        cx,
                    )
                });
                workspace.update(cx, |workspace, cx| {
                    workspace.bind_chat(&crate::tabs::chat(&dir), chat.clone(), cx);
                });
                chats.push(chat);
            }
            let receipt = workspace.update(cx, |workspace, _| {
                // Hold a receipt without a network request. Until the lease
                // is installed, the pending identity by itself is insufficient
                // to prove that a later signal was coalesced.
                workspace
                    .session_catalog
                    .begin(api.connection_id(), workspace.session_catalog_epoch)
                    .unwrap()
            });
            (workspace, chats, api, receipt)
        });
        let notifications = Rc::new(Cell::new(0));
        let _observer = visual.update(|_, cx| {
            let notifications = notifications.clone();
            cx.observe(&workspace, move |_, _| {
                notifications.set(notifications.get() + 1)
            })
        });
        chats[0].update(visual, |_, cx| cx.emit(ChatEvent::CatalogUpdated));
        assert_eq!(notifications.get(), 1);
        workspace.update(visual, |workspace, _| {
            assert!(!workspace.session_catalog.pending.as_ref().unwrap().stale);
            workspace.test_set_api(api.clone());
            workspace.test_set_core(api.clone());
        });
        notifications.set(0);
        for chat in &chats {
            chat.update(visual, |_, cx| cx.emit(ChatEvent::CatalogUpdated));
            assert_eq!(notifications.get(), 0);
        }
        workspace.read_with(visual, |workspace, _| {
            let pending = workspace.session_catalog.pending.as_ref().unwrap();
            assert_eq!(pending.receipt, receipt);
            assert!(pending.stale);
            assert!(workspace.session_catalog.failure().is_none());
        });
        // Child projection can change even while the catalog is pending.
        // Its own notification must not be suppressed by the no-op guard.
        chats[0].update(visual, |chat, cx| {
            chat.session.connected = !chat.session.connected;
            cx.emit(ChatEvent::CatalogUpdated);
        });
        assert_eq!(notifications.get(), 1);
        notifications.set(0);
        let row = AppSessionSummary::new(
            "/synthetic/catalog-0".into(),
            new_session_id(),
            "/synthetic".into(),
            1,
            None,
            None,
        );
        let stale = workspace.update(visual, |workspace, cx| {
            workspace.finish_session_catalog_refresh(api.clone(), receipt, Ok(vec![row]), cx)
        });
        assert!(stale);
        assert_eq!(notifications.get(), 1);
        workspace.read_with(visual, |workspace, _| {
            assert_eq!(workspace.sessions.len(), 1);
            assert!(workspace.session_catalog.pending.is_none());
        });
        // The existing retry admission and error notification remain intact.
        notifications.set(0);
        workspace.update(visual, |workspace, cx| {
            let retry = workspace.begin_session_catalog_refresh(None).unwrap().1;
            assert!(!workspace.finish_session_catalog_refresh(
                api,
                retry,
                Err(Arc::new(anyhow::anyhow!("fixture error"))),
                cx,
            ));
            assert!(workspace.session_catalog.failure().is_some());
        });
        assert_eq!(notifications.get(), 1);
    }

    #[test]
    fn session_list_failure_is_local_to_its_connection() {
        let mut catalog = super::SessionCatalogRead::default();
        catalog.failure = Some((7, "unavailable".into()));
        catalog.stop(6);
        assert!(catalog.failure().is_some());
        let _ = catalog.begin(8, 0);
        assert!(catalog.failure().is_none());
        catalog.failure = Some((8, "offline".into()));
        catalog.stop(8);
        assert!(catalog.failure().is_none());
    }

    #[test]
    fn delayed_catalog_does_not_reverse_a_background_start_or_finish() {
        use super::{AppSessionActivity, CatalogReceipt, SessionCatalogRead};
        let mut catalog = SessionCatalogRead::default();
        let row = AppSessionSummary::new(
            "/sessions/chat".into(),
            new_session_id(),
            "/project".into(),
            3,
            None,
            None,
        );
        let idle = AppSessionActivity::from_counts(0, 0, 0);
        let busy = AppSessionActivity::from_counts(1, 0, 0);
        for (old, new) in [(&idle, &busy), (&busy, &idle)] {
            let receipt = catalog.begin(7, 0).unwrap();
            catalog.observe(7, row.session_id, new);
            catalog.observe(8, row.session_id, old);
            let CatalogReceipt::Apply(read) = catalog.complete(receipt, Some(7), 0) else {
                panic!()
            };
            let mut rows = [row.clone().with_activity(old.clone())];
            assert!(read.reconcile(&mut rows));
            assert_eq!(rows[0].activity.as_ref(), Some(new));
            let confirm = catalog.begin(7, 0).unwrap();
            let CatalogReceipt::Apply(read) = catalog.complete(confirm, Some(7), 0) else {
                panic!()
            };
            assert!(!read.reconcile(&mut rows));
        }
        // Reopening a different chat at the same path must not inherit a run.
        let receipt = catalog.begin(7, 0).unwrap();
        catalog.observe(7, row.session_id, &busy);
        let CatalogReceipt::Apply(read) = catalog.complete(receipt, Some(7), 0) else {
            panic!()
        };
        let mut rows = [AppSessionSummary {
            session_id: new_session_id(),
            ..row
        }];
        assert!(!read.reconcile(&mut rows));
        assert!(rows[0].activity.is_none());
    }

    #[test]
    fn catalog_prunes_only_project_overrides_owned_by_listed_sessions() {
        let listed = PathBuf::from("/sessions/listed");
        let live = PathBuf::from("/sessions/unlisted-live");
        let fallback = PathBuf::from("/workspace/fallback");
        let mut projects = HashMap::from([
            (listed.clone(), fallback.clone()),
            (live.clone(), fallback.clone()),
        ]);
        let summary = |dir| {
            AppSessionSummary::new(
                dir,
                new_session_id(),
                "/workspace/current".into(),
                0,
                None,
                None,
            )
        };
        forget_catalogued_projects(&mut projects, &[]);
        assert_eq!(projects.len(), 2);
        forget_catalogued_projects(
            &mut projects,
            &[
                summary(listed.clone()),
                summary(listed),
                summary("/sessions/another".into()),
            ],
        );
        assert_eq!(projects, HashMap::from([(live.clone(), fallback)]));
        forget_catalogued_projects(&mut projects, &[summary(live)]);
        assert!(projects.is_empty());
    }
}
