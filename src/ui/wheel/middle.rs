//! Hold-only middle-button scrolling. The chat owns its page loader, while
//! lists, document editors and ordinary scroll areas move their own handles.
//! Pin the gesture to its starting surface, even across a pane boundary.
use std::time::Instant;

use gpui_kit::component::*;
use gpui_kit::*;

use super::fades;
use crate::ui::prefs;

const MAX_SPEED: f32 = 9000.;
const MAX_FRAME_SECONDS: f32 = 1. / 30.;

#[derive(Default)]
pub(in crate::ui) struct MiddleScroll {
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
pub(in crate::ui) enum Arrow {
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

    pub(in crate::ui) fn origin(&self) -> Option<Point<Pixels>> {
        self.gesture.as_ref().map(|gesture| gesture.origin)
    }

    pub(in crate::ui) fn marker(&self) -> Option<(Point<Pixels>, Arrow)> {
        self.gesture.as_ref().map(|g| (g.origin, g.arrow()))
    }

    /// Always sample velocity, but only invalidate the owner when its marker
    /// changes. The running scroll frame already consumes the latest distance.
    pub(in crate::ui) fn moved(&mut self, pointer_y: Pixels, button: Option<MouseButton>) -> bool {
        self.moved_with_clock(pointer_y, button, Instant::now)
    }

    fn moved_with_clock(
        &mut self,
        pointer_y: Pixels,
        button: Option<MouseButton>,
        now: impl FnOnce() -> Instant,
    ) -> bool {
        if button != Some(MouseButton::Middle) {
            return self.stop();
        }
        let Some(gesture) = &mut self.gesture else {
            return false;
        };
        let arrow = gesture.arrow();
        gesture.pointer_y = pointer_y;
        let next = gesture.arrow();
        if arrow == Arrow::Both && next != Arrow::Both {
            // Neutral holds have no active frame loop. The first moving
            // frame should integrate only time since leaving the deadzone.
            gesture.last_frame = now();
        }
        arrow != next
    }

    pub(in crate::ui) fn stop(&mut self) -> bool {
        self.escape = None;
        self.activation = None;
        self.gesture.take().is_some()
    }

    pub(in crate::ui) fn step(&mut self, now: Instant, focused: bool) -> Option<Pixels> {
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

pub(in crate::ui) trait Owner: Sized + 'static {
    fn middle(&self) -> &MiddleScroll;
    fn middle_mut(&mut self) -> &mut MiddleScroll;
    /// Stop-dependent state specific to the scroll owner.
    fn middle_stopped(&mut self) {}

    fn stop_middle(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.middle_mut().stop() {
            return false;
        }
        self.middle_stopped();
        cx.notify();
        true
    }

    fn move_middle(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        if self.middle().origin().is_none() {
            return false;
        }
        if self
            .middle_mut()
            .moved(event.position.y, event.pressed_button)
        {
            if self.middle().origin().is_none() {
                self.middle_stopped();
            }
            cx.notify();
        }
        true
    }

    fn start_hold(&mut self, origin: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let deadzone = prefs::scaled(12.).to_pixels(window.rem_size());
        self.middle_mut().begin(origin, deadzone, Instant::now());
        let owner = cx.weak_entity();
        let window_id = window.window_handle().window_id();
        // As with the native drag boundary, intercept before an editor or
        // popup maps Escape to another action. The subscription is gesture-only.
        self.middle_mut().escape = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key == "escape" && window.window_handle().window_id() == window_id {
                let stopped = owner
                    .update(cx, |state, cx| state.stop_middle(cx))
                    .unwrap_or(false);
                if stopped {
                    cx.stop_propagation();
                }
            }
        }));
        self.middle_mut().activation =
            Some(cx.observe_window_activation(window, |state, window, cx| {
                if !window.is_window_active() {
                    state.stop_middle(cx);
                }
            }));
        cx.notify();
    }
}
pub(in crate::ui) fn indicator(
    (origin, arrow): (Point<Pixels>, Arrow),
    viewport: Point<Pixels>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    // Use one snapped origin for the dot and both strokes. In particular,
    // never lay out the lower half on a font baseline of its own.
    let radius = window.pixel_snap(prefs::scaled(14.).to_pixels(window.rem_size()));
    let color = cx.theme().foreground;
    let center = window.pixel_snap_point(origin);
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            let unit = radius / 14.;
            let dot = unit * 3.;
            window.paint_quad(
                fill(
                    Bounds::new(center - point(dot, dot), size(dot * 2., dot * 2.)),
                    color,
                )
                .corner_radii(dot),
            );
            let mut strokes = PathBuilder::stroke(unit * 2.);
            for (direction, sign) in [(Arrow::Up, -1.), (Arrow::Down, 1.)] {
                if arrow == Arrow::Both || arrow == direction {
                    let side = center.y + unit * (sign * 6.);
                    strokes.move_to(point(center.x - unit * 5., side));
                    strokes.line_to(point(center.x, center.y + unit * (sign * 11.)));
                    strokes.line_to(point(center.x + unit * 5., side));
                }
            }
            if let Ok(path) = strokes.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .left(center.x - viewport.x - radius)
    .top(center.y - viewport.y - radius)
    .size(radius * 2.)
}

