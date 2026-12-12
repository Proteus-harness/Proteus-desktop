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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Layout {
    #[default]
    Waiting,
    Ready,
    /// Rows retained across an edge splice still have one measured step.
    /// New rows at either end have no native geometry yet.
    Spliced,
    /// Index of the retained reading anchor after adding older rows.
    Prepended(usize),
}

impl Layout {
    pub(super) fn spliced(self) -> bool {
        matches!(self, Self::Spliced | Self::Prepended(_))
    }
}

#[derive(Default)]
pub(super) struct WheelScroll {
    pub(super) layout: Rc<Cell<Layout>>,
    remaining: Pixels,
    pub(super) last_step: Pixels,
    /// Available room before the last step, excluding an unmeasured splice.
    pub(super) last_room: Option<Pixels>,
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

    pub(super) fn layout_ready(&self) -> bool {
        self.layout.get() != Layout::Waiting
    }

    /// Only accelerate upward bursts with over four ordinary steps queued.
    /// GPUI backfills from the old visible anchor with fresh row heights.
    /// Keep the entering strip within the overdraw and the last clean viewport.
    pub(super) fn step(
        &mut self,
        list: &ListState,
        overdraw: Pixels,
        viewport_room: Pixels,
        boundary: Option<Boundary>,
    ) -> bool {
        let share = if self.remaining < px(0.) {
            if boundary.as_ref().is_some_and(|edge| edge.has_more) {
                // Leave the ordinary lead time as a page approaches.
                overdraw / 2.
            } else {
                (-self.remaining / 4.).floor()
            }
        } else {
            self.remaining / 2.
        };
        let limit = share.min(viewport_room).min(overdraw).max(overdraw / 2.);
        self.step_with_limit(list, limit, boundary, false)
    }

    /// At a stopped head the previous visible row is still a known edge.
    /// GPUI's reverse fill walks every inserted row from that edge and
    /// measures it before committing the offset. Only velocity samples can
    /// use this: a short page must not discard any queued wheel distance.
    pub(super) fn step_held(
        &mut self,
        list: &ListState,
        overdraw: Pixels,
        boundary: Option<Boundary>,
    ) -> bool {
        let backfill = self.remaining < px(0.)
            && boundary.as_ref().is_some_and(|edge| edge.room == px(0.))
            && matches!(self.layout.get(), Layout::Prepended(anchor)
                if anchor > 0 && anchor < list.item_count().saturating_sub(1)
                    && list.logical_scroll_top().item_ix == anchor);
        self.step_with_limit(list, overdraw, boundary, backfill)
    }

