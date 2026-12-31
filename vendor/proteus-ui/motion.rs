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

/// Reversible slide of an insertion gap. Each host owns its frame clock.
#[derive(Clone, Copy)]
pub struct SlideState {
    progress: f32,
    at: Option<Instant>,
}

impl SlideState {
    pub fn new(progress: f32) -> Self {
        Self { progress, at: None }
    }

    /// Keep the current position on reversal and stop scheduling frames once
    /// settled. A delayed frame advances along the same wall-clock transition.
    pub fn sample(
        &mut self,
        target: f32,
        duration: Duration,
        now: Instant,
        animate: bool,
    ) -> (f32, bool) {
        if !animate || duration.is_zero() {
            self.progress = target;
        }
        if self.progress == target {
            self.at = None;
            return (target, false);
        }
        let elapsed = self
            .at
            .map_or(0., |at| now.saturating_duration_since(at).as_secs_f32());
        self.at = Some(now);
        let step = elapsed / duration.as_secs_f32();
        self.progress = if target > self.progress {
            (self.progress + step).min(target)
        } else {
            (self.progress - step).max(target)
        };
        let running = self.progress != target;
        if !running {
            self.at = None;
        }
        (
            self.progress * self.progress * (3. - 2. * self.progress),
            running,
        )
    }
}

#[cfg(test)]
mod slide_tests {
    use super::*;

    #[test]
    fn reversal_keeps_the_visible_position_and_resumes_from_it() {
        let now = Instant::now();
        let mut state = SlideState::new(0.);
        assert_eq!(state.sample(1., BASE, now, true), (0., true));
        let opening = state.sample(1., BASE, now + BASE / 4, true).0;
        assert!(opening > 0. && opening < 1.);
        // A new target does not restart at an endpoint in the same frame.
        assert_eq!(state.sample(0., BASE, now + BASE / 4, true).0, opening);
        let closing = state.sample(0., BASE, now + BASE / 2, true).0;
        assert!(closing < opening);
        assert_eq!(state.sample(1., BASE, now + BASE / 2, true).0, closing);
        assert!(state.sample(1., BASE, now + BASE * 3 / 4, true).0 > closing);
    }

    #[test]
    fn completed_transitions_do_not_keep_requesting_frames() {
        let now = Instant::now();
        let mut state = SlideState::new(0.);
        assert_eq!(state.sample(0., BASE, now, true), (0., false));
        state.sample(1., BASE, now, true);
        for frame in 1..=10 {
            state.sample(1., BASE, now + BASE * frame / 4, true);
        }
        assert_eq!(state.sample(1., BASE, now + BASE * 3, true), (1., false));
        assert!(state.at.is_none());
    }

    #[test]
    fn disabling_motion_during_a_transition_settles_without_more_frames() {
        let now = Instant::now();
        let mut state = SlideState::new(0.);
        state.sample(1., BASE, now, true);
        state.sample(1., BASE, now + BASE / 4, true);
        assert_eq!(state.sample(1., BASE, now + BASE / 4, false), (1., false));
        assert_eq!(state.sample(0., BASE, now + BASE / 4, false), (0., false));
        assert!(state.at.is_none());
    }

    #[test]
    fn zero_duration_finishes_in_the_first_frame() {
        let mut state = SlideState::new(0.);
        assert_eq!(
            state.sample(1., Duration::ZERO, Instant::now(), true),
            (1., false)
        );
        assert!(state.at.is_none());
    }

    #[test]
    fn dropped_frames_do_not_extend_the_transition() {
        let now = Instant::now();
        let mut state = SlideState::new(0.);
        assert_eq!(state.sample(1., BASE, now, true), (0., true));
        let (middle, running) = state.sample(1., BASE, now + BASE / 2, true);
        assert!((middle - 0.5).abs() < f32::EPSILON);
        assert!(running);
        assert_eq!(state.sample(1., BASE, now + BASE, true), (1., false));
    }
}