/// Global capture during an active hold, including release outside the list.
/// An inactive list adds no hitbox and does not consume any input.
pub(in crate::ui) fn boundary<T: Owner>(state: Entity<T>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            let release = state.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture()
                    && event.button == MouseButton::Middle
                    && release.read(cx).middle().origin().is_some()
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
                    && other.read(cx).middle().origin().is_some()
                {
                    other.update(cx, |state, cx| state.stop_middle(cx));
                }
            });
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase.capture()
                    && state.read(cx).middle().origin().is_some()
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

/// This state belongs to a mounted element, never to the last active tab.
/// A detached frame callback holds only a weak handle.
#[derive(Default)]
struct Hold {
    middle: MiddleScroll,
    pending: bool,
}

impl Owner for Hold {
    fn middle(&self) -> &MiddleScroll {
        &self.middle
    }
    fn middle_mut(&mut self) -> &mut MiddleScroll {
        &mut self.middle
    }
}

use gpui_kit::component::input::EditorState;
use gpui_kit::component::scroll::{Scrollable, ScrollbarHandle};

#[derive(Clone)]
pub(in crate::ui) enum Target {
    List(ListState),
    Rows(UniformListScrollHandle),
    Area(ScrollHandle),
    Editor(Entity<EditorState>),
    /// VT engines own their history rather than a GPUI scroll area.
    Terminal(std::rc::Rc<dyn Fn(Pixels)>),
}

impl Target {
    fn slide(&self, distance: Pixels, cx: &mut App) {
        fn scroll(handle: &impl ScrollbarHandle, distance: Pixels) {
            let max =
                (handle.content_size().height - handle.viewport_bounds().size.height).max(px(0.));
            let mut pos = handle.offset();
            pos.y = (pos.y - distance).clamp(-max, px(0.));
            handle.set_offset(pos);
        }
        match self {
            Target::List(list) => list.scroll_by(distance),
            Target::Terminal(scroll) => scroll(distance),
            Target::Rows(rows) => scroll(rows, distance),
            Target::Area(handle) => scroll(handle, distance),
            Target::Editor(editor) => editor.update(cx, |editor, cx| {
                let mut offset = editor.scroll_offset();
                offset.y -= distance;
                editor.set_scroll_offset(offset, cx);
            }),
        }
    }
}

/// Use the same handle as the standard scrollable wrapper. Its scrollbar,
/// gutter, wheel and keyboard navigation retain their ordinary behavior.
#[derive(IntoElement)]
pub(in crate::ui) struct Column<E: InteractiveElement + Styled + ParentElement + Element + 'static>
{
    id: ElementId,
    content: Scrollable<E>,
    background: Option<Hsla>,
}

pub(in crate::ui) fn column<E: InteractiveElement + Styled + ParentElement + Element + 'static>(
    id: impl Into<ElementId>,
    content: Scrollable<E>,
) -> Column<E> {
    Column {
        id: id.into(),
        content,
        background: None,
    }
}

impl<E: InteractiveElement + Styled + ParentElement + Element + 'static> Column<E> {
    pub(in crate::ui) fn fade_on(mut self, color: Hsla) -> Self {
        self.background = Some(color);
        self
    }
}

impl<E: InteractiveElement + Styled + ParentElement + Element + 'static> RenderOnce for Column<E> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window.use_keyed_state((self.id.clone(), "hold-position"), cx, |_, _| {
            ScrollHandle::new()
        });
        let handle = handle.read(cx).clone();
        area(
            self.id.clone(),
            self.content.id(self.id).with_scroll_handle(&handle),
            Target::Area(handle),
        )
        .fade_on(self.background.unwrap_or_else(|| cx.theme().background))
    }
}

