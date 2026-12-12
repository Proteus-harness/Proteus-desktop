//! Browser-style, hold-only middle-button scrolling, explicitly requested for
//! the chat. Zed's editor/scroll/autoscroll.rs follows selections; it has no
//! matching middle-button mode. Keep this intentional difference local here.
use std::time::Instant;

use gpui_kit::component::*;
use gpui_kit::*;

use super::{ChatScroller, StartupFill};
use crate::ui::prefs;

const MAX_SPEED: f32 = 9000.;
const MAX_FRAME_SECONDS: f32 = 1. / 30.;

#[derive(Default)]
pub(super) struct MiddleScroll {
    gesture: Option<Gesture>,
    escape: Option<Subscription>,
    activation: Option<Subscription>,
}

struct Gesture {
    origin: Point<Pixels>,
    pointer_y: Pixels,
    deadzone: Pixels,
    last_frame: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arrow {
    Up,
    Both,
    Down,
}

impl Gesture {
    /// The marker and the scroll speed must use exactly the same neutral zone.
    fn travel(&self) -> Pixels {
        let offset = self.pointer_y - self.origin.y;
        offset - offset.clamp(-self.deadzone, self.deadzone)
    }

    fn arrow(&self) -> Arrow {
        let travel = self.travel();
        if travel < px(0.) {
            Arrow::Up
        } else if travel > px(0.) {
            Arrow::Down
        } else {
            Arrow::Both
        }
    }
}

impl MiddleScroll {
    fn begin(&mut self, origin: Point<Pixels>, deadzone: Pixels, now: Instant) {
        self.gesture = Some(Gesture {
            origin,
            pointer_y: origin.y,
            deadzone,
            last_frame: now,
        });
    }

    pub(super) fn origin(&self) -> Option<Point<Pixels>> {
        self.gesture.as_ref().map(|gesture| gesture.origin)
    }

    pub(super) fn marker(&self) -> Option<(Point<Pixels>, Arrow)> {
        self.gesture.as_ref().map(|g| (g.origin, g.arrow()))
    }

    fn moved(&mut self, pointer_y: Pixels, button: Option<MouseButton>) -> bool {
        if button != Some(MouseButton::Middle) {
            return self.stop();
        }
        let Some(gesture) = &mut self.gesture else {
            return false;
        };
        std::mem::replace(&mut gesture.pointer_y, pointer_y) != pointer_y
    }

    fn stop(&mut self) -> bool {
        self.escape = None;
        self.activation = None;
        self.gesture.take().is_some()
    }

    fn step(&mut self, now: Instant, focused: bool) -> Option<Pixels> {
        if !focused {
            self.stop();
            return None;
        }
        let gesture = self.gesture.as_mut()?;
        let dt = now
            .duration_since(gesture.last_frame)
            .as_secs_f32()
            .min(MAX_FRAME_SECONDS);
        gesture.last_frame = now;
        let offset = gesture.travel();
        let distance = f32::from(offset.abs());
        let speed = (distance * 14. + distance * distance * 0.18).min(MAX_SPEED);
        Some(px(f32::from(offset).signum() * speed * dt))
    }
}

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
        let deadzone = prefs::scaled(12.).to_pixels(window.rem_size());
        self.middle.begin(origin, deadzone, Instant::now());
        let owner = cx.weak_entity();
        let window_id = window.window_handle().window_id();
        // As with the native drag boundary, intercept before an editor or
        // popup maps Escape to another action. The subscription is gesture-only.
        self.middle.escape = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key == "escape" && window.window_handle().window_id() == window_id {
                let stopped = owner
                    .update(cx, |state, cx| state.stop_middle(cx))
                    .unwrap_or(false);
                if stopped {
                    cx.stop_propagation();
                }
            }
        }));
        self.middle.activation = Some(cx.observe_window_activation(window, |state, window, cx| {
            if !window.is_window_active() {
                state.stop_middle(cx);
            }
        }));
        cx.notify();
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

