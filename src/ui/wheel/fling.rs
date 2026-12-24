//! Touchpad inertia starts when fingers lift. Platforms that report precise
//! deltas without an end event use a short pause as a fallback.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::FrameOwner;

/// Silence after which the fingers count as lifted: a few missed touchpad
/// reports, which come every 7-12 ms while the fingers move.
const PAUSE: Duration = Duration::from_millis(30);
/// Usual interval between touchpad reports; closer ones were bunched on the
/// way to the window and are spread over it.
const REPORT: Duration = Duration::from_millis(8);
/// How fast the speed estimate follows the fingers. The last ~20 ms weigh
/// most, so fingers that slow down before lifting leave no glide.
const FOLLOW_SECONDS: f32 = 0.012;
/// Slower gestures stop where the fingers left them.
const MIN_SPEED: f32 = 500.;
const MAX_SPEED: f32 = 8000.;
const STOP_SPEED: f32 = 40.;
/// Time constant of the friction: the speed shrinks by ~63% per τ, and a
/// glide covers about speed × τ.
const FRICTION_SECONDS: f32 = 0.4;

#[derive(Default, PartialEq)]
enum State {
    #[default]
    Idle,
    /// Fingers move; wait for release, or a pause when the source has no phase.
    Tracking {
        explicit_end: bool,
    },
    Gliding,
}

#[derive(Default)]
struct Fling {
    frame: FrameOwner,
    state: State,
    last_report: Option<Instant>,
    motion_reports: usize,
    position: Point<Pixels>,
    modifiers: Modifiers,
    /// Pixels per second: of the fingers while tracking, of the glide after.
    velocity: Point<f32>,
    last_frame: Option<Instant>,
    /// A frame callback is scheduled; `stop` alone does not cancel it.
    looping: bool,
}

thread_local! {
    static FLING: RefCell<Fling> = RefCell::default();
}

/// Records one step of a touchpad gesture; a glide in progress stops.
pub(super) fn track(
    position: Point<Pixels>,
    delta: Point<Pixels>,
    modifiers: Modifiers,
    explicit_end: bool,
    window: &mut Window,
) {
    let now = Instant::now();
    let start = FLING.with_borrow_mut(|fling| {
        if let Some(frame) = fling.frame.rebind(window) {
            *fling = Fling {
                frame,
                ..Default::default()
            };
        }
        sample_motion(fling, delta, explicit_end, now);
        fling.position = position;
        fling.modifiers = modifiers;
        !explicit_end && !std::mem::replace(&mut fling.looping, true)
    });
    if start {
        let generation = FLING.with_borrow(|fling| fling.frame.generation);
        window.on_next_frame(move |window, cx| tick(window, cx, generation));
    }
}

fn sample_motion(fling: &mut Fling, delta: Point<Pixels>, explicit_end: bool, now: Instant) {
    let since = fling
        .last_report
        .filter(|_| matches!(fling.state, State::Tracking { .. }))
        .map(|last| now.duration_since(last))
        // The same inferred release deadline applies to motion arriving
        // before a delayed frame callback has observed the quiet gap.
        .filter(|elapsed| explicit_end || *elapsed < PAUSE);
    // Stationary reports still damp the velocity estimate, but do not
    // supply evidence of movement for the minimum two-sample gesture.
    let moved = usize::from(delta.x != px(0.) || delta.y != px(0.));
    let dt = since.unwrap_or(REPORT).max(REPORT).as_secs_f32();
    let speed = point(f32::from(delta.x) / dt, f32::from(delta.y) / dt);
    if since.is_some() {
        let follow = 1. - (-dt / FOLLOW_SECONDS).exp();
        fling.velocity = point(
            fling.velocity.x + (speed.x - fling.velocity.x) * follow,
            fling.velocity.y + (speed.y - fling.velocity.y) * follow,
        );
        fling.motion_reports += moved;
    } else {
        fling.velocity = speed;
        fling.motion_reports = moved;
    }
    fling.last_report = Some(now);
    fling.state = State::Tracking { explicit_end };
}

