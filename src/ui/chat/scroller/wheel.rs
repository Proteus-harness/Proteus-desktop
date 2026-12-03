//! Keep wheel movement inside the pixels measured by the previous layout.
//!
//! Like Zed's virtual list, GPUI gives brand new rows zero height until their
//! first measurement. A wheel burst past the overdraw can therefore skip a
//! whole unmeasured page. Replay the requested pixels between real layouts.
use std::{cell::Cell, rc::Rc};

use gpui_kit::{ListState, Pixels, px};

#[derive(Default)]
pub(super) struct WheelScroll {
    pub(super) layout_ready: Rc<Cell<bool>>,
    remaining: Pixels,
}

impl WheelScroll {
    /// Accumulate wheel input without changing the list until the next frame.
    pub(super) fn push(&mut self, delta: Pixels) {
        self.remaining -= delta;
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
    ) -> bool {
        if self.remaining != px(0.) && self.layout_ready.replace(false) {
            let normal = overdraw / 2.;
            let forward = (self.remaining / 2.)
                .min(forward_room)
                .min(overdraw)
                .max(normal);
            let distance = self.remaining.clamp(-normal, forward);
            self.remaining -= distance;
            list.scroll_by(distance);
        }
        self.remaining != px(0.)
    }

    pub(super) fn invalidate(&mut self) {
        self.layout_ready.set(false);
    }

    pub(super) fn clear(&mut self) {
        self.remaining = px(0.);
        self.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::WheelScroll;
    use gpui_kit::{ListAlignment, ListOffset, ListState, px};

    #[test]
    fn a_burst_preserves_every_pixel_but_waits_for_layout_between_steps() {
        let list =
            ListState::new(1000, ListAlignment::Top, px(400.)).with_uniform_item_height(px(20.));
        let mut wheel = WheelScroll::default();
        wheel.painted.set(Some(list.logical_scroll_top()));
        for _ in 0..3 {
            // The native handler already moved before the parent's handler.
            list.scroll_by(px(180.));
            wheel.push(px(-180.), &list);
        }
        assert_eq!(list.logical_scroll_top().item_ix, 0);
        assert!(wheel.step(&list, px(400.), px(0.)));
        assert_eq!(list.logical_scroll_top().item_ix, 10);
        assert!(wheel.step(&list, px(400.), px(0.)));
        assert_eq!(list.logical_scroll_top().item_ix, 10);
        wheel.painted.set(Some(list.logical_scroll_top()));
        assert!(wheel.step(&list, px(400.), px(0.)));
        wheel.painted.set(Some(list.logical_scroll_top()));
        assert!(!wheel.step(&list, px(400.), px(0.)));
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
        wheel.painted.set(Some(list.logical_scroll_top()));
        wheel.push(px(-600.), &list);
        wheel.push(px(600.), &list);
        assert!(!wheel.step(&list, px(400.), px(0.)));
        assert_eq!(list.logical_scroll_top().offset_in_item, px(7.));
        wheel.push(px(-600.), &list);
        wheel.clear(&list);
        wheel.painted.set(Some(list.logical_scroll_top()));
        assert!(!wheel.step(&list, px(400.), px(0.)));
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
        wheel.painted.set(Some(list.logical_scroll_top()));
        wheel.push(px(-600.), &list);
        // Newly prepended rows really have zero height until their layout.
        // The native list preserves the old row, now at resident index 70.
        list.splice(0..0, 50);
        list.remeasure();
        wheel.invalidate(&list);
        // Native input during the page/layout gap must not consume those
        // zero-height rows either. It joins the same pending pixel request.
        list.scroll_by(px(180.));
        wheel.push(px(-180.), &list);
        assert!(wheel.step(&list, px(400.), px(0.)));
        assert_eq!(list.logical_scroll_top().item_ix, 70);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(7.));
        wheel.painted.set(Some(list.logical_scroll_top()));
        assert!(wheel.step(&list, px(400.), px(0.)));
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
        wheel.painted.set(Some(start));
        wheel.push(px(-3600.), &list);
        assert!(wheel.step(&list, px(400.), px(340.)));
        assert_eq!(list.logical_scroll_top().item_ix, 417);
        for _ in 0..11 {
            wheel.painted.set(Some(list.logical_scroll_top()));
            if !wheel.step(&list, px(400.), px(340.)) {
                break;
            }
        }
        let top = list.logical_scroll_top();
        assert_eq!(top.item_ix, 580);
        assert_eq!(top.offset_in_item, start.offset_in_item);
    }
}
