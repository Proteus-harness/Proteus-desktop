//! Locking a pane's size: a locked pane keeps its pixels along its split
//! when the window grows or its neighbours close, and is not split further;
//! an unlocked one keeps its share of the room.

use super::layout::TabLayout;
use super::size::{Size, balance};
use super::tree::{Axis, Child, Node, PaneId, needs_room};

impl TabLayout {
    /// Whether `pane` is locked, or `None` when locking means nothing: it
    /// fills the tree alone.
    pub fn pane_locked(&self, pane: PaneId) -> Option<bool> {
        let (children, ix) = self.siblings(pane)?;
        Some(children[ix].is_locked())
    }

    /// Whether `pane` is locked, so nothing splits it.
    pub fn is_locked(&self, pane: PaneId) -> bool {
        self.pane_locked(pane) == Some(true)
    }

    /// Locks or unlocks `pane` at the size it has when the tree is
    /// `width` × `height` with `gap` pixels per divider.
    pub fn lock_pane(&mut self, pane: PaneId, locked: bool, width: f32, height: f32, gap: f32) {
        let Some((parent, ix)) = self.parent_path(pane) else {
            return;
        };
        if let Some(split) = self.root.split_at(&parent)
            && split.children[ix].is_locked() == locked
        {
            return;
        }
        // Only the size along the path affects the lock, not the pane's origin.
        let mut node = self.root_mut();
        let (mut w, mut h) = (width, height);
        for at in parent {
            let Node::Split(split) = node else {
                return;
            };
            let Some(len) = split.lengths(w, h, gap).nth(at) else {
                return;
            };
            match split.axis {
                Axis::Row => w = len,
                Axis::Column => h = len,
            }
            node = &mut split.children[at].node;
        }
        let Node::Split(split) = node else {
            return;
        };
        let lengths: Vec<_> = split.lengths(w, h, gap).collect();
        if locked {
            split.children[ix].size = Size::Fixed(lengths[ix].max(1.));
            // Someone has to take the rest: when no neighbour shares it, the
            // fixed panes beside it give up their pixels.
            if split.children.iter().all(|child| child.size.is_fixed()) {
                for (at, (child, len)) in split.children.iter_mut().zip(&lengths).enumerate() {
                    if at == ix {
                        continue;
                    }
                    child.size = Size::Weight(len.max(1.));
                    if let Node::Pane(neighbour) = &mut child.node {
                        neighbour.locked = false;
                    }
                }
            }
        } else {
            // Weights equal to the current lengths keep everything in place.
            for (at, (child, len)) in split.children.iter_mut().zip(&lengths).enumerate() {
                if at == ix || !child.size.is_fixed() {
                    child.size = Size::Weight(len.max(1.));
                }
            }
        }
        balance(&mut split.children);
        if let Node::Pane(target) = &mut split.children[ix].node {
            target.locked = locked;
        }
        // An empty pane that held the room of a pane now unlocked goes.
        let ids = self.pane_ids();
        self.settle(&ids);
    }

    /// Forgets locks that stopped meaning anything after a change, e.g. of
    /// a pane left alone in the tree.
    pub(super) fn forget_stale_locks(&mut self) {
        fn visit(node: &mut Node, fixed: bool) {
            match node {
                Node::Pane(pane) => pane.locked &= fixed,
                Node::Split(split) => {
                    for child in &mut split.children {
                        visit(&mut child.node, child.size.is_fixed());
                    }
                }
            }
        }
        // Only the immediate split can hold a pane at a fixed size.
        visit(self.root_mut(), false);
    }

    /// Whether `pane` is empty and holds the room of fixed neighbours, some
    /// of them locked, which would grow without it.
    pub fn holds_room(&self, pane: PaneId) -> bool {
        let Some((children, ix)) = self.siblings(pane) else {
            return false;
        };
        matches!(&children[ix].node, Node::Pane(pane) if pane.tabs.is_empty())
            && needs_room(children[..ix].iter().chain(&children[ix + 1..]))
    }

    /// Before `pane` closes, makes sure a neighbour takes its room: when all
    /// of them are fixed, the nearest unlocked one shares the rest from now
    /// on, else the nearest locked one, which loses its lock.
    pub(super) fn hand_room(&mut self, pane: PaneId) {
        let Some((parent, ix)) = self.parent_path(pane) else {
            return;
        };
        let Some(split) = self.root_mut().split_at_mut(&parent) else {
            return;
        };
        let others = || (0..split.children.len()).filter(move |&at| at != ix);
        if others().any(|at| !split.children[at].size.is_fixed()) {
            return;
        }
        let Some(heir) =
            others().min_by_key(|&at| (split.children[at].is_locked(), at.abs_diff(ix)))
        else {
            return;
        };
        let child = &mut split.children[heir];
        child.size = Size::Weight(1.);
        if let Node::Pane(neighbour) = &mut child.node {
            neighbour.locked = false;
        }
    }

    /// The children of the split holding `pane`, and its index among them.
    pub(super) fn siblings(&self, pane: PaneId) -> Option<(&[Child], usize)> {
        // Read-only lock/room checks run during layout. Return the owning
        // split in the same walk instead of allocating a path and revisiting it.
        fn find(node: &Node, pane: PaneId) -> Option<(&[Child], usize)> {
            let Node::Split(split) = node else {
                return None;
            };
            split
                .children
                .iter()
                .enumerate()
                .find_map(|(ix, child)| match &child.node {
                    Node::Pane(found) => {
                        (found.id == pane).then_some((split.children.as_slice(), ix))
                    }
                    Node::Split(_) => find(&child.node, pane),
                })
        }
        find(&self.root, pane)
    }

    fn parent_path(&self, pane: PaneId) -> Option<(Vec<usize>, usize)> {
        let mut path = self.root.path_to(pane)?;
        let ix = path.pop()?;
        Some((path, ix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Edge;

    #[test]
    fn lock_lookup_uses_immediate_children_in_nested_axes() {
        let mut tabs = TabLayout::default();
        for id in ["chat:/one", "chat:/two", "chat:/three", "chat:/four"] {
            tabs.open(id, |_| false);
        }
        tabs.split("chat:/two", PaneId(0), Edge::Right);
        tabs.split("chat:/three", PaneId(1), Edge::Bottom);
        tabs.split("chat:/four", PaneId(2), Edge::Left);
        let locked = tabs.pane_of("chat:/three").unwrap();
        tabs.lock_pane(locked, true, 1600., 1000., 5.);
        let (siblings, at) = tabs.siblings(locked).unwrap();
        assert_eq!(siblings.len(), 2);
        assert!(matches!(&siblings[at].node, Node::Pane(pane) if pane.id == locked));
        assert_eq!(tabs.pane_locked(locked), Some(true));
        assert_eq!(tabs.pane_locked(PaneId(u32::MAX)), None);
        assert_eq!(TabLayout::default().pane_locked(PaneId(0)), None);
        assert_eq!(tabs.validate(), Ok(()));
    }
}
