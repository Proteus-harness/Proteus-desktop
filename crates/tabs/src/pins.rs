//! Pinned tabs: kept in front of their pane and left alone by closing the
//! others.

use super::layout::TabLayout;
use super::pane::Pane;

impl Pane {
    /// Same close actions when the caller already knows this tab's position.
    pub fn close_availability_at(&self, at: usize) -> (bool, bool) {
        close_availability_of(self.unpinned_neighbors_at(at))
    }

    fn unpinned_neighbors_at(&self, at: usize) -> (&[String], &[String]) {
        if at >= self.tabs.len() {
            return (&[], &[]);
        }
        let left = self.tabs.get(self.pinned..at).unwrap_or_default();
        let right = self.tabs.get(self.pinned.max(at + 1)..).unwrap_or_default();
        (left, right)
    }
}

fn close_availability_of((left, right): (&[String], &[String])) -> (bool, bool) {
    (!left.is_empty() || !right.is_empty(), !right.is_empty())
}

impl TabLayout {
    /// Pins or unpins a tab; a pinned preview becomes a regular tab.
    pub fn set_pinned(&mut self, id: &str, pinned: bool) {
        let Some((owner, at)) = self.tab_position(id) else {
            return;
        };
        let owner = owner.id;
        if pinned {
            self.keep(id);
        }
        let pane = self.root_mut().pane_mut(owner).expect("pane exists");
        // A malformed saved tree may repeat a pane ID. Never reorder another tab.
        if (at < pane.pinned) == pinned || pane.tabs.get(at).is_none_or(|tab| tab != id) {
            return;
        }
        // Only the range between the tab and the pin boundary shifts.
        if pinned {
            pane.tabs[pane.pinned..=at].rotate_right(1);
            pane.pinned += 1;
        } else {
            pane.tabs[at..pane.pinned].rotate_left(1);
            pane.pinned -= 1;
        }
    }

    /// Unpinned tabs of the pane of `id` besides `id` itself.
    pub fn others(&self, id: &str) -> Vec<String> {
        let (left, right) = self.unpinned_neighbors(id);
        left.iter().chain(right).cloned().collect()
    }

    /// Unpinned tabs to the right of `id` in its pane.
    pub fn right_of(&self, id: &str) -> Vec<String> {
        self.unpinned_neighbors(id).1.to_vec()
    }

    /// Whether "close others" and "close to the right" would each close a tab.
    pub fn close_availability(&self, id: &str) -> (bool, bool) {
        close_availability_of(self.unpinned_neighbors(id))
    }

    /// Eligible tabs on each side of `id`, in the owning pane's strip order.
    fn unpinned_neighbors(&self, id: &str) -> (&[String], &[String]) {
        let Some((pane, at)) = self.tab_position(id) else {
            return (&[], &[]);
        };
        pane.unpinned_neighbors_at(at)
    }

    /// Closes the unpinned tabs of the pane of `id` besides `id`, which
    /// becomes active.
    pub fn close_others(&mut self, id: &str) {
        self.close_group(id, true);
    }

    /// Closes the unpinned tabs to the right of `id`, which becomes active.
    pub fn close_right(&mut self, id: &str) {
        self.close_group(id, false);
    }

    fn close_group(&mut self, keep: &str, others: bool) {
        let Some((pane, at)) = self.tab_position(keep) else {
            return;
        };
        let owner = pane.id;
        let (left, right) = pane.unpinned_neighbors_at(at);
        let left = if others { left } else { &[] };
        let left_count = left.len();
        if left_count + right.len() >= 32
            && self
                .pane(owner)
                .is_some_and(|found| std::ptr::eq(found, pane))
        {
            self.activate(owner, keep);
            self.close_unpinned_batch(owner, at, left_count);
        } else {
            let tabs: Vec<_> = left.iter().chain(right).cloned().collect();
            self.activate(owner, keep);
            self.close_tabs(tabs);
        }
    }
}
