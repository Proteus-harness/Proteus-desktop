//! Smooth scrolling. A notched wheel arrives as whole lines and gpui
//! scrolls them in one jump; the window root takes those events and replays
//! them as pixel steps over a few frames, so whatever scrolls under the
//! pointer glides as in a browser. Touchpad scrolling comes in pixels and
//! passes through, then keeps gliding after a flick (`fling`). Nothing is
//! smoothed when motion is off. Holding Ctrl scrolls several times faster.

#[path = "wheel/fades.rs"]
pub(super) mod fades;
#[path = "wheel/fling.rs"]
mod fling;
#[path = "wheel/middle.rs"]
pub(super) mod middle;

use std::cell::{Cell, RefCell};
use std::time::Instant;

use gpui_kit::*;

use super::motion;

/// Time constant of the glide: the remaining distance shrinks by ~63% per τ,
/// so a notch settles in about 0.2 s.
const GLIDE_SECONDS: f32 = 0.07;
const SETTLED: Pixels = px(0.5);
/// How much faster scrolling goes while Ctrl is held.
const FAST: f32 = 5.;

/// Identifies the window and gesture that own a queued frame.
#[derive(Clone, Copy, Default)]
struct FrameOwner {
    window: Option<WindowId>,
    generation: u64,
}

impl FrameOwner {
    fn owns(self, window: &Window) -> bool {
        self.window == Some(window.window_handle().window_id())
    }

    fn accepts(self, window: &Window, generation: u64) -> bool {
        self.owns(window) && self.generation == generation
    }

    fn reset(self, window: Option<WindowId>) -> Self {
        Self {
            window,
            generation: self.generation.wrapping_add(1),
        }
    }

    fn rebind(self, window: &Window) -> Option<Self> {
        (!self.owns(window)).then(|| self.reset(Some(window.window_handle().window_id())))
    }
}

#[derive(Default)]
struct Glide {
    frame: FrameOwner,
    remaining: Point<Pixels>,
    modifiers: Modifiers,
    last_frame: Option<Instant>,
    running: bool,
    moved: bool,
}

impl Glide {
    fn push(&mut self, delta: Point<Pixels>) {
        // Before the first frame opposite notches cancel. Once the user
        // sees motion, reversing an axis should brake it immediately.
        if self.moved {
            for (left, input) in [
                (&mut self.remaining.x, delta.x),
                (&mut self.remaining.y, delta.y),
            ] {
                if (*left > px(0.) && input < px(0.)) || (*left < px(0.) && input > px(0.)) {
                    *left = px(0.);
                }
            }
        }
        self.remaining += delta;
    }

    fn take_step(&mut self, now: Instant) -> Point<Pixels> {
        let dt = self.last_frame.map_or(1. / 60., |at| {
            now.duration_since(at).as_secs_f32().min(0.05)
        });
        // A notch can arrive just before the frame callback. Give that one
        // frame a visible share even then, without adding travel or imposing
        // a rate on subsequent frames or direct touchpad input.
        let dt = if self.moved { dt } else { dt.max(1. / 240.) };
        self.last_frame = Some(now);
        let share = 1. - (-dt / GLIDE_SECONDS).exp();
        let mut delta = point(self.remaining.x * share, self.remaining.y * share);
        let left = self.remaining - delta;
        if left.x.abs() < SETTLED && left.y.abs() < SETTLED {
            delta = self.remaining;
            self.remaining = Point::default();
            self.running = false;
            self.moved = false;
        } else {
            self.remaining = left;
            self.moved = true;
        }
        delta
    }
}

