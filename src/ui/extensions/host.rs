use std::path::{Path, PathBuf};

use gpui_kit::*;
use proteus_contracts::app_protocol::AppSessionActivity;

use crate::api::Api;
use crate::tabs::ChatKey;
use crate::ui::chat::{Chat, Session};
use crate::ui::chats::session_projection::{self, SessionChanged};
use crate::ui::workspace::Workspace;

mod scope;
pub(in crate::ui) use scope::{Lifetime, RuntimeScope, ViewOwner};

// A destination selects data, never permissions. RuntimeScope remains
// monotonic when a view is rebound, including to a local or isolated owner.
#[derive(Clone)]
enum Destination {
    Panel,
    Command,
    Content(WeakEntity<Chat>, ChatKey),
    Document {
        root: ChatKey,
        // Only a detached document may fall back to its original chat.
        inherited: Option<(WeakEntity<Chat>, ChatKey)>,
    },
}

/// What an extension gets from the client: read access to the active chat's
/// session,
/// the server API, host events and navigation. It holds no strong reference,
/// so extensions never keep the workspace alive.
///
/// Reads must happen outside workspace and chat updates: views read it while
/// rendering or from event handlers, never from their constructors (defer
/// the first load instead).
#[derive(Clone)]
pub(in crate::ui) struct Host {
    workspace: WeakEntity<Workspace>,
    extension: SharedString,
    destination: Destination,
    runtime_scope: RuntimeScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum HostEvent {
    /// Another chat became active, or the last one closed.
    SessionOpened,
    /// Session summaries arrived; the addressed folder may now be known.
    /// This does not change the session or its transcript projection.
    ContextChanged,
    /// A run of the active chat finished; files and quotas may differ.
    RunSettled,
    NavigationChanged,
}

impl EventEmitter<HostEvent> for Workspace {}

/// One successfully installed workspace process-retention slot.
/// This never keeps the workspace or the process itself alive.
pub(super) struct RetainedProcessOwner {
    workspace: WeakEntity<Workspace>,
    key: SharedString,
}

impl RetainedProcessOwner {
    pub(super) fn same_slot(&self, other: &Self) -> bool {
        self.workspace.entity_id() == other.workspace.entity_id() && self.key == other.key
    }

    pub(super) fn is_alive(&self) -> bool {
        self.workspace.upgrade().is_some()
    }

    pub(super) fn release(self, retired: EntityId, cx: &mut App) {
        let _ = self.workspace.update(cx, |workspace, _| {
            // A newer/default runtime may have replaced this slot since the
            // original registration. Never remove its process.
            if workspace
                .extension_processes
                .get(&self.key)
                .is_some_and(|process| process.entity_id() == retired)
            {
                workspace.extension_processes.remove(&self.key);
            }
        });
    }
}

impl Host {
    pub(in crate::ui) fn document_title(
        &self,
        argument: &str,
        view: EntityId,
        title: String,
        cx: &mut App,
    ) {
        if !self.runtime_scope.lifetime.session() {
            return;
        }
        let id = crate::tabs::document(self.extension(), argument);
        let _ = self.workspace.update(cx, |workspace, cx| {
            workspace.set_document_title_for_view(self.pinned_root(), &id, view, title, cx);
        });
    }
    pub(super) fn retain_process(
        &self,
        process: AnyEntity,
        cx: &mut App,
    ) -> Option<RetainedProcessOwner> {
        if !self.retains_process() {
            return None;
        }
        let key = self.extension_key();
        self.workspace.update(cx, |workspace, _| {
            workspace.extension_processes.insert(key.clone(), process);
        }).ok()?;
        Some(RetainedProcessOwner {
            workspace: self.workspace.clone(),
            key,
        })
    }
    pub(in crate::ui) fn session_snapshot<'a>(
        &self,
        include_entries: bool,
        entry_tools: Option<&'a [String]>,
        cx: &'a App,
    ) -> crate::declarative::protocol::Outgoing<'a> {
        use crate::declarative::session::Entries;

