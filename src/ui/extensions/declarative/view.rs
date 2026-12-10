//! A surface of an installed extension: panel, document or icon.

use crate::ui::kit::{ButtonLabel as _, Frame as _};
use std::{collections::HashMap, rc::Rc, sync::Arc};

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
use crate::declarative::widget::{Node, PopupPage};
use crate::ui::kit;

/// A user gesture can change content height. Runtime notifications and the
/// first asynchronous preview only remeasure; they must not stop following.
pub(super) struct WillResize;

impl EventEmitter<WillResize> for DeclarativeView {}

#[derive(Clone, Copy)]
pub(super) enum Reset {
    Restart,
    Stop,
}

pub(super) type Snapshot = (Rc<Node>, HashMap<String, String>);

/// A child keeps the last accepted home, if there was one. Its own tree and
/// field keys remain live only for as long as that page is rendered.
#[derive(Default)]
enum PopupNavigation {
    #[default]
    Home,
    Child(Option<Snapshot>),
}

impl PopupNavigation {
    fn before_replace(
        &mut self,
        next: &Node,
        root: &mut Option<Rc<Node>>,
        keys: &mut HashMap<String, String>,
    ) {
        match popup_page_of(next) {
            PopupPage::Home => *self = Self::Home,
            PopupPage::Child if matches!(self, Self::Home) => {
                let home = root.take().map(|root| (root, std::mem::take(keys)));
                *self = Self::Child(home);
            }
            PopupPage::Child => {}
        }
    }