fn stop_glide(window: &Window) {
    GLIDE.with_borrow_mut(|glide| {
        if glide.running && glide.frame.owns(window) {
            // A callback already scheduled for the old gesture must not
            // dispatch another notch over the newly grabbed scrollbar.
            *glide = Glide {
                frame: glide.frame.reset(None),
                ..Default::default()
            };
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Replay {
    None,
    Other,
    NotchFrame,
}

thread_local! {
    static GLIDE: RefCell<Glide> = RefCell::default();
    /// Set while this layer dispatches its own steps, which pass through it.
    static REPLAYING: Cell<Replay> = const { Cell::new(Replay::None) };
}

/// A notch converted to pixels by an already-running frame callback, not a
/// direct trackpad event or an event replayed to remove Ctrl.
pub(crate) fn replaying_notch_frame() -> bool {
    REPLAYING.get() == Replay::NotchFrame
}

pub(crate) fn notch_pending(window: &Window) -> bool {
    GLIDE.with_borrow(|glide| glide.running && glide.frame.owns(window))
}

/// An invisible layer for the window root that turns wheel lines into a glide,
/// lets touchpad flicks coast and speeds up any scrolling while Ctrl is held.
/// It goes before the content: capture handlers run in paint order, and a
/// scroller that consumes the wheel there (gpui-kit's `ScrollableMask` over
/// the chat list) would otherwise hide the gesture from the layer.
pub(super) fn layer() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, _| {
            window.on_mouse_event(|_: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    fling::stop();
                    stop_glide(window);
                    if super::kit::keyboard_input(false) {
                        cx.refresh_windows();
                    }
                    super::tip::dismiss(window, cx);
                }
            });
            window.on_mouse_event(|event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    super::tip::moved(event.position, window, cx);
                }
            });
            window.on_mouse_event(|event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                super::tip::dismiss(window, cx);
                if REPLAYING.get() != Replay::None {
                    return;
                }
                if !matches!(event.delta, ScrollDelta::Lines(_)) {
                    stop_glide(window);
                }
                // GPUI owns touch pans and their momentum; this layer only
                // smooths wheel notches and pointer/trackpad gestures.
                if event.source == ScrollSource::Touch {
                    fling::stop();
                    return;
                }
                if event.touch_phase == TouchPhase::Ended && event.source == ScrollSource::Touchpad
                {
                    fling::end(window);
                    // Nested scroll areas use Ended to release their axis
                    // lock. Starting our inertia must not hide that boundary.
                    return;
                }
                let fast = event.modifiers.control;
                // Replayed events go out without Ctrl.
                let modifiers = Modifiers {
                    control: false,
                    ..event.modifiers
                };
                let speed = if fast { FAST } else { 1. };
                match event.delta {
                    ScrollDelta::Pixels(pixels) if coasts(cx) => {
                        fling::track(
                            event.position,
                            pixels * speed,
                            modifiers,
                            event.source == ScrollSource::Touchpad,
                            window,
                        );
                    }
                    _ => fling::stop(),
                }
                let lines = matches!(event.delta, ScrollDelta::Lines(_));
                let glide = lines && motion::plays(cx);
                if !glide && !fast {
                    return;
                }
                cx.stop_propagation();
                if !glide {
                    let delta = match event.delta {
                        ScrollDelta::Lines(lines) => ScrollDelta::Lines(lines * speed),
                        ScrollDelta::Pages(pages) => ScrollDelta::Pages(pages * speed),
                        ScrollDelta::Pixels(pixels) => ScrollDelta::Pixels(pixels * speed),
                    };
                    let replayed = ScrollEvent {
                        delta,
                        modifiers,
                        ..event.clone()
                    };
                    window.defer(cx, move |window, cx| replay(replayed, window, cx));
                    return;
                }
                let delta = event.delta.pixel_delta(window.line_height()) * speed;
                let start = GLIDE.with_borrow_mut(|glide| {
                    if let Some(frame) = glide.frame.rebind(window) {
                        *glide = Glide {
                            frame,
                            ..Default::default()
                        };
                    }
                    glide.push(delta);
                    glide.modifiers = modifiers;
                    !std::mem::replace(&mut glide.running, true)
                });
                if start {
                    GLIDE.with_borrow_mut(|glide| glide.last_frame = Some(Instant::now()));
                    let generation = GLIDE.with_borrow(|glide| glide.frame.generation);
                    window.on_next_frame(move |window, cx| step(window, cx, generation));
                }
            });
        },
    )
    .absolute()
    .size_full()
}

/// Touchpad inertia is added where the platform has none of its own.
fn coasts(cx: &App) -> bool {
    cfg!(target_os = "linux") && motion::plays(cx)
}