pub(super) fn end(window: &mut Window) {
    let now = Instant::now();
    let generation = FLING.with_borrow_mut(|fling| {
        if !fling.frame.owns(window) || fling.state != (State::Tracking { explicit_end: true }) {
            return None;
        }
        if fling
            .last_report
            .is_some_and(|at| now.duration_since(at) >= PAUSE)
        {
            fling.state = State::Idle;
            return None;
        }
        if start_glide(fling, now) && !std::mem::replace(&mut fling.looping, true) {
            Some(fling.frame.generation)
        } else {
            None
        }
    });
    if let Some(generation) = generation {
        window.on_next_frame(move |window, cx| tick(window, cx, generation));
    }
}

fn start_glide(fling: &mut Fling, started_at: Instant) -> bool {
    let velocity = fling.velocity;
    let size = velocity.x.hypot(velocity.y);
    if fling.motion_reports < 2 || size < MIN_SPEED {
        fling.state = State::Idle;
        return false;
    }
    let scale = size.min(MAX_SPEED) / size;
    fling.velocity = point(velocity.x * scale, velocity.y * scale);
    // The first frame must integrate from release too. A synthetic 1/60 s
    // interval otherwise gives high-refresh displays a large initial jump.
    fling.last_frame = Some(started_at);
    fling.state = State::Gliding;
    true
}

pub(super) fn stop() {
    FLING.with_borrow_mut(|fling| fling.state = State::Idle);
}

fn tick(window: &mut Window, cx: &mut App, generation: u64) {
    if FLING.with_borrow(|fling| !fling.frame.accepts(window, generation)) {
        return;
    }
    let now = Instant::now();
    let pointer = window.mouse_position();
    let step = FLING.with_borrow_mut(|fling| next_step_at_pointer(fling, now, pointer));
    if let Some(delta) = step
        && (delta.x != px(0.) || delta.y != px(0.))
    {
        let (position, modifiers) = FLING.with_borrow(|fling| (fling.position, fling.modifiers));
        super::replay(
            ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(delta),
                modifiers,
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            },
            window,
            cx,
        );
    }
    let more = FLING.with_borrow_mut(|fling| {
        fling.looping = matches!(
            fling.state,
            State::Gliding
                | State::Tracking {
                    explicit_end: false
                }
        );
        fling.looping
    });
    if more {
        window.on_next_frame(move |window, cx| tick(window, cx, generation));
    }
}

/// The viewport stays anchored during inertia. Do not send an old scroll
/// position after real pointer movement: GPUI would also use it for hover.
fn next_step_at_pointer(
    fling: &mut Fling,
    now: Instant,
    pointer: Point<Pixels>,
) -> Option<Point<Pixels>> {
    if pointer != fling.position {
        fling.state = State::Idle;
        return None;
    }
    next_step(fling, now)
}

/// Advances the gesture without introducing time when a glide first starts.
fn next_step(fling: &mut Fling, now: Instant) -> Option<Point<Pixels>> {
    match fling.state {
        State::Idle | State::Tracking { explicit_end: true } => None,
        State::Tracking {
            explicit_end: false,
        } => {
            // The pause is the inferred release boundary, not a movement
            // interval. A late callback only integrates time after it.
            let started_at = fling.last_report? + PAUSE;
            (now >= started_at && start_glide(fling, started_at)).then(|| advance(fling, now))
        }
        State::Gliding => Some(advance(fling, now)),
    }
}

