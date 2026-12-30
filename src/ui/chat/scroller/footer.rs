//! Local status is real list content, while anchor retention is only a
//! minimum height. Neither changes persisted row indexes or history counts.

use gpui_kit::*;

use super::{ChatScroller, EDGE, SETTLED};
use crate::ui::wheel::fades::Edges;

#[derive(Clone, Default, PartialEq, Eq)]
pub(in crate::ui::chat) struct FooterState {
    pub thinking: bool,
    pub reserve_stamp: bool,
    /// A local result waiting for its system row, or a slow cancellation.
    pub turn_note: Option<usize>,
    // Queue text can change without a transcript splice or a new message ID.
    // Delivery can also hide a row before a new pending revision arrives.
    pub queue: Option<(String, u64, usize, bool, bool)>,
    /// Receipt text and images are immutable for an id.
    pub receipt: Option<String>,
}

impl FooterState {
    pub(super) fn visible(&self) -> bool {
        self.turn_note.is_some()
            || self.thinking
            || self.reserve_stamp
            || self.receipt.is_some()
            || self.queue.is_some()
    }
}

impl ChatScroller {
    /// Read the current anchor after list layout. Earlier pages count even
    /// when the first resident item sits exactly at the viewport's top.
    /// The lower edge shares the jump button's test: a retained floor or a
    /// reading gap by itself must never cover the final line.
    pub(super) fn scroll_fades(&self) -> Edges {
        let anchor = self.list.logical_scroll_top();
        Edges {
            top: self.row_count() > 0
                && (self.scrollbar.document_start() > 0
                    || anchor.item_ix > 0
                    || anchor.offset_in_item > EDGE + SETTLED),
            bottom: self.scrolled_up(),
        }
    }

    pub(super) fn set_reading_gap(&mut self, gap: Pixels) -> bool {
        if self.reading_gap == gap {
            return false;
        }
        self.reading_gap = gap;
        self.wheel.invalidate();
        self.remeasure_tail();
        self.last_offset = None;
        self.dirty = true;
        true
    }

    /// Blank room shares the tail's minimum with real status content. It
    /// never warrants a jump button by itself, even before exact row bounds
    /// are available during a history seek or the first layout.
    pub(super) fn trailing_blank(&self) -> Pixels {
        let status = if self.footer.visible() {
            self.footer_height
        } else {
            px(0.)
        };
        self.footer_min_height().max(status + self.reading_gap) - status
    }

    /// The pending watch can publish removal before the delivery event.
    /// Keep only the measured space, not a stale bubble or actionable buttons.
    /// A tail splice consumes it; deletion or a lost event must not leave a gap.
    pub(in crate::ui::chat) fn begin_queue_handoff(&mut self, cx: &mut Context<Self>) {
        if !self.following
            || self.archived
            || self.footer.queue.is_none()
            || self.footer_height <= SETTLED
            || self.queue_handoff.is_some()
        {
            return;
        }
        let height = self.footer_height + self.reading_gap;
        let timeout = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(crate::ui::motion::BASE)
                .await;
            this.update(cx, |state, cx| {
                state.finish_queue_handoff();
                cx.notify();
            })
            .ok();
        });
        self.queue_handoff = Some((height, timeout));
    }

    pub(super) fn finish_queue_handoff(&mut self) {
        if self.queue_handoff.take().is_some() {
            self.remeasure_tail();
            self.last_offset = None;
            self.dirty = true;
        }
    }

    pub(super) fn footer_min_height(&self) -> Pixels {
        let height = self.tail.height();
        self.queue_handoff
            .as_ref()
            .map_or(height, |(held, _)| height.max(*held))
    }

    pub(super) fn update_footer(&mut self, footer: FooterState) -> bool {
        if self.footer == footer {
            return false;
        }
        // Removing status below a paused reader must not make native list
        // layout clamp their position toward the new, shorter end.
        if !self.following && self.footer.visible() {
            self.tail.hold(self.footer_height + self.reading_gap);
        }
        self.footer = footer;
        self.wheel.invalidate();
        self.remeasure_tail();
        self.dirty = true;
        true
    }

    pub(super) fn measure_footer(&mut self, height: Pixels) -> bool {
        // The retained tail is a minimum on the same row, not empty room
        // added after the footer. A freshly measured footer can consume that
        // entire minimum even when its own height has not changed. Clearing
        // it changes no row geometry, so no list mutation is needed during
        // prepaint; it only releases the guard against resuming following.
        let consumed_floor = height + self.reading_gap >= self.tail.height() && self.tail.clear();
        let resized = (self.footer_height - height).abs() > SETTLED;
        if !resized && !consumed_floor {
            return false;
        }
        self.footer_height = height;
        // A receipt being replaced by its canonical row can shorten the
        // footer. Its layout adjustment is not an upward wheel gesture.
        if resized {
            self.last_offset = None;
        }
        self.dirty = true;
        true
    }
}
