// Адаптировано из Zed: crates/workspace/src/pane.rs (closed navigation stack)
//! Reopening closed tabs is shared by chats and every extension document.
//! Moving, preview replacement and invalidating unavailable pages do not
//! count as closing, and never fill the reopen stack.

use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::Arc;

use super::{Pane, PaneId, TabLayout};

const MAX_CLOSED: usize = 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct ClosedTab {
    pub id: String,
    pane: PaneId,
    index: usize,
    pub(super) pinned: bool,
}

/// Frozen reopen records are shared by live layouts and saved areas.
/// Most navigation does not change them. An empty display snapshot owns no
/// allocation or atomic reference; actual mutations detach only their history.
#[derive(Clone, Default)]
pub(super) struct ClosedHistory(Option<Arc<VecDeque<ClosedTab>>>);

impl Deref for ClosedHistory {
    type Target = VecDeque<ClosedTab>;

    fn deref(&self) -> &Self::Target {
        static EMPTY: VecDeque<ClosedTab> = VecDeque::new();
        self.0.as_deref().unwrap_or(&EMPTY)
    }
}

impl std::fmt::Debug for ClosedHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.deref().fmt(f)
    }
}

impl PartialEq for ClosedHistory {
    fn eq(&self, other: &Self) -> bool {
        self.0
            .as_ref()
            .zip(other.0.as_ref())
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            || self.deref() == other.deref()
    }
}

impl ClosedHistory {
    pub(super) fn make_mut(&mut self) -> &mut VecDeque<ClosedTab> {
        Arc::make_mut(self.0.get_or_insert_with(Arc::default))
    }

    pub(super) fn retain(&mut self, keep: impl FnMut(&ClosedTab) -> bool) {
        if !self.is_empty() {
            self.make_mut().retain(keep);
        }
    }

    fn clear(&mut self) {
        // Keep private capacity for the next bulk fill, but don't copy a
        // shared stack just to discard all of its records.
        if let Some(rows) = self.0.as_mut().and_then(Arc::get_mut) {
            rows.clear();
        } else {
            self.0 = None;
        }
    }

