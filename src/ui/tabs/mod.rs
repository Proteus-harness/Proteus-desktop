//! Tabs of the window: chats and extension documents (files) in a tree of
//! panes. Each window owns its layout; preferences retain all open tabs. This module
//! turns user actions into layout changes and keeps the focus where the
//! user is.

mod arrange;
mod bar;
mod catalog;
mod controls;
mod document;
mod drop;
pub(super) mod menu;
mod motion;
mod split;
mod strip_tab;
mod tab;
mod view;

pub(super) use arrange::TabArrangement;
pub(super) use drop::TabDrop;
pub(super) use motion::TabMotion;
pub(super) use split::MIN_WIDTH;
pub(super) use split::{SplitDrag, SplitResize};
pub(super) use strip_tab::{BAR_HEIGHT, StripTab};

use gpui_kit::*;
use std::borrow::Cow;

use document::Target as DocumentTarget;

use super::extensions::{self, Host, HostEvent, OpenDocument, SurfaceView};
use super::prefs;
use super::workspace::Workspace;
use crate::tabs::{self, Edge, PaneId, TabLayout};

/// Width a pane needs before a new tab may split it.
const SPLIT_WIDTH: f32 = 760.;

impl Workspace {
    /// A display snapshot without unavailable tabs or the reopen stack,
    /// with the split being resized at its current size.
    pub(super) fn tab_layout(&self, cx: &App) -> TabLayout {
        let mut layout = self.layout.display_snapshot();
        layout.retain(|id| tab_available(id, cx));
        if let Some(resize) = &self.split_drag {
            layout.set_sizes(&resize.path, &resize.sizes);
        }
        layout
    }