/// Moves the glide to `now`, slowing it down; the glide ends once slow.
fn advance(fling: &mut Fling, now: Instant) -> Point<Pixels> {
    const MAX_STEP_SECONDS: f32 = 0.1;
    let elapsed = fling
        .last_frame
        .map_or(0., |at| now.duration_since(at).as_secs_f32());
    fling.last_frame = Some(now);
    // Cap the distance of a late frame. Friction still acts during the
    // entire delay, including time when the window received no frames.
    let velocity = fling.velocity;
    let decay = (-elapsed / FRICTION_SECONDS).exp();
    fling.velocity = point(velocity.x * decay, velocity.y * decay);
    if fling.velocity.x.hypot(fling.velocity.y) < STOP_SPEED {
        fling.state = State::Idle;
        if elapsed > MAX_STEP_SECONDS {
            return Point::default();
        }
    }
    let step_decay = if elapsed > MAX_STEP_SECONDS {
        (-MAX_STEP_SECONDS / FRICTION_SECONDS).exp()
    } else {
        decay
    };
    let travel = FRICTION_SECONDS * (1. - step_decay);
    point(px(velocity.x * travel), px(velocity.y * travel))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracking(last_report: Instant, explicit_end: bool) -> Fling {
        Fling {
            state: State::Tracking { explicit_end },
            last_report: Some(last_report),
            motion_reports: 3,
            velocity: point(2000., 0.),
            ..Default::default()
        }
    }

    fn expected_distance(seconds: f64) -> f64 {
        let friction = f64::from(FRICTION_SECONDS);
        2000. * friction * (1. - (-seconds / friction).exp())
    }

    #[::core::prelude::v1::test]
    fn pointer_departure_stops_a_glide_and_an_inferred_release() {
        let now = Instant::now();
        let origin = point(px(20.), px(30.));
        let moved = point(px(220.), px(30.));
        for active in [false, true] {
            let mut fling = tracking(now - PAUSE - REPORT, active);
            fling.position = origin;
            if active {
                assert!(start_glide(&mut fling, now - REPORT));
            }

            assert!(next_step_at_pointer(&mut fling, now, origin).is_some());
            assert!(next_step_at_pointer(&mut fling, now + REPORT, moved).is_none());
            assert!(matches!(fling.state, State::Idle));
            assert!(next_step_at_pointer(&mut fling, now + REPORT * 2, origin).is_none());
        }
    }

    #[::core::prelude::v1::test]
    fn zero_distance_reports_do_not_turn_one_movement_into_a_flick() {
        let now = Instant::now();
        for explicit_end in [false, true] {
            for steps in [[0., 32.], [32., 0.]] {
                let mut fling = Fling::default();
                for (index, delta) in steps.into_iter().enumerate() {
                    sample_motion(
                        &mut fling,
                        point(px(delta), px(0.)),
                        explicit_end,
                        now + REPORT * index as u32,
                    );
                }
                assert!(!start_glide(&mut fling, now + REPORT * 2));
                assert!(matches!(fling.state, State::Idle));
            }
        }
    }

    #[::core::prelude::v1::test]
    fn stationary_reports_still_slow_a_real_two_sample_flick() {
        let now = Instant::now();
        let mut fling = Fling::default();
        sample_motion(&mut fling, point(px(24.), px(0.)), true, now);
        sample_motion(&mut fling, point(px(24.), px(0.)), true, now + REPORT);
        let before = fling.velocity.x;
        sample_motion(&mut fling, Point::default(), true, now + REPORT * 2);
        assert!(fling.velocity.x < before);
        assert!(start_glide(&mut fling, now + REPORT * 3));
        assert!(matches!(fling.state, State::Gliding));
    }

    #[::core::prelude::v1::test]
    fn first_pulse_after_implicit_release_does_not_inherit_old_motion() {
        let now = Instant::now();
        for frame_ran in [false, true] {
            let mut fling = tracking(now, false);
            let new_gesture = now + PAUSE + Duration::from_millis(2);
            if frame_ran {
                assert!(next_step(&mut fling, now + PAUSE).is_some());
            }
            // A late main-thread frame must not join disjoint gestures.
            sample_motion(&mut fling, point(px(30.), px(0.)), false, new_gesture);
            assert_eq!(fling.motion_reports, 1);
            assert!(next_step(&mut fling, new_gesture + PAUSE).is_none());
            assert!(matches!(fling.state, State::Idle));
        }

        let mut explicit = tracking(now, true);
        let later = now + PAUSE + Duration::from_millis(2);
        sample_motion(&mut explicit, point(px(30.), px(0.)), true, later);
        assert_eq!(explicit.motion_reports, 4);
        assert!(start_glide(&mut explicit, later + REPORT));
    }

    #[::core::prelude::v1::test]
    fn first_glide_step_uses_elapsed_time_since_release() {
        let released_at = Instant::now();
        for hz in [60., 144., 240.] {
            let mut fling = tracking(released_at, true);
            assert!(start_glide(&mut fling, released_at));
            let elapsed = Duration::from_secs_f64(1. / hz);
            let delta = next_step(&mut fling, released_at + elapsed).unwrap();
            assert!(
                (f64::from(f32::from(delta.x)) - expected_distance(elapsed.as_secs_f64())).abs()
                    < 0.001,
                "first step at {hz} Hz: {delta:?}"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn elapsed_glide_distance_is_independent_of_frame_cadence() {
        let released_at = Instant::now();
        for hz in [60, 144, 240] {
            let mut fling = tracking(released_at, true);
            assert!(start_glide(&mut fling, released_at));
            let mut distance = 0.;
            for frame in 1..=hz / 2 {
                let at = released_at + Duration::from_secs_f64(f64::from(frame) / f64::from(hz));
                distance += f64::from(f32::from(next_step(&mut fling, at).unwrap().x));
            }
            assert!(
                (distance - expected_distance(0.5)).abs() < 0.01,
                "distance after 500 ms at {hz} Hz: {distance}"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn implicit_release_integrates_only_time_after_the_pause() {
        let last_report = Instant::now();
        let mut fling = tracking(last_report, false);
        assert!(next_step(&mut fling, last_report + PAUSE - Duration::from_millis(1)).is_none());
        let delta = next_step(&mut fling, last_report + PAUSE).unwrap();
        assert_eq!(delta, point(px(0.), px(0.)));
        let delta = next_step(&mut fling, last_report + PAUSE + Duration::from_millis(7)).unwrap();
        assert!((f64::from(f32::from(delta.x)) - expected_distance(0.007)).abs() < 0.001);

        // A late first callback uses the same release boundary, not a fixed
        // display interval or the whole preceding silence.
        let mut late = tracking(last_report, false);
        let delta = next_step(&mut late, last_report + PAUSE + Duration::from_millis(7)).unwrap();
        assert!((f64::from(f32::from(delta.x)) - expected_distance(0.007)).abs() < 0.001);
    }

    #[::core::prelude::v1::test]
    fn delayed_frame_keeps_the_existing_hitch_limit() {
        let released_at = Instant::now();
        let mut fling = tracking(released_at, true);
        assert!(start_glide(&mut fling, released_at));
        let delta = next_step(&mut fling, released_at + Duration::from_millis(250)).unwrap();
        assert!((f64::from(f32::from(delta.x)) - expected_distance(0.1)).abs() < 0.001);
    }

    #[::core::prelude::v1::test]
    fn slow_frames_limit_the_step_without_extending_the_glide() {
        let released_at = Instant::now();
        for period in [16, 100, 160, 200] {
            let mut fling = tracking(released_at, true);
            assert!(start_glide(&mut fling, released_at));
            // At this velocity the glide falls below 40 px/s after 1.57 s.
            for tick in 1..=1600 / period {
                let at = released_at + Duration::from_millis(period * tick);
                let step = next_step(&mut fling, at).unwrap_or_default();
                assert!(f32::from(step.x) <= expected_distance(0.1) as f32 + 0.001);
            }
            assert!(matches!(fling.state, State::Idle), "period={period}");
            assert!(next_step(&mut fling, released_at + Duration::from_millis(1800)).is_none());
        }
    }

    #[::core::prelude::v1::test]
    fn a_frame_after_a_long_pause_does_not_replay_a_stale_step() {
        let now = Instant::now();
        let mut fling = tracking(now, false);
        let step = next_step(&mut fling, now + Duration::from_secs(3)).unwrap_or_default();
        assert_eq!(step, point(px(0.), px(0.)));
        assert!(matches!(fling.state, State::Idle));
    }
}
