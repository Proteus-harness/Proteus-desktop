//! Opening tabs: where a new chat or document goes, and the preview tab
//! that browsing replaces.

use super::is_chat;
use super::layout::TabLayout;
use super::tree::{Edge, PaneId};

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

    /// Opens `id` in `pane`, chosen by the user, or shows it where it is
    /// open; without that pane it goes where [`Self::open`] puts it.
    pub fn open_in(&mut self, id: &str, pane: PaneId, can_split: impl Fn(PaneId) -> bool) {
        if let Some(open) = self.pane_of(id) {
            self.activate(open, id);
        } else if self.pane(pane).is_some() {
            self.put_new(id, pane, false);
        } else {
            self.open_new(id, false, can_split);
        }
    }

    /// Place a known-absent tab directly in its final pin group.
    pub(super) fn open_new(&mut self, id: &str, pinned: bool, can_split: impl Fn(PaneId) -> bool) {
        // Empty beats matching content, then focus breaks ties within a class.
        // Keep the first pane in reading order on equal ranks.
        let opens_chat = is_chat(id);
        let mut best = None;
        self.root.for_each_pane(&mut |pane| {
            let empty = pane.tabs.is_empty();
            let matches = empty || pane.active.as_deref().is_some_and(is_chat) == opens_chat;
            let rank = (empty, matches, pane.id == self.focused);
            if best.is_none_or(|(current, _)| rank > current) {
                best = Some((rank, pane.id));
            }
        });
        let ((_, matches, _), base) = best.expect("layout has a pane");
        let pane = if matches || opens_chat {
            base
        } else {
            let neighbor = Self::neighbor_ordered(
                &self.rects(),
                base,
                &[Edge::Right, Edge::Left, Edge::Bottom, Edge::Top],
            );
            if let Some(pane) = neighbor {
                pane
            } else if can_split(base) && !self.is_locked(base) {
                let new = self.new_pane(id, pinned);
                self.root_mut().insert_beside(base, Edge::Right, new);
                return;
            } else {
                base
            }
        };
        self.put_new(id, pane, pinned);
    }

    fn put_new(&mut self, id: &str, pane: PaneId, pinned: bool) {
        let target = self.root_mut().pane_mut(pane).expect("pane exists");
        target.insert(id, None, pinned);
        // Generic activation searches the tab strip and removes an old
        // visit. This ID was absent, including when restoring many tabs
        // from another window, so its visit can be appended directly.
        target.history.push(id.to_owned());
        target.active = Some(id.to_owned());
        self.focused = pane;
        self.remember_chat(id);
    }

    /// Opens `id` in place of the preview tab, or like [`Self::open`] when
    /// there is none; `id` becomes the preview. An open tab just comes
    /// forward and keeps its kind.
    pub fn open_preview(&mut self, id: &str, can_split: impl Fn(PaneId) -> bool) {
        if let Some(pane) = self.pane_of(id) {
            self.activate(pane, id);
            return;
        }
        let replaced = self.preview.take().and_then(|old| {
            let (pane, index) = self.tab_position(&old)?;
            Some((pane.id, index, old))
        });
        match replaced {
            Some((pane, index, old)) => {
                let target = self.root_mut().pane_mut(pane).expect("pane exists");
                // The immutable lookup already found the slot. Retain the
                // old validation path for duplicate pane IDs in saved state.
                let index = if target.tabs.get(index) == Some(&old) {
                    index
                } else {
                    target.position(&old).expect("tab is open")
                };
                target.tabs[index] = id.to_owned();
                // A replacement is already known to be present. Record
                // its visit while removing the replaced one, rather than
                // searching the newly edited tab strip in Pane::show.
                target.history.retain(|tab| tab != &old && tab != id);
                target.history.push(id.to_owned());
                target.active = Some(id.to_owned());
                self.focused = pane;
            }
            None => self.open_new(id, false, can_split),
        }
        self.preview = Some(id.to_string());
        self.sync_chat_context();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_an_inactive_preview_keeps_its_slot_pin_group_and_other_visits() {
        let mut layout = TabLayout::default();
        layout.open("files:pin", |_| false);
        layout.set_pinned("files:pin", true);
        layout.open("files:regular", |_| false);
        layout.open_preview("files:first-preview", |_| false);
        layout.open("files:recent", |_| false);
        let recorded = layout.pane(PaneId(0)).unwrap().history.clone();
        layout.open_preview("files:second-preview", |_| false);
        let pane = layout.pane(PaneId(0)).unwrap();
        assert_eq!(
            pane.tabs,
            ["files:pin", "files:regular", "files:second-preview", "files:recent"]
        );
        let mut expected = recorded;
        expected.retain(|id| id != "files:first-preview");
        expected.push("files:second-preview".into());
        assert_eq!(pane.history, expected);
        assert_eq!(layout.active(PaneId(0)), Some("files:second-preview"));
        assert_eq!(layout.preview.as_deref(), Some("files:second-preview"));
        assert!(!layout.is_pinned("files:second-preview"));
        layout.close("files:second-preview");
        assert_eq!(layout.active(PaneId(0)), Some("files:recent"));
        assert_eq!(layout.validate(), Ok(()));
    }

}