        let session_dir = self.session_dir(cx);
        let projection = session_dir
            .as_ref()
            .and_then(|_| self.view(cx))
            .and_then(|host| Some((host.session()?, host.activity())));
        let (state, rows) = projection.map_or((None, &[][..]), |(session, activity)| {
            (
                Some(Box::new(session_projection::state(
                    session,
                    &session.execution,
                    activity,
                ))),
                if include_entries {
                    session.transcript.entries()
                } else {
                    &[]
                },
            )
        });
        crate::declarative::protocol::Outgoing::SessionSnapshot {
            context: self.scope(),
            session_dir,
            state,
            entries: Entries::snapshot(rows, entry_tools),
        }
    }

    pub(in crate::ui) fn accepts_session_event(
        &self,
        source: EntityId,
        event: &SessionChanged,
        cx: &App,
    ) -> bool {
        self.workspace.entity_id() == source
            && self.session_dir(cx).as_ref() == Some(&event.session_dir)
    }

    /// Register with the workspace even before a Core chat opens. On delivery
    /// the runtime checks the current scope, not a Host captured here.
    pub(in crate::ui) fn subscribe_session<T: 'static>(
        &self,
        cx: &mut Context<T>,
        mut on_event: impl FnMut(&mut T, EntityId, &SessionChanged, &mut Context<T>) + 'static,
    ) -> Option<Subscription> {
        if !self.runtime_scope.lifetime.session() || self.runtime_scope.content_only {
            return None;
        }
        Some(cx.subscribe(
            &self.workspace.upgrade()?,
            move |this, workspace, event: &SessionChanged, cx| {
                on_event(this, workspace.entity_id(), event, cx);
            },
        ))
    }
    pub(in crate::ui) fn identity(&self) -> EntityId {
        match &self.destination {
            Destination::Content(chat, _) => chat.entity_id(),
            _ => self.workspace.entity_id(),
        }
    }

    fn pinned_root(&self) -> Option<&ChatKey> {
        match &self.destination {
            Destination::Document { root, .. } => Some(root),
            _ => None,
        }
    }

    /// Retained documents use a stable context inside the shared process;
    /// panels follow the displayed space, composer controls the command chat,
    /// and bound content its own chat.
    pub(in crate::ui) fn scope(&self) -> String {
        self.runtime_scope.context().unwrap_or_else(|| {
            let context = space_context(self.workspace.entity_id().to_string(), self.pinned_root());
            if matches!(self.destination, Destination::Command) {
                format!("{context}:command")
            } else {
                context
            }
        })
    }

    pub(in crate::ui) fn runtime_scope(&self) -> RuntimeScope {
        self.runtime_scope
    }

    fn retains_process(&self) -> bool {
        self.runtime_scope.lifetime.session()
            && !matches!(self.destination, Destination::Content(..))
    }

    /// Root settings/preview scope. Clones and with_extension preserve this
    /// owner, so every nested renderer stays outside production runtimes.
    pub(in crate::ui) fn isolated(mut self, lifetime: Lifetime) -> Self {
        self.runtime_scope = RuntimeScope::isolated(lifetime);
        self.destination = Destination::Panel;
        self
    }

    pub(in crate::ui) fn rehost(&self, workspace: WeakEntity<Workspace>) -> Self {
        Self {
            workspace,
            ..self.clone()
        }
    }

    pub(in crate::ui) fn inherit(&mut self, source: Option<(WeakEntity<Chat>, ChatKey)>) {
        if let Destination::Document { root, inherited } = &mut self.destination {
            *inherited = source.filter(|(_, key)| key == root);
        }
    }

    pub(in crate::ui) fn session_source(&self, cx: &App) -> Option<(WeakEntity<Chat>, ChatKey)> {
        if !self.runtime_scope.lifetime.session() {
            return None;
        }
        if let Destination::Content(chat, key) = &self.destination {
            return Some((chat.clone(), key.clone()));
        }
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let root = self.workspace_key(workspace)?;
        workspace
            .chats
            .get(&root.tab_id())
            .map(|chat| (chat.view.downgrade(), root.clone()))
            .or_else(|| self.inherited_root(&root).cloned())
    }

    pub(in crate::ui) fn new(
        workspace: WeakEntity<Workspace>,
        extension: impl Into<SharedString>,
    ) -> Self {
        let extension = extension.into();
        let content_only = super::find(extension.as_ref())
            .is_some_and(|entry| !entry.manifest.dependencies.core);
        Self {
            workspace,
            extension,
            destination: Destination::Panel,
            runtime_scope: RuntimeScope {
                content_only,
                ..RuntimeScope::default()
            },
        }
    }

    /// A link in a reply belongs to that chat, never to the currently focused
    /// tab. Panels, settings and previews have no such file-link destination.
    pub(super) fn content_chat(&self) -> Option<WeakEntity<Chat>> {
        match &self.destination {
            Destination::Content(chat, _) if self.runtime_scope.lifetime.session() => {
                Some(chat.clone())
            }
            _ => None,
        }
    }

    pub(in crate::ui) fn for_chat(mut self, chat: WeakEntity<Chat>, key: ChatKey) -> Self {
        self.runtime_scope.content_only |= key.proteus_dir().is_none();
        self.destination = Destination::Content(chat, key);
        self
    }

    /// Saved conversations can render content without handing any renderer
    /// credentials or a command capability for the foreign session.
    pub(in crate::ui) fn content_only(mut self) -> Self {
        self.restrict_core();
        self
    }

    /// A route may lose Core access, but reusing it cannot grant it.
    pub(in crate::ui) fn restrict_core(&mut self) {
        self.runtime_scope.content_only = true;
    }

    /// Pin a document to its root without creating another extension process.
    /// An isolated/local host retains its narrower runtime capabilities.
    pub(in crate::ui) fn for_space(mut self, root: ChatKey) -> Self {
        self.runtime_scope.content_only |= root.proteus_dir().is_none();
        self.destination = Destination::Document {
            root,
            inherited: None,
        };
        self
    }

    /// Composer badges address the same dynamic chat as the input, without
    /// allocating another process or borrowing a currently rendering Chat.
    pub(in crate::ui) fn for_command_chat(mut self) -> Self {
        self.destination = Destination::Command;
        self
    }

    /// Id of the extension this host was handed to.
    pub(in crate::ui) fn extension(&self) -> &str {
        self.extension.as_ref()
    }

    /// Owned identity for deferred callbacks and composite map keys.
    pub(in crate::ui) fn extension_key(&self) -> SharedString {
        self.extension.clone()
    }

    pub(in crate::ui) fn with_extension(&self, extension: impl Into<SharedString>) -> Self {
        let extension = extension.into();
        let mut runtime_scope = self.runtime_scope;
        runtime_scope.content_only |=
            super::find(extension.as_ref()).is_some_and(|entry| !entry.manifest.dependencies.core);
        Self {
            extension,
            runtime_scope,
            ..self.clone()
        }
    }

    /// Folder the agent works in.
    pub(in crate::ui) fn workspace_path(&self, cx: &App) -> Option<PathBuf> {
        if !self.runtime_scope.lifetime.session() {
            return None;
        }
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        let key = self.workspace_key(workspace);
        let project = if self.pinned_root().is_some() {
            // Late metadata can fill this in; another displayed folder cannot.
            workspace.known_project(key.as_ref())?
        } else {
            workspace.project_for_key(key.as_ref())
        };
        Some(project.to_path_buf())
    }

    pub(in crate::ui) fn read<R>(&self, cx: &App, read: impl FnOnce(&HostView) -> R) -> Option<R> {
        Some(read(&self.view(cx)?))
    }

    fn view<'a>(&self, cx: &'a App) -> Option<HostView<'a>> {
        if !self.runtime_scope.lifetime.session() {
            return None;
        }
        let chat = self.chat(cx);
        let workspace = self.workspace.upgrade()?.read(cx);
        let chat = chat.as_ref().map(|chat| chat.read(cx));
        Some(HostView { workspace, chat })
    }

    /// The active chat, for extensions that change its session settings.
    pub(in crate::ui) fn chat(&self, cx: &App) -> Option<Entity<Chat>> {
        if !self.runtime_scope.lifetime.session() {
            return None;
        }
        let workspace = || Some(self.workspace.upgrade()?.read(cx));
        match &self.destination {
            Destination::Content(chat, _) => chat.upgrade(),
            Destination::Document { root, .. } => workspace()?
                .chats
                .get(&root.tab_id())
                .map(|chat| chat.view.clone())
                .or_else(|| self.inherited_root(root)?.0.upgrade()),
            Destination::Command => workspace()?.active_chat_view().cloned(),
            Destination::Panel => {
                let workspace = workspace()?;
                workspace.space_root_key()?;
                workspace.space_root_chat_view().cloned()
            }
        }
    }

    /// Core capability is attached to the addressed conversation, not the
    /// existence of a Core process elsewhere in this window group.
    pub(in crate::ui) fn supports_core(&self, cx: &App) -> bool {
        self.session_dir(cx).is_some()
    }

    /// Resolve the addressed Core conversation and its connection together.
    /// Check an explicit command target before reading its workspace API.
    pub(in crate::ui) fn session_api(
        &self,
        cx: &App,
        expected: Option<&Path>,
    ) -> Option<(PathBuf, Api)> {
        let session = self.session_dir(cx)?;
        if expected.is_some_and(|expected| expected != session.as_path()) {
            return None;
        }
        let api = self.workspace.upgrade()?.read(cx).api()?;
        Some((session, api))
    }

    /// Immutable host identity is safe to inspect while its Chat is rendering.
    /// Do not route metadata reads through Host::read: that leases the Chat again.
    pub(in crate::ui) fn session_dir(&self, cx: &App) -> Option<PathBuf> {
        let workspace = || Some(self.workspace.upgrade()?.read(cx));
        self.context_session(
            || workspace()?.space_root_key(),
            || workspace()?.active_chat_key(),
        )
    }

    fn context_session(
        &self,
        panel: impl FnOnce() -> Option<ChatKey>,
        command: impl FnOnce() -> Option<ChatKey>,
    ) -> Option<PathBuf> {
        if !self.runtime_scope.lifetime.session() || self.runtime_scope.content_only {
            return None;
        }
        self.context_key(panel, command)?
            .proteus_dir()
            .map(std::path::Path::to_path_buf)
            .and_then(nonempty_session)
    }

    fn workspace_key(&self, workspace: &Workspace) -> Option<ChatKey> {
        self.context_key(
            || workspace.space_root_key(),
            || workspace.active_chat_key(),
        )
    }

    /// Select exactly one source. Never read the workspace for bound metadata
    /// or fall back to the root when the command target disappears.
    fn context_key(
        &self,
        panel: impl FnOnce() -> Option<ChatKey>,
        command: impl FnOnce() -> Option<ChatKey>,
    ) -> Option<ChatKey> {
        match &self.destination {
            Destination::Content(_, key) | Destination::Document { root: key, .. } => {
                Some(key.clone())
            }
            Destination::Panel => panel(),
            Destination::Command => command(),
        }
    }

    fn inherited_root(&self, root: &ChatKey) -> Option<&(WeakEntity<Chat>, ChatKey)> {
        match &self.destination {
            Destination::Document {
                root: fixed,
                inherited,
            } if fixed == root => inherited.as_ref().filter(|(_, key)| key == root),
            _ => None,
        }
    }

    fn displays_space(&self, workspace: &Workspace) -> bool {
        self.pinned_root()
            .is_none_or(|root| workspace.space_root_key().as_ref() == Some(root))
    }

    pub(in crate::ui) fn active_document(&self, cx: &App) -> Option<String> {
        if !self.runtime_scope.lifetime.session() {
            return None;
        }
        let workspace = self.workspace.upgrade()?;
        let workspace = workspace.read(cx);
        if !self.displays_space(workspace) {
            return None;
        }
        let id = workspace.focused_tab(cx)?;
        let (owner, argument) = crate::tabs::split_document(&id)?;
        (owner == self.extension()).then(|| argument.to_string())
    }

    /// Calls `on_event` for every host event while `cx`'s entity lives.
    pub(in crate::ui) fn subscribe<T: 'static>(
        &self,
        cx: &mut Context<T>,
        mut on_event: impl FnMut(&mut T, HostEvent, &mut Context<T>) + 'static,
    ) -> Option<Subscription> {
        // A content source is immutable and bound to its chat. Switching the
        // active tab must neither repaint it nor change its session context.
        if !self.runtime_scope.lifetime.session() {
            return None;
        }
        let bound = matches!(self.destination, Destination::Content(..));
        let workspace = self.workspace.upgrade()?;
        Some(
            cx.subscribe(&workspace, move |this, _, event: &HostEvent, cx| {
                if !bound || *event == HostEvent::ContextChanged {
                    on_event(this, *event, cx)
                }
            }),
        )
    }

    /// Opens a document of extension `extension` as a tab and returns its
    /// view. A preview tab is replaced by the next preview until it is kept.
    pub(in crate::ui) fn open_document(
        &self,
        extension: &str,
        argument: &str,
        open: OpenDocument,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyView> {
        if !self.runtime_scope.lifetime.session() {
            return None;
        }
        let id = crate::tabs::document(extension, argument);
        self.workspace
            .update(cx, |workspace, cx| {
                self.displays_space(workspace)
                    .then(|| workspace.open_document(&id, open, window, cx))
                    .flatten()
            })
            .ok()
            .flatten()
    }

    /// Brings an extension forward: opens or shows its panel.
    pub(in crate::ui) fn activate(&self, id: &str, window: &mut Window, cx: &mut App) {
        if !self.runtime_scope.lifetime.session() {
            return;
        }
        self.workspace
            .update(cx, |workspace, cx| {
                if self.displays_space(workspace) {
                    workspace.activate_extension(id, window, cx)
                }
            })
            .ok();
    }
}