    fn step_with_limit(
        &mut self,
        list: &ListState,
        limit: Pixels,
        boundary: Option<Boundary>,
        backfill: bool,
    ) -> bool {
        self.last_step = px(0.);
        self.last_room = None;
        if self.remaining != px(0.) && self.layout_ready() {
            let mut distance = self.remaining.clamp(-limit, limit);
            let spliced = self.layout.get().spliced();
            // Input can arrive or reverse between a page splice and this
            // frame. Only now do we know how much retained room is needed.
            if spliced && !backfill && boundary.as_ref().is_none_or(|edge| edge.room <= px(0.)) {
                self.invalidate();
                return true;
            }
            if !spliced {
                self.last_room = boundary.as_ref().map(|edge| edge.room);
            }
            let hit = boundary.filter(|edge| !backfill && distance.abs() >= edge.room);
            if let Some(edge) = &hit {
                // A splice can turn the old leading header into a hidden
                // member. Spend its remaining pixels now, before layout
                // clamps the old offset to zero. The new page must wait.
                distance = distance.clamp(-edge.room, edge.room);
                if !spliced && !edge.has_more {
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
            if !spliced && hit.is_some() {
                return false;
            }
        }
        self.remaining != px(0.)
    }

    pub(super) fn invalidate(&mut self) {
        self.layout.set(Layout::Waiting);
    }

    /// A held button samples current speed each frame. Replacing its previous
    /// sample must neither spend nor grant a layout's one measured step.
    pub(super) fn discard_pending(&mut self) {
        self.remaining = px(0.);
        self.last_step = px(0.);
        self.last_room = None;
        self.replaying = false;
    }

    pub(super) fn clear(&mut self) {
        self.discard_pending();
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::{Boundary, Layout, WheelScroll};
    use gpui_kit::{ListAlignment, ListOffset, ListState, px};

    #[test]
    fn dropping_a_held_sample_preserves_the_current_layout_credit() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        for ready in [
            Layout::Waiting,
            Layout::Ready,
            Layout::Spliced,
            Layout::Prepended(50),
        ] {
            let mut wheel = WheelScroll::default();
            wheel.layout.set(Layout::Ready);
            wheel.push(px(-600.));
            assert!(wheel.step(&list, px(400.), px(0.), None));
            wheel.layout.set(ready);
            wheel.discard_pending();
            assert_eq!(wheel.pending(), px(0.));
            assert_eq!(wheel.last_step, px(0.));
            assert!(!wheel.replaying);
            assert_eq!(wheel.layout.get(), ready);
        }
    }

    #[test]
    fn upward_acceleration_requires_a_large_queue_and_a_clean_viewport() {
        let list =
            ListState::new(1000, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        for (input, room, step) in [
            (11.25, 600., 11.25),
            (180., 600., 180.),
            (800., 600., 200.),
            (1200., 600., 300.),
            (2400., 340., 340.),
            (2400., 600., 400.),
            (2400., 0., 200.),
        ] {
            let mut wheel = WheelScroll::default();
            list.scroll_to(ListOffset {
                item_ix: 500,
                offset_in_item: px(7.),
            });
            wheel.layout.set(Layout::Ready);
            wheel.push(px(input));
            wheel.step(&list, px(400.), px(room), None);
            assert_eq!(wheel.last_step, px(-step));
            assert_eq!(wheel.pending(), px(step - input));
            let before_layout = list.logical_scroll_top();
            wheel.step(&list, px(400.), px(room), None);
            assert_eq!(list.logical_scroll_top(), before_layout);
            assert_eq!(wheel.pending(), px(step - input));
            wheel.push(px(-12.5));
            wheel.layout.set(Layout::Ready);
            assert!(!wheel.step(&list, px(400.), px(room), None));
            assert_eq!(wheel.last_step, px(12.5));
        }
    }

    #[test]
    fn a_spliced_page_cannot_spend_unknown_pixels_or_drop_the_rest_at_the_last_page() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let mut wheel = WheelScroll::default();
        list.scroll_to(ListOffset {
            item_ix: 10,
            offset_in_item: px(0.),
        });
        let edge = |room| {
            Some(Boundary {
                room,
                has_more: false,
            })
        };
        wheel.layout.set(Layout::Spliced);
        wheel.push(px(600.));
        assert!(wheel.step(&list, px(400.), px(0.), edge(px(0.))));
        assert_eq!(wheel.pending(), px(-600.));
        assert_eq!(list.logical_scroll_top().item_ix, 10);
        wheel.layout.set(Layout::Spliced);
        assert!(wheel.step(&list, px(400.), px(0.), edge(px(150.))));
        assert_eq!(wheel.pending(), px(-450.));
        assert_eq!(list.logical_scroll_top().item_ix, 2);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(10.));
    }

    #[test]
    fn reversing_a_moving_burst_applies_the_new_direction_on_the_next_layout() {
        let list =
            ListState::new(100, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let mut wheel = WheelScroll::default();
        wheel.layout.set(Layout::Ready);
        wheel.push(px(-1800.));
        assert!(wheel.step(&list, px(400.), px(400.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 20);
        wheel.push(px(180.));
        wheel.layout.set(Layout::Ready);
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
            wheel.layout.set(Layout::Ready);
            wheel.push(px(-600. * direction));
            let page = |room| {
                Some(Boundary {
                    room,
                    has_more: true,
                })
            };
            assert!(!wheel.step(&list, px(400.), px(0.), page(px(40.))));
            assert_eq!(wheel.pending(), px(560. * direction));
            wheel.layout.set(Layout::Ready);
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
        wheel.layout.set(Layout::Ready);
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
        wheel.layout.set(Layout::Ready);
        for _ in 0..3 {
            wheel.push(px(-180.));
        }
        assert_eq!(list.logical_scroll_top().item_ix, 0);
        assert!(wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 10);
        assert!(wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 10);
        wheel.layout.set(Layout::Ready);
        assert!(wheel.step(&list, px(400.), px(0.), None));
        wheel.layout.set(Layout::Ready);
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
        wheel.layout.set(Layout::Ready);
        wheel.push(px(-600.));
        wheel.push(px(600.));
        assert!(!wheel.step(&list, px(400.), px(0.), None));
        assert_eq!(list.logical_scroll_top().offset_in_item, px(7.));
        wheel.push(px(-600.));
        wheel.clear();
        wheel.layout.set(Layout::Ready);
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
        wheel.layout.set(Layout::Ready);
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
        wheel.layout.set(Layout::Ready);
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
        wheel.layout.set(Layout::Ready);
        wheel.push(px(-3600.));
        assert!(wheel.step(&list, px(400.), px(340.), None));
        assert_eq!(list.logical_scroll_top().item_ix, 417);
        for _ in 0..11 {
            wheel.layout.set(Layout::Ready);
            if !wheel.step(&list, px(400.), px(340.), None) {
                break;
            }
        }
        let top = list.logical_scroll_top();
        assert_eq!(top.item_ix, 580);
        assert_eq!(top.offset_in_item, start.offset_in_item);
    }
}
