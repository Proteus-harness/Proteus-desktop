//! The tree of areas: panes with tabs, and splits that share their space
//! between children.

pub use super::shape::{Axis, Child, Node, PaneId, Split};
use super::shape::{Pane, Size};
use super::size;

/// Side of a pane: where a new pane appears, or where to look for a
/// neighbor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub fn axis(self) -> Axis {
        match self {
            Edge::Left | Edge::Right => Axis::Row,
            Edge::Top | Edge::Bottom => Axis::Column,
        }
    }

    /// Whether the side comes first along its axis.
    fn leading(self) -> bool {
        matches!(self, Edge::Left | Edge::Top)
    }
}

impl Child {
    pub(super) fn is_locked(&self) -> bool {
        self.size.is_fixed() && matches!(&self.node, Node::Pane(pane) if pane.locked)
    }

    fn weighted(node: Node) -> Self {
        Self {
            size: Size::Weight(1.),
            node,
        }
    }
}

/// A vacant pane is only needed when all remaining neighbours are fixed
/// and at least one of them is locked. A nested split is not a pane lock.
pub(super) fn needs_room<'a>(siblings: impl IntoIterator<Item = &'a Child>) -> bool {
    let mut locked = false;
    for child in siblings {
        if !child.size.is_fixed() {
            return false;
        }
        locked = locked || child.is_locked();
    }
    locked
}

impl Node {
    /// Panes in reading order: left to right, top to bottom.
    pub fn panes(&self) -> Vec<&Pane> {
        let mut panes = Vec::new();
        self.for_each_pane(&mut |pane| panes.push(pane));
        panes
    }

    /// First pane in reading order, for the identity of an emptied subtree.
    fn first_pane_id(&self) -> PaneId {
        self.find_pane(&|_| true).expect("subtree has a pane").id
    }

    pub(super) fn for_each_pane<'a>(&'a self, visit: &mut impl FnMut(&'a Pane)) {
        self.find_map_pane::<()>(&mut |pane| {
            visit(pane);
            None
        });
    }

    /// The first matching pane in reading order, without collecting the rest.
    pub(super) fn find_pane(&self, matches: &impl Fn(&Pane) -> bool) -> Option<&Pane> {
        self.find_map_pane(&mut |pane| matches(pane).then_some(pane))
    }

    pub(super) fn find_map_pane<'a, R>(
        &'a self,
        visit: &mut impl FnMut(&'a Pane) -> Option<R>,
    ) -> Option<R> {
        self.find_map_sized_pane(None, &mut |pane, _| visit(pane))
    }

