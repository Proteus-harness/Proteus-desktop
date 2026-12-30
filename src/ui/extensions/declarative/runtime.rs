//! One extension process shared by all surfaces of the extension.

mod commands;
mod content_ack;
#[cfg(test)]
mod content_ack_tests;
use content_ack::ContentAck;
mod content_queue;
use content_queue::ContentQueue;
mod documents;
mod invalidation;
mod scopes;
mod visual_preferences;
pub(super) use crate::ui::extensions::host::Lifetime;
use scopes::Scope;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;

use super::view::{DeclarativeView, Reset};
use crate::declarative::manifest::Installed;
use crate::declarative::presentation::Presentation;
use crate::declarative::process::{Busy, Process, Signal, Signals};
use crate::declarative::protocol::{
    CONTENT_RENDER_ACK, Content, ContentRender, HostEventKind, Incoming, Outgoing,
    PANEL_VISIBILITY, PROTOCOL, RenderContent, Server, SurfaceKind,
};
use crate::ui::extensions::host::{Host, HostEvent, OpenDocument};

/// One UI-thread owner for the runtime's admitted installation and retirement.
#[derive(Clone)]
pub(super) enum PackageBinding {
    Current(Arc<Installed>),
    Retired(Arc<Installed>),
}

impl PackageBinding {
    pub(super) fn installed(&self) -> &Arc<Installed> {
        match self {
            Self::Current(installation) | Self::Retired(installation) => installation,
        }
    }

    pub(super) fn accepts(&self, expected: &Installed) -> bool {
        matches!(self, Self::Current(current) if std::ptr::eq(current.as_ref(), expected))
    }
}

pub(super) struct Runtime {
    generation: u64,
    settings: VecDeque<commands::Setting>,
    settings_bytes: usize,
    session_events: scopes::EventCursor,
    setting_running: bool,
    package: Rc<RefCell<PackageBinding>>,
    extension_id: SharedString,
    host: Host,
    lifetime: Lifetime,
    scopes: HashMap<String, Scope>,
    process: Option<Process>,
    content_ack: ContentAck,
    views: HashMap<String, Attached>,
    /// Only IDs already admitted by this process. Pause new renders while
    /// draining so a stalled writer cannot accumulate detached chat rows.
    pending_closes: VecDeque<String>,
    /// Why the process is not running, or its last protocol mistake.
    /// Changes and clears must notify the runtime. Content views rely on their observer.
    pub(super) error: Option<String>,
    pub(super) popup_closed: u64,
    transport: Option<Task<()>>,
    render_retry: Option<Task<()>>,
    _preferences: Subscription,
}

struct Attached {
    view: WeakEntity<DeclarativeView>,
    surface: SurfaceKind,
    hidden: bool,
    argument: Option<String>,
    content: Option<Arc<Content>>,
    context: String,
    // Only a move to a scope not installed yet needs its own destination.
    pending_host: Option<Host>,
    window: AnyWindowHandle,
    route_generation: u64,
    /// At most one source render is in the process. `content` is the latest
    /// requested source, replacing rather than queueing intermediate edits.
    queue: ContentQueue,
    retry_render: bool,
    sent_to_process: bool,
}

impl Attached {
    fn source_revision(&self) -> Option<u64> {
        self.content
            .as_ref()
            .and_then(|content| content.source_revision)
    }
}

fn restrict_package_host(extension: &Installed, host: &mut Host) {
    if !extension.manifest.dependencies.core {
        host.restrict_core();
    }
}

impl Runtime {
    pub(super) fn new(
        extension: &Arc<Installed>,
        mut host: Host,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        restrict_package_host(extension, &mut host);
        let lifetime = host.runtime_scope().lifetime;
        Self {
            generation: 0,
            settings: VecDeque::new(),
            settings_bytes: 0,
            session_events: scopes::EventCursor::default(),
            setting_running: false,
            package: Rc::new(RefCell::new(PackageBinding::Current(Arc::clone(extension)))),
            extension_id: SharedString::from(&extension.manifest.id),
            host,
            lifetime,
            scopes: HashMap::new(),
            process: None,
            content_ack: ContentAck::default(),
            views: HashMap::new(),
            pending_closes: VecDeque::new(),
            error: None,
            popup_closed: 0,
            transport: None,
            render_retry: None,
            _preferences: cx.observe_global::<crate::ui::prefs::WindowVisualPreferences>(
                |this, cx| this.visual_preferences_changed(cx),
            ),
        }
    }