fn space_context(workspace: String, root: Option<&ChatKey>) -> String {
    match root {
        Some(root) => format!("{workspace}:space:{}", root.tab_id()),
        None => workspace,
    }
}

fn nonempty_session(session: PathBuf) -> Option<PathBuf> {
    (!session.as_os_str().is_empty()).then_some(session)
}

#[cfg(test)]
mod tests;

/// How [`Host::open_document`] shows a document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct OpenDocument {
    /// Temporary tab, replaced by the next preview.
    pub preview: bool,
    /// Move keyboard focus to the document.
    pub focus: bool,
}

/// Borrowed chat and workspace during a synchronous read or snapshot.
pub(in crate::ui) struct HostView<'a> {
    workspace: &'a Workspace,
    chat: Option<&'a Chat>,
}

impl<'a> HostView<'a> {
    /// Session of the active chat.
    pub(in crate::ui) fn session(&self) -> Option<&'a Session> {
        self.chat
            .filter(|chat| chat.supports_core())
            .map(|chat| &chat.session)
    }

    /// Server-side activity of the active chat's session.
    pub(in crate::ui) fn activity(&self) -> Option<&'a AppSessionActivity> {
        let session = self.session()?;
        self.workspace
            .sessions
            .iter()
            .find(|summary| summary.key == session.key)?
            .activity
            .as_ref()
    }
}
