//! Window routes of a shared process. A move changes only one attachment;
//! subscription lifetimes follow the windows that still own its surfaces.

use super::*;
use crate::ui::chat::Chat;
use crate::ui::workspace::Workspace;
use gpui_kit::component::*;

/// Keep even a spelling-only change for later messages, but don't query
/// the session, selection or package preferences unless the folder changed.
fn replace_workspace(current: &mut PathBuf, workspace: PathBuf) -> bool {
    let changed = *current != workspace;
    *current = workspace;
    changed
}

/// NavigationChanged makes existing protocol-1 extensions redraw after Context;
/// Context alone only updates the SDK's metadata.
fn workspace_messages(
    context: &str,
    workspace: PathBuf,
    session_dir: Option<PathBuf>,
    document: Option<String>,
    window_visual: crate::declarative::protocol::WindowVisual,
) -> [Outgoing<'static>; 2] {
    [
        Outgoing::Context {
            context: context.into(),
            workspace,
            session_dir: session_dir.clone(),
            window_visual,
        },
        Outgoing::Event {
            context: context.into(),
            event: HostEventKind::NavigationChanged,
            session_dir,
            document,
        },
    ]
}

/// GPUI preserves the originating Chat event's FIFO order. A shared runtime
/// forwards it once even when several workspace-local subscriptions receive it.
#[derive(Default)]
pub(super) struct EventCursor(u64);
impl EventCursor {
    fn admit(&mut self, id: u64) -> bool {
        if id <= self.0 {
            return false;
        }
        self.0 = id;
        true
    }
}

pub(super) struct Scope {
    pub(super) host: Host,
    pub(super) window: AnyWindowHandle,
    pub(super) popup_closed: u64,
    pub(super) visual_revision: Option<u64>,
    source: Option<(WeakEntity<Chat>, crate::tabs::ChatKey)>,
    pub(super) session: Option<PathBuf>,
    pub(super) workspace: PathBuf,
    announced: bool,
    _events: Option<Subscription>,
    _session_events: Option<Subscription>,
}

impl Scope {
    pub(super) fn restrict_core(&mut self) {
        self.host.restrict_core();
        self.session = None;
        self._session_events = None;
    }
}

#[cfg(test)]
mod bootstrap_tests;

#[cfg(test)]
mod tests {
    use super::{replace_workspace, workspace_messages};
    use std::path::PathBuf;

    #[test]
    fn originating_event_is_forwarded_once_without_electing_a_destination_subscription() {
        let mut cursor = super::EventCursor::default();
        // Only the source Workspace receives the shared Chat's event. A
        // document-only destination has no subscription to that emitter.
        assert!(cursor.admit(10));
        // A second surface/source copy must not splice that event twice.
        assert!(!cursor.admit(10));
        // Identical payload in a different event remains a real update.
        assert!(cursor.admit(11));
        assert!(!cursor.admit(11));
    }

    #[test]
    fn restored_chat_gets_its_late_project_without_a_second_session_open() {
        let session = Some(PathBuf::from("/sessions/chat-b"));
        let mut workspace = PathBuf::from("/project-a");
        assert!(replace_workspace(&mut workspace, "/project-b".into()));
        let messages = workspace_messages(
            "window",
            workspace.clone(),
            session,
            Some("README.md".into()),
            Default::default(),
        );
        let messages: Vec<_> = messages
            .iter()
            .map(|message| serde_json::to_value(message).unwrap())
            .collect();
        assert_eq!(
            messages,
            vec![
                serde_json::json!({"type":"context", "context":"window", "workspace":"/project-b", "session_dir":"/sessions/chat-b", "window_visual":{"revision":0,"preferences":{}}}),
                serde_json::json!({"type":"event", "context":"window", "event":"navigation_changed", "session_dir":"/sessions/chat-b", "document":"README.md"}),
            ]
        );
        // A later visual refresh must see the latest spelling even when
        // the platform considers these two paths equal.
        assert!(!replace_workspace(&mut workspace, "/project-b".into()));
        assert!(!replace_workspace(&mut workspace, "/project-b/".into()));
        assert_eq!(workspace.as_os_str(), "/project-b/");
    }
}

impl Attached {
    pub(super) fn host_in<'a>(&'a self, scopes: &'a HashMap<String, Scope>) -> Option<&'a Host> {
        scopes
            .get(&self.context)
            .map(|scope| &scope.host)
            .or(self.pending_host.as_ref())
    }
}

impl Runtime {
    pub(in crate::ui::extensions::declarative) fn host_for(&self, view: &str) -> Option<&Host> {
        self.views.get(view)?.host_in(&self.scopes)
    }

    pub(in crate::ui::extensions::declarative) fn popup_closed(&self, view: &str) -> u64 {
        self.popup_closed
            + self
                .views
                .get(view)
                .and_then(|view| self.scopes.get(&view.context))
                .map_or(0, |scope| scope.popup_closed)
    }