    pub(super) fn extension(&self) -> Arc<Installed> {
        Arc::clone(self.package.borrow().installed())
    }

    pub(super) fn weak_package(&self) -> Weak<RefCell<PackageBinding>> {
        Rc::downgrade(&self.package)
    }

    pub(super) fn accepts_package(&self, expected: &Installed) -> bool {
        self.package.borrow().accepts(expected)
    }

    fn retire_package(&self) {
        let extension = self.extension();
        *self.package.borrow_mut() = PackageBinding::Retired(extension);
    }

    pub(super) fn title(&self) -> SharedString {
        SharedString::from(self.package.borrow().installed().manifest.title.as_str())
    }

    pub(super) fn accepts_views(&self) -> bool {
        matches!(*self.package.borrow(), PackageBinding::Current(_))
    }

    pub(super) fn retired_and_idle(&self) -> bool {
        !self.accepts_views() && self.views.is_empty()
    }

    fn release_retired_if_idle(&self, cx: &mut Context<Self>) {
        if self.retired_and_idle() {
            let runtime = cx.weak_entity();
            cx.defer(move |cx| super::release_retired_processes(runtime, cx));
        }
    }

    pub(super) fn attach(
        &mut self,
        view: String,
        surface: SurfaceKind,
        argument: Option<String>,
        content: Option<Arc<Content>>,
        entity: WeakEntity<DeclarativeView>,
        host: Host,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let context = host.scope();
        self.ensure_scope(host, window, cx);
        self.views.insert(
            view.clone(),
            Attached {
                view: entity,
                surface,
                hidden: false,
                argument,
                content,
                context,
                pending_host: None,
                window,
                route_generation: 0,
                queue: ContentQueue::default(),
                retry_render: false,
                sent_to_process: false,
            },
        );
        if self.process.is_some() {
            self.render(&view, cx);
        } else {
            self.start(cx);
        }
    }

    pub(super) fn set_panel_hidden(&mut self, view: &str, hidden: bool, cx: &mut Context<Self>) {
        let Some(attached) = self.views.get_mut(view) else {
            return;
        };
        if attached.surface != SurfaceKind::Panel || attached.hidden == hidden {
            return;
        }
        // The retained view belongs to Desktop, not to one package revision.
        attached.hidden = hidden;
        let sends_visibility = Self::sends_panel_visibility(self.package.borrow().installed());
        if sends_visibility {
            self.render(view, cx);
        }
    }

    fn sends_panel_visibility(extension: &Installed) -> bool {
        extension
            .manifest
            .required_features
            .iter()
            .any(|feature| feature == PANEL_VISIBILITY)
    }

    pub(super) fn detach(&mut self, view: &str, cx: &mut Context<Self>) {
        if let Some((id, attached)) = self.views.remove_entry(view) {
            if attached.sent_to_process {
                self.pending_closes.push_back(id);
            }
            self.prune_scopes(cx);
            if self.views.is_empty() && (!self.accepts_views() || !self.lifetime.session()) {
                // Temporary and retired processes belong to attached surfaces.
                self.generation += 1;
                self.transport = None;
                self.clear_process(cx);
                self.release_retired_if_idle(cx);
            }
        }
    }

    pub(super) fn send(&self, message: &Outgoing<'_>) {
        if let Some(process) = &self.process {
            // Transport failure is also delivered through the priority pump;
            // it closes the process and reports the error to every surface.
            if let Err(error) = process.send(message)
                && error.is::<Busy>()
            {
                eprintln!("{}: {error}", self.extension_id());
            }
        }
    }