/// Dispatches a scroll step of this layer past its own handler.
fn replay(event: ScrollEvent, window: &mut Window, cx: &mut App) {
    replay_as(event, Replay::Other, window, cx);
}

fn replay_as(event: ScrollEvent, mode: Replay, window: &mut Window, cx: &mut App) {
    let prior = REPLAYING.replace(mode);
    window.dispatch_event(PlatformInput::Scroll(event), cx);
    REPLAYING.set(prior);
}

/// Scrolls by this frame's share of the remaining distance.
fn step(window: &mut Window, cx: &mut App, generation: u64) {
    if GLIDE.with_borrow(|glide| !glide.frame.accepts(window, generation)) {
        return;
    }
    let now = Instant::now();
    let (delta, modifiers, more) = GLIDE.with_borrow_mut(|glide| {
        let delta = glide.take_step(now);
        (delta, glide.modifiers, glide.running)
    });
    replay_as(
        ScrollEvent {
            position: window.mouse_position(),
            delta: ScrollDelta::Pixels(delta),
            modifiers,
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        },
        Replay::NotchFrame,
        window,
        cx,
    );
    if more {
        window.on_next_frame(move |window, cx| step(window, cx, generation));
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn immediate_notch_starts_visibly_and_preserves_exact_travel() {
        let start = Instant::now();
        let mut glide = Glide {
            last_frame: Some(start),
            running: true,
            ..Default::default()
        };
        let requested = point(px(-24.), px(48.));
        glide.push(requested);
        let mut moved = glide.take_step(start);
        assert!(moved.y >= px(1.) && moved.y < px(4.));
        assert_eq!(glide.take_step(start), Point::default());
        for i in 1..=100 {
            if !glide.running {
                break;
            }
            let step = glide.take_step(start + std::time::Duration::from_millis(i * 7));
            assert!(step.x <= px(0.) && step.y >= px(0.));
            moved += step;
        }
        assert!(!glide.running);
        assert!((moved.x - requested.x).abs() < px(0.001));
        assert!((moved.y - requested.y).abs() < px(0.001));
    }

    #[::core::prelude::v1::test]
    fn notch_reversal_brakes_only_the_moving_axis() {
        let mut glide = Glide::default();
        glide.push(point(px(30.), px(200.)));
        glide.push(point(px(0.), px(-200.)));
        assert_eq!(glide.remaining, point(px(30.), px(0.)));
        glide.push(point(px(0.), px(160.)));
        glide.moved = true;
        glide.push(point(px(20.), px(-40.)));
        assert_eq!(glide.remaining, point(px(50.), px(-40.)));
    }

    #[::core::prelude::v1::test]
    fn stale_window_and_generation_callbacks_cannot_move_the_new_glide() {
        let mut cx = ::gpui::TestAppContext::single();
        let a = cx
            .add_empty_window()
            .update(|window, _| window.window_handle());
        let b = cx
            .add_empty_window()
            .update(|window, _| window.window_handle());
        GLIDE.with_borrow_mut(|glide| {
            *glide = Glide {
                frame: FrameOwner {
                    window: Some(b.window_id()),
                    generation: 2,
                },
                remaining: point(px(0.), px(200.)),
                running: true,
                ..Default::default()
            }
        });
        cx.update_window(a, |_, window, cx| step(window, cx, 1))
            .unwrap();
        cx.update_window(b, |_, window, cx| step(window, cx, 1))
            .unwrap();
        assert_eq!(GLIDE.with_borrow(|glide| glide.remaining.y), px(200.));
        cx.update_window(a, |_, window, _| stop_glide(window))
            .unwrap();
        assert_eq!(GLIDE.with_borrow(|glide| glide.remaining.y), px(200.));
        cx.update_window(b, |_, window, _| stop_glide(window))
            .unwrap();
        assert!(!GLIDE.with_borrow(|glide| glide.running));
        assert_ne!(GLIDE.with_borrow(|glide| glide.frame.generation), 2);
        assert_eq!(GLIDE.with_borrow(|glide| glide.remaining.y), px(0.));
        GLIDE.with_borrow_mut(|glide| *glide = Glide::default());
    }
}
