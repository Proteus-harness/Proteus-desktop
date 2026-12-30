//! Common clock. Each client owns its frame scheduler and motion preference.
use std::time::{Duration, Instant};

/// Hover-sized changes: tabs appearing, small toggles.
pub const FAST: Duration = Duration::from_millis(120);
/// Blocks appearing and panes taking their new places.
pub const BASE: Duration = Duration::from_millis(180);
/// Larger content opening: disclosures, screens.
pub const SLOW: Duration = Duration::from_millis(260);

/// A transition started at a moment; samples its progress over time.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    at: Instant,
    duration: Duration,
}

impl Tween {
    pub fn start(duration: Duration) -> Self {
        Self::start_at(duration, Instant::now())
    }

    pub fn start_at(duration: Duration, at: Instant) -> Self {
        Self { at, duration }
    }

    /// Linear progress in `0..=1`.
    pub fn linear(&self, now: Instant) -> f32 {
        let duration = self.duration.as_secs_f32();
        if duration <= 0. {
            return 1.;
        }
        (now.saturating_duration_since(self.at).as_secs_f32() / duration).min(1.)
    }

    pub fn running(&self, now: Instant) -> bool {
        self.age(now) < self.duration
    }

    /// Time since the transition started.
    pub fn age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.at)
    }
}

pub const PERIOD: Duration = Duration::from_millis(1_200);
pub const STEPS: usize = 36;

pub fn wave_lift(phase: Option<f32>, index: usize) -> f32 {
    let Some(phase) = phase else { return 0. };
    (phase * std::f32::consts::TAU - index as f32 * 0.7)
        .sin()
        .max(0.)
}

pub fn ease_enter(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

pub fn destination(open: bool) -> f32 {
    if open { 1. } else { 0. }
}

/// Stationary fade for menus, hover cards and widgets. Disclosures use the
/// same progress for height instead of opacity. Reversing travels only the
/// distance still visible; calculate that duration once, not on every draw.
pub struct Presence {
    open: bool,
    from: f32,
    at: Instant,
    duration_secs: f32,
}

impl Default for Presence {
    fn default() -> Self {
        Self {
            open: false,
            from: 0.,
            at: Instant::now(),
            duration_secs: 0.,
        }
    }
}

impl Presence {
    pub fn transition(open: bool, now: Instant) -> Self {
        Self {
            open,
            from: destination(!open),
            at: now,
            duration_secs: SLOW.as_secs_f32(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn sample(&self, now: Instant) -> f32 {
        let target = destination(self.open);
        if self.duration_secs == 0. {
            return target;
        }
        let elapsed = now.saturating_duration_since(self.at).as_secs_f32();
        self.from + (target - self.from) * ease_enter(elapsed / self.duration_secs)
    }

    pub fn target(&mut self, open: bool, now: Instant) -> bool {
        if self.open == open {
            return false;
        }
        self.from = self.sample(now);
        self.open = open;
        self.at = now;
        self.duration_secs = SLOW
            .mul_f32((destination(open) - self.from).abs())
            .as_secs_f32();
        true
    }

    /// Off snaps permanently. Re-enabling animations must not replay an entrance.
    pub fn progress(&mut self, now: Instant, play: bool) -> f32 {
        if !play {
            self.duration_secs = 0.;
        }
        self.sample(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_menu_and_widget_fade_is_reversible_and_does_not_restart() {
        let start = Instant::now();
        let mut p = Presence::default();
        assert!(p.target(true, start));
        let half = start + SLOW / 2;
        assert_eq!(p.sample(half), 0.875);
        assert!(!p.target(true, half));
        assert!(p.target(false, half));
        assert_eq!(p.sample(half), 0.875);
        assert_eq!(p.sample(half + SLOW.mul_f32(0.875)), 0.);
        assert!(p.target(true, half + SLOW));
        assert_eq!(p.progress(half + SLOW, false), 1.);
        assert_eq!(p.progress(half + SLOW, true), 1.);
    }
}