    /// The size belongs to the immediate child, not to any enclosing split.
    pub(super) fn find_map_sized_pane<'a, R>(
        &'a self,
        size: Option<&'a Size>,
        visit: &mut impl FnMut(&'a Pane, Option<&'a Size>) -> Option<R>,
    ) -> Option<R> {
        match self {
            Node::Pane(pane) => visit(pane, size),
            Node::Split(split) => split
                .children
                .iter()
                .find_map(|child| child.node.find_map_sized_pane(Some(&child.size), visit)),
        }
    }

    pub(super) fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.find_map_pane_mut(&mut |pane| (pane.id == id).then_some(pane))
    }

    pub(super) fn find_map_pane_mut<'a, R>(
        &'a mut self,
        visit: &mut impl FnMut(&'a mut Pane) -> Option<R>,
    ) -> Option<R> {
        match self {
            Node::Pane(pane) => visit(pane),
            Node::Split(split) => split
                .children
                .iter_mut()
                .find_map(|child| child.node.find_map_pane_mut(visit)),
        }
    }

    /// Mutate every pane once in reading order without materializing IDs.
    pub(super) fn for_each_pane_mut(&mut self, visit: &mut impl FnMut(&mut Pane)) {
        self.find_map_pane_mut::<()>(&mut |pane| {
            visit(pane);
            None
        });
    }

    /// Child indices from this node down to a pane.
    pub(super) fn path_to(&self, id: PaneId) -> Option<Vec<usize>> {
        match self {
            Node::Pane(pane) => (pane.id == id).then(Vec::new),
            Node::Split(split) => split.children.iter().enumerate().find_map(|(ix, child)| {
                let mut path = child.node.path_to(id)?;
                path.insert(0, ix);
                Some(path)
            }),
        }
    }

    fn node_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        match path.split_first() {
            None => Some(self),
            Some((&ix, rest)) => match self {
                Node::Split(split) => split.children.get_mut(ix)?.node.node_mut(rest),
                Node::Pane(_) => None,
            },
        }
    }

    pub fn split_at(&self, path: &[usize]) -> Option<&Split> {
        let mut node = self;
        for &ix in path {
            match node {
                Node::Split(split) => node = &split.children.get(ix)?.node,
                Node::Pane(_) => return None,
            }
        }
        match node {
            Node::Split(split) => Some(split),
            Node::Pane(_) => None,
        }
    }

    pub(super) fn split_at_mut(&mut self, path: &[usize]) -> Option<&mut Split> {
        match self.node_mut(path)? {
            Node::Split(split) => Some(split),
            Node::Pane(_) => None,
        }
    }

    /// Fewest panes that line up along `axis` inside this node; each needs
    /// its minimum size.
    pub(super) fn min_panes(&self, axis: Axis) -> usize {
        match self {
            Node::Pane(_) => 1,
            Node::Split(split) => {
                let counts = split
                    .children
                    .iter()
                    .map(|child| child.node.min_panes(axis));
                if split.axis == axis {
                    counts.sum()
                } else {
                    counts.max().unwrap_or(1)
                }
            }
        }
    }

    /// Places `pane` at `edge` of the pane `target`. A weighted target
    /// gives it half of its share; next to a fixed one it shares the room
    /// of the weighted siblings.
    pub(super) fn insert_beside(&mut self, target: PaneId, edge: Edge, pane: Pane) -> bool {
        let Some(path) = self.path_to(target) else {
            return false;
        };
        let axis = edge.axis();
        if let Some((&ix, parent)) = path.split_last()
            && let Some(split) = self.split_at_mut(parent)
            && split.axis == axis
        {
            let child = &mut split.children[ix];
            let size = match &mut child.size {
                Size::Weight(weight) => {
                    *weight /= 2.;
                    Size::Weight(*weight)
                }
                Size::Fixed(_) => Size::Weight(1.),
            };
            let at = if edge.leading() { ix } else { ix + 1 };
            let node = Node::Pane(pane);
            split.children.insert(at, Child { size, node });
            return true;
        }
        let slot = self.node_mut(&path).expect("pane is in the tree");
        let old = std::mem::replace(slot, Node::Pane(Pane::new(target)));
        let mut children = vec![old, Node::Pane(pane)];
        if edge.leading() {
            children.reverse();
        }
        *slot = Node::Split(Split {
            axis,
            children: children.into_iter().map(Child::weighted).collect(),
        });
        true
    }

    /// Drops empty panes besides `keep`, collapses splits with one child and
    /// merges a split into its parent of the same axis; sizes of each split
    /// are balanced. A weighted child that empties beside only fixed
    /// siblings, some of them locked, leaves an empty pane holding its room,
    /// so that they keep their pixels. A tree left without panes keeps its
    /// first one, empty.
    pub(super) fn normalize(&mut self, keep: Option<PaneId>) {
        let first = self.first_pane_id();
        let tree = std::mem::replace(self, Node::Pane(Pane::new(first)));
        if let (_, Some(tree)) = tree.normalized(keep) {
            *self = tree;
        }
    }

    // Carry the original first pane even when this subtree disappears.
    fn normalized(self, keep: Option<PaneId>) -> (PaneId, Option<Node>) {
        let split = match self {
            Node::Pane(pane) => {
                let id = pane.id;
                let node = (!pane.tabs.is_empty() || Some(id) == keep).then_some(Node::Pane(pane));
                return (id, node);
            }
            Node::Split(split) => split,
        };
        let axis = split.axis;
        let mut first = None;
        let mut vacated = None;
        let mut entries: Vec<(Size, Option<Node>)> = Vec::with_capacity(split.children.len());
        for (ix, child) in split.children.into_iter().enumerate() {
            let (id, node) = child.node.normalized(keep);
            first.get_or_insert(id);
            if node.is_none() && !child.size.is_fixed() && vacated.is_none() {
                vacated = Some((ix, child.size, id));
            }
            entries.push((child.size, node));
        }
        let first = first.expect("subtree has a pane");
        size::hand_over(
            &mut entries,
            |_, entry| entry.1.is_some(),
            |entry| &mut entry.0,
        );
        let mut children = Vec::with_capacity(entries.len());
        let mut slot = 0;
        for (ix, (size, node)) in entries.into_iter().enumerate() {
            if vacated.is_some_and(|(at, ..)| at == ix) {
                slot = children.len();
            }
            match node {
                None => {}
                Some(Node::Split(inner)) if inner.axis == axis => {
                    children.extend(size::merge(size, inner.children));
                }
                Some(node) => children.push(Child { size, node }),
            }
        }
        if let Some((_, size, id)) = vacated
            && needs_room(&children)
        {
            let node = Node::Pane(Pane::new(id));
            children.insert(slot, Child { size, node });
        }
        let mut children = reconcile_empty(children, keep);
        let normalized = match children.len() {
            0 => None,
            1 => children.pop().map(|child| child.node),
            _ => {
                size::balance(&mut children);
                Some(Node::Split(Split { axis, children }))
            }
        };
        (first, normalized)
    }

    /// Checks the shape of a split: enough children, usable sizes with at
    /// least one weighted child, no child split of the same axis.
    pub(super) fn validate(&self) -> Result<(), String> {
        let Node::Split(split) = self else {
            return Ok(());
        };
        if split.children.len() < 2 {
            return Err("a split needs at least two children".into());
        }
        if split.children.iter().all(|child| child.size.is_fixed()) {
            return Err("a split has no weighted child".into());
        }
        for child in &split.children {
            if !child.size.is_valid() {
                return Err(format!("size {:?} must be positive", child.size));
            }
            match &child.node {
                Node::Split(inner) if inner.axis == split.axis => {
                    return Err("a split holds a split of the same axis".into());
                }
                node => node.validate()?,
            }
        }
        Ok(())
    }
}

/// A child holder may have acquired new siblings when its wrapper collapsed
/// and merged above. Decide every removal against these final siblings before
/// handing shares over, so a removed holder cannot receive another's share.
fn reconcile_empty(mut children: Vec<Child>, keep: Option<PaneId>) -> Vec<Child> {
    let empty = |child: &Child| matches!(&child.node, Node::Pane(pane) if pane.tabs.is_empty() && Some(pane.id) != keep);
    let room = if needs_room(children.iter().filter(|child| !empty(child))) {
        children
            .iter()
            .position(|child| empty(child) && !child.size.is_fixed())
    } else {
        None
    };
    let survives = |ix, child: &Child| !empty(child) || Some(ix) == room;
    if !children
        .iter()
        .enumerate()
        .all(|(ix, child)| survives(ix, child))
    {
        size::hand_over(&mut children, survives, |child| &mut child.size);
        let mut ix = 0;
        children.retain(|child| {
            let keep = survives(ix, child);
            ix += 1;
            keep
        });
    }
    children
}
