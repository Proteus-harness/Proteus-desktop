// Адаптировано из Zed: crates/workspace/src/pane.rs (activation history)
//! A pane: its tabs, the pinned ones first, and which one is shown.

pub use super::shape::Pane;
use super::shape::PaneId;

impl Pane {
    pub fn new(id: PaneId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            pinned: 0,
            active: None,
            locked: false,
            history: Vec::new(),
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.tabs.iter().any(|tab| tab == id)
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.tabs.iter().position(|tab| tab == id)
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.tabs.iter().take(self.pinned).any(|tab| tab == id)
    }

    pub fn show(&mut self, id: &str) {
        if self.has(id) {
            let mut visited = None;
            self.history.retain_mut(|tab| {
                if tab.as_str() != id {
                    return true;
                }
                if visited.is_none() {
                    visited = Some(std::mem::take(tab));
                }
                false
            });
            self.history.push(visited.unwrap_or_else(|| id.to_owned()));
            if self.active.as_deref() != Some(id) {
                self.active = Some(id.to_owned());
            }
        }
    }

    /// Puts a tab in front of `before`, or at the end of its group: pinned
    /// tabs stay among the pinned ones, others after them.
    pub(super) fn insert(&mut self, id: &str, before: Option<&str>, pinned: bool) {
        let at = self.insertion_index(before, pinned);
        self.tabs.insert(at, id.to_string());
        if pinned {
            self.pinned += 1;
        }
    }

    pub(super) fn insertion_index(&self, before: Option<&str>, pinned: bool) -> usize {
        let (start, end) = if pinned {
            (0, self.pinned)
        } else {
            (self.pinned, self.tabs.len())
        };
        before
            .and_then(|before| self.position(before))
            .unwrap_or(end)
            .clamp(start, end)
    }

    /// Takes a tab out; the previously shown one, else its left neighbor,
    /// becomes active. Returns the removed ID and whether it was pinned.
    pub(super) fn remove_at(&mut self, ix: usize) -> (String, bool) {
        let id = self.tabs.remove(ix);
        let pinned = ix < self.pinned;
        if pinned {
            self.pinned -= 1;
        }
        // Visits are unique: the active tab is usually the most recent
        // visit, so its removal need not walk the whole visit history.
        if self.history.last() == Some(&id) {
            self.history.pop();
        } else {
            self.history.retain(|tab| tab != &id);
        }
        if self.active.as_ref() == Some(&id) {
            if let Some(previous) = self.history.last() {
                // This visit is already last. Going through show() would
                // remove/reinsert it and scan the same history again.
                self.active = self.has(previous).then(|| previous.clone());
            } else {
                self.active = self.tabs.get(ix.saturating_sub(1)).cloned();
                if let Some(next) = &self.active {
                    self.history.push(next.clone());
                }
            }
        }
        (id, pinned)
    }
}