    fn extend(&mut self, items: impl IntoIterator<Item = ClosedTab>) {
        let mut items = items.into_iter().peekable();
        if items.peek().is_some() {
            self.make_mut().extend(items);
        }
    }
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
        let mut before = None;
        for id in tabs {
            let id = id.as_ref();
            if before.is_none() {
                // A menu can close an empty group, or a stale tab can
                // already be gone. Do not copy or normalize a shared tree
                // unless at least one tab is actually removed.
                if !self.contains(id) {
                    continue;
                }
                before = Some(self.pane_ids());
            }
            let preview = self.preview.as_deref() == Some(id);
            if let Some(closed) = self.detach(id)
                && !preview
            {
                self.record_closed(closed);
            }
        }
        if let Some(before) = before {
            self.settle(&before);
        }
    }

    // The kept tab is active, so none of these removals changes activation.
    // Draining the two unpinned slices preserves the original close indexes:
    // each successive close on a side used the same index after shifting.
    pub(super) fn close_unpinned_batch(&mut self, owner: PaneId, at: usize, left: usize) {
        let before = self.pane_ids();
        let first_left = at - left;
        let pane = self.root_mut().pane_mut(owner).expect("pane exists");
        let right_start = pane.pinned.max(at + 1);
        let first_right = right_start - left;
        let mut retired = Vec::with_capacity(left + (pane.tabs.len() - right_start));
        retired.extend(pane.tabs.drain(first_left..at).map(|id| (id, first_left)));
        retired.extend(pane.tabs.drain(first_right..).map(|id| (id, first_right)));
        let mut ids: std::collections::HashSet<_> =
            retired.iter().map(|(id, _)| id.as_str()).collect();
        pane.history.retain(|id| !ids.contains(id.as_str()));

        let preview = self.preview.as_deref().filter(|id| ids.remove(*id));
        let count = retired.len() - usize::from(preview.is_some());
        // Same suffix as recording each tab separately: new visits follow
        // the still distinct old visits. Filter the old ring only once.
        if count >= MAX_CLOSED {
            self.closed.clear();
        } else {
            self.closed.retain(|tab| !ids.contains(tab.id.as_str()));
            let overflow = (self.closed.len() + count).saturating_sub(MAX_CLOSED);
            if overflow != 0 {
                self.closed.make_mut().drain(..overflow);
            }
        }
        if let Some(preview) = preview {
            let index = retired.iter().position(|(id, _)| id == preview).unwrap();
            self.preview = None;
            retired.remove(index);
        }
        retired.drain(..count.saturating_sub(MAX_CLOSED));
        self.closed
            .extend(retired.into_iter().map(|(id, index)| ClosedTab {
                id,
                pane: owner,
                index,
                pinned: false,
            }));
        self.settle(&before);
    }

    fn record_closed(&mut self, closed: ClosedTab) {
        let history = self.closed.make_mut();
        history.retain(|tab| tab.id != closed.id);
        if history.len() == MAX_CLOSED {
            history.pop_front();
        }
        history.push_back(closed);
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
        if self.closed.is_empty() {
            return None;
        }
        let mut waiting = Vec::new();
        let root = &self.root;
        let history = self.closed.make_mut();
        let mut direct = 64;
        let mut indexed = None;
        let selected = loop {
            let Some(tab) = history.pop_back() else {
                break None;
            };
            // The common top-of-stack reopen needs no index. For a deep
            // search, do not revisit a large pane tree for every closed ID.
            let open = if direct > 0 {
                direct -= 1;
                root.find_pane(&|pane| pane.has(&tab.id)).is_some()
            } else {
                indexed
                    .get_or_insert_with(|| {
                        let mut open = std::collections::HashSet::new();
                        root.for_each_pane(&mut |pane| {
                            open.extend(pane.tabs.iter().map(String::as_str))
                        });
                        open
                    })
                    .contains(tab.id.as_str())
            };
            if open {
                continue;
            }
            if available(&tab.id) {
                break Some(tab);
            }
            if deferred(&tab.id) {
                waiting.push(tab);
            }
        };
        history.extend(waiting.into_iter().rev());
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
    fn navigation_shares_reopen_history_until_a_real_mutation() {
        let mut layout = TabLayout::default();
        assert!(layout.closed.0.is_none());
        assert!(layout.display_snapshot().closed.0.is_none());
        layout.open("chat:/one", |_| false);
        layout.open("chat:/two", |_| false);
        for i in 0..MAX_CLOSED {
            layout.closed.make_mut().push_back(ClosedTab {
                id: format!("fixture:{i}"),
                pane: PaneId(0),
                index: i,
                pinned: false,
            });
        }
        let saved = layout.clone();
        assert!(Arc::ptr_eq(
            layout.closed.0.as_ref().unwrap(),
            saved.closed.0.as_ref().unwrap()
        ));
        layout.activate(PaneId(0), "chat:/one");
        assert!(Arc::ptr_eq(
            layout.closed.0.as_ref().unwrap(),
            saved.closed.0.as_ref().unwrap()
        ));
        layout.close("chat:/one");
        assert!(!Arc::ptr_eq(
            layout.closed.0.as_ref().unwrap(),
            saved.closed.0.as_ref().unwrap()
        ));
        assert_eq!(layout.closed.len(), MAX_CLOSED);
        assert_eq!(saved.closed_ids().next(), Some("fixture:0"));
        assert_eq!(layout.closed_ids().next_back(), Some("chat:/one"));
        let closed = layout.take_closed(|_| true).unwrap();
        assert_eq!(closed.id, "chat:/one");
        assert_eq!(saved.closed_ids().count(), MAX_CLOSED);
        let wire = serde_json::to_value(&layout).unwrap();
        assert!(wire.get("closed").is_none());
        let restored: TabLayout = serde_json::from_value(wire).unwrap();
        assert!(restored.closed.0.is_none());
        let mut empty = ClosedHistory::default();
        empty.make_mut();
        assert_eq!(empty, ClosedHistory::default());
    }

    #[test]
    fn empty_or_stale_closes_do_not_detach_a_shared_split_tree() {
        use std::sync::Arc;

        let mut layout = TabLayout::default();
        layout.open("chat:/left", |_| false);
        layout.open("chat:/right", |_| false);
        layout.split("chat:/right", PaneId(0), crate::Edge::Right);
        let snapshot = layout.display_snapshot();
        layout.close_tabs(std::iter::empty::<&str>()); // nothing to close
        assert!(Arc::ptr_eq(&layout.root, &snapshot.root));
        layout.close("chat:/already-closed");
        assert!(Arc::ptr_eq(&layout.root, &snapshot.root));
        assert!(layout.closed_ids().next().is_none());

        layout.close_tabs(["chat:/already-closed", "chat:/right"]);
        assert_eq!(layout.pane_count(), 1);
        assert_eq!(layout.closed_ids().collect::<Vec<_>>(), ["chat:/right"]);
        assert!(snapshot.contains("chat:/right"));
        assert_eq!(layout.validate(), Ok(()));
    }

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

#[cfg(test)]
mod bulk_close_tests {
    use super::*;

    #[test]
    fn bulk_close_with_preview_and_full_reopen_stack_matches_ordered_close() {
        check_bulk_close(116);
        check_bulk_close(MAX_CLOSED + 128);
    }

    fn check_bulk_close(count: usize) {
        for (left, keep_pinned) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut layout = TabLayout::default();
            for n in 0..MAX_CLOSED {
                layout.closed.make_mut().push_back(ClosedTab {
                    id: format!("fixture:{n}"),
                    pane: PaneId(0),
                    index: n,
                    pinned: false,
                });
            }
            let keep = "fixture:keep";
            for n in 0..count {
                layout.open(&format!("fixture:{n}"), |_| false);
                if n == 36 {
                    layout.open(keep, |_| false);
                }
            }
            for id in ["fixture:8", "fixture:15", "fixture:18"] {
                layout.set_pinned(id, true);
            }
            layout.set_pinned(keep, keep_pinned);
            // Previously closed as a kept tab; closing the preview should not
            // erase that older visit unless the bounded stack evicts it.
            layout.open("fixture:preview", |_| false);
            layout.close("fixture:preview");
            layout.open_preview("fixture:preview", |_| false);

            let mut oracle = layout.clone();
            let tabs = if left {
                oracle.others(keep)
            } else {
                oracle.right_of(keep)
            };
            let pane = oracle.pane_of(keep).unwrap();
            oracle.activate(pane, keep);
            oracle.close_tabs(tabs);
            if left {
                layout.close_others(keep);
            } else {
                layout.close_right(keep);
            }
            assert_eq!(layout, oracle);
            assert_eq!(
                layout.closed_ids().any(|id| id == "fixture:preview"),
                count < MAX_CLOSED
            );
            assert_eq!(layout.validate(), Ok(()));
        }
    }
}

