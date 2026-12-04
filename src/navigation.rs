//! Bounded, headless navigation history shared by tabs and Settings pages.

/// Maximum number of navigation targets retained for one window.
pub(crate) const HISTORY_LIMIT: usize = 128;

#[derive(Debug)]
pub(crate) struct History<T: Clone + PartialEq> {
    entries: Vec<T>,
    cursor: Option<usize>,
}

/// An available history entry. Dropping the step leaves the cursor unchanged.
pub(crate) struct Step<'a, T: Clone + PartialEq> {
    history: &'a mut History<T>,
    index: usize,
}

impl<T: Clone + PartialEq> Step<'_, T> {
    pub(crate) fn target(&self) -> &T {
        &self.history.entries[self.index]
    }

    pub(crate) fn commit(self) -> T {
        self.history.cursor = Some(self.index);
        self.target().clone()
    }
}

impl<T: Clone + PartialEq> Default for History<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            cursor: None,
        }
    }
}

impl<T: Clone + PartialEq> History<T> {
    /// Record a target. Visiting the current target is a no-op; other visits
    /// branch from the cursor and discard the old forward path.
    pub(crate) fn visit(&mut self, target: T) -> bool {
        if self.cursor.and_then(|cursor| self.entries.get(cursor)) == Some(&target) {
            return false;
        }

        if let Some(cursor) = self.cursor {
            self.entries.truncate(cursor + 1);
        }
        self.entries.push(target);
        if self.entries.len() > HISTORY_LIMIT {
            self.entries.remove(0);
        }
        self.cursor = Some(self.entries.len() - 1);
        true
    }

    /// Retarget identities without adding a visit or moving the cursor.
    pub(crate) fn map(&mut self, mut change: impl FnMut(&mut T)) {
        for entry in &mut self.entries {
            change(entry);
        }
    }

    /// Stage the nearest available target before the current one.
    pub(crate) fn back_step(&mut self, available: impl FnMut(&T) -> bool) -> Option<Step<'_, T>> {
        self.step((0..self.cursor?).rev(), available)
    }

    /// Stage the nearest available target after the current one.
    pub(crate) fn forward_step(
        &mut self,
        available: impl FnMut(&T) -> bool,
    ) -> Option<Step<'_, T>> {
        self.step(self.cursor? + 1..self.entries.len(), available)
    }

    fn step(
        &mut self,
        mut indices: impl Iterator<Item = usize>,
        mut available: impl FnMut(&T) -> bool,
    ) -> Option<Step<'_, T>> {
        let index = indices.find(|&index| available(&self.entries[index]))?;
        Some(Step {
            history: self,
            index,
        })
    }

    #[cfg(test)]
    fn current(&self) -> Option<&T> {
        self.cursor.and_then(|cursor| self.entries.get(cursor))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::{HISTORY_LIMIT, History, Step};

    #[test]
    fn traverses_back_back_forward() {
        let mut history = History::default();
        for target in ['A', 'B', 'C'] {
            history.visit(target);
        }

        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('B'));
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('A'));
        assert_eq!(history.forward_step(|_| true).map(Step::commit), Some('B'));
        assert_eq!(history.current(), Some(&'B'));
    }

    #[test]
    fn a_visit_after_back_branches_and_discards_forward_history() {
        let mut history = History::default();
        for target in ['A', 'B', 'C'] {
            history.visit(target);
        }

        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('B'));
        assert!(history.visit('D'));
        assert_eq!(history.forward_step(|_| true).map(Step::commit), None);
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('B'));
    }

    #[test]
    fn visiting_current_target_keeps_forward_history() {
        let mut history = History::default();
        for target in ['A', 'B', 'C'] {
            history.visit(target);
        }

        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('B'));
        assert!(!history.visit('B'));
        assert_eq!(history.forward_step(|_| true).map(Step::commit), Some('C'));
    }

    #[test]
    fn unavailable_targets_are_skipped_and_failed_traversal_keeps_cursor() {
        let mut history = History::default();
        for target in ['A', 'B', 'C', 'D'] {
            history.visit(target);
        }

        assert_eq!(
            history.back_step(|target| *target != 'C').map(Step::commit),
            Some('B')
        );
        assert_eq!(
            history
                .forward_step(|target| *target != 'C')
                .map(Step::commit),
            Some('D')
        );
        assert_eq!(history.current(), Some(&'D'));
        assert_eq!(history.back_step(|_| false).map(Step::commit), None);
        assert_eq!(history.current(), Some(&'D'));
    }

    #[test]
    fn inspecting_a_step_preserves_cursor_and_does_not_skip_to_another_target() {
        let mut history = History::default();
        for target in ['A', 'B', 'C', 'D'] {
            history.visit(target);
        }
        let mut inspected = Vec::new();
        {
            let step = history
                .back_step(|&target| {
                    inspected.push(target);
                    target != 'C'
                })
                .unwrap();
            assert_eq!(step.target(), &'B');
        }
        assert_eq!(inspected, ['C', 'B']);
        assert_eq!(history.current(), Some(&'D'));
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('C'));
        assert_eq!(history.forward_step(|_| true).unwrap().target(), &'D');
        assert_eq!(history.current(), Some(&'C'));
        assert_eq!(history.forward_step(|_| true).map(Step::commit), Some('D'));
    }

    #[test]
    fn history_does_not_exceed_its_capacity() {
        let mut history = History::default();
        for target in 0..HISTORY_LIMIT + 2 {
            history.visit(target);
        }

        assert_eq!(history.len(), HISTORY_LIMIT);
        assert_eq!(history.current(), Some(&(HISTORY_LIMIT + 1)));
        for _ in 1..HISTORY_LIMIT {
            assert!(history.back_step(|_| true).map(Step::commit).is_some());
        }
        assert_eq!(history.current(), Some(&2));
        assert_eq!(history.back_step(|_| true).map(Step::commit), None);
    }
}
