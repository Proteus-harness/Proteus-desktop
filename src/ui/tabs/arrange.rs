//! Live rearranging while a tab is dragged: the tab moves into the strip it
//! hovers, where it would land, and its old place closes up behind it. Over
//! a pane's content or away from every strip it goes back to its place.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;

use crate::tabs::{Pane, PaneId};
use crate::ui::prefs;

/// How far above and below a strip the pointer still counts as over it.
const REACH_Y: Pixels = px(8.);

/// Where the dragged tab would land: a pane and an index among its other
/// tabs.
#[derive(Clone, Copy, Default, PartialEq)]
enum Target {
    #[default]
    Home,
    At(PaneId, usize),
}

#[derive(Default)]
struct Arrange {
    dragging: Option<String>,
    /// Bumped whenever a drag starts or ends, so the strips are drawn afresh
    /// instead of gliding between the dragged and the settled layout.
    generation: u64,
    target: Target,
    /// Last drawn bounds of every tab, for hit testing and the gap width.
    bounds: HashMap<String, Bounds<Pixels>>,
    centers_revision: u64,
}

/// Shared by the strips of one workspace, never by two system windows.
#[derive(Clone, Default)]
pub(in crate::ui) struct TabArrangement(Rc<RefCell<Arrange>>);

impl TabArrangement {
    pub(super) fn forget(&self, id: &str) {
        self.update(|state| {
            if state.bounds.remove(id).is_some() {
                state.centers_revision = state.centers_revision.wrapping_add(1);
            }
        });
    }

    fn update<R>(&self, f: impl FnOnce(&mut Arrange) -> R) -> R {
        f(&mut self.0.borrow_mut())
    }
}

/// How one strip is drawn this frame.
pub(super) struct Frame {
    /// Gap among the other tabs of this strip that stays open.
    pub open_gap: Option<usize>,
    pub generation: u64,
    /// Width of the dragged tab, the room a gap opens to.
    pub gap_width: Pixels,
}

pub(super) fn frame(
    arrangement: &TabArrangement,
    pane: &Pane,
    dragging: Option<&str>,
    cx: &App,
) -> Frame {
    arrangement.update(|state| {
        if state.dragging.as_deref() != dragging {
            if dragging.is_none() && !state.bounds.is_empty() {
                state.bounds.clear();
                state.centers_revision = state.centers_revision.wrapping_add(1);
            }
            state.dragging = dragging.map(str::to_owned);
            state.generation += 1;
            state.target = Target::Home;
        }
        let open_gap = match state.target {
            Target::At(at, index) if at == pane.id => Some(index),
            Target::At(..) => None,
            Target::Home => dragging.and_then(|id| pane.tabs.iter().position(|tab| tab == id)),
        };
        let gap_width = dragging
            .and_then(|id| state.bounds.get(id))
            .map_or(px(120. * prefs::scale(cx)), |bounds| bounds.size.width);
        Frame {
            open_gap,
            generation: state.generation,
            gap_width,
        }
    })
}

pub(super) fn record(arrangement: &TabArrangement, id: &str, bounds: Bounds<Pixels>) {
    arrangement.update(|state| {
        let changed = match state.bounds.get_mut(id) {
            Some(known) => {
                let changed = known.center().x != bounds.center().x;
                *known = bounds;
                changed
            }
            None => {
                state.bounds.insert(id.to_owned(), bounds);
                true
            }
        };
        if changed {
            state.centers_revision = state.centers_revision.wrapping_add(1);
        }
    });
}

/// One callback's pane and dragged tab are immutable snapshots. While the
/// pointer stays between the same measured centers, the drop slot is known.
#[derive(Default)]
pub(super) struct Hover(Cell<Option<(u64, Option<Hit>)>>);

impl Hover {
    pub(super) fn update(
        &self,
        arrangement: &TabArrangement,
        pane: &Pane,
        dragged: (&str, bool),
        strip: Bounds<Pixels>,
        position: Point<Pixels>,
        window: &mut Window,
    ) {
        let reach = strip.extend(Edges {
            top: REACH_Y,
            bottom: REACH_Y,
            ..Default::default()
        });
        arrangement.update(|state| {
            let next = if reach.contains(&position) {
                Target::At(pane.id, self.index(state, pane, dragged, position.x))
            } else {
                match state.target {
                    Target::At(at, _) if at == pane.id => Target::Home,
                    _ => return,
                }
            };
            if state.target != next {
                state.target = next;
                window.refresh();
            }
        });
    }

    fn index(&self, state: &Arrange, pane: &Pane, dragged: (&str, bool), x: Pixels) -> usize {
        // Tiny strips and non-finite coordinates use the direct calculation.
        if pane.tabs.len() < 16 || !x.as_f32().is_finite() {
            return scan_slot::<false>(pane, dragged, &state.bounds, x).index;
        }
        if let Some((revision, hit)) = self.0.get() {
            if revision != state.centers_revision {
                // Moving centers may invalidate every pointer event during
                // an animation. Use a direct scan until the next stable move.
                self.0.set(Some((state.centers_revision, None)));
                return scan_slot::<false>(pane, dragged, &state.bounds, x).index;
            }
            if let Some(hit) = hit
                && hit.left < x
                && x <= hit.right
            {
                return hit.index;
            }
        }
        let hit = scan_slot::<true>(pane, dragged, &state.bounds, x);
        self.0.set(Some((state.centers_revision, Some(hit))));
        hit.index
    }
}

/// The tab a drop on the strip of `pane` lands in front of: `Some(None)`
/// for the end of its group, `None` when the drag is not over this strip.
pub(super) fn drop_before(
    arrangement: &TabArrangement,
    pane: &Pane,
    dragging: &str,
) -> Option<Option<String>> {
    let index = match arrangement.0.borrow().target {
        Target::At(at, index) if at == pane.id => index,
        _ => return None,
    };
    Some(others(pane, dragging).nth(index).cloned())
}

