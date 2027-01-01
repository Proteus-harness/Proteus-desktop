//! All values are logical pixels. Record only the sides covered on this frame.

// Adjacent layout edges can round in opposite directions. A single
// pixel of residual scroll must not produce a 22px gradient.
const TOLERANCE: f32 = 1.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edges {
    pub top: bool,
    pub bottom: bool,
}

impl Edges {
    /// Handles use a negative offset and can transiently overshoot the range.
    pub fn from_scroll(height: f32, content: f32, offset: f32) -> Self {
        let range = content - height;
        if !range.is_finite() || !offset.is_finite() || height <= 0. || range <= TOLERANCE {
            return Self::default();
        }
        let position = (-offset).clamp(0., range);
        Self {
            top: position > TOLERANCE,
            bottom: range - position > TOLERANCE,
        }
    }

    /// A code editor can scroll well beyond the last line. Its scroll range
    /// includes that blank tail even when all the source fits on screen.
    pub fn from_editor(height: f32, line: f32, rows: usize, offset: f32) -> Self {
        if height <= 0. || line <= 0. || rows == 0 || !offset.is_finite() {
            return Self::default();
        }
        let position = (-offset).max(0.);
        Self {
            top: position > TOLERANCE,
            bottom: rows as f32 * line - position > height + TOLERANCE,
        }
    }
}

/// Leave at least the middle half completely clear, including in a narrow
/// status strip or a partially opened pane.
pub fn depth(height: f32, requested: f32) -> f32 {
    (height * 0.25).min(requested).max(0.)
}

/// One moving edge for a whole run of virtual rows. Keep complete rows at
/// their natural height: clipping every child by the same percentage would
/// show a strip of every label at once. At most one row straddles the edge.
#[derive(Clone, Debug)]
pub struct RowReveal {
    pub rows: std::ops::Range<usize>,
    pub edge: f32,
}

impl RowReveal {
    pub fn visible_part(&self, index: usize) -> f32 {
        (self.edge - (index - self.rows.start) as f32).clamp(0., 1.)
    }
}

/// Which measured sibling slot this row fills during a virtual drag. Ranks
/// come from the settled list, so moving the rendered row cannot change the
/// insertion point under the pointer.
pub fn virtual_displacement(
    source: usize,
    target: usize,
    after: bool,
    row: usize,
) -> std::cmp::Ordering {
    let to = insertion(source, target, after);
    if row > source && row <= to {
        std::cmp::Ordering::Less
    } else if row < source && row >= to {
        std::cmp::Ordering::Greater
    } else {
        std::cmp::Ordering::Equal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_fades_follow_the_measured_range_in_both_directions() {
        for (offset, top, bottom) in [
            (25., false, true),
            (0., false, true),
            (-0.5, false, true),
            (-20., true, true),
            (-99.5, true, false),
            (-100., true, false),
            (-120., true, false),
        ] {
            assert_eq!(
                Edges::from_scroll(200., 300., offset),
                Edges { top, bottom }
            );
        }
        for (height, content, offset) in [
            (0., 700., -40.),
            (100., 50., 0.),
            (100., 100.4, -0.2),
            (100., 101., 0.),
            (400., 300., -150.),
            (200., f32::NAN, -120.),
        ] {
            assert_eq!(
                Edges::from_scroll(height, content, offset),
                Edges::default()
            );
        }
    }

    #[test]
    fn scroll_fades_exclude_empty_editor_tail_and_follow_wrapping() {
        assert_eq!(Edges::from_editor(100., 20., 5, 0.), Edges::default());
        assert_eq!(Edges::from_editor(100., 20., 0, -10.), Edges::default());
        let top = Edges {
            top: true,
            bottom: false,
        };
        let both = Edges {
            top: true,
            bottom: true,
        };
        assert_eq!(Edges::from_editor(100., 20., 6, -10.), both);
        assert_eq!(Edges::from_editor(100., 20., 6, -20.), top);
        assert_eq!(Edges::from_editor(100., 20., 6, -70.), top);
        assert_eq!(Edges::from_editor(100., 20., 4, -10.), top);
        assert_eq!(Edges::from_editor(100., 20., 12, -70.), both);
    }

    #[test]
    fn scroll_fade_depth_scales_and_never_covers_the_center() {
        for scale in [0.75, 1., 1.5, 2.] {
            for nominal in [22., 32.] {
                assert_eq!(depth(800., nominal * scale), nominal * scale);
                assert_eq!(depth(48., nominal * scale), 12.);
                assert_eq!(depth(0., nominal * scale), 0.);
            }
        }
    }
}

/// A drop on the top or bottom half of a row names a boundary in the
/// *original* list. The final index accounts for removing the source first.
pub fn insertion(source: usize, target: usize, after: bool) -> usize {
    if target > source {
        target - usize::from(!after)
    } else if target < source {
        target + usize::from(after)
    } else {
        source
    }
}

#[cfg(test)]
mod insertion_tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn all_shifts_land_in_the_slots_used_at_commit_including_adjacent_no_ops() {
        for source in 0..26 {
            for target in 0..26 {
                for after in [false, true] {
                    let mut order: Vec<_> = (0..26).collect();
                    let to = insertion(source, target, after);
                    let moved = order.remove(source);
                    order.insert(to, moved);
                    for (slot, &row) in order.iter().enumerate() {
                        if row != source {
                            let shift = virtual_displacement(source, target, after, row);
                            assert_eq!(shift, slot.cmp(&row));
                            assert_eq!(slot.abs_diff(row), usize::from(shift != Ordering::Equal));
                        }
                    }
                }
            }
        }
    }
}
