//! Keep wheel movement inside the pixels measured by the previous layout.
//!
//! Like Zed's virtual list, GPUI gives brand new rows zero height until their
//! first measurement. A wheel burst past the overdraw can therefore skip a
//! whole unmeasured page. Replay the requested pixels between real layouts.
use std::{cell::Cell, rc::Rc};

use gpui_kit::{ListState, Pixels, px};

pub(super) struct Boundary {
    pub room: Pixels,
    pub has_more: bool,
}

#[derive(Default)]
pub(super) struct WheelScroll {
    pub(super) layout_ready: Rc<Cell<bool>>,
    remaining: Pixels,
    pub(super) last_step: Pixels,
    replaying: bool,
}

impl WheelScroll {
    /// Accumulate requested pixels without moving the list before the next frame.
    pub(super) fn push(&mut self, delta: Pixels) {
        // Before any frame has used the input, opposing deltas can cancel.
        // Afterward even a small reversal takes over from the entire burst,
        // including movement parked at an unloaded page.
        if self.replaying
            && ((delta > px(0.) && self.remaining > px(0.))
                || (delta < px(0.) && self.remaining < px(0.)))
        {
            self.remaining = px(0.);
            self.replaying = false;
        }
        self.remaining -= delta;
    }

    pub(super) fn pending(&self) -> Pixels {
        self.remaining
    }

    /// At most one step per layout. Toward newer rows, a large burst may
    /// move farther if its next anchor is still inside the painted viewport.
    /// Toward older rows, overdraw alone does not prove that the heights
    /// ahead of the current anchor have settled yet.
    pub(super) fn step(
        &mut self,
        list: &ListState,
        overdraw: Pixels,
        forward_room: Pixels,
        boundary: Option<Boundary>,
    ) -> bool {
        self.last_step = px(0.);
        if self.remaining != px(0.) && self.layout_ready.get() {
            let normal = overdraw / 2.;
            let forward = (self.remaining / 2.)
                .min(forward_room)
                .min(overdraw)
                .max(normal);
            let mut distance = self.remaining.clamp(-normal, forward);
            let hit = boundary.filter(|edge| distance.abs() >= edge.room);
            if let Some(edge) = &hit {
                distance = distance.clamp(-edge.room, edge.room);
                if !edge.has_more {
                    // A hard document end must not spend the next several
                    // frames replaying an overshoot against the same row.
                    self.remaining = distance;
                }
            }
            self.remaining -= distance;
            self.last_step = distance;
            self.replaying = self.remaining != px(0.);
            if distance != px(0.) {
                self.invalidate();
                list.scroll_by_anchored(distance);
            }
            // An actual offset change is drawn by the caller. If we hit
            // the loaded edge, wait for a splice to supply more pixels.
            if hit.is_some() {
                return false;
            }
        }
        self.remaining != px(0.)
    }

    pub(super) fn invalidate(&mut self) {
        self.layout_ready.set(false);
    }