/// Keep the original element and its layout. Only this area consumes a hold,
/// leaving tab close, editor paste and terminal input outside it untouched.
#[derive(IntoElement)]
pub(in crate::ui) struct Area<E: InteractiveElement + ParentElement + IntoElement + 'static> {
    id: ElementId,
    element: E,
    target: Target,
    background: Option<Hsla>,
    scrollbar: bool,
}

pub(in crate::ui) fn area<E: InteractiveElement + ParentElement + IntoElement + 'static>(
    id: impl Into<ElementId>,
    element: E,
    target: Target,
) -> Area<E> {
    Area {
        id: id.into(),
        element,
        target,
        background: None,
        scrollbar: true,
    }
}

impl<E: InteractiveElement + ParentElement + IntoElement + 'static> RenderOnce for Area<E> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let background = self.background.unwrap_or_else(|| cx.theme().background);
        let scrollbar = self.scrollbar;
        let target = self.target.clone();
        let element = self.with_hold(window, cx);
        match target {
            Target::List(handle) => fades::tracked(element, handle, background, scrollbar),
            Target::Rows(handle) => fades::tracked(element, handle, background, scrollbar),
            Target::Area(handle) => fades::tracked(element, handle, background, scrollbar),
            // Editor paints inside its own scrollbar presentation. Its synthetic
            // blank tail is not a row and must not cause a bottom fade.
            Target::Editor(_) | Target::Terminal(_) => element.into_any_element(),
        }
    }
}

impl<E: InteractiveElement + ParentElement + IntoElement + 'static> Area<E> {
    pub(in crate::ui) fn fade_on(mut self, color: Hsla) -> Self {
        self.background = Some(color);
        self
    }

    pub(in crate::ui) fn without_scrollbar(mut self) -> Self {
        self.scrollbar = false;
        self
    }

    fn with_hold(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state((self.id, "middle-hold"), cx, |_, _| Hold::default());
        let press = state.downgrade();
        let element = self
            .element
            .on_mouse_down(MouseButton::Middle, move |event, window, cx| {
                if press
                    .update(cx, |hold, cx| hold.start_hold(event.position, window, cx))
                    .is_ok()
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .child(boundary(state.clone()));
        let Some((origin, arrow)) = state.read(cx).middle.marker() else {
            return element;
        };
        if arrow != Arrow::Both && !state.read(cx).pending {
            state.update(cx, |hold, _| hold.pending = true);
            let weak = state.downgrade();
            window.on_next_frame(move |window, cx| {
                let _ = weak.update(cx, |hold, cx| {
                    hold.pending = false;
                    let Some(distance) =
                        hold.middle.step(Instant::now(), window.is_window_active())
                    else {
                        return;
                    };
                    if distance != px(0.) {
                        self.target.slide(distance, cx);
                    }
                    // Even if the first moving frame arrived at the exact
                    // same instant, keep stepping while outside the deadzone.
                    if hold
                        .middle
                        .marker()
                        .is_some_and(|(_, arrow)| arrow != Arrow::Both)
                    {
                        cx.notify();
                    }
                });
            });
        }
        // Position in window coordinates so scrolling never moves the marker.
        let radius = prefs::scaled(28.).to_pixels(window.rem_size()) / 2.;
        let top_left = origin - point(radius, radius);
        let marker = indicator((origin, arrow), top_left, window, cx);
        element.child(deferred(
            anchored()
                .position(top_left)
                .child(div().relative().size(radius * 2.).child(marker)),
        ))
    }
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
            middle.moved_with_clock(px(y), Some(MouseButton::Middle), || now);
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
        assert!(!middle.moved(px(110.), Some(MouseButton::Middle)));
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
        assert!(middle.moved_with_clock(px(50.), Some(MouseButton::Middle), || now));
        let near = middle.step(now + Duration::from_millis(16), true).unwrap();
        for y in 51..=100 {
            assert!(!middle.moved(px(y as f32), Some(MouseButton::Middle)));
        }
        let far = middle.step(now + Duration::from_millis(32), true).unwrap();
        assert!((near - px(12.67)).abs() < px(0.01));
        assert!((far - px(42.01)).abs() < px(0.01));
        assert!(middle.moved(px(-10000.), Some(MouseButton::Middle)));
        let delayed = middle.step(now + Duration::from_secs(60), true).unwrap();
        assert!((delayed + px(300.)).abs() < px(0.01));
    }

    #[::core::prelude::v1::test]
    fn normal_middle_hold_rebases_each_departure_from_the_neutral_zone() {
        let mut middle = MiddleScroll::default();
        let origin = point(px(0.), px(0.));
        let begin = Instant::now();
        middle.begin(origin, px(12.), begin);
        let first = begin + Duration::from_secs(5);
        assert!(middle.moved_with_clock(px(10_000.), Some(MouseButton::Middle), || first));
        assert_eq!(middle.step(first, true), Some(px(0.)));
        let motion = middle.step(first + Duration::from_millis(4), true).unwrap();
        assert!((motion - px(36.)).abs() < px(0.01));

        assert!(middle.moved_with_clock(px(0.), Some(MouseButton::Middle), || {
            panic!("no new frame clock is needed while neutral")
        }));
        let restart = first + Duration::from_secs(10);
        assert!(middle.moved_with_clock(px(-10_000.), Some(MouseButton::Middle), || restart));
        let motion = middle.step(restart + Duration::from_millis(6), true).unwrap();
        assert!((motion + px(54.)).abs() < px(0.01));
    }

    #[test]
    fn lost_middle_button_or_window_focus_stops_the_hold() {
        let now = Instant::now();
        let mut middle = MiddleScroll::default();
        middle.begin(point(px(0.), px(0.)), px(12.), now);
        assert!(middle.moved(px(100.), None));
        assert!(middle.origin().is_none());
        middle.begin(point(px(0.), px(0.)), px(12.), now);
        assert_eq!(middle.step(now + Duration::from_millis(16), false), None);
        assert!(middle.origin().is_none());
    }
}

