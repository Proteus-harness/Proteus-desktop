//! Opening tabs: where a new chat or document goes, and the preview tab
//! that browsing replaces.

use super::is_chat;
use super::layout::TabLayout;
use super::tree::{Edge, PaneId};

/// Where [`TabLayout::open`] puts a new chat or document.
enum Target {
    Pane(PaneId),
    /// A new pane to the right of this one.
    Split(PaneId),
}

impl TabLayout {
    /// Shows `id` where it is open, or opens it. An empty pane takes it
    /// first. A chat joins the chat in view; a document avoids covering a
    /// chat: it goes to another pane, or splits the pane when `can_split`
    /// says it is wide enough.
    pub fn open(&mut self, id: &str, can_split: impl Fn(PaneId) -> bool) {
        if let Some(pane) = self.pane_of(id) {
            self.activate(pane, id);
            return;
        }
        self.open_new(id, false, can_split);
    }

    /// Place a known-absent tab directly in its final pin group.
    pub(super) fn open_new(&mut self, id: &str, pinned: bool, can_split: impl Fn(PaneId) -> bool) {
        match self.open_target(id, can_split) {
            Target::Pane(pane) => self.put(id, pane, None, pinned),
            Target::Split(pane) => {
                let new = self.new_pane(id, pinned);
                self.root.insert_beside(pane, Edge::Right, new);
            }
        }
    }

    /// Opens `id` in `pane`, chosen by the user, or shows it where it is
    /// open; without that pane it goes where [`Self::open`] puts it.
    pub fn open_in(&mut self, id: &str, pane: PaneId, can_split: impl Fn(PaneId) -> bool) {
        if let Some(open) = self.pane_of(id) {
            self.activate(open, id);
        } else if self.pane(pane).is_some() {
            self.put(id, pane, None, false);
        } else {
            self.open_new(id, false, can_split);
        }
    }

    fn open_target(&self, id: &str, can_split: impl Fn(PaneId) -> bool) -> Target {
        // Keep the pane data in reading order, with the focused pane first.
        let mut panes = self.panes();
        if let Some(ix) = panes.iter().position(|pane| pane.id == self.focused) {
            panes[..=ix].rotate_right(1);
        }
        let base = panes[0].id;
        if let Some(pane) = panes.iter().find(|pane| pane.tabs.is_empty()) {
            return Target::Pane(pane.id);
        }
        let opens_chat = is_chat(id);
        if let Some(pane) = panes
            .iter()
            .find(|pane| pane.active.as_deref().is_some_and(is_chat) == opens_chat)
        {
            return Target::Pane(pane.id);
        }
        if opens_chat {
            return Target::Pane(base);
        }
        // All directions query the same immutable geometry.
        let rects = self.rects();
        let neighbor = [Edge::Right, Edge::Left, Edge::Bottom, Edge::Top]
            .into_iter()
            .find_map(|edge| Self::neighbor_in(&rects, base, edge));
        match neighbor {
            Some(pane) => Target::Pane(pane),
            None if can_split(base) && !self.is_locked(base) => Target::Split(base),
            None => Target::Pane(base),
        }
    }

    /// Opens `id` in place of the preview tab, or like [`Self::open`] when
    /// there is none; `id` becomes the preview. An open tab just comes
    /// forward and keeps its kind.
    pub fn open_preview(&mut self, id: &str, can_split: impl Fn(PaneId) -> bool) {
        if let Some(pane) = self.pane_of(id) {
            self.activate(pane, id);
            return;
        }
        let replaced = self
            .preview
            .take()
            .and_then(|old| Some((self.pane_of(&old)?, old)));
        match replaced {
            Some((pane, old)) => {
                let target = self.root.pane_mut(pane).expect("pane exists");
                let ix = target.position(&old).expect("tab is open");
                target.tabs[ix] = id.to_string();
                target.history.retain(|tab| tab != &old);
                target.show(id);
                self.focused = pane;
            }
            None => self.open(id, can_split),
        }
        self.preview = Some(id.to_string());
        self.sync_chat_context();
    }

    /// Turns the preview tab `id` into a regular one.
    pub fn keep(&mut self, id: &str) {
        if self.preview.as_deref() == Some(id) {
            self.preview = None;
        }
    }
}