    pub(super) fn clear(&mut self) {
        self.remaining = px(0.);
        self.last_step = px(0.);
        self.replaying = false;
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::{Boundary, WheelScroll};
    use gpui_kit::{ListAlignment, ListOffset, ListState, px};

    #[test]
    fn reversing_a_moving_burst_applies_the_new_direction_on_the_next_layout() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let mut wheel = WheelScroll::default();
        wheel.layout_ready.set(true);
        wheel.push(px(-1800.));
        assert!(wheel.step(&list, px(400.), px(400.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 20);
        wheel.push(px(180.));
        wheel.layout_ready.set(true);
        assert!(!wheel.step(&list, px(400.), px(400.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 11);
        assert_eq!(wheel.pending(), px(0.));
    }

    #[test]
    fn loading_edge_parks_only_unspent_motion_and_allows_an_immediate_reversal() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let mut wheel = WheelScroll::default();
        for direction in [-1., 1.] {
            list.scroll_to(ListOffset {
                item_ix: 40,
                offset_in_item: px(0.),
            });
            wheel.layout_ready.set(true);
            wheel.push(px(-600. * direction));
            let page = |room| {
                Some(Boundary {
                    room,
                    has_more: true,
                })
            };
            assert!(!wheel.step(&list, px(400.), px(0.), page(px(40.))));
            assert_eq!(wheel.pending(), px(560. * direction));
            wheel.layout_ready.set(true);
            for _ in 0..3 {
                assert!(!wheel.step(&list, px(400.), px(0.), page(px(0.))));
            }
            assert_eq!(wheel.pending(), px(560. * direction));
            wheel.push(px(40. * direction));
            assert!(!wheel.step(&list, px(400.), px(0.), None));
            assert_eq!(list.logical_scroll_top().item_ix, 40);
        }
    }

    #[test]
    fn overshoot_at_a_real_end_drops_the_unused_burst() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let mut wheel = WheelScroll::default();
        list.scroll_to(ListOffset {
            item_ix: 1,
            offset_in_item: px(10.),
        });
        wheel.layout_ready.set(true);
        wheel.push(px(12000.));
        let edge = Boundary {
            room: px(30.),
            has_more: false,
        };
        assert!(!wheel.step(&list, px(400.), px(0.), Some(edge)));
        assert_eq!(wheel.pending(), px(0.));
        assert_eq!(list.logical_scroll_top().item_ix, 0);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(0.));
    }

    #[test]
    fn a_burst_preserves_every_pixel_but_waits_for_layout_between_steps() {
        let list =
            ListState::new(1000, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let mut wheel = WheelScroll::default();
        wheel.layout_ready.set(true);
        for _ in 0..3 {
            wheel.push(px(-180.));
        }
        assert_eq!(list.logical_scroll_top().item_ix, 0);
        assert!(wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 10);
        assert!(wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 10);
        wheel.layout_ready.set(true);
        assert!(wheel.step(&list, px(400.), px(0.), None));
        wheel.layout_ready.set(true);
        assert!(!wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 27);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(0.));
    }

    #[test]
    fn opposite_input_cancels_queued_motion_and_a_seek_discards_it() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        list.scroll_to(ListOffset {
            item_ix: 20,
            offset_in_item: px(7.),
        });
        let mut wheel = WheelScroll::default();
        wheel.layout_ready.set(true);
        wheel.push(px(-600.));
        wheel.push(px(600.));
        assert!(!wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().offset_in_item, px(7.));
        wheel.push(px(-600.));
        wheel.clear();
        wheel.layout_ready.set(true);
        assert!(!wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 20);
    }

    #[test]
    fn page_insertion_and_remeasurement_wait_for_a_fresh_layout_anchor() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        list.scroll_to(ListOffset {
            item_ix: 20,
            offset_in_item: px(7.),
        });
        let mut wheel = WheelScroll::default();
        wheel.layout_ready.set(true);
        wheel.push(px(-600.));
        // Newly prepended rows really have zero height until their layout.
        // The native list preserves the old row, now at resident index 70.
        list.splice(0..0, 50);
        list.remeasure();
        wheel.invalidate();
        // Input during the page/layout gap joins the pending pixels. It
        // cannot scroll across the new zero-height rows before layout.
        wheel.push(px(-180.));
        assert!(wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 70);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(7.));
        wheel.layout_ready.set(true);
        assert!(wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 80);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(7.));
    }

    #[test]
    fn large_forward_input_uses_painted_room_without_changing_the_destination() {
        let list =
            ListState::new(1000, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let start = ListOffset {
            item_ix: 400,
            offset_in_item: px(7.),
        };
        list.scroll_to(start);
        let mut wheel = WheelScroll::default();
        wheel.layout_ready.set(true);
        wheel.push(px(-3600.));
        assert!(wheel.step(&list, px(400.), px(340.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 417);
        for _ in 0..11 {
            wheel.layout_ready.set(true);
            if !wheel.step(&list, px(400.), px(340.), None) {
                break;
            }
        }
        let top = list.logical_scroll_top();
        assert_eq!(top.item_ix, 580);
        assert_eq!(top.offset_in_item, start.offset_in_item);
    }
}
