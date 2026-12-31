//! A surface of an installed extension: panel, document or icon.

use crate::ui::kit::{ButtonLabel as _, Frame as _};
use std::{cell::Cell, collections::HashMap, rc::Rc, sync::Arc};

mod inline;
mod preparation;
use preparation::Preparation;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::render;
use super::runtime::Runtime;
use crate::declarative::presentation::{Face, Presentation};
use crate::declarative::protocol::{Content, Outgoing, SurfaceKind};
use crate::declarative::widget::{ChildKey, Node, PopupPage};
use crate::ui::kit;

/// A user gesture can change content height. Runtime notifications and the
/// first asynchronous preview only remeasure; they must not stop following.
pub(super) struct WillResize;

impl EventEmitter<WillResize> for DeclarativeView {}

pub(super) fn list_background(view: &WeakEntity<DeclarativeView>, cx: &App) -> Hsla {
    view.upgrade()
        .map(|view| view.read(cx).scroll_background(cx))
        .unwrap_or_else(|| cx.theme().background)
}

#[derive(Clone, Copy)]
pub(super) enum Reset {
    Restart,
    Stop,
}

// A tree and its shortcuts are one immutable process reply.
pub(super) type Snapshot = Rc<ViewFrame>;

pub(super) struct ViewFrame {
    node: Node,
    keys: HashMap<String, String>,
}

#[cfg(test)]
impl ViewFrame {
    pub(super) fn node(&self) -> &Node {
        &self.node
    }
}

/// A child keeps the last accepted home, if there was one. Its own tree and
/// field keys remain live only for as long as that page is rendered.
#[derive(Default)]
enum PopupNavigation {
    #[default]
    Home,
    Child(Option<Snapshot>),
}

impl PopupNavigation {
    fn before_replace(&mut self, next: &Node, current: &mut Option<Snapshot>) {
        match popup_page_of(next) {
            PopupPage::Home => *self = Self::Home,
            PopupPage::Child if matches!(self, Self::Home) => *self = Self::Child(current.take()),
            PopupPage::Child => {}
        }
    }

    fn snapshot(&self, current: &Option<Snapshot>) -> Option<Snapshot> {
        match self {
            Self::Home => current.clone(),
            Self::Child(home) => home.clone(),
        }
    }
}