    pub(super) fn send_action(&self, message: &Outgoing<'_>) -> anyhow::Result<()> {
        self.process
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("расширение ещё не запущено"))?
            .send(message)
    }

    /// Starts the process again, e.g. after the user fixed it.
    pub(super) fn restart(&mut self, cx: &mut Context<Self>) {
        super::super::bump_render_generation(cx);
        let current = if !self.accepts_views() {
            super::installed(self.extension_id())
        } else {
            Some(self.extension())
        };
        self.use_package(current, cx);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.transport_running() || !self.launch_allowed(cx) {
            return;
        }
        let extension = self.extension();
        let generation = self.generation;
        self.transport = Some(cx.spawn(async move |this, cx| {
            // The host lives in the workspace, which may be updating while
            // the surface is attached. Read it after that update finishes.
            let ready = this
                .read_with(cx, |this, cx| {
                    generation == this.generation
                        && this.launch_allowed(cx)
                        && this.launch_connection(cx).is_some()
                })
                .unwrap_or(false);
            if !ready {
                return;
            }
            // Linux keeps these executor threads for the app's lifetime.
            // The child uses a parent-death signal tied to its spawning thread.
            let opened = cx
                .background_executor()
                .spawn(async move { Process::spawn(&extension) })
                .await;
            let Ok(Some(signals)) = this.update(cx, |this, cx| {
                if generation != this.generation || !this.launch_allowed(cx) {
                    return None;
                }
                this.finish_launch(opened, cx)
            }) else {
                return;
            };
            while let Ok(delivery) = signals.recv().await {
                if this
                    .update(cx, |this, cx| {
                        delivery.with_signal(|signal| this.handle(signal, cx))
                    })
                    .is_err()
                {
                    break;
                }
                // A ready stdout receiver can be refilled continuously.
                // Yield after a complete delivery whose permit has been released.
                crate::ui::chat::yield_after_batch().await;
            }
        }));
    }

    fn transport_running(&self) -> bool {
        self.transport.as_ref().is_some_and(|task| !task.is_ready())
    }

    fn launch_allowed(&self, cx: &App) -> bool {
        self.accepts_views()
            && self.process.is_none()
            && self.error.is_none()
            && (self.lifetime.session() || !self.views.is_empty())
            && self.allowed_in_any_window(cx)
    }

    fn launch_connection(&self, cx: &App) -> Option<(Server, PathBuf)> {
        let host = self
            .scopes
            .values()
            .next()
            .map_or(&self.host, |scope| &scope.host);
        let (server, workspace) = host.runtime_scope().connection(
            || {
                host.session_api(cx, None).map(|(_, api)| Server {
                    origin: api.origin().to_string(),
                    token: api.token().to_string(),
                })
            },
            || host.workspace_path(cx),
        );
        Some((server?, workspace?))
    }

    pub(super) fn package_changed(
        &mut self,
        current: Option<Arc<Installed>>,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_views() || current.as_deref().is_some_and(|extension| self.accepts_package(extension))
        {
            return;
        }
        if self.process.is_some() && !self.views.is_empty() {
            // Existing surfaces own this process until their last detach.
            // New surfaces choose the package that is currently installed.
            self.retire_package();
            return;
        }
        self.use_package(current, cx);
    }

    fn use_package(&mut self, current: Option<Arc<Installed>>, cx: &mut Context<Self>) {
        self.stop(
            if current.is_some() {
                Reset::Restart
            } else {
                Reset::Stop
            },
            cx,
        );
        match current {
            Some(extension) => {
                self.bind_package(&extension);
                self.error = None;
                self.start(cx);
            }
            None => {
                self.retire_package();
                self.error = Some("расширение удалено".into());
                self.release_retired_if_idle(cx);
            }
        }
        cx.notify();
    }

    fn bind_package(&mut self, extension: &Arc<Installed>) {
        if !extension.manifest.dependencies.core {
            // Reused runtime routes do not acquire the permissions of a more
            // permissive package. For a narrower package revoke every retained
            // route before any new child or asynchronous completion can use it.
            self.host.restrict_core();
            for scope in self.scopes.values_mut() {
                scope.restrict_core();
            }
            for attached in self.views.values_mut() {
                if let Some(host) = &mut attached.pending_host {
                    host.restrict_core();
                }
            }
        }
        self.extension_id = SharedString::from(&extension.manifest.id);
        *self.package.borrow_mut() = PackageBinding::Current(Arc::clone(extension));
    }

    fn finish_launch(
        &mut self,
        opened: anyhow::Result<(Process, Signals)>,
        cx: &mut Context<Self>,
    ) -> Option<Signals> {
        // Resolve live inputs again before providing credentials and exposing
        // the process to views. A chat may have moved during process creation.
        let (server, workspace) = self.launch_connection(cx)?;
        let opened = opened.and_then(|(process, signals)| {
            process.send(&Outgoing::Hello {
                protocol: PROTOCOL,
                features: crate::declarative::protocol::FEATURES
                    .iter()
                    .map(|feature| (*feature).into())
                    .collect(),
                workspace,
                server,
            })?;
            Ok((process, signals))
        });
        let (process, signals) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return None;
            }
        };
        self.process = Some(process);
        self.content_ack = ContentAck::default();
        let contexts: Vec<_> = self.scopes.keys().cloned().collect();
        for context in contexts {
            self.announce_scope(&context, cx);
        }
        let views: Vec<_> = self.views.keys().cloned().collect();
        for view in views {
            self.render(&view, cx);
        }
        cx.notify();
        Some(signals)
    }

    fn render(&mut self, view: &str, cx: &mut Context<Self>) {
        let Some(process) = &self.process else {
            return;
        };
        let Some(attached) = self.views.get_mut(view) else {
            return;
        };
        if !self.pending_closes.is_empty() {
            // The scheduled close retry will render only still-attached views.
            attached.retry_render = true;
            return;
        }
        if attached.surface == SurfaceKind::Content && self.content_ack.waiting() {
            // The retained desired payload is sufficient. Ready readmits all
            // content views after every earlier legacy response was drained.
            return;
        }
        let session_dir = self
            .lifetime
            .session()
            .then(|| {
                self.scopes
                    .get(&attached.context)
                    .and_then(|scope| scope.host.session_dir(cx))
            })
            .flatten();
        let latest = attached.content.as_deref();
        let window = attached.window;
        // The queue may discard this render attempt. Build appearance only
        // for a payload that will actually carry it.
        let materialize =
            || latest.map(|content| content.for_render(Self::content_theme_for(window, cx)));
        let mut render_request_id = None;
        let content = if attached.surface == SurfaceKind::Preview {
            // Only the generic appearance is sent; the package owns the
            // synthetic source and calls its own production renderer.
            Some(RenderContent::preview(Self::content_theme_for(window, cx)))
        } else if attached.surface == SurfaceKind::Content {
            let revision = latest.and_then(|content| content.source_revision);
            if self.content_ack.enabled() {
                let Some((id, content)) =
                    attached
                        .queue
                        .begin_tracked_with(revision, &session_dir, || {
                            (uuid::Uuid::new_v4().to_string(), materialize())
                        })
                else {
                    return;
                };
                render_request_id = Some(id);
                content
            } else {
                let Some(content) = attached.queue.begin_with(revision, materialize) else {
                    return;
                };
                content
            }
        } else {
            materialize()
        };
        let message = Outgoing::Render {
            context: attached.context.clone(),
            view: view.into(),
            surface: attached.surface,
            hidden: attached.hidden && Self::sends_panel_visibility(self.package.borrow().installed()),
            argument: attached.argument.clone(),
            content,
            session_dir,
            render_request_id,
        };
        let result = process.send_render(message);
        attached.sent_to_process |= result.is_ok();
        let busy = result.is_err_and(|error| error.is::<Busy>());
        attached.retry_render = busy;
        if busy {
            // The source stays in Attached. Retry just that latest snapshot,
            // after releasing the provisional in-flight reservation.
            attached.queue.reset();
            self.schedule_render_retry(cx);
        }
    }

    fn schedule_render_retry(&mut self, cx: &mut Context<Self>) {
        if self.render_retry.is_some() {
            return;
        }
        self.render_retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(40))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.render_retry = None;
                if !this.prune_scopes(cx) {
                    return;
                }
                let pending = this
                    .views
                    .iter()
                    .filter(|(_, attached)| attached.retry_render)
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                for id in pending {
                    this.render(&id, cx);
                }
            });
        }));
    }

    /// Return whether the mounted content can keep showing the appended prefix.
    pub(super) fn set_content(
        &mut self,
        view: &str,
        content: Arc<Content>,
        cx: &mut Context<Self>,
    ) -> bool {
        let append = if let Some(attached) = self.views.get_mut(view) {
            let append = attached.content.as_ref().is_some_and(|previous| {
                previous.language == content.language
                    && previous.context == content.context
                    && previous.source.len() < content.source.len()
                    && content.source.starts_with(previous.source.as_ref())
            });
            if !append {
                attached.queue.replace_source_line(content.source_revision);
            }
            attached.content = Some(content);
            append
        } else {
            false
        };
        if self.process.is_some() {
            self.render(view, cx);
        }
        append
    }

    fn content_finished(&mut self, view: &str, revision: Option<u64>, cx: &mut Context<Self>) {
        if self.content_ack.enabled() {
            return;
        }
        let Some(attached) = self.views.get_mut(view) else {
            return;
        };
        if attached.surface == SurfaceKind::Content
            && attached.queue.finish(revision, attached.source_revision())
        {
            self.render(view, cx);
        }
    }

    /// Views and failures share a publication gate. RenderDone still drains
    /// the captured request even when a rehost blocks publication.
    fn output_target(
        &self,
        view: &str,
        session: &Option<PathBuf>,
        render: &Option<ContentRender>,
        revision: Option<u64>,
        cx: &App,
    ) -> Option<&Attached> {
        let attached = self.views.get(view)?;
        let accepted = if attached.surface == SurfaceKind::Content && self.content_ack.enabled() {
            render
                .as_ref()?
                .request_id
                .as_ref()
                .is_none_or(|id| attached.queue.matches_output(id, session, revision))
        } else {
            render.is_none()
        };
        (accepted && session == &self.session_dir(view, cx)).then_some(attached)
    }

    fn narrow_badge(&self) -> bool {
        self.package.borrow().installed()
            .manifest
            .surfaces
            .badge
            .as_ref()
            .is_some_and(|badge| badge.narrow)
    }

    fn clear_process(&mut self, cx: &mut Context<Self>) {
        self.process = None;
        self.render_retry = None;
        self.pending_closes.clear();
        self.prune_scopes(cx);
        self.content_ack = ContentAck::default();
        for attached in self.views.values_mut() {
            attached.queue.reset();
            attached.retry_render = false;
            attached.sent_to_process = false;
        }
    }

    fn stop(&mut self, reset: Reset, cx: &mut Context<Self>) {
        self.generation += 1;
        self.settings.clear();
        self.settings_bytes = 0;
        self.session_events = scopes::EventCursor::default();
        self.popup_closed += 1;
        self.transport = None;
        self.clear_process(cx);
        self.reset_scopes();
        for attached in self.views.values() {
            if let Some(view) = attached.view.upgrade() {
                view.update(cx, |view, cx| view.reset(reset, cx));
            }
        }
    }

    fn handle(&mut self, signal: Signal, cx: &mut Context<Self>) {
        match signal {
            Signal::Message(Incoming::Capabilities { features }) => {
                if self.process.is_some()
                    && let Some(nonce) = self.content_ack.offer(
                        features.iter().any(|feature| feature == CONTENT_RENDER_ACK),
                        || uuid::Uuid::new_v4().to_string(),
                    )
                {
                    if let Some(process) = &self.process
                        && process
                            .send(&Outgoing::EnableContentRenderAck { nonce })
                            .is_err()
                    {
                        self.content_ack = ContentAck::default();
                    }
                }
                return;
            }
            Signal::Message(Incoming::ContentRenderAckReady { nonce }) => {
                if self.process.is_some() && self.content_ack.ready(&nonce) {
                    let views: Vec<_> = self
                        .views
                        .iter_mut()
                        .filter_map(|(view, attached)| {
                            (attached.surface == SurfaceKind::Content).then(|| {
                                attached.queue.reset();
                                view.clone()
                            })
                        })
                        .collect();
                    for view in views {
                        self.render(&view, cx);
                    }
                }
                return;
            }
            Signal::Message(Incoming::RenderDone {
                view,
                session_dir,
                render_request_id,
                outcome: _,
            }) => {
                // Completion uses the captured request/session, independently
                // of whether rehost/source/action guards allow publication.
                if self.content_ack.enabled()
                    && let Some(attached) = self.views.get_mut(&view)
                    && attached.surface == SurfaceKind::Content
                    && attached.queue.finish_request(
                        &render_request_id,
                        &session_dir,
                        attached.source_revision(),
                    )
                {
                    self.render(&view, cx);
                }
                return;
            }
            Signal::Message(Incoming::InvalidateSurfaces {}) => {
                let extension = self.extension_id.clone();
                cx.defer(move |cx| invalidation::broadcast_surfaces(extension.as_ref(), cx));
            }
            Signal::Message(Incoming::InvalidateContent {}) => {
                let extension = self.extension_id.clone();
                // The sender is one of the targets. Drop its active entity
                // borrow before walking the registry and updating runtimes.
                cx.defer(move |cx| invalidation::broadcast(extension.as_ref(), cx));
            }
            Signal::Message(Incoming::ContentError {
                view,
                session_dir,
                error,
                sequence,
                source_revision,
                content_render,
            }) => {
                let Some(attached) =
                    self.output_target(&view, &session_dir, &content_render, source_revision, cx)
                else {
                    return;
                };
                if attached.surface == SurfaceKind::Content
                    && let Some(entity) = attached.view.upgrade()
                {
                    entity.update(cx, |view, cx| {
                        view.fail_with_revision(error, sequence, source_revision, cx)
                    });
                }
                self.content_finished(&view, source_revision, cx);
                // The addressed view notified if it accepted the failure.
                // Queue progress is not a change to every other surface.
                return;
            }
            Signal::Message(Incoming::Focus {
                view: view_id,
                control,
            }) => {
                if let Some(view) = self
                    .views
                    .get(&view_id)
                    .and_then(|attached| attached.view.upgrade())
                {
                    let Some(attached) = self.views.get(&view_id) else {
                        return;
                    };
                    let _ = attached.window.update(cx, move |_, window, cx| {
                        if let Some(control) = control {
                            view.update(cx, |view, cx| view.focus_control(&control, window, cx));
                        } else {
                            view.read(cx).focus().focus(window, cx);
                        }
                    });
                }
            }
            Signal::Message(Incoming::ClosePopup { context }) => {
                if let Some(scope) = self.scopes.get_mut(&context) {
                    scope.popup_closed += 1;
                }
            }
            Signal::Message(Incoming::Clipboard { text }) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            Signal::Message(Incoming::SetVisualPreferences {
                context,
                view,
                id,
                expected_revision,
                values,
            }) => self.set_visual_preferences(context, view, id, expected_revision, values, cx),
            Signal::Message(Incoming::SetSession {
                context,
                view,
                id,
                session_dir,
                setting,
            }) => {
                if !self.lifetime.session() {
                    return;
                }
                let context = view
                    .as_ref()
                    .and_then(|view| self.views.get(view))
                    .map_or(context, |view| view.context.clone());
                self.set_session(context, view, id, session_dir, setting, cx);
            }
            Signal::Message(Incoming::Badge {
                hidden,
                view,
                session_dir,
                title,
                lines,
                face,
            }) => {
                if session_dir != self.session_dir(&view, cx) {
                    return;
                }
                let Some(attached) = self
                    .views
                    .get(&view)
                    .filter(|view| view.surface == SurfaceKind::Badge)
                else {
                    self.error = Some("badge message requires an attached badge surface".into());
                    cx.notify();
                    return;
                };
                if self.narrow_badge() && !face.narrow() {
                    self.error = Some("a narrow badge cannot display text".into());
                } else if let Some(entity) = attached.view.upgrade() {
                    entity.update(cx, |view, cx| {
                        view.present(
                            Some(Presentation {
                                hidden,
                                title,
                                lines,
                                face,
                            }),
                            cx,
                        )
                    });
                    self.error = None;
                }
            }
            Signal::Message(Incoming::View {
                source_revision,
                content_render,
                title,
                keys,
                view,
                root,
                sequence,
                session_dir,
            }) => {
                let Some(attached) =
                    self.output_target(&view, &session_dir, &content_render, source_revision, cx)
                else {
                    return;
                };
                if self.narrow_badge() && attached.surface == SurfaceKind::Badge {
                    self.error = Some("narrow badges require a badge presentation".into());
                    cx.notify();
                    return;
                }
                let progressive = content_render
                    .as_ref()
                    .and_then(|render| render.request_id.as_deref())
                    .is_some_and(|id| {
                        attached.queue.allows_intermediate(
                            id,
                            &session_dir,
                            source_revision,
                            attached.source_revision(),
                        )
                    });
                if let Some(entity) = attached.view.upgrade() {
                    let accepted = entity.update(cx, |view, cx| {
                        view.show_with_revision(
                            root,
                            sequence,
                            keys,
                            source_revision,
                            progressive,
                            cx,
                        )
                    });
                    if accepted
                        && let Some(title) = title
                        && attached.surface == SurfaceKind::Document
                        && let Some(argument) = &attached.argument
                        && let Some(host) = self.host_for(&view)
                    {
                        host.document_title(argument, entity.entity_id(), title, cx);
                    }
                }
                self.content_finished(&view, source_revision, cx);
                // show_with_revision already notifies the accepted target.
                // Only clearing a shared runtime error affects other views.
                if self.error.take().is_none() {
                    return;
                }
            }
            Signal::Message(Incoming::RetargetDocument { context, from, to }) => {
                self.retarget_document(&context, from, to, cx);
            }
            Signal::Message(Incoming::OpenDocument {
                mut context,
                view,
                argument,
                preview,
                focus,
            }) => {
                if self.lifetime == Lifetime::Preview {
                    return;
                }
                if self.extension().manifest.surfaces.document.is_none() {
                    self.error = Some("расширение не объявило документы".into());
                } else {
                    if let Some(view) = &view {
                        let Some(attached) = self.views.get(view) else {
                            return;
                        };
                        context = attached.context.clone();
                    }
                    let Some(scope) = self.scopes.get(&context) else {
                        return;
                    };
                    let (host, id) = (scope.host.clone(), self.extension_id.clone());
                    let _ = scope.window.update(cx, move |_, window, cx| {
                        let open = OpenDocument { preview, focus };
                        host.open_document(id.as_ref(), &argument, open, window, cx);
                    });
                }
            }
            Signal::Invalid(error) => self.error = Some(format!("неверное сообщение: {error}")),
            Signal::Exited(text) => {
                // A failed process cannot send Done. Retain presentation and
                // desired content, but release its transport accounting now.
                self.clear_process(cx);
                self.error = Some(text);
            }
        }
        cx.notify();
    }

    pub(super) fn extension_id(&self) -> &str {
        self.extension_id.as_ref()
    }

    fn session_dir(&self, view: &str, cx: &App) -> Option<PathBuf> {
        self.lifetime
            .session()
            .then(|| self.host_for(view).and_then(|host| host.session_dir(cx)))
            .flatten()
    }
}