/// The tabs of `pane` other than the dragged one, in order.
fn others<'a>(pane: &'a Pane, dragging: &'a str) -> impl Iterator<Item = &'a String> {
    pane.tabs.iter().filter(move |tab| tab.as_str() != dragging)
}

#[derive(Clone, Copy)]
struct Hit {
    index: usize,
    left: Pixels,
    right: Pixels,
}

/// Count passed centers and the pinned boundary among the same siblings.
/// A center exactly at the pointer is not counted: the interval is (left, right].
#[inline]
fn scan_slot<const HOLD_INTERVAL: bool>(
    pane: &Pane,
    (dragging, pinned): (&str, bool),
    bounds: &HashMap<String, Bounds<Pixels>>,
    x: Pixels,
) -> Hit {
    let mut passed = 0;
    let mut pinned_others = 0;
    let mut left = px(f32::NEG_INFINITY);
    let mut right = px(f32::INFINITY);
    for (ix, tab) in pane.tabs.iter().enumerate() {
        if tab == dragging {
            continue;
        }
        pinned_others += usize::from(ix < pane.pinned);
        if let Some(center) = bounds.get(tab).map(|bounds| bounds.center().x) {
            if center < x {
                passed += 1;
                if HOLD_INTERVAL && left < center {
                    left = center;
                }
            } else if HOLD_INTERVAL && center < right {
                right = center;
            }
        }
    }
    let index = if pinned {
        passed.min(pinned_others)
    } else {
        passed.max(pinned_others)
    };
    Hit { index, left, right }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insertion_index(
        pane: &Pane,
        dragging: &str,
        pinned: bool,
        bounds: &HashMap<String, Bounds<Pixels>>,
        x: Pixels,
    ) -> usize {
        scan_slot::<false>(pane, (dragging, pinned), bounds, x).index
    }

    #[::core::prelude::v1::test]
    fn slot_interval_updates_when_a_center_moves_or_disappears() {
        let arrangement = TabArrangement::default();
        let mut pane = Pane::new(PaneId(7));
        pane.tabs = (0..32).map(|i| format!("tab-{i}")).collect();
        pane.pinned = 3;
        let at = |center: f32| Bounds::new(point(px(center - 10.), px(0.)), size(px(20.), px(5.)));
        for (i, id) in pane.tabs.iter().enumerate() {
            if i != 4 {
                record(&arrangement, id, at(i as f32 * 20.));
            }
        }
        let hover = Hover::default();
        let index =
            |x| arrangement.update(|state| hover.index(state, &pane, ("tab-3", false), px(x)));
        assert_eq!(index(120.), 4);
        let Some((revision, Some(hit))) = hover.0.get() else {
            panic!("missing measured range")
        };
        assert_eq!((hit.left, hit.right), (px(100.), px(120.)));
        assert_eq!(index(101.), 4);
        record(&arrangement, "tab-6", at(120.));
        assert_eq!(arrangement.0.borrow().centers_revision, revision);
        assert_eq!(index(121.), 5);
        record(&arrangement, "tab-4", at(119.));
        assert_eq!(index(120.), 5);
        arrangement.forget("tab-5");
        assert_eq!(index(120.), 4);
        record(&arrangement, "tab-6", at(110.));
        assert_eq!(index(120.), 5);
        assert_eq!(
            index(f32::NAN),
            arrangement.update(|state| {
                insertion_index(&pane, "tab-3", false, &state.bounds, px(f32::NAN))
            })
        );
    }

    #[::core::prelude::v1::test]
    fn unmeasured_tabs_still_define_the_dragged_tabs_group() {
        let mut pane = Pane::new(PaneId(9));
        pane.tabs = ["a", "b", "c", "d"].map(str::to_owned).into();
        pane.pinned = 2;
        let bounds = HashMap::from([(
            "d".into(),
            Bounds::new(point(px(0.), px(0.)), size(px(20.), px(12.))),
        )]);
        // Dragging from another pane: even missing pinned bounds hold two places.
        assert_eq!(
            insertion_index(&pane, "foreign", false, &bounds, px(10.)),
            2
        );
        // A hit exactly at the center is not past it; a pinned sibling is skipped.
        assert_eq!(insertion_index(&pane, "a", true, &bounds, px(10.)), 0);
        assert_eq!(insertion_index(&pane, "a", true, &bounds, px(11.)), 1);
    }

    #[::core::prelude::v1::test]
    fn another_windows_frame_keeps_the_first_windows_target_and_geometry() {
        let app = ::gpui::TestAppContext::single();
        let first = TabArrangement::default();
        let second = TabArrangement::default();
        let mut pane = Pane::new(PaneId(0));
        pane.tabs = vec!["a".into(), "b".into(), "c".into()];
        record(
            &first,
            "a",
            Bounds::new(point(px(10.), px(20.)), size(px(80.), px(24.))),
        );
        first.update(|state| {
            state.dragging = Some("a".into());
            state.target = Target::At(pane.id, 1);
        });
        record(
            &second,
            "a",
            Bounds::new(point(px(400.), px(90.)), size(px(160.), px(24.))),
        );
        app.update(|cx| {
            prefs::init_in_memory(cx);
            frame(&second, &pane, None, cx);
        });
        assert_eq!(drop_before(&first, &pane, "a"), Some(Some("c".into())));
        assert_eq!(first.0.borrow().bounds["a"].size.width, px(80.));
        assert!(drop_before(&second, &pane, "a").is_none());
    }
}