fn popup_page_of(root: &Node) -> PopupPage {
    if let Node::Stack {
        popup_layout: Some(layout),
        ..
    } = root
    {
        return layout.page;
    }
    // Older packages implied navigation by adding a back button to a picker.
    if root.any(&mut |node| {
        matches!(
            node,
            Node::Picker {
                back_action: Some(_),
                ..
            }
        )
    }) {
        PopupPage::Child
    } else {
        PopupPage::Home
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn an_explicit_popup_page_does_not_follow_the_picker_back_button() {
    let mut wire = serde_json::json!({"type": "stack", "children": [{
        "type": "picker", "id": "items", "options": [], "action": "select", "back_action": "back"
    }]});
    let root = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(popup_page_of(&root), PopupPage::Child);

    wire["popup_layout"] = serde_json::json!({"page": "home"});
    let root = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(popup_page_of(&root), PopupPage::Home);

    wire["children"] = serde_json::json!([]);
    wire["popup_layout"] = serde_json::json!({"page": "child"});
    let root = serde_json::from_value(wire).unwrap();
    assert_eq!(popup_page_of(&root), PopupPage::Child);
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn navigating_children_retains_the_home_tree_and_its_original_keys() {
    let frame = |page: &str, key: &str| {
        Rc::new(ViewFrame {
            node: serde_json::from_value(serde_json::json!({
                "type": "stack", "popup_layout": { "page": page }, "children": [],
            }))
            .unwrap(),
            keys: HashMap::from([("select".into(), key.into())]),
        })
    };
    let (home, child, new_home) = (
        frame("home", "home-key"),
        frame("child", "child-key"),
        frame("home", "new-home-key"),
    );
    let mut navigation = PopupNavigation::default();
    let mut root = Some(home.clone());

    navigation.before_replace(&child.node, &mut root);
    assert!(root.is_none());
    root = Some(Rc::clone(&child));
    navigation.before_replace(&child.node, &mut root);
    let cached = navigation.snapshot(&root).unwrap();
    assert!(Rc::ptr_eq(&home, &cached));
    assert_eq!(cached.keys["select"], "home-key");
    assert_eq!(root.as_ref().unwrap().keys["select"], "child-key");

    navigation.before_replace(&new_home.node, &mut root);
    root = Some(Rc::clone(&new_home));
    let cached = navigation.snapshot(&root).unwrap();
    assert!(Rc::ptr_eq(&new_home, &cached));
    assert_eq!(cached.keys["select"], "new-home-key");
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn first_child_reply_cannot_become_the_cached_home() {
    let mut navigation = PopupNavigation::default();
    let child = Rc::new(ViewFrame {
        node: serde_json::from_value(serde_json::json!({
            "type": "stack", "popup_layout": { "page": "child" }, "children": [],
        }))
        .unwrap(),
        keys: HashMap::new(),
    });
    let mut root = None;
    navigation.before_replace(&child.node, &mut root);
    root = Some(Rc::clone(&child));
    navigation.before_replace(&child.node, &mut root);
    assert!(navigation.snapshot(&root).is_none());
}

pub(super) struct DeclarativeView {
    runtime: Entity<Runtime>,
    view: String,
    surface: SurfaceKind,
    /// Natural height inside the single host settings scroller.
    pub(super) embedded: bool,
    root: Option<Snapshot>,
    popup_navigation: PopupNavigation,
    preparation: Preparation,
    failure: Option<String>,
    action_failure: Option<String>,
    pub(super) images: super::images::Images,
    pub(super) root_revision: u64,
    /// Positive mountability of this accepted tree, not its layout or source revision.
    ready_tree: Cell<bool>,
    /// One unready text in this root. Its live state, not a cached negative,
    /// lets repeated pending polls avoid rescanning already ready siblings.
    pending_tree: Cell<Option<super::rich_text::ReadinessWitness>>,
    action_sequence: u64,
    pub(super) root_action_sequence: u64,
    resize_on_reply: bool,
    source_revision: Option<u64>,
    accepted_source_revision: Option<u64>,
    pub(super) layout_owner: Option<crate::ui::layout_readiness::Token>,
    focus_page: bool,
    /// A reset can remove its control on an asynchronous reply. Keep the
    /// surviving root focused until the user explicitly moves to a control.
    keep_root_focus: bool,
    pub(super) presentation: Option<Presentation>,
    /// Selected tab of every `tabs` node, by tree path.
    pub(super) tabs: HashMap<String, usize>,
    pub(super) focus: FocusHandle,
    pub(super) fields: super::fields::Fields,
    _runtime: Subscription,
}

impl DeclarativeView {
    /// Finite visual content keeps its authored width inside the common shell.
    /// Text and composite layouts continue to use the available column width.
    pub(super) fn preferred_width(&self) -> Option<f32> {
        match self.root_node()? {
            Node::Svg { width, .. } => Some(*width),
            _ => None,
        }
    }

    /// Settings pages share their outer scroll area with growing text fields.
    pub(super) fn settings_page(&self) -> bool {
        self.surface == SurfaceKind::Page
    }

    pub(super) fn popup_page(&self) -> bool {
        self.surface == SurfaceKind::Popup
    }

    pub(super) fn popup_tree(&self) -> Option<&Node> {
        self.root_node()
    }

    fn root_node(&self) -> Option<&Node> {
        self.root.as_deref().map(|frame| &frame.node)
    }

    pub(super) fn reset_nested_disclosures(&mut self, parent: &str) {
        let Some(root) = self.root.as_deref().map(|frame| &frame.node) else {
            return;
        };
        let mut children = None;
        root.visit(&mut |node| {
            if let Node::Disclosure {
                id,
                children: nodes,
                ..
            } = node
                && id == parent
            {
                children = Some(nodes);
            }
        });
        for child in children.into_iter().flatten() {
            child.visit(&mut |node| {
                if let Node::Disclosure { id, .. } = node {
                    self.fields.disclosures.remove(id);
                }
            });
        }
    }

    pub(super) fn new(
        runtime: Entity<Runtime>,
        host: crate::ui::extensions::Host,
        surface: SurfaceKind,
        argument: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_content(runtime, host, surface, argument, None, window, cx)
    }

    pub(super) fn with_content(
        runtime: Entity<Runtime>,
        host: crate::ui::extensions::Host,
        surface: SurfaceKind,
        argument: Option<String>,
        content: Option<Arc<Content>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source_revision = content.as_ref().and_then(|content| content.source_revision);
        let view = format!(
            "{}@{}",
            crate::declarative::protocol::view_id(surface, argument.as_deref()),
            cx.entity_id()
        );
        let window = window.window_handle();
        let me = cx.weak_entity();
        let (id, attach_runtime) = (view.clone(), runtime.clone());
        // Attach after construction: the runtime may answer synchronously.
        cx.defer(move |cx| {
            attach_runtime.update(cx, |runtime, cx| {
                runtime.attach(id, surface, argument, content, me, host, window, cx)
            });
        });
        let (detach_runtime, id) = (runtime.clone(), view.clone());
        cx.on_release(move |_, cx| {
            detach_runtime.update(cx, |runtime, cx| runtime.detach(&id, cx));
        })
        .detach();
        Self {
            _runtime: cx.observe(&runtime, |_, _, cx| cx.notify()),
            runtime,
            view,
            surface,
            embedded: false,
            root: None,
            popup_navigation: PopupNavigation::default(),
            preparation: Preparation::default(),
            failure: None,
            action_failure: None,
            images: super::images::Images::default(),
            root_revision: 0,
            ready_tree: Cell::default(),
            pending_tree: Cell::default(),
            action_sequence: 0,
            root_action_sequence: 0,
            resize_on_reply: false,
            source_revision,
            accepted_source_revision: None,
            layout_owner: None,
            focus_page: false,
            keep_root_focus: false,
            presentation: None,
            tabs: HashMap::new(),
            focus: cx.focus_handle(),
            fields: super::fields::Fields::default(),
        }
    }

    pub(super) fn focus(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub(super) fn set_panel_hidden(&self, hidden: bool, cx: &mut App) {
        let runtime = self.runtime.clone();
        let id = self.view.clone();
        // Rendering an addressed surface reads this window's workspace route.
        cx.defer(move |cx| {
            runtime.update(cx, |runtime, cx| runtime.set_panel_hidden(&id, hidden, cx))
        });
    }

    pub(super) fn is_document(&self) -> bool {
        self.surface == SurfaceKind::Document
    }

    pub(super) fn scroll_background(&self, cx: &App) -> Hsla {
        match self.surface {
            SurfaceKind::Panel => cx.theme().sidebar,
            SurfaceKind::Popup => cx.theme().popover,
            _ => cx.theme().background,
        }
    }

    pub(super) fn is_embedded_content(&self) -> bool {
        self.surface == SurfaceKind::Content
    }

    pub(super) fn chat_scroll_identity(&self, node: &str, cx: &App) -> Option<SharedString> {
        let (address, _) = self.view.rsplit_once('@')?;
        let row: u64 = address.strip_prefix("content:")?.parse().ok()?;
        let host = self.host(cx)?;
        let chat = host.chat(cx)?.entity_id();
        Some(format!("{chat}:{row}:{}:{node}", host.extension()).into())
    }

    /// Embedded views observe shared errors through `_runtime` and their own
    /// target through `show_with_revision` / `rehost`. Resolving a link or
    /// checking an error must not subscribe the entire row to traffic for
    /// every other message in the same renderer process.
    fn runtime_for_render<'a>(&self, cx: &'a App) -> &'a Runtime {
        if self.is_embedded_content() {
            self.runtime.read_observed(cx)
        } else {
            self.runtime.read(cx)
        }
    }

    pub(super) fn host(&self, cx: &App) -> Option<crate::ui::extensions::Host> {
        self.runtime_for_render(cx).host_for(&self.view).cloned()
    }

    pub(super) fn badge_preview(&self, face: &Face, path: &str, cx: &Context<Self>) -> AnyElement {
        if self.surface != SurfaceKind::Preview {
            return div().into_any_element();
        }
        self.host(cx).map_or_else(
            || div().into_any_element(),
            |host| {
                super::badge::preview_face(
                    host.extension(),
                    ElementId::Name(format!("badge-sample-{}-{path}", cx.entity_id()).into()),
                    face,
                    cx,
                )
            },
        )
    }

    /// Update the desired revision and return whether it extends the same
    /// source. The enclosing content shell decides whether to notify now.
    pub(super) fn set_content(
        &mut self,
        content: Arc<Content>,
        markdown_body: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.source_revision = content.source_revision;
        self.failure = None;
        let id = self.view.clone();
        let append = self
            .runtime
            .update(cx, |runtime, cx| runtime.set_content(&id, content, cx));
        // A growing answer can show its formatted prefix. After replacement,
        // the old tree is not a prefix of the answer being presented anymore.
        if markdown_body && !append {
            self.accepted_source_revision = None;
        }
        append
    }

    pub(super) fn show_with_revision(
        &mut self,
        root: Node,
        sequence: u64,
        keys: HashMap<String, String>,
        source_revision: Option<u64>,
        progressive: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if source_revision != self.source_revision
            && (!progressive || self.accepted_source_revision >= source_revision)
        {
            return false;
        }
        let accepted = self.show(root, sequence, keys, cx);
        if accepted {
            self.accepted_source_revision = source_revision;
        }
        accepted
    }

    pub(super) fn fail_with_revision(
        &mut self,
        error: String,
        sequence: u64,
        source_revision: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if source_revision == self.source_revision {
            self.fail(error, sequence, cx);
        }
    }

    pub(super) fn rehost(
        &mut self,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for content in self
            .fields
            .contents
            .values()
            .filter_map(super::rich_text::Content::view)
        {
            content.update(cx, |content, cx| {
                content.rehost(workspace.clone(), window, cx)
            });
        }
        for text in self.fields.rich_text.values() {
            text.rehost(workspace.clone(), window, cx);
        }
        let id = self.view.clone();
        self.runtime.update(cx, |runtime, cx| {
            runtime.rehost(&id, workspace, window.window_handle(), cx)
        });
        cx.notify();
    }

    pub(super) fn show(
        &mut self,
        root: Node,
        sequence: u64,
        keys: HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.install_frame(sequence, || Rc::new(ViewFrame { node: root, keys }), cx)
    }

    pub(super) fn seed_popup(&mut self, frame: Snapshot, cx: &mut Context<Self>) {
        self.install_frame(0, || frame, cx);
    }

    fn install_frame(
        &mut self,
        sequence: u64,
        frame: impl FnOnce() -> Snapshot,
        cx: &mut Context<Self>,
    ) -> bool {
        if sequence < self.action_sequence {
            return false;
        }
        if std::mem::take(&mut self.resize_on_reply) {
            cx.emit(WillResize);
        }
        self.failure = None;
        let mut frame = frame();
        // A fresh accepted reply owns its tree. Seeded popup snapshots may
        // still belong to another view: never clone or mutate those trees.
        let root = match Rc::get_mut(&mut frame) {
            Some(frame) => super::images::Root::Unique(&mut frame.node),
            None => super::images::Root::Shared(&frame.node),
        };
        self.images.prepare(root, cx);
        self.advance_root_revision();
        if let (
            Some(Node::Stack {
                transition: Some(old),
                ..
            }),
            Node::Stack {
                transition: Some(new),
                ..
            },
        ) = (self.root.as_deref().map(|old| &old.node), &frame.node)
        {
            self.focus_page |= old != new;
        }
        if self.popup_page() {
            self.popup_navigation
                .before_replace(&frame.node, &mut self.root);
        }
        self.accepted_source_revision = self.source_revision;
        self.root = Some(frame);
        self.root_action_sequence = sequence;
        cx.notify();
        true
    }

    pub(super) fn fail(&mut self, error: String, sequence: u64, cx: &mut Context<Self>) {
        if sequence >= self.action_sequence {
            if std::mem::take(&mut self.resize_on_reply) {
                cx.emit(WillResize);
            }
            self.failure = Some(error);
            cx.notify();
        }
    }

    /// A previously accepted root may stay visible while its replacement is
    /// in flight, but that root is not a final size for the current source.
    pub(super) fn layout_pending(&self, cx: &App) -> bool {
        self.layout_pending_with(self.error(cx).is_some(), || self.tree_ready(cx))
    }

    fn layout_pending_with(&self, failed: bool, ready: impl FnOnce() -> bool) -> bool {
        // An accepted empty container explicitly falls back to the source.
        // Only an older reply or a tree with unfinished work is pending.
        !failed
            && (self.accepted_source_revision != self.source_revision
                || (!self.empty_root() && !ready()))
    }

    pub(super) fn ready(&self, cx: &App) -> bool {
        self.tree_ready(cx) && self.error(cx).is_none()
    }

    /// One read of the attached tree and the current error for a mounted shell.
    /// The accepted tree can still be drawable when newer text is pending.
    pub(super) fn content_status(&self, enabled: bool, cx: &App) -> (bool, bool, Option<String>) {
        let tree_ready = enabled && self.tree_ready(cx);
        let error = self.error(cx);
        let failed = error.is_some();
        let ready = tree_ready && !failed;
        (
            ready,
            self.layout_pending_with(failed, || tree_ready),
            error,
        )
    }

    fn advance_root_revision(&mut self) {
        self.root_revision = self.root_revision.wrapping_add(1);
        self.ready_tree.set(false);
        self.pending_tree.set(None);
    }

    pub(super) fn text_readiness_changed(&self, ready: impl FnOnce() -> bool) {
        if self.ready_tree.get() && !ready() {
            self.ready_tree.set(false);
        }
    }

    fn tree_ready(&self, cx: &App) -> bool {
        if self.source_revision.is_some() && self.accepted_source_revision.is_none() {
            return false;
        }
        if self.ready_tree.get() {
            return true;
        }
        if let Some(witness) = self.pending_tree.take()
            && witness
                .upgrade()
                .is_some_and(|state| !state.read(cx).is_ready())
        {
            self.pending_tree.set(Some(witness));
            return false;
        }
        let ready = self.root_node().is_some_and(|root| {
            if self.empty_root() {
                return false;
            }
            let blocked = root.first_matching(&mut |node| match node {
                Node::Unknown => true,
                Node::RichText { id, .. } => self
                    .fields
                    .rich_text
                    .get(id)
                    .is_none_or(|text| !text.ready(cx)),
                _ => false,
            });
            if let Some(Node::RichText { id, .. }) = blocked
                && let Some(text) = self.fields.rich_text.get(id)
            {
                self.pending_tree.set(Some(text.readiness_witness()));
            }
            blocked.is_none()
        });
        // A missing field or unknown node has no live witness. Readiness
        // still rechecks the tree until its actual states can render.
        self.ready_tree.set(ready);
        ready
    }

    fn empty_root(&self) -> bool {
        matches!(
            self.root_node(),
            Some(Node::Stack { children, .. } | Node::Fill { children }) if children.is_empty()
        )
    }

    /// Prepare an accepted tree before a content shell chooses its fallback.
    /// Native HTML parsing can finish asynchronously; it must start even while
    /// the source is still mounted. Revision guards retain controls and caches.
    pub(super) fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(frame) = self.root.clone() else {
            return;
        };
        let scale = window.scale_factor() * crate::ui::prefs::scale(cx);
        let changed = self.preparation.for_frame(self.root_revision, scale);
        if changed.images && self.images.sync_raster_owners(&frame.node, scale) {
            cx.notify();
        }
        if changed.fields {
            // An unprepared root may have borrowed ready controls from the
            // previous one. Preparing can replace them or change their source.
            self.ready_tree.set(false);
            self.pending_tree.set(None);
            self.prune_fields(&frame.node);
            self.prepare_fields(&frame.node, window, cx);
        }
    }

    /// Seed a reopened popup with its home screen while the process replies.
    pub(super) fn snapshot(&self) -> Option<Snapshot> {
        self.popup_navigation.snapshot(&self.root)
    }

    pub(super) fn present(&mut self, presentation: Option<Presentation>, cx: &mut Context<Self>) {
        self.presentation = presentation;
        cx.notify();
    }

    /// Hand keyboard routing to a node that survives a settings reset. Do
    /// not auto-focus an old input before the asynchronous replacement tree.
    pub(super) fn focus_reset_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_root_focus = true;
        self.focus.focus(window, cx);
    }

    pub(super) fn act(&mut self, action: String, value: Option<Value>, cx: &mut Context<Self>) {
        let _ = self.send_action(action, value, cx);
    }

    pub(super) fn send_action(
        &mut self,
        action: String,
        value: Option<Value>,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let sequence = self.action_sequence + 1;
        let message = Outgoing::Action {
            sequence,
            view: self.view.clone(),
            action,
            value,
        };
        match self.runtime.read(cx).send_action(&message) {
            Ok(()) => {
                self.action_sequence = sequence;
                self.action_failure = None;
                self.resize_on_reply = true;
                cx.emit(WillResize);
                Some(sequence)
            }
            Err(error) => {
                self.action_failure = Some(format!("Действие не отправлено: {error}"));
                cx.notify();
                None
            }
        }
    }

    /// Face of the compact icon; `None` shows the extension icon.
    pub(super) fn face(&self, cx: &App) -> Option<(SharedString, Hsla)> {
        self.root_node().and_then(|root| render::compact(root, cx))
    }

    pub(super) fn error(&self, cx: &App) -> Option<String> {
        self.failure
            .clone()
            .or_else(|| self.images.error())
            .or_else(|| self.runtime_for_render(cx).error.clone())
    }

    pub(super) fn popup_closed(&self, cx: &App) -> u64 {
        self.runtime.read(cx).popup_closed(&self.view)
    }

    pub(super) fn reset(&mut self, reset: Reset, cx: &mut Context<Self>) {
        self.root = None;
        self.popup_navigation = PopupNavigation::default();
        self.preparation = Preparation::default();
        self.failure = None;
        self.action_failure = None;
        self.images = super::images::Images::default();
        self.advance_root_revision();
        self.presentation = None;
        self.action_sequence = 0;
        self.root_action_sequence = 0;
        self.resize_on_reply = false;
        // Only a restart may reconnect the same native PTY. On disable/removal
        // stop it explicitly: a hidden retained element can still own its Entity.
        let terminals = match reset {
            Reset::Restart => std::mem::take(&mut self.fields.terminals),
            Reset::Stop => {
                for terminal in self.fields.terminals.values() {
                    terminal.update(cx, |terminal, cx| terminal.stop(cx));
                }
                HashMap::new()
            }
        };
        self.fields = super::fields::Fields::default();
        self.fields.terminals = terminals;
        self.tabs.clear();
        cx.notify();
    }

    fn render_error(&self, error: String, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .px_4()
            .py_3()
            .surface_frame(cx)
            .border_color(theme.danger.opacity(0.4))
            .child(
                div()
                    .text_sm()
                    .text_color(crate::ui::theme::danger_text(&theme))
                    .child("Расширение не отвечает"),
            )
            .child(
                div()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(error),
            )
            .child(
                kit::button("declarative-restart")
                    .small()
                    .faded_label("Перезапустить")
                    .on_click(cx.listener(|this, _, window, cx| {
                        let runtime = this.runtime.clone();
                        window.defer(cx, move |_, cx| {
                            runtime.update(cx, |runtime, cx| runtime.restart(cx));
                        });
                    })),
            )
    }
}

impl Focusable for DeclarativeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DeclarativeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // This tree owns its disclosures. Another view's animation need not
        // schedule fresh widget preparation and layout here.
        crate::ui::motion::drive_owned(window, cx);
        if std::mem::take(&mut self.focus_page) && self.focus.contains_focused(window, cx) {
            // A root page replaces its controls. Release the old control's
            // focus so the visible page gets the normal first-control focus.
            self.focus.focus(window, cx);
        }
        self.prepare(window, cx);
        if !self.focus.is_focused(window) {
            self.keep_root_focus = false;
        }
        if !self.keep_root_focus && self.focus.is_focused(window) {
            // Follow visible tree order, not a HashMap of controls that also
            // contains hidden tabs and collapsed disclosures.
            let focus = self
                .root_node()
                .and_then(|root| self.first_automatic_control(root, cx));
            if let Some(focus) = focus {
                let container = self.focus.clone();
                cx.defer_in(window, move |this, window, cx| {
                    if !this.keep_root_focus && container.is_focused(window) {
                        focus.focus(window, cx);
                    }
                });
            }
        }
        let error = self.error(cx);
        let body = self
            .root
            .clone()
            .map(|frame| self.node(&frame.node, "root", cx));
        let waiting = self.root.is_none() && error.is_none() && self.surface != SurfaceKind::Badge;
        let fill = matches!(self.root_node(), Some(Node::Fill { .. }));
        let view = v_flex()
            .id(ElementId::Name(format!("declarative-{}", self.view).into()))
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !event.keystroke.modifiers.modified()
                    && this
                        .fields
                        .pickers
                        .values()
                        .any(|picker| picker.read(cx).contains_focused(window, cx))
                {
                    // The picker owns arrows, Enter and Esc-clear before an
                    // outer popup action is allowed to dismiss it.
                    return;
                }
                let chord =
                    crate::shortcuts::normalize(&event.keystroke.unparse(cx.platform_info().os))
                        .ok();
                if chord.as_deref() == Some("ctrl-f")
                    && let Some(focus) = this
                        .root_node()
                        .and_then(|root| this.first_control(root, &mut String::new(), 3, cx))
                {
                    focus.focus(window, cx);
                    window.refresh();
                    cx.stop_propagation();
                    return;
                }
                if !event.keystroke.modifiers.modified() && event.keystroke.key == "escape" {
                    let search_focused = this.root_node().is_some_and(|root| {
                        root.any(&mut |node| match node {
                            Node::Input {
                                id, search: true, ..
                            } => this.fields.inputs.get(id).is_some_and(|input| {
                                input.state.focus_handle(cx).is_focused(window)
                            }),
                            _ => false,
                        })
                    });
                    if search_focused {
                        // The shared search clears/collapses before an outer
                        // extension or popup Escape action may dismiss it.
                        return;
                    }
                }
                let typing = !event.keystroke.modifiers.modified()
                    && event.keystroke.key != "escape"
                    && this
                        .fields
                        .inputs
                        .values()
                        .any(|input| input.state.focus_handle(cx).is_focused(window));
                if !typing
                    && let Some(action) = chord
                        .and_then(|chord| this.root.as_ref()?.keys.get(&chord))
                        .cloned()
                {
                    this.act(action, None, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.surface != SurfaceKind::Popup || event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "left" | "right" => {
                        let Some(stepper) = this.fields.popup_stepper(cx) else {
                            return;
                        };
                        let offset = if event.keystroke.key == "left" { -1 } else { 1 };
                        cx.defer(move |cx| {
                            stepper.update(cx, |stepper, cx| stepper.step(offset, cx))
                        });
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .w_full()
            .when(
                !self.embedded
                    && !matches!(self.surface, SurfaceKind::Popup | SurfaceKind::Content),
                |view| view.h_full(),
            )
            .p_3()
            .gap_3()
            .when(self.surface == SurfaceKind::Popup, |view| {
                view.p(crate::ui::surfaces::model_picker::popup_padding())
            })
            .when(fill, |view| view.p_0().gap_0())
            .when_some(error, |view, error| {
                view.child(self.render_error(error, cx))
            })
            .when_some(self.action_failure.clone(), |view, error| {
                view.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(error),
                )
            })
            .when_some(body, |view, body| view.child(body))
            .when(waiting, |view| {
                let title = self.runtime.read(cx).title();
                view.child(crate::ui::state::loading(
                    SharedString::from(format!("extension-loading-{}", cx.entity_id())),
                    format!("{title}: загрузка…"),
                    cx,
                ))
            });
        if self.surface == SurfaceKind::Content {
            view.p_0().gap_2().min_w_0().into_any_element()
        } else if self.embedded {
            view.p_0().min_w_0().into_any_element()
        } else if fill {
            view.overflow_hidden().into_any_element()
        } else {
            let id = ElementId::Name(format!("declarative-scroll-{}", self.view).into());
            if self.surface == SurfaceKind::Popup {
                let scroll = window
                    .use_keyed_state((id.clone(), "popup-scroll"), cx, |_, _| ScrollHandle::new());
                let scroll = scroll.read(cx).clone();
                crate::ui::wheel::fades::tracked(
                    view.overflow_y_scrollbar()
                        .id(id)
                        .with_scroll_handle(&scroll),
                    scroll,
                    self.scroll_background(cx),
                    true,
                )
            } else {
                crate::ui::wheel::middle::column(id, view.overflow_y_scrollbar())
                    .fade_on(self.scroll_background(cx))
                    .into_any_element()
            }
        }
    }
}

enum FocusTarget<'a> {
    Input(&'a str),
    Picker { id: &'a str, search: bool },
    Tree(&'a str),
    Lanes(&'a str),
    List(&'a str),
    Diff(&'a str),
    Code(&'a str),
    Terminal(&'a str),
}

impl DeclarativeView {
    fn first_automatic_control(&self, root: &Node, cx: &App) -> Option<FocusHandle> {
        let fields = &self.fields;
        // Each target lookup below can only resolve a native field. An
        // empty group cannot acquire focus, even in a retained hidden
        // subtree. A nonempty group still searches the visible tree in
        // exactly the original priority and declaration order.
        let possible = [
            !fields.pickers.is_empty(),
            !fields.trees.is_empty()
                || !fields.lanes.is_empty()
                || !fields.lists.is_empty()
                || !fields.diffs.is_empty()
                || !fields.terminals.is_empty()
                || !fields.codes.is_empty(),
            !fields.inputs.is_empty(),
        ];
        let mut path = String::new();
        possible.into_iter().enumerate().find_map(|(priority, possible)| {
            if possible {
                self.first_control(root, &mut path, priority as u8, cx)
            } else {
                None
            }
        })
    }

    fn first_control(
        &self,
        node: &Node,
        path: &mut String,
        priority: u8,
        cx: &App,
    ) -> Option<FocusHandle> {
        let target = match node {
            Node::Picker {
                id, search: true, ..
            } if priority == 3 => Some(FocusTarget::Picker { id, search: true }),
            Node::Picker { id, .. } if priority == 0 => {
                Some(FocusTarget::Picker { id, search: false })
            }
            Node::Tree { id, .. } if priority == 1 => Some(FocusTarget::Tree(id)),
            Node::Lanes { id, .. } if priority == 1 => Some(FocusTarget::Lanes(id)),
            Node::List { id, .. } if priority == 1 => Some(FocusTarget::List(id)),
            Node::Diff { id, .. } if priority == 1 => Some(FocusTarget::Diff(id)),
            Node::Terminal { id, .. } if priority == 1 => Some(FocusTarget::Terminal(id)),
            Node::Code { id, .. } if priority == 1 => Some(FocusTarget::Code(id)),
            Node::Input { id, search, .. }
                if matches!((*search, priority), (true, 3) | (false, 2)) =>
            {
                Some(FocusTarget::Input(id))
            }
            _ => None,
        };
        if let Some(focus) = target.and_then(|target| self.target_focus(target, cx)) {
            return Some(focus);
        }
        if let Node::Disclosure { id, open, .. } = node
            && !self.fields.disclosures.get(id).copied().unwrap_or(*open)
        {
            return None;
        }
        const ROOT: &str = "root";
        let selected = match node {
            Node::Tabs { tabs, .. } => {
                Some(self.selected_tab(if path.is_empty() { ROOT } else { path }, tabs.len()))
            }
            _ => None,
        };
        node.find_child(selected, |child, key| {
            use std::fmt::Write as _;
            let parent = path.len();
            // No path is needed before the first explicit tab selection.
            if !self.tabs.is_empty() {
                if path.is_empty() {
                    path.push_str(ROOT);
                }
                match key {
                    ChildKey::Index(i) => write!(path, ".{i}"),
                    ChildKey::Setting(id) => write!(path, ".setting({}:{id})", id.len()),
                    ChildKey::Item(id, i) => write!(path, ".sort({}:{id}).{i}", id.len()),
                    ChildKey::Tab(tab, i) => write!(path, ".{tab}.{i}"),
                }
                .expect("writing to a String");
            }
            let focus = self.first_control(child, path, priority, cx);
            path.truncate(parent);
            focus
        })
    }

    fn target_focus(&self, target: FocusTarget<'_>, cx: &App) -> Option<FocusHandle> {
        match target {
            FocusTarget::Input(id) => self
                .fields
                .inputs
                .get(id)
                .map(|input| input.state.focus_handle(cx)),
            FocusTarget::Picker { id, search } => self.fields.pickers.get(id).map(|picker| {
                let picker = picker.read(cx);
                if search {
                    picker.search_focus(cx)
                } else {
                    picker.focus(cx)
                }
            }),
            FocusTarget::Tree(id) => self.fields.trees.get(id).map(|tree| tree.read(cx).focus()),
            FocusTarget::Lanes(id) => self
                .fields
                .lanes
                .get(id)
                .map(|lanes| lanes.read(cx).focus()),
            FocusTarget::List(id) => self.fields.lists.get(id).map(|list| list.read(cx).focus()),
            FocusTarget::Diff(id) => self.fields.diffs.get(id).map(|diff| diff.read(cx).focus()),
            FocusTarget::Code(id) => self
                .fields
                .codes
                .get(id)
                .and_then(super::fields::Code::editor)
                .map(|editor| editor.read(cx).focus_handle(cx)),
            FocusTarget::Terminal(id) => self
                .fields
                .terminals
                .get(id)
                .map(|terminal| terminal.read(cx).focus_handle(cx)),
        }
    }

    pub(super) fn focus_control(&self, id: &str, window: &mut Window, cx: &mut App) {
        let focus = [
            FocusTarget::Input(id),
            FocusTarget::Picker { id, search: false },
            FocusTarget::Tree(id),
            FocusTarget::Lanes(id),
            FocusTarget::List(id),
            FocusTarget::Diff(id),
            FocusTarget::Code(id),
            FocusTarget::Terminal(id),
        ]
        .into_iter()
        .find_map(|target| self.target_focus(target, cx));
        if let Some(focus) = focus {
            focus.focus(window, cx);
        }
    }
}

#[cfg(test)]
mod focus_priority_tests {
    use super::*;
    use crate::declarative::manifest::Installed;
    use crate::ui::extensions::{Host, host::Lifetime};
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn automatic_focus_skips_empty_groups_but_searches_visible_retained_controls() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let visual = app.add_empty_window();
        visual.update(|window, cx| {
            let installed = Arc::new(Installed {
                dir: "/synthetic-focus-priorities".into(),
                revision: 0,
                manifest: serde_json::from_value(json!({
                    "protocol":1, "id":"focus-fixture", "title":"Fixture",
                    "command":["never-start"], "surfaces":{"page":{}}
                }))
                .unwrap(),
            });
            let host =
                Host::new(WeakEntity::new_invalid(), "focus-fixture").isolated(Lifetime::Preview);
            let runtime = cx.new(|cx| Runtime::new(&installed, host.clone(), window, cx));
            runtime.update(cx, |runtime, _| runtime.error = Some("hold startup".into()));
            let view =
                cx.new(|cx| DeclarativeView::new(runtime, host, SurfaceKind::Page, None, window, cx));
            let picker = |id| json!({
                "type":"picker","id":id,"search":true,"action":"pick",
                "options":[{"label":"one","value":"one","selected":true}]
            });
            let root: Node = serde_json::from_value(json!({
                "type":"stack","children":[
                    {"type":"input","id":"edit","value":"","placeholder":"","action":"edit"},
                    {"type":"disclosure","id":"closed","label":"closed","open":false,
                     "children":[picker("hidden")]},
                    {"type":"tabs","tabs":[
                       {"label":"visible","children":[{"type":"tree","id":"tree","rows":[],"action":"row"}]},
                       {"label":"picker","children":[picker("selected")]}
                    ]},
                    {"type":"input","id":"search","value":"","placeholder":"","search":true,"action":"search"}
                ]
            }))
            .unwrap();
            let pure: Node = serde_json::from_value(json!({
                "type":"stack","children":[{"type":"text","text":"display"}]
            }))
            .unwrap();
            let search: Node = serde_json::from_value(json!({
                "type":"input","id":"search","value":"","placeholder":"","search":true,"action":"search"
            }))
            .unwrap();
            view.update(cx, |view, cx| {
                let baseline = |view: &DeclarativeView, node: &Node, cx: &App| {
                    let mut path = String::new();
                    (0..3).find_map(|priority| view.first_control(node, &mut path, priority, cx))
                };
                view.prepare_fields(&pure, window, cx);
                assert!(view.first_automatic_control(&pure, cx).is_none());
                view.prune_fields(&root);
                view.prepare_fields(&root, window, cx);
                assert!(!view.fields.pickers.is_empty());
                assert!(view.first_automatic_control(&root, cx) == baseline(view, &root, cx));
                assert!(view.first_automatic_control(&root, cx)
                    == view.target_focus(FocusTarget::Tree("tree"), cx));
                // Hidden controls are retained, but selection changes visible
                // priority without rebuilding or replacing their handles.
                view.tabs.insert("root.2".into(), 1);
                assert!(view.first_automatic_control(&root, cx) == baseline(view, &root, cx));
                assert!(view.first_automatic_control(&root, cx)
                    == view.target_focus(FocusTarget::Picker { id: "selected", search: false }, cx));
                view.prune_fields(&search);
                view.prepare_fields(&search, window, cx);
                // A search input is not an automatic focus target.
                assert!(view.first_automatic_control(&search, cx).is_none());
                assert!(view.first_control(&search, &mut String::new(), 3, cx).is_some());
            });
        });
    }
}