    pub(super) fn ensure_scope(
        &mut self,
        mut host: Host,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        restrict_package_host(&self.extension(), &mut host);
        let context = host.scope();
        if let Some(scope) = self.scopes.get_mut(&context) {
            // Isolated settings/preview owners have a stable context even
            // when their retained surface moves to another native window.
            let moved = scope.window.window_id() != window.window_id();
            if moved {
                scope.window = window;
                scope.host = host;
                scope.visual_revision = None;
            }
            if moved && self.process.is_some() {
                self.announce_scope(&context, cx);
            }
            return;
        }
        let (events, session_events, source) = if self.lifetime.session() {
            let events_context = context.clone();
            let events = host.subscribe(cx, move |this, event, cx| {
                this.scope_event(&events_context, event, cx)
            });
            let session_context = context.clone();
            let session_events = host.subscribe_session(cx, move |this, id, event, cx| {
                // A retained context can still receive source events while a
                // close is queued. Resolve its current workspace and session
                // before using the process-wide event cursor.
                if !this
                    .scopes
                    .get(&session_context)
                    .is_some_and(|scope| scope.host.accepts_session_event(id, event, cx))
                {
                    return;
                }
                if this
                    .extension()
                    .manifest
                    .accepts_session_update(&event.update)
                    && this.session_events.admit(event.event_id)
                {
                    let extension = this.extension();
                    let names = extension.manifest.session_entry_tools.as_deref();
                    this.send(&Outgoing::SessionUpdate {
                        context: &session_context,
                        session_dir: &event.session_dir,
                        update: event.update.wire(names),
                    });
                }
            });
            (events, session_events, host.session_source(cx))
        } else {
            (None, None, None)
        };
        self.scopes.insert(
            context.clone(),
            Scope {
                host,
                window,
                popup_closed: 0,
                visual_revision: None,
                source,
                session: None,
                workspace: PathBuf::new(),
                announced: false,
                _events: events,
                _session_events: session_events,
            },
        );
        if self.process.is_some() {
            self.announce_scope(&context, cx);
        }
    }

    pub(super) fn announce_scope(&mut self, context: &str, cx: &App) {
        let Some(scope) = self.scopes.get(context) else {
            return;
        };
        let initialize_navigation = !scope.announced;
        let host = scope.host.clone();
        let session = self
            .lifetime
            .session()
            .then(|| host.session_dir(cx))
            .flatten();
        let snapshot_known = self
            .scopes
            .iter()
            .any(|(id, scope)| id != context && scope.announced && scope.session == session);
        let workspace = if !self.lifetime.session() {
            PathBuf::new()
        } else {
            host.workspace_path(cx).unwrap_or_default()
        };
        let window_visual = self.visual_snapshot(scope.window, cx);
        let visual_revision = window_visual.revision;
        self.send(&Outgoing::Context {
            context: context.into(),
            workspace: workspace.clone(),
            session_dir: session.clone(),
            window_visual,
        });
        let extension = self.extension();
        if self.lifetime.session() && extension.manifest.session_events && !snapshot_known {
            self.send(&host.session_snapshot(
                extension.manifest.session_entries,
                extension.manifest.session_entry_tools.as_deref(),
                cx,
            ));
        }
        if self.lifetime.session() && initialize_navigation {
            // Context/snapshot do not carry per-context document selection.
            self.send(&Outgoing::Event {
                context: context.into(),
                event: HostEventKind::NavigationChanged,
                session_dir: session.clone(),
                document: host.active_document(cx),
            });
        }
        if let Some(scope) = self.scopes.get_mut(context) {
            scope.session = session;
            scope.workspace = workspace;
            scope.visual_revision = Some(visual_revision);
            // A deferred launch must not inherit an announcement sent to no process.
            scope.announced = self.process.is_some();
        }
    }

    fn scope_event(&mut self, context: &str, event: HostEvent, cx: &mut Context<Self>) {
        let Some(scope) = self.scopes.get_mut(context) else {
            return;
        };
        if event == HostEvent::ContextChanged {
            // A late catalog changes folder metadata only. Do not announce
            // SessionOpened or resend a potentially large session snapshot.
            if self.process.is_none() {
                self.start(cx);
                return;
            }
            if !scope.announced {
                return;
            }
            let workspace = scope.host.workspace_path(cx).unwrap_or_default();
            if !replace_workspace(&mut scope.workspace, workspace) {
                return;
            }
            let window = scope.window;
            let messages = workspace_messages(
                context,
                scope.workspace.clone(),
                scope.host.session_dir(cx),
                scope.host.active_document(cx),
                self.visual_snapshot(window, cx),
            );
            for message in messages {
                self.send(&message);
            }
            return;
        }
        if event == HostEvent::SessionOpened {
            // Keep the last explicitly chosen session as the fallback if its
            // tab later closes. Neither fallback holds a Chat entity alive.
            if let Some(source) = scope.host.session_source(cx) {
                scope.source = Some(source.clone());
                scope.host.inherit(Some(source));
            }
        }
        let host = scope.host.clone();
        let session_changed = scope.session != host.session_dir(cx);
        let event = match event {
            HostEvent::SessionOpened => HostEventKind::SessionOpened,
            HostEvent::RunSettled => HostEventKind::RunSettled,
            HostEvent::NavigationChanged => HostEventKind::NavigationChanged,
            HostEvent::ContextChanged => unreachable!("metadata refresh handled above"),
        };
        if self.process.is_none() {
            self.start(cx);
        }
        if event == HostEventKind::SessionOpened {
            self.announce_scope(context, cx);
        }
        self.send(&Outgoing::Event {
            context: context.into(),
            event,
            session_dir: host.session_dir(cx),
            document: host.active_document(cx),
        });
        if session_changed {
            let views: Vec<_> = self
                .views
                .iter_mut()
                .filter_map(|(id, view)| {
                    (view.context == context).then(|| {
                        view.queue.reset();
                        id.clone()
                    })
                })
                .collect();
            for view in views {
                self.render(&view, cx);
            }
        }
    }

