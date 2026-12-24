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

    fn weight(self) -> f64 {
        match self {
            Size::Weight(weight) => f64::from(weight),
            Size::Fixed(_) => 0.,
        }
    }
}

struct ExtentScale {
    fixed_scale: f64,
    rest: f64,
    weights: f64,
}

impl ExtentScale {
    fn new(children: &[Child], total: f32) -> Self {
        // Persisted sizes are finite f32 values individually, not in sum.
        // Keep intermediate geometry wide before rounding final pixels.
        let total = f64::from(total);
        let mut fixed = 0.;
        let mut weights = 0.;
        for child in children {
            match child.size {
                Size::Fixed(px) => fixed += f64::from(px),
                Size::Weight(weight) => weights += f64::from(weight),
            }
        }
        let fixed_scale = if fixed > total && fixed > 0. {
            total / fixed
        } else {
            1.
        };
        Self {
            fixed_scale,
            rest: (total - fixed).max(0.),
            weights,
        }
    }

    fn pixels(&self, size: Size) -> f32 {
        match size {
            Size::Fixed(px) => (f64::from(px) * self.fixed_scale) as f32,
            Size::Weight(weight) => (self.rest * f64::from(weight) / self.weights) as f32,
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
    let total: f64 = children.iter().map(|child| child.size.weight()).sum();
    for child in children {
        if let Size::Weight(weight) = &mut child.size {
            *weight = stored_weight(f64::from(*weight) * weighted as f64 / total);
        }
    }
}

// Keep the persisted f32 representation, including a positive share when
// an otherwise valid ratio is too small to represent exactly.
fn stored_weight(weight: f64) -> f32 {
    let rounded = weight as f32;
    if rounded == 0. && weight > 0. {
        f32::from_bits(1)
    } else {
        rounded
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
        Weights { share: f64, weights: f64 },
    }
    let scale = match outer {
        Size::Fixed(px) => MergeScale::Pixels(ExtentScale::new(&inner, px)),
        Size::Weight(share) => MergeScale::Weights {
            share: f64::from(share),
            weights: inner.iter().map(|child| child.size.weight()).sum(),
        },
    };
    inner.into_iter().map(move |child| {
        let size = match (&scale, child.size) {
            (_, fixed @ Size::Fixed(_)) => fixed,
            (MergeScale::Weights { share, weights }, Size::Weight(weight)) => {
                Size::Weight(stored_weight(share * f64::from(weight) / weights))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Axis, Node, Pane, PaneId, TabLayout, shape::Split};

    fn pane(index: u32, size: Size) -> Child {
        let mut pane = Pane::new(PaneId(index));
        let tab = format!("tab-{index}");
        pane.tabs.push(tab.clone());
        pane.active = Some(tab);
        Child {
            size,
            node: Node::Pane(pane),
        }
    }

    #[test]
    fn closing_a_pane_keeps_extreme_saved_weight_ratios_valid() {
        for (weights, expected) in [
            ([f32::MAX, f32::MAX], [150., 150.]),
            ([f32::MAX, f32::from_bits(1)], [300., 0.]),
        ] {
            let mut layout = TabLayout {
                root: Node::Split(Split {
                    axis: Axis::Row,
                    children: vec![
                        pane(0, Size::Weight(weights[0])),
                        pane(1, Size::Weight(weights[1])),
                        pane(2, Size::Fixed(20.)),
                    ],
                })
                .into(),
                next_id: 3,
                ..TabLayout::default()
            };
            layout.validate().unwrap();
            layout.close("tab-2");
            layout
                .validate()
                .expect("closing keeps the retained split valid");
            let widths: Vec<_> = layout
                .rects_in(300., 200.)
                .into_iter()
                .map(|(_, rect)| rect.w)
                .collect();
            assert_eq!(widths.len(), expected.len());
            for (width, target) in widths.into_iter().zip(expected) {
                assert!((width - target).abs() < 0.001, "{width} vs {target}");
            }
        }
    }

    #[test]
    fn closing_a_nested_pane_flattens_large_weights_without_losing_a_column() {
        let merge = Child {
            size: Size::Weight(1.),
            node: Node::Split(Split {
                axis: Axis::Row,
                children: vec![pane(0, Size::Weight(3.)), pane(1, Size::Weight(1.))],
            }),
        };
        let nested = Child {
            size: Size::Weight(f32::MAX),
            node: Node::Split(Split {
                axis: Axis::Column,
                children: vec![merge, pane(2, Size::Fixed(20.))],
            }),
        };
        let mut layout = TabLayout {
            root: Node::Split(Split {
                axis: Axis::Row,
                children: vec![nested, pane(3, Size::Weight(f32::MAX))],
            })
            .into(),
            next_id: 4,
            ..TabLayout::default()
        };
        layout.validate().unwrap();
        layout.close("tab-2");
        layout
            .validate()
            .expect("flattening keeps the saved shares valid");
        let widths: Vec<_> = layout
            .rects_in(300., 200.)
            .into_iter()
            .map(|(_, rect)| rect.w)
            .collect();
        assert_eq!(widths, [112.5, 37.5, 150.]);
    }

    #[test]
    fn finite_saved_split_sizes_fill_the_available_pane_strip() {
        for (sizes, expected) in [
            (
                [
                    Size::Weight(f32::MAX),
                    Size::Weight(f32::MAX),
                    Size::Fixed(20.),
                ],
                [140., 140., 20.],
            ),
            (
                [
                    Size::Fixed(f32::MAX),
                    Size::Fixed(f32::MAX),
                    Size::Weight(1.),
                ],
                [150., 150., 0.],
            ),
        ] {
            let children = sizes
                .into_iter()
                .enumerate()
                .map(|(index, size)| {
                    let mut pane = Pane::new(PaneId(index as u32));
                    let tab = format!("tab-{index}");
                    pane.tabs.push(tab.clone());
                    pane.active = Some(tab);
                    Child {
                        size,
                        node: Node::Pane(pane),
                    }
                })
                .collect();
            let layout = TabLayout {
                root: Node::Split(Split {
                    axis: Axis::Row,
                    children,
                })
                .into(),
                next_id: 3,
                ..TabLayout::default()
            };
            layout.validate().expect("finite, valid persisted sizes");
            let widths: Vec<_> = layout
                .rects_in(300., 200.)
                .into_iter()
                .map(|(_, rect)| rect.w)
                .collect();
            assert_eq!(widths, expected);
        }
    }
}
