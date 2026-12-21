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

    /// Retarget identities without adding a visit. A renamed destination
    /// can equal its neighbour; retain one visit to that destination and
    /// keep the cursor on the same logical visit.
    pub(crate) fn map(&mut self, mut change: impl FnMut(&mut T)) {
        let mut kept = 0;
        let mut cursor = None;
        for from in 0..self.entries.len() {
            change(&mut self.entries[from]);
            if kept == 0 || self.entries[from] != self.entries[kept - 1] {
                if from != kept {
                    self.entries.swap(from, kept);
                }
                kept += 1;
            }
            if self.cursor == Some(from) {
                cursor = Some(kept - 1);
            }
        }
        self.entries.truncate(kept);
        self.cursor = cursor;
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
        let current = &self.entries[self.cursor?];
        let index = indices.find(|&index| {
            let target = &self.entries[index];
            // Skipping a closed tab may expose another visit to the same
            // target. It cannot change what the user sees.
            target != current && available(target)
        })?;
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
    fn closing_the_only_intervening_tab_does_not_add_a_noop_navigation_step() {
        let mut history = History::default();
        for target in ['S', 'A', 'B', 'A', 'Z'] {
            history.visit(target);
        }
        let still_open = |target: &char| *target != 'B';

        assert_eq!(history.back_step(still_open).map(Step::commit), Some('A'));
        assert_eq!(history.back_step(still_open).map(Step::commit), Some('S'));
        assert_eq!(
            history.forward_step(still_open).map(Step::commit),
            Some('A')
        );
        assert_eq!(
            history.forward_step(still_open).map(Step::commit),
            Some('Z')
        );
    }

    #[test]
    fn stepping_with_only_the_current_tab_left_preserves_the_cursor() {
        let mut history = History::default();
        for target in ['A', 'B', 'A', 'Z'] {
            history.visit(target);
        }
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('A'));

        // B was unavailable, then becomes available again. A failed Back
        // must not silently skip over it by moving to the older A.
        assert!(history.back_step(|target| *target != 'B').is_none());
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('B'));
        assert_eq!(history.forward_step(|_| true).map(Step::commit), Some('A'));

        // If B is still available there are two distinct visits to A.
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('B'));
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('A'));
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
    fn alias_collapse_keeps_current_target_and_both_directions() {
        for at in 0..5 {
            let mut history = History::default();
            for target in ['A', 'b', 'B', 'b', 'C'] {
                history.visit(target);
            }
            for _ in at..4 {
                history.back_step(|_| true).unwrap().commit();
            }
            history.map(|target| {
                if *target == 'b' {
                    *target = 'B';
                }
            });
            let cursor = [0usize, 1, 1, 1, 2][at];
            let expected = ['A', 'B', 'C'];
            assert_eq!(history.current(), Some(&expected[cursor]));
            assert_eq!(history.len(), expected.len());
            assert_eq!(
                history.back_step(|_| true).map(|step| *step.target()),
                cursor.checked_sub(1).map(|i| expected[i])
            );
            assert_eq!(
                history.forward_step(|_| true).map(|step| *step.target()),
                expected.get(cursor + 1).copied()
            );
            assert!(!history.visit(expected[cursor]));
        }
    }

    #[test]
    fn retarget_keeps_a_real_return_visit_separated_by_a_different_target() {
        let mut history = History::default();
        for target in ['a', 'B', 'A'] {
            history.visit(target);
        }
        history.map(|target| {
            if *target == 'a' {
                *target = 'A';
            }
        });
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('B'));
        assert_eq!(history.back_step(|_| true).map(Step::commit), Some('A'));
        assert_eq!(history.back_step(|_| true).map(Step::commit), None);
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