pub(super) fn indicator(
    (origin, arrow): (Point<Pixels>, Arrow),
    viewport: Point<Pixels>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let diameter = prefs::scaled(28.);
    let radius = diameter.to_pixels(window.rem_size()) / 2.;
    v_flex()
        .absolute()
        .left(origin.x - viewport.x - radius)
        .top(origin.y - viewport.y - radius)
        .w(diameter)
        .h(diameter)
        .items_center()
        .justify_center()
        .rounded(cx.theme().radius_full())
        .border_1()
        .border_color(cx.theme().transparent)
        .bg(cx.theme().popover)
        .text_color(cx.theme().muted_foreground)
        .children(match arrow {
            Arrow::Both => vec![
                Icon::new(IconName::ChevronUp).xsmall(),
                Icon::new(IconName::ChevronDown).xsmall(),
            ],
            Arrow::Up => vec![Icon::new(IconName::ChevronUp).small()],
            Arrow::Down => vec![Icon::new(IconName::ChevronDown).small()],
        })
}

/// Global capture during an active hold, including release outside the list.
/// An inactive list adds no hitbox and does not consume any input.
pub(super) fn boundary(state: Entity<ChatScroller>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            let release = state.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture()
                    && event.button == MouseButton::Middle
                    && release.read(cx).middle.origin().is_some()
                    && release.update(cx, |state, cx| state.stop_middle(cx))
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            });
            let other = state.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                if phase.capture()
                    && event.button != MouseButton::Middle
                    && other.read(cx).middle.origin().is_some()
                {
                    other.update(cx, |state, cx| state.stop_middle(cx));
                }
            });
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase.capture()
                    && state.read(cx).middle.origin().is_some()
                    && state.update(cx, |state, cx| state.move_middle(event, cx))
                {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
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

#[cfg(test)]
mod tests {
    use super::{Arrow, MiddleScroll};
    use gpui_kit::{MouseButton, point, px};
    use std::time::{Duration, Instant};

    #[test]
    fn marker_tracks_velocity_and_keeps_its_original_position() {
        let mut middle = MiddleScroll::default();
        let mut now = Instant::now();
        let origin = point(px(80.), px(200.));
        middle.begin(origin, px(15.), now);
        for (y, arrow) in [
            (200., Arrow::Both),
            (184., Arrow::Up),
            (185., Arrow::Both),
            (215., Arrow::Both),
            (260., Arrow::Down),
            (200., Arrow::Both),
        ] {
            middle.moved(px(y), Some(MouseButton::Middle));
            assert_eq!(middle.marker(), Some((origin, arrow)));
            now += Duration::from_millis(16);
            let step = middle.step(now, true).unwrap();
            assert_eq!(step < px(0.), arrow == Arrow::Up);
            assert_eq!(step > px(0.), arrow == Arrow::Down);
        }
        middle.stop();
        assert!(middle.marker().is_none());
    }

    #[test]
    fn a_click_or_small_pointer_wobble_does_not_scroll_or_latch() {
        let now = Instant::now();
        let mut middle = MiddleScroll::default();
        middle.begin(point(px(100.), px(100.)), px(12.), now);
        assert!(!middle.moved(px(100.), Some(MouseButton::Middle)));
        assert!(middle.moved(px(110.), Some(MouseButton::Middle)));
        assert_eq!(
            middle.step(now + Duration::from_millis(16), true),
            Some(px(0.))
        );
        assert!(middle.stop());
        assert_eq!(middle.step(now + Duration::from_secs(1), true), None);
    }

    #[test]
    fn speed_follows_direction_and_distance_with_bounded_delayed_frames() {
        let now = Instant::now();
        let mut middle = MiddleScroll::default();
        middle.begin(point(px(0.), px(0.)), px(12.), now);
        middle.moved(px(50.), Some(MouseButton::Middle));
        let near = middle.step(now + Duration::from_millis(16), true).unwrap();
        middle.moved(px(100.), Some(MouseButton::Middle));
        let far = middle.step(now + Duration::from_millis(32), true).unwrap();
        assert!((near - px(12.67)).abs() < px(0.01));
        assert!((far - px(42.01)).abs() < px(0.01));
        middle.moved(px(-10000.), Some(MouseButton::Middle));
        let delayed = middle.step(now + Duration::from_secs(60), true).unwrap();
        assert!((delayed + px(300.)).abs() < px(0.01));
    }

    #[test]
    fn lost_middle_button_or_window_focus_stops_the_hold() {
        let now = Instant::now();
        let mut middle = MiddleScroll::default();
        middle.begin(point(px(0.), px(0.)), px(12.), now);
        middle.moved(px(100.), None);
        assert!(middle.origin().is_none());
        middle.begin(point(px(0.), px(0.)), px(12.), now);
        assert_eq!(middle.step(now + Duration::from_millis(16), false), None);
        assert!(middle.origin().is_none());
    }
}