    fn snapshot(
        &self,
        root: Option<&Rc<Node>>,
        keys: &HashMap<String, String>,
    ) -> Option<Snapshot> {
        match self {
            Self::Home => root.map(|root| (Rc::clone(root), keys.clone())),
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
    let mut has_back = false;
    root.visit(&mut |node| {
        has_back |= matches!(
            node,
            Node::Picker {
                back_action: Some(_),
                ..
            }
        );
    });
    if has_back {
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
    let page = |page: &str| {
        Rc::new(
            serde_json::from_value(serde_json::json!({
                "type": "stack", "popup_layout": { "page": page }, "children": [],
            }))
            .unwrap(),
        )
    };
    let (home, child, new_home) = (page("home"), page("child"), page("home"));
    let mut navigation = PopupNavigation::default();
    let mut root = Some(Rc::clone(&home));
    let mut keys: HashMap<String, String> = HashMap::from([("select".into(), "home-key".into())]);
    let original_key = keys["select"].as_ptr();

    navigation.before_replace(&child, &mut root, &mut keys);
    assert!(root.is_none());
    assert!(keys.is_empty());
    let PopupNavigation::Child(Some((stored_root, stored_keys))) = &navigation else {
        panic!("the first child must retain the home");
    };
    assert!(Rc::ptr_eq(&home, stored_root));
    assert_eq!(stored_keys["select"].as_ptr(), original_key);

    root = Some(Rc::clone(&child));
    keys.insert("select".into(), "child-key".into());
    navigation.before_replace(&child, &mut root, &mut keys);
    let (tree, captured_keys) = navigation.snapshot(root.as_ref(), &keys).unwrap();
    assert!(Rc::ptr_eq(&home, &tree));
    assert_eq!(captured_keys["select"], "home-key");

    navigation.before_replace(&new_home, &mut root, &mut keys);
    root = Some(Rc::clone(&new_home));
    keys.insert("select".into(), "new-home-key".into());
    let (tree, captured_keys) = navigation.snapshot(root.as_ref(), &keys).unwrap();
    assert!(Rc::ptr_eq(&new_home, &tree));
    assert_eq!(captured_keys["select"], "new-home-key");
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn first_child_reply_cannot_become_the_cached_home() {
    let mut navigation = PopupNavigation::default();
    let child = Rc::new(
        serde_json::from_value(serde_json::json!({
            "type": "stack", "popup_layout": { "page": "child" }, "children": [],
        }))
        .unwrap(),
    );
    let mut root = None;
    let mut keys = HashMap::new();
    navigation.before_replace(&child, &mut root, &mut keys);
    root = Some(Rc::clone(&child));
    navigation.before_replace(&child, &mut root, &mut keys);
    assert!(navigation.snapshot(root.as_ref(), &keys).is_none());
}

pub(super) struct DeclarativeView {
    runtime: Entity<Runtime>,
    view: String,
    surface: SurfaceKind,
    /// Natural height inside the single host settings scroller.
    pub(super) embedded: bool,
    root: Option<Rc<Node>>,
    popup_navigation: PopupNavigation,
    preparation: Preparation,
    failure: Option<String>,
    action_failure: Option<String>,
    pub(super) images: super::images::Images,
    pub(super) root_revision: u64,
    keys: HashMap<String, String>,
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
    pub(super) steps: HashMap<String, Entity<super::steps::Stepper>>,
    pub(super) focus: FocusHandle,
    pub(super) fields: super::fields::Fields,
    _runtime: Subscription,
}

impl DeclarativeView {
    /// Finite visual content keeps its authored width inside the common shell.
    /// Text and composite layouts continue to use the available column width.
    pub(super) fn preferred_width(&self) -> Option<f32> {
        match self.root.as_deref()? {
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
        self.root.as_deref()
    }

    pub(super) fn reset_nested_disclosures(&mut self, parent: &str) {
        let Some(root) = self.root.as_deref() else {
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
        let detach = (runtime.clone(), view.clone());
        cx.on_release(move |_, cx| {
            detach.0.update(cx, |runtime, _| runtime.detach(&detach.1));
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
            keys: HashMap::new(),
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
            steps: HashMap::new(),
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

    pub(super) fn host(&self, cx: &App) -> Option<crate::ui::extensions::Host> {
        self.runtime.read(cx).host_for(&self.view).cloned()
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

    pub(super) fn set_content(
        &mut self,
        content: Arc<Content>,
        markdown_body: bool,
        cx: &mut Context<Self>,
    ) {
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
        cx.notify();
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
            .filter_map(|content| content.view.as_ref())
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
        root: impl Into<Rc<Node>>,
        sequence: u64,
        keys: HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if sequence < self.action_sequence {
            return false;
        }
        if std::mem::take(&mut self.resize_on_reply) {
            cx.emit(WillResize);
        }
        self.failure = None;
        let root = root.into();
        self.images.prepare(root.as_ref(), cx);
        self.root_revision = self.root_revision.wrapping_add(1);
        if let (
            Some(Node::Stack {
                transition: Some(old),
                ..
            }),
            Node::Stack {
                transition: Some(new),
                ..
            },
        ) = (self.root.as_deref(), root.as_ref())
        {
            self.focus_page |= old != new;
        }
        if self.popup_page() {
            self.popup_navigation
                .before_replace(&root, &mut self.root, &mut self.keys);
        }
        self.keys = keys;
        self.accepted_source_revision = self.source_revision;
        self.root = Some(root);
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

    fn tree_ready(&self, cx: &App) -> bool {
        if self.source_revision.is_some() && self.accepted_source_revision.is_none() {
            return false;
        }
        let mut pending = false;
        if let Some(root) = &self.root {
            root.visit(&mut |node| match node {
                Node::Unknown => pending = true,
                Node::RichText { id, .. } => {
                    pending |= self
                        .fields
                        .rich_text
                        .get(id)
                        .is_none_or(|text| !text.ready(cx));
                }
                _ => {}
            });
        }
        !pending && self.root.is_some() && !self.empty_root()
    }

    fn empty_root(&self) -> bool {
        matches!(
            self.root.as_deref(),
            Some(Node::Stack { children, .. } | Node::Fill { children }) if children.is_empty()
        )
    }

    /// Prepare an accepted tree before a content shell chooses its fallback.
    /// Native HTML parsing can finish asynchronously; it must start even while
    /// the source is still mounted. Revision guards retain controls and caches.
    pub(super) fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let scale = window.scale_factor() * crate::ui::prefs::scale(cx);
        let changed = self.preparation.for_frame(self.root_revision, scale);
        if changed.images && self.images.rasterize(&root, scale, cx) {
            cx.notify();
        }
        if changed.fields {
            self.prune_fields(&root);
            self.prepare_steps(&root, cx);
            self.prepare_fields(&root, window, cx);
        }
    }

    /// Seed a reopened popup with its home screen while the process replies.
    pub(super) fn snapshot(&self) -> Option<Snapshot> {
        self.popup_navigation
            .snapshot(self.root.as_ref(), &self.keys)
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
    pub(super) fn face(&self, cx: &App) -> Option<(String, Hsla)> {
        self.root
            .as_ref()
            .and_then(|root| render::compact(root, cx))
    }

    pub(super) fn error(&self, cx: &App) -> Option<String> {
        self.failure
            .clone()
            .or_else(|| self.images.error())
            .or_else(|| self.runtime.read(cx).error.clone())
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
        self.root_revision = self.root_revision.wrapping_add(1);
        self.keys.clear();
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
        self.steps.clear();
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
            let focus = self.root.as_ref().and_then(|root| {
                (0..3).find_map(|priority| self.first_control(root, "root", priority, cx))
            });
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
        let body = match &self.root {
            Some(root) => {
                let root = root.clone();
                Some(self.node(&root, "root", cx))
            }
            None => None,
        };
        let waiting = self.root.is_none() && error.is_none() && self.surface != SurfaceKind::Badge;
        let fill = matches!(self.root.as_deref(), Some(Node::Fill { .. }));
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
                        .root
                        .as_ref()
                        .and_then(|root| this.first_control(root, "root", 3, cx))
                {
                    focus.focus(window, cx);
                    window.refresh();
                    cx.stop_propagation();
                    return;
                }
                if !event.keystroke.modifiers.modified() && event.keystroke.key == "escape" {
                    let mut search_focused = false;
                    if let Some(root) = &this.root {
                        root.visit(&mut |node| {
                            if let Node::Input {
                                id, search: true, ..
                            } = node
                            {
                                search_focused |= this.fields.inputs.get(id).is_some_and(|input| {
                                    input.state.focus_handle(cx).is_focused(window)
                                });
                            }
                        });
                    }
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
                    && let Some(action) = chord.and_then(|chord| this.keys.get(&chord)).cloned()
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
                    "left" | "right" if this.steps.len() == 1 => {
                        let stepper = this.steps.values().next().unwrap().clone();
                        if stepper.read(cx).disabled() {
                            return;
                        }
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
            .when(self.surface == SurfaceKind::Popup, |view| view.p_1p5())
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
            view.overflow_y_scrollbar()
                .id(ElementId::Name(
                    format!("declarative-scroll-{}", self.view).into(),
                ))
                .into_any_element()
        }
    }
}

impl DeclarativeView {
    fn prepare_steps(&mut self, node: &Node, cx: &mut Context<Self>) {
        match node {
            Node::Sortable { items, .. } => {
                for item in items {
                    for child in &item.children {
                        self.prepare_steps(child, cx);
                    }
                }
            }

            Node::Steps {
                id,
                options,
                selected,
                empty_label,
                disabled,
                action,
            } => {
                if let Some(stepper) = self.steps.get(id) {
                    stepper.update(cx, |stepper, cx| {
                        if stepper.sync_options(
                            options,
                            *selected,
                            empty_label.as_deref(),
                            *disabled,
                        ) {
                            cx.notify();
                        }
                    });
                } else {
                    let (this, action) = (cx.weak_entity(), action.clone());
                    let stepper = cx.new(|_| {
                        super::steps::Stepper::new(
                            options.clone(),
                            *selected,
                            empty_label.clone(),
                            *disabled,
                            move |index, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.act(action.clone(), Some(serde_json::json!(index)), cx)
                                });
                            },
                        )
                    });
                    self.steps.insert(id.clone(), stepper);
                }
            }
            Node::Stack { children, .. }
            | Node::Card { children, .. }
            | Node::Fill { children }
            | Node::Disclosure { children, .. }
            | Node::Bar { children, .. }
            | Node::PanelEditor { children }
            | Node::Split { children, .. } => {
                for child in children {
                    self.prepare_steps(child, cx);
                }
            }
            Node::Tabs { tabs, .. } => {
                for tab in tabs {
                    for child in &tab.children {
                        self.prepare_steps(child, cx);
                    }
                }
            }
            _ => {}
        }
    }
}

impl DeclarativeView {
    fn first_control(
        &self,
        node: &Node,
        path: &str,
        priority: u8,
        cx: &App,
    ) -> Option<FocusHandle> {
        let focus = match node {
            Node::Picker {
                id, search: true, ..
            } if priority == 3 => self
                .fields
                .pickers
                .get(id)
                .map(|picker| picker.read(cx).search_focus(cx)),
            Node::Picker { id, .. } if priority == 0 => self
                .fields
                .pickers
                .get(id)
                .map(|picker| picker.read(cx).focus(cx)),
            Node::Tree { id, .. } if priority == 1 => {
                self.fields.trees.get(id).map(|tree| tree.read(cx).focus())
            }
            Node::Lanes { id, .. } if priority == 1 => self
                .fields
                .lanes
                .get(id)
                .map(|lanes| lanes.read(cx).focus()),
            Node::List { id, .. } if priority == 1 => {
                self.fields.lists.get(id).map(|list| list.read(cx).focus())
            }
            Node::Diff { id, .. } if priority == 1 => {
                self.fields.diffs.get(id).map(|diff| diff.read(cx).focus())
            }
            Node::Terminal { id, .. } if priority == 1 => self
                .fields
                .terminals
                .get(id)
                .map(|terminal| terminal.read(cx).focus_handle(cx)),
            Node::Code { id, .. } if priority == 1 => self
                .fields
                .codes
                .get(id)
                .and_then(super::fields::Code::editor)
                .map(|code| code.read(cx).focus_handle(cx)),
            Node::Input {
                id, search: true, ..
            } if priority == 3 => self
                .fields
                .inputs
                .get(id)
                .map(|input| input.state.focus_handle(cx)),
            Node::Input {
                id, search: false, ..
            } if priority == 2 => self
                .fields
                .inputs
                .get(id)
                .map(|input| input.state.focus_handle(cx)),
            _ => None,
        };
        if focus.is_some() {
            return focus;
        }
        let children = match node {
            Node::SettingRow { control, id, .. } => {
                return self.first_control(
                    control,
                    &format!("{path}.setting({}:{id})", id.len()),
                    priority,
                    cx,
                );
            }
            Node::Sortable { items, .. } => {
                return items.iter().find_map(|item| {
                    let path = format!("{path}.sort({}:{})", item.id.len(), item.id);
                    item.children.iter().enumerate().find_map(|(i, child)| {
                        self.first_control(child, &format!("{path}.{i}"), priority, cx)
                    })
                });
            }

            Node::Disclosure {
                id, open, children, ..
            } if self.fields.disclosures.get(id).copied().unwrap_or(*open) => children.as_slice(),
            Node::Stack { children, .. }
            | Node::Fill { children }
            | Node::Card { children, .. }
            | Node::Bar { children, .. }
            | Node::PanelEditor { children }
            | Node::Split { children, .. } => children.as_slice(),
            Node::Tabs { tabs, .. } => {
                let selected = self
                    .tabs
                    .get(path)
                    .copied()
                    .unwrap_or(0)
                    .min(tabs.len().saturating_sub(1));
                return tabs.get(selected).and_then(|tab| {
                    tab.children.iter().enumerate().find_map(|(i, child)| {
                        self.first_control(child, &format!("{path}.{selected}.{i}"), priority, cx)
                    })
                });
            }
            _ => &[],
        };
        children
            .iter()
            .enumerate()
            .find_map(|(i, child)| self.first_control(child, &format!("{path}.{i}"), priority, cx))
    }

    pub(super) fn focus_control(&self, id: &str, window: &mut Window, cx: &mut App) {
        let focus = self
            .fields
            .inputs
            .get(id)
            .map(|input| input.state.focus_handle(cx))
            .or_else(|| {
                self.fields
                    .pickers
                    .get(id)
                    .map(|picker| picker.read(cx).focus(cx))
            })
            .or_else(|| self.fields.trees.get(id).map(|tree| tree.read(cx).focus()))
            .or_else(|| {
                self.fields
                    .lanes
                    .get(id)
                    .map(|lanes| lanes.read(cx).focus())
            })
            .or_else(|| self.fields.lists.get(id).map(|list| list.read(cx).focus()))
            .or_else(|| self.fields.diffs.get(id).map(|diff| diff.read(cx).focus()))
            .or_else(|| {
                self.fields
                    .codes
                    .get(id)
                    .and_then(super::fields::Code::editor)
                    .map(|editor| editor.read(cx).focus_handle(cx))
            })
            .or_else(|| {
                self.fields
                    .terminals
                    .get(id)
                    .map(|terminal| terminal.read(cx).focus_handle(cx))
            });
        if let Some(focus) = focus {
            focus.focus(window, cx);
        }
    }
}