#[cfg(test)]
mod reopen_depth_tests {
    use super::*;

    #[test]
    fn deep_reopen_keeps_deferred_order_and_skips_open_duplicate_records() {
        let mut layout = TabLayout::default();
        let pane = layout.root_mut().pane_mut(PaneId(0)).unwrap();
        pane.tabs = (0..350).map(|n| format!("open-{n}")).collect();
        pane.active = pane.tabs.first().cloned();
        let id = |n| format!("closed-{n}");
        for (n, name) in ["ready".into()]
            .into_iter()
            .chain((0..120).map(id))
            .chain(["open-349".into(), "unavailable".into()])
            .enumerate()
        {
            layout.closed.make_mut().push_back(ClosedTab {
                id: name,
                pane: PaneId(0),
                index: n,
                pinned: n == 0,
            });
        }
        let found = layout
            .take_closed_preserving(
                |id| id == "ready" || id == "open-349",
                |id| id.starts_with("closed-"),
            )
            .unwrap();
        assert_eq!(
            (found.id.as_str(), found.index, found.pinned),
            ("ready", 0, true)
        );
        assert_eq!(
            layout.closed_ids().collect::<Vec<_>>(),
            (0..120).map(id).collect::<Vec<_>>()
        );
        assert_eq!(layout.validate(), Ok(()));
    }
}
