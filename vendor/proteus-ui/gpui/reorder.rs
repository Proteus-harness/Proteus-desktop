//! Motion for insertion previews; use measured slot offsets, never the previous paint.
use crate::primitives::motion;
use gpui_kit::Pixels;
use std::time::{Duration, Instant};

pub(crate) struct Position {
    pub(crate) from: Pixels,
    pub(crate) target: Pixels,
    pub(crate) tween: motion::Tween,
}

/// Animate a visual offset without changing a virtual row's measured slot.
#[derive(Default)]
pub(crate) struct Shift(Option<Position>);

impl Shift {
    pub fn update(&mut self, target: Pixels, now: Instant, animate: bool) -> (Pixels, bool) {
        if !animate {
            self.0 = (target != Pixels::default()).then(|| Position {
                from: target,
                target,
                tween: motion::Tween::start_at(Duration::ZERO, now),
            });
            return (target, false);
        }
        let current = self
            .0
            .as_ref()
            .map_or(Pixels::default(), |shift| shift.sample(now));
        if self
            .0
            .as_ref()
            .map_or(Pixels::default(), |shift| shift.target)
            != target
        {
            self.0 = Some(Position {
                from: current,
                target,
                tween: motion::Tween::start_at(motion::FAST, now),
            });
        }
        (current, current != target)
    }
}

impl Position {
    pub fn sample(&self, now: Instant) -> Pixels {
        let progress = self.tween.linear(now);
        if progress == 1. {
            // Interpolation can round away from a fractional endpoint and keep
            // requesting frames even after the tween has finished.
            return self.target;
        }
        self.from + (self.target - self.from) * motion::ease_enter(progress)
    }
}