#[cfg(test)]
mod area_tests {
    use super::*;
    use ::gpui::{TestAppContext, VisualTestContext};

    #[derive(Default)]
    struct Panes {
        left: ScrollHandle,
        right: ScrollHandle,
    }

    impl Render for Panes {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let pane = |id: &'static str, handle: &ScrollHandle| {
                area(
                    id,
                    div().relative().w(px(220.)).h(px(300.)).child(
                        div()
                            .id(id)
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(handle)
                            .child(div().h(px(3000.)).w_full()),
                    ),
                    Target::Area(handle.clone()),
                )
            };
            h_flex()
                .child(pane("left", &self.left))
                .child(pane("right", &self.right))
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }

    fn step(cx: &mut VisualTestContext) {
        draw(cx);
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        draw(cx);
    }

    #[::core::prelude::v1::test]
    fn hold_stays_with_the_pressed_pane_and_stops_on_outside_release_or_escape() {
        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::init(cx);
            prefs::init_in_memory(cx);
        });
        let (panes, cx) = app.add_window_view(|_, _| Panes::default());
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        draw(cx);
        let (left, right) =
            panes.read_with(cx, |panes, _| (panes.left.clone(), panes.right.clone()));
        assert!(left.max_offset().y > px(0.));
        let start = left.bounds().center() - point(px(0.), px(90.));
        let end = right.bounds().center() + point(px(0.), px(90.));
        assert!(left.bounds().contains(&start) && right.bounds().contains(&end));
        cx.update(|window, _| assert!(window.is_window_active()));
        for escape in [false, true] {
            left.set_offset(Point::default());
            cx.simulate_mouse_move(start, None, Modifiers::none());
            cx.simulate_mouse_down(start, MouseButton::Middle, Modifiers::none());
            step(cx);
            assert_eq!(left.offset().y, px(0.));
            cx.simulate_mouse_move(end, Some(MouseButton::Middle), Modifiers::none());
            step(cx);
            assert!(left.offset().y < px(0.), "the original pane must move");
            assert_eq!(right.offset().y, px(0.));
            let at = left.offset();
            if escape {
                cx.simulate_keystrokes("escape");
            } else {
                cx.simulate_mouse_up(end, MouseButton::Middle, Modifiers::none());
            }
            step(cx);
            step(cx);
            assert_eq!(left.offset(), at);
            assert_eq!(right.offset().y, px(0.));
        }
    }
}
