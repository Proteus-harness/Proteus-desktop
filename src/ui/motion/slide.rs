//! A reveal that eases itself open or shut, so a row or a column can part
//! smoothly where something is about to land.

use std::time::{Duration, Instant};

use gpui_kit::*;

use super::{Collapse, FAST};
use crate::primitives::motion::SlideState;

/// Shows its child at full width (or height, when vertical) when `open`,
/// gliding there from where the previous frames left it. The first frame
/// shows the requested state at once.
#[derive(IntoElement)]
pub(in crate::ui) struct Slide {
    id: ElementId,
    open: bool,
    child: AnyElement,
    vertical: bool,
}

impl Slide {
    pub(in crate::ui) fn new(
        id: impl Into<ElementId>,
        open: bool,
        child: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            open,
            child: child.into_any_element(),
            vertical: false,
        }
    }

    pub(in crate::ui) fn vertical(mut self, vertical: bool) -> Self {
        self.vertical = vertical;
        self
    }
}

impl RenderOnce for Slide {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let eased = glide(self.id.clone(), self.open, FAST, window, cx);
        Collapse::new(self.id, eased, self.child).vertical(self.vertical)
    }
}

/// Eased share (0..=1) of an opening that glides toward `open` across
/// frames over `duration`; the first frame under `id` returns the requested
/// state at once.
pub(in crate::ui) fn glide(
    id: ElementId,
    open: bool,
    duration: Duration,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    progress(id, open, duration, super::moves(cx), window, cx)
}

/// Reversible opacity progress. Reduced motion keeps this fade, while disabled
/// animations or the system reduce-motion flag settle immediately. The first
/// frame under `id` shows the requested state, just like `glide`.
pub(in crate::ui) fn blend(
    id: ElementId,
    open: bool,
    duration: Duration,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    progress(id, open, duration, super::plays(cx), window, cx)
}

fn progress(
    id: ElementId,
    open: bool,
    duration: Duration,
    enabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let target = if open { 1. } else { 0. };
    let state = window.use_keyed_state(id, cx, |_, _| SlideState::new(target));
    let animate = enabled && !cx.reduce_motion();
    let now = Instant::now();
    let (progress, running) =
        state.update(cx, |state, _| state.sample(target, duration, now, animate));
    if running {
        window.request_animation_frame();
    }
    progress
}