    /// Read the visible destination without cloning the whole layout. Filtering
    /// other tabs cannot remove a pane whose active tab is still available.
    /// If the tab vanished, let the normal layout choose its replacement.
    pub(super) fn focused_tab(&self, cx: &App) -> Option<Cow<'_, str>> {
        if let Some(id) = self
            .layout
            .active(self.layout.focused)
            .filter(|id| tab_available(id, cx))
        {
            return Some(Cow::Borrowed(id));
        }
        let layout = self.tab_layout(cx);
        layout
            .active(layout.focused)
            .map(|id| Cow::Owned(id.to_owned()))
    }

    pub(super) fn update_tabs<R>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut TabLayout) -> R,
    ) -> R {
        let mut layout = self.layout.clone();
        layout.retain(|id| tab_available(id, cx));
        // Motion compares pane trees. Only a change during filtering
        // needs a snapshot, and even that excludes the reopen stack.
        let old = crate::ui::motion::plays(cx).then(|| {
            if layout.root() == self.layout.root() {
                Cow::Borrowed(&self.layout)
            } else {
                Cow::Owned(layout.display_snapshot())
            }
        });
        let result = change(&mut layout);
        if let Some(old) = old {
            self.tab_motion.record(&old, &layout);
        }
        self.spaces.save_active(layout.clone());
        self.space_views.documents.retain(|id, _| {
            let keep = layout.contains(id);
            // A parked area may still have the same document ID.
            if !keep && !self.spaces.contains(id) {
                self.tab_arrangement.forget(id);
            }
            keep
        });
        self.space_views.titles.retain(|id, _| layout.contains(id));
        self.sync_chats(Some(&layout), cx);
        self.layout = layout;
        self.windows.persist(cx.entity_id(), &self.spaces, cx);
        cx.emit(HostEvent::NavigationChanged);
        cx.notify();
        result
    }

    /// The view of a document tab, built on first use.
    pub(super) fn ensure_document(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SurfaceView> {
        let document = match DocumentTarget::resolve(id, cx)? {
            DocumentTarget::Operations => return Some(self.ensure_operations_document(window, cx)),
            DocumentTarget::SavedSubagent(target) => {
                return self.ensure_subagent_document(id, target, window, cx);
            }
            DocumentTarget::Extension(document) => document,
        };
        let entry = document.entry;
        if entry.manifest.dependencies.core && !self.core_context() {
            return None;
        }
        if let Some(view) = self.space_views.documents.get(id) {
            return Some(view.clone());
        }
        let host = Host::new(cx.weak_entity(), entry.id());
        let host = match self.space_root_key() {
            Some(root) => host.for_space(root),
            None => host,
        };
        let view = extensions::build_document(host, document.argument.to_owned(), window, cx);
        self.space_views
            .documents
            .insert(id.to_string(), view.clone());
        Some(view)
    }

    /// Opens a fresh shell in a new terminal tab, in `pane` when the user
    /// chose one.
    pub(super) fn open_terminal(
        &mut self,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        let Some(id) = extensions::next_document(
            "terminal.new",
            |prefix| self.windows.max_tab_suffix(prefix),
            cx,
        ) else {
            return;
        };
        if self.ensure_document(&id, window, cx).is_none() {
            return;
        }
        self.show_tab_in(&id, pane, window, cx);
    }

    /// Opens a document as a tab, or shows it where it is open.
    pub(super) fn open_document(
        &mut self,
        id: &str,
        open: OpenDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyView> {
        if !self.begin_navigation(cx) {
            return None;
        }
        if self.show_external_tab(id, cx) {
            return None;
        }
        let view = self.ensure_document(id, window, cx)?;
        self.show_tab(id, open, window, cx);
        Some(view.view)
    }

    /// Opens a tab whose page exists, or shows it where it is open. A
    /// preview tab is replaced by the next preview until it is kept.
    pub(super) fn show_tab(
        &mut self,
        id: &str,
        open: OpenDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_split = self.auto_split_for(id, cx);
        self.update_tabs(cx, |tabs| {
            if open.preview {
                tabs.open_preview(id, can_split);
            } else {
                tabs.open(id, can_split);
                tabs.keep(id);
            }
        });
        if open.focus {
            self.focus_tab(id, window, cx);
        }
    }

    /// Opens a kept tab in `pane`, or like [`Self::show_tab`] without one,
    /// and focuses it.
    pub(super) fn show_tab_in(
        &mut self,
        id: &str,
        pane: Option<PaneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_split = self.auto_split_for(id, cx);
        self.update_tabs(cx, |tabs| {
            match pane {
                Some(pane) => tabs.open_in(id, pane, can_split),
                None => tabs.open(id, can_split),
            }
            tabs.keep(id);
        });
        self.focus_tab(id, window, cx);
    }

    /// Only documents can trigger an automatic split. Opening a chat never
    /// asks for the pane width, so it needs no second layout snapshot.
    fn auto_split_for(&self, tab: &str, cx: &App) -> impl Fn(PaneId) -> bool + use<> {
        let rects = self
            .tab_area
            .get()
            .filter(|_| !tabs::is_chat(tab))
            .map(|area| {
                let scale = prefs::scale(cx);
                self.tab_layout(cx).rects_spaced(
                    area.width.as_f32() / scale,
                    area.height.as_f32() / scale,
                    split::DIVIDER,
                )
            })
            .unwrap_or_default();
        move |pane: PaneId| {
            rects
                .iter()
                .any(|(id, rect)| *id == pane && rect.w >= SPLIT_WIDTH)
        }
    }

    pub(super) fn activate_tab(
        &mut self,
        pane: PaneId,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_navigation(cx) {
            return;
        }
        if let Some(key) = tabs::chat_key(id)
            && self.open_chat_in_other_space(key, window, cx).is_none()
        {
            return;
        }
        self.retry_subagent_document(id, cx);
        self.update_tabs(cx, |tabs| tabs.activate(pane, id));
        self.focus_tab(id, window, cx);
    }

    /// Turns a preview tab into a regular one.
    pub(super) fn keep_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.layout.preview.as_deref() == Some(id) {
            self.update_tabs(cx, |tabs| tabs.keep(id));
        }
    }

    pub(super) fn close_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_navigation();
        let closed_active = self.update_tabs(cx, |tabs| {
            let active = tabs.active(tabs.focused) == Some(id);
            tabs.close(id);
            active
        });
        if closed_active {
            self.focus_active(window, cx);
        }
    }

    /// Keyboard close protects pinned tabs; an open settings page closes first.
    pub(super) fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_navigation();
        if let Some(settings) = self.settings.clone() {
            settings.update(cx, |settings, cx| settings.request_close(cx));
            return;
        }
        self.update_tabs(cx, TabLayout::close_active);
        self.focus_active(window, cx);
    }

    /// Reopens any supported page through the same history. Chats restore
    /// their loading tab first; late replies cannot change that selection.
    pub(super) fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_navigation();
        if self.settings.is_some() {
            return;
        }
        // Only one closed tab can reopen. Filtering the live layout cannot remove
        // an available tab, and it never adds a tab or changes close history.
        let candidate = self
            .layout
            .closed_ids()
            .rfind(|id| {
                tab_available(id, cx)
                    && !self.layout.contains(id)
                    && tabs::chat_key(id).is_none_or(|key| {
                        !self.deleting_sessions.contains(&key)
                            && self.sessions.iter().any(|session| session.key == key)
                    })
            })
            .map(str::to_owned);
        // Missing catalog rows and pending deletes are not delete ACKs.
        // Keep those chat entries until we can reopen them or confirm removal.
        let closed = self.update_tabs(cx, |layout| {
            layout.take_closed_preserving(|id| candidate.as_deref() == Some(id), tabs::is_chat)
        });
        let Some(closed) = closed else { return };
        if self.show_external_tab(&closed.id, cx) {
            return;
        }
        if tabs::is_chat(&closed.id) {
            self.restore_closed_chat(closed, window, cx);
        } else if self.ensure_document(&closed.id, window, cx).is_some() {
            self.update_tabs(cx, |tabs| tabs.restore_closed(&closed));
            self.focus_tab(&closed.id, window, cx);
        }
    }

    pub(super) fn move_tab(
        &mut self,
        id: &str,
        pane: PaneId,
        before: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_tabs(cx, |tabs| tabs.move_tab(id, pane, before));
        self.focus_tab(id, window, cx);
    }

    /// Moves a tab into a new pane at `edge` of `pane`.
    pub(super) fn split_tab(
        &mut self,
        id: &str,
        pane: PaneId,
        edge: Edge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_tabs(cx, |tabs| tabs.split(id, pane, edge));
        self.focus_tab(id, window, cx);
    }

    /// Splits the active tab of the focused pane off to `edge`.
    pub(super) fn split_active(&mut self, edge: Edge, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        self.update_tabs(cx, |tabs| tabs.split_active(edge));
        self.focus_active(window, cx);
    }

    pub(super) fn close_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_navigation();
        self.update_tabs(cx, |tabs| tabs.close_pane(pane));
        self.focus_active(window, cx);
    }

    /// Locks a pane at the size it has on screen, or gives it back a share.
    pub(super) fn lock_pane(&mut self, pane: PaneId, locked: bool, cx: &mut Context<Self>) {
        let Some(area) = self.tab_area.get() else {
            return;
        };
        // The layout is measured at 100% scale.
        let scale = prefs::scale(cx);
        let (width, height) = (area.width.as_f32() / scale, area.height.as_f32() / scale);
        self.update_tabs(cx, |tabs| {
            tabs.lock_pane(pane, locked, width, height, split::DIVIDER)
        });
    }

    pub(super) fn focus_pane(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if self.layout.focused != pane {
            self.update_tabs(cx, |tabs| tabs.focus(pane));
        }
    }

    /// Moves the focus to the pane beyond `edge` of the focused one.
    pub(super) fn focus_neighbor(
        &mut self,
        edge: Edge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.is_some() {
            return;
        }
        let area = self
            .tab_area
            .get()
            .filter(|a| a.width > px(0.) && a.height > px(0.));
        let scale = prefs::scale(cx);
        let next = self.update_tabs(cx, |tabs| {
            if let Some(area) = area {
                let rects = tabs.rects_spaced(
                    area.width.as_f32() / scale,
                    area.height.as_f32() / scale,
                    split::DIVIDER,
                );
                tabs.focus_neighbor_in(edge, &rects)
            } else {
                tabs.focus_neighbor(edge)
            }
        });
        if let Some(id) = next {
            self.focus_tab(&id, window, cx);
        }
    }

    /// Cycles the tabs of the focused pane.
    pub(super) fn step_tab(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        let next = self.update_tabs(cx, |tabs| tabs.step(offset));
        if let Some(id) = next {
            self.focus_tab(&id, window, cx);
        }
    }

    /// Moves the keyboard to the active tab of the focused pane.
    pub(in crate::ui) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.focused_tab(cx).map(Cow::into_owned) {
            self.focus_tab(&id, window, cx);
        }
    }

    fn focus_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if tabs::is_chat(id) {
            if let Some(chat) = self.chats.get(id) {
                chat.view.update(cx, |chat, cx| chat.focus(window, cx));
            }
        } else if let Some(view) = self.ensure_document(id, window, cx) {
            view.focus.focus(window, cx);
        }
    }
}

/// Whether a tab id stands for something that can be shown. Chats whose
/// sessions are gone are closed when the workspace starts.
pub(super) fn tab_available(id: &str, cx: &App) -> bool {
    tabs::is_chat(id) || DocumentTarget::resolve(id, cx).is_some()
}

#[cfg(test)]
mod available_area_tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn auto_split_uses_measured_tabs_with_sidebar_and_waits_for_first_layout() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        cx.add_empty_window().update(|window, cx| {
            let workspace = cx.new(|cx| Workspace::test_empty(window, cx));
            workspace.update(cx, |workspace, cx| {
                let pane = workspace.layout.focused;
                assert!(!workspace.auto_split_for("files:main.rs", cx)(pane));
                workspace.tab_area.set(Some(size(px(660.), px(600.))));
                assert!(!workspace.auto_split_for("files:main.rs", cx)(pane));
                workspace.tab_area.set(Some(size(px(900.), px(600.))));
                assert!(workspace.auto_split_for("files:main.rs", cx)(pane));
                assert!(!workspace.auto_split_for("chat:/session", cx)(pane));
                assert!(!workspace.auto_split_for("codex:thread", cx)(pane));
            });
        });
    }
}
