//! Remember which open disclosures were rendered inside each parent.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Paths {
    rendering: Cell<bool>,
    branch: RefCell<Vec<String>>,
    open_paths: RefCell<HashMap<String, Vec<String>>>,
}

impl Paths {
    pub(super) fn render<T>(&self, build: impl FnOnce() -> T) -> T {
        self.rendering.set(true);
        let result = build();
        self.rendering.set(false);
        result
    }

    pub(super) fn nested<T>(&self, key: &str, build: impl FnOnce() -> T) -> T {
        self.branch.borrow_mut().push(key.to_owned());
        let result = build();
        self.branch.borrow_mut().pop();
        result
    }

    pub(super) fn record(&self, key: &str) {
        if !self.rendering.get() {
            return;
        }
        let branch = self.branch.borrow();
        let mut paths = self.open_paths.borrow_mut();
        if branch.is_empty() {
            paths.remove(key);
        } else if paths.get(key) != Some(&*branch) {
            paths.insert(key.to_owned(), branch.clone());
        }
    }

    pub(super) fn retain_open(&mut self, open: &HashSet<String>) {
        self.open_paths
            .get_mut()
            .retain(|key, _| open.contains(key));
    }

    /// Reset on reopening so the parent can animate closed at its old height.
    pub(super) fn reset(&mut self, parent: &str, open: &mut HashSet<String>) {
        self.open_paths.get_mut().retain(|key, branch| {
            if branch.iter().any(|ancestor| ancestor == parent) {
                open.remove(key);
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopening_a_parent_keeps_open_disclosures_outside_its_branch() {
        let mut paths = Paths::default();
        let mut open: HashSet<String> = ["parent", "child", "nested-editor", "parent:other"]
            .map(str::to_owned)
            .into_iter()
            .collect();
        paths.render(|| {
            paths.nested("parent", || {
                paths.record("child");
                paths.nested("child", || paths.record("nested-editor"));
            });
            paths.record("parent:other");
        });
        // An editor preparation read outside layout must not redefine ancestry.
        paths.record("nested-editor");
        open.remove("parent");
        paths.retain_open(&open);
        assert!(open.contains("child") && open.contains("nested-editor"));

        paths.reset("parent", &mut open);

        assert_eq!(open, HashSet::from(["parent:other".to_owned()]));
    }
}