    pub(in crate::ui::extensions::declarative) fn rehost(
        &mut self,
        view: &str,
        workspace: WeakEntity<Workspace>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let Some(attached) = self.views.get(view) else {
            return;
        };
        let Some(host) = attached.host_in(&self.scopes) else {
            return;
        };
        let mut host = host.rehost(workspace);
        if let Some(scope) = self.scopes.get(&attached.context) {
            host.inherit(scope.source.clone());
        }
        let context = host.scope();
        let pending_host = (!self.scopes.contains_key(&context)).then(|| host.clone());
        let attached = self.views.get_mut(view).unwrap();
        attached.context = context.clone();
        attached.pending_host = pending_host;
        attached.window = window;
        attached.route_generation = attached.route_generation.wrapping_add(1);
        attached.queue.reset();
        let generation = attached.route_generation;
        let view = view.to_owned();
        let runtime = cx.entity();
        // Destination Workspace/Chat may themselves still be updating during
        // transfer. Read the new host and retain its process after that turn.
        cx.defer(move |cx| {
            if runtime
                .read(cx)
                .views
                .get(&view)
                .is_none_or(|view| view.route_generation != generation)
            {
                return;
            }
            if runtime.read(cx).lifetime == Lifetime::Workspace {
                let current = super::super::installed(host.extension());
                super::super::rehost_runtime(&runtime, &host, current.as_deref(), cx);
            }
            runtime.update(cx, |this, cx| {
                this.ensure_scope(host, window, cx);
                if let Some(attached) = this.views.get_mut(&view)
                    && attached.route_generation == generation
                {
                    attached.pending_host = None;
                }
                this.send(&Outgoing::Rehost {
                    view: view.clone(),
                    context,
                });
                if this
                    .views
                    .get(&view)
                    .is_some_and(|attached| attached.surface == SurfaceKind::Content)
                {
                    this.render(&view, cx);
                }
                this.prune_scopes(cx);
                cx.notify();
            });
        });
    }

    /// The SDK ignores CloseContext while it still has a view in that scope.
    /// Recheck ownership on each retry in case another row has since mounted.
    pub(super) fn prune_scopes(&mut self, cx: &mut Context<Self>) -> bool {
        // Control frames are encoded synchronously. Borrow each ID in place
        // so a busy writer leaves the original available for retry.
        let close_busy = |message: Outgoing<'_>| {
            self.process.as_ref().is_some_and(|process| {
                process
                    .send(&message)
                    .is_err_and(|error| error.is::<Busy>())
            })
        };
        while let Some(view) = self.pending_closes.front() {
            if close_busy(Outgoing::Close { view }) {
                self.schedule_render_retry(cx);
                return false;
            }
            self.pending_closes.pop_front();
        }

        let mut busy = false;
        self.scopes.retain(|context, _| {
            // After the first rejection, leave all remaining scopes for retry.
            if busy || self.views.values().any(|view| &view.context == context) {
                return true;
            }
            busy = close_busy(Outgoing::CloseContext { context });
            busy
        });
        if busy {
            self.schedule_render_retry(cx);
        }
        !busy
    }

    pub(super) fn reset_scopes(&mut self) {
        for scope in self.scopes.values_mut() {
            scope.announced = false;
        }
    }

    pub(super) fn content_theme_for(window: AnyWindowHandle, cx: &App) -> serde_json::Value {
        let theme = cx
            .window_global::<gpui_kit::component::Theme>(window.window_id())
            .unwrap_or_else(|| cx.theme());
        serde_json::json!({
            "foreground": theme.foreground.to_hex(), "background": theme.background.to_hex(),
            "muted": theme.muted_foreground.to_hex(), "border": theme.border.to_hex(),
            "accent": theme.primary.to_hex(), "danger": theme.danger.to_hex(),
            "surface": theme.muted.to_hex(), "surface_alt": theme.group_box.to_hex(),
            "font_family": theme.font_family.to_string(), "font_family_mono": theme.mono_font_family.to_string(),
            "radius": f32::from(theme.radius), "radius_lg": f32::from(theme.radius_lg),
        })
    }
}
