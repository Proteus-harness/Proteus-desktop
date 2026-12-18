//! How a child of a split claims its room: a share of what fixed children
//! leave, or a fixed number of pixels that resizing the window keeps.

use super::shape::Child;
pub use super::shape::Size;

impl Size {
    pub fn is_valid(self) -> bool {
        let value = match self {
            Size::Weight(value) | Size::Fixed(value) => value,
        };
        value.is_finite() && value > 0.
    }

    pub fn is_fixed(self) -> bool {
        matches!(self, Size::Fixed(_))
    }

    fn weight(self) -> f32 {
        match self {
            Size::Weight(weight) => weight,
            Size::Fixed(_) => 0.,
        }
    }
}

struct ExtentScale {
    fixed_scale: f32,
    rest: f32,
    weights: f32,
}

impl ExtentScale {
    fn new(children: &[Child], total: f32) -> Self {
        let fixed: f32 = children
            .iter()
            .map(|child| match child.size {
                Size::Fixed(px) => px,
                Size::Weight(_) => 0.,
            })
            .sum();
        let fixed_scale = if fixed > total && fixed > 0. {
            total / fixed
        } else {
            1.
        };
        Self {
            fixed_scale,
            rest: (total - fixed).max(0.),
            weights: children.iter().map(|child| child.size.weight()).sum(),
        }
    }

    fn pixels(&self, size: Size) -> f32 {
        match size {
            Size::Fixed(px) => px * self.fixed_scale,
            Size::Weight(weight) => self.rest * weight / self.weights,
        }
    }
}

/// Lengths of `children` along a split `total` pixels long: fixed children
/// get their pixels, shrunk together when they do not fit, and weighted
/// ones share the rest.
pub(super) fn extents(children: &[Child], total: f32) -> impl ExactSizeIterator<Item = f32> {
    let scale = ExtentScale::new(children, total);
    children.iter().map(move |child| scale.pixels(child.size))
}

/// Gives children the lengths `lengths`: fixed children among `changed`
/// take their new pixels, weighted ones weights in proportion to their
/// lengths. Returns `false`, changing nothing, when a length is not usable.
pub(super) fn set_extents(children: &mut [Child], lengths: &[f32], changed: &[usize]) -> bool {
    if children.len() != lengths.len() {
        return false;
    }
    let usable = children
        .iter()
        .zip(lengths)
        .enumerate()
        .all(|(ix, (child, len))| {
            let needed = !child.size.is_fixed() || changed.contains(&ix);
            !needed || (len.is_finite() && *len > 0.)
        });
    if !usable {
        return false;
    }
    for (ix, (child, len)) in children.iter_mut().zip(lengths).enumerate() {
        child.size = match child.size {
            Size::Weight(_) => Size::Weight(*len),
            Size::Fixed(_) if changed.contains(&ix) => Size::Fixed(*len),
            fixed => fixed,
        };
    }
    balance(children);
    true
}

/// Keeps a split resizable with the window: without weighted children the
/// fixed ones turn into weights in proportion to their pixels. Weights are
/// rescaled to average one.
pub(super) fn balance(children: &mut [Child]) {
    if children.iter().all(|child| child.size.is_fixed()) {
        for child in children.iter_mut() {
            if let Size::Fixed(px) = child.size {
                child.size = Size::Weight(px);
            }
        }
    }
    let weighted = children.iter().filter(|c| !c.size.is_fixed()).count();
    let total: f32 = children.iter().map(|child| child.size.weight()).sum();
    for child in children {
        if let Size::Weight(weight) = &mut child.size {
            *weight = *weight * weighted as f32 / total;
        }
    }
}

/// Gives the share of each dropped weighted child (`None`) to its nearest
/// weighted sibling, preferring any earlier one to a later one. The keep
/// predicate only observes which entries survive, not their changing weights.
pub(super) fn hand_over<T>(
    entries: &mut [T],
    keep: impl Fn(usize, &T) -> bool,
    size: impl Fn(&mut T) -> &mut Size,
) {
    // Until reaching the first survivor, every dropped share goes forward.
    // After that, use the previous survivor even if the next one is closer.
    let Some(mut heir) = entries
        .iter_mut()
        .enumerate()
        .position(|(ix, entry)| keep(ix, entry) && !size(entry).is_fixed())
    else {
        return;
    };
    for ix in 0..entries.len() {
        let entry = &mut entries[ix];
        let Size::Weight(share) = *size(entry) else {
            continue;
        };
        if keep(ix, entry) {
            heir = ix;
        } else if let Size::Weight(weight) = size(&mut entries[heir]) {
            *weight += share;
        }
    }
}

/// Children of a split that sized `outer` in its parent of the same axis,
/// sized for the parent. Weighted children of a fixed split become fixed
/// at their current pixels.
pub(super) fn merge(outer: Size, inner: Vec<Child>) -> impl Iterator<Item = Child> {
    enum MergeScale {
        Pixels(ExtentScale),
        Weights { share: f32, weights: f32 },
    }
    let scale = match outer {
        Size::Fixed(px) => MergeScale::Pixels(ExtentScale::new(&inner, px)),
        Size::Weight(share) => MergeScale::Weights {
            share,
            weights: inner.iter().map(|child| child.size.weight()).sum(),
        },
    };
    inner.into_iter().map(move |child| {
        let size = match (&scale, child.size) {
            (_, fixed @ Size::Fixed(_)) => fixed,
            (MergeScale::Weights { share, weights }, Size::Weight(weight)) => {
                Size::Weight(share * weight / weights)
            }
            (MergeScale::Pixels(scale), Size::Weight(_)) => {
                Size::Fixed(scale.pixels(child.size).max(1.))
            }
        };
        Child {
            size,
            node: child.node,
        }
    })
}
