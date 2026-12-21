// Адаптировано из Zed: crates/workspace/src/pane.rs (closed navigation stack)
//! Reopening closed tabs is shared by chats and every extension document.
//! Moving, preview replacement and invalidating unavailable pages do not
//! count as closing, and never fill the reopen stack.

use super::{Pane, PaneId, TabLayout};

const MAX_CLOSED: usize = 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct ClosedTab {
    pub id: String,
    pane: PaneId,
    index: usize,
    pub(super) pinned: bool,
}

impl TabLayout {
    pub fn close(&mut self, id: &str) {
        self.close_tabs([id]);
    }

    /// The keyboard close command protects pins. Like Zed it first moves
    /// to an unpinned tab, including another pane, rather than closing a pin.
    /// An explicit close button/context action still uses `close` directly.
    pub fn close_active(&mut self) {
        let Some(focused) = self.pane(self.focused) else {
            return;
        };
        let Some(active) = focused.active.as_deref() else {
            return;
        };
        if !focused.is_pinned(active) {
            let id = active.to_owned();
            self.close(&id);
            return;
        }

        let has_unpinned = |pane: &Pane| pane.pinned < pane.tabs.len();
        let target = if has_unpinned(focused) {
            Some(focused)
        } else {
            self.root.find_pane(&has_unpinned)
        };
        if let Some(pane) = target {
            let id = pane.tabs[pane.pinned].clone();
            self.activate(pane.id, &id);
        }
    }

    /// Most recent closed pages, used to check availability before a UI action.
    pub fn closed_ids(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.closed.iter().map(|tab| tab.id.as_str())
    }

    pub(super) fn close_tabs(&mut self, tabs: impl IntoIterator<Item = impl AsRef<str>>) {
        let before = self.pane_ids();
        for id in tabs {
            let id = id.as_ref();
            let preview = self.preview.as_deref() == Some(id);
            if let Some(closed) = self.detach(id)
                && !preview
            {
                self.closed.retain(|tab| tab.id != closed.id);
                if self.closed.len() == MAX_CLOSED {
                    self.closed.pop_front();
                }
                self.closed.push_back(closed);
            }
        }
        self.settle(&before);
    }

    /// The removal itself supplies the original position, pin and owned ID.
    pub(super) fn detach(&mut self, id: &str) -> Option<ClosedTab> {
        self.keep(id);
        self.root_mut().find_map_pane_mut(&mut |pane| {
            let index = pane.position(id)?;
            let (id, pinned) = pane.remove_at(index);
            Some(ClosedTab {
                id,
                pane: pane.id,
                index,
                pinned,
            })
        })
    }

    /// Takes the latest closed page that is still available. A tab already
    /// opened by another action is skipped rather than opened twice.
    pub fn take_closed(&mut self, available: impl Fn(&str) -> bool) -> Option<ClosedTab> {
        self.take_closed_preserving(available, |_| false)
    }

    /// Skip unavailable pages, keeping ones whose availability is not yet known.
    /// Their relative order and restore positions survive reopening an older page.
    pub fn take_closed_preserving(
        &mut self,
        available: impl Fn(&str) -> bool,
        deferred: impl Fn(&str) -> bool,
    ) -> Option<ClosedTab> {
        let mut waiting = Vec::new();
        let selected = loop {
            let Some(tab) = self.closed.pop_back() else {
                break None;
            };
            if self.contains(&tab.id) {
                continue;
            }
            if available(&tab.id) {
                break Some(tab);
            }
            if deferred(&tab.id) {
                waiting.push(tab);
            }
        };
        self.closed.extend(waiting.into_iter().rev());
        selected
    }

    /// Restores the page after its document or session is ready. The old
    /// position and pin survive while the pane does; a removed pane falls
    /// back to the focused one without recreating an obsolete split.
    pub fn restore_closed(&mut self, tab: &ClosedTab) {
        if let Some(pane) = self.pane_of(&tab.id) {
            self.activate(pane, &tab.id);
            self.keep(&tab.id);
            return;
        }
        let original = self.pane(tab.pane);
        let before = original.and_then(|pane| pane.tabs.get(tab.index)).cloned();
        let pane = original.map_or(self.focused, |pane| pane.id);
        self.put(&tab.id, pane, before.as_deref(), tab.pinned);
    }
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn closed_record_budget_keeps_reopen_and_duplicate_order_after_wrapping() {
        let mut layout = TabLayout::default();
        let id = |n| format!("fixture:{n}");
        for n in 0..MAX_CLOSED + 17 {
            let id = id(n);
            layout.open(&id, |_| false);
            layout.close(&id);
        }
        let before: Vec<_> = (17..MAX_CLOSED + 17).map(id).collect();
        assert_eq!(layout.closed_ids().collect::<Vec<_>>(), before);

        // Reclosing an existing record refreshes it without evicting a second one.
        let refreshed = id(19);
        layout.open(&refreshed, |_| false);
        layout.set_pinned(&refreshed, true);
        layout.close(&refreshed);
        let expected: Vec<_> = (17..MAX_CLOSED + 17)
            .filter(|&n| n != 19)
            .map(id)
            .chain(std::iter::once(refreshed.clone()))
            .collect();
        assert_eq!(layout.closed_ids().collect::<Vec<_>>(), expected);
        let closed = layout.take_closed(|_| true).unwrap();
        assert_eq!(closed.id, refreshed);
        assert!(closed.pinned);
        assert_eq!(layout.closed_ids().next(), Some("fixture:17"));
        assert_eq!(layout.validate(), Ok(()));
    }
}
