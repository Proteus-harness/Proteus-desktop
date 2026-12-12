//! The chat routes middle-button velocity through its history window.
use std::time::Instant;

use gpui_kit::*;

use super::{ChatScroller, StartupFill};
use crate::ui::wheel::middle::Owner;
pub(super) use crate::ui::wheel::middle::{Arrow, MiddleScroll, boundary, indicator};

impl ChatScroller {
    pub(super) fn begin_middle(
        &mut self,
        origin: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.startup_fill = StartupFill::Done;
        self.wheel.clear();
        self.hold = None;
        self.start_hold(origin, window, cx);
    }
    pub(super) fn stop_middle(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.middle.stop() {
            return false;
        }
        self.wheel.clear();
        cx.notify();
        true
    }

    pub(super) fn move_middle(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        if self.middle.origin().is_none() {
            return false;
        }
        if self.middle.moved(event.position.y, event.pressed_button) {
            if self.middle.origin().is_none() {
                self.wheel.clear();
            }
            cx.notify();
        }
        true
    }

    pub(super) fn step_middle(
        &mut self,
        now: Instant,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.middle.origin().is_none() {
            return false;
        }
        let Some(distance) = self.middle.step(now, focused) else {
            self.wheel.clear();
            cx.notify();
            return false;
        };
        // Held scrolling asks for a velocity, not a queue of wheel notches.
        // A late page must not replay time spent waiting for it, especially
        // after crossing the origin or returning to the neutral zone.
        self.wheel.discard_pending();
        if distance != px(0.)
            && let Some(true) = self.user_scroll(point(px(0.), -distance))
        {
            cx.emit(super::HistorySeekCanceled);
        }
        true
    }
}

impl Owner for ChatScroller {
    fn middle(&self) -> &MiddleScroll {
        &self.middle
    }
    fn middle_mut(&mut self) -> &mut MiddleScroll {
        &mut self.middle
    }
    fn stop_middle(&mut self, cx: &mut Context<Self>) -> bool {
        ChatScroller::stop_middle(self, cx)
    }
    fn move_middle(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        ChatScroller::move_middle(self, event, cx)
    }
}

pub(super) fn next_frame(state: Entity<ChatScroller>, window: &mut Window) {
    window.on_next_frame(move |_, cx| {
        state.update(cx, |state, cx| {
            if state.middle.origin().is_some() {
                cx.notify();
            }
        });
    });
}
