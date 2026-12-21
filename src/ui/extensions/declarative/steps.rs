//! A stepped track with a tick for each option and a thumb on the chosen one.
//! A click or drag picks a step, then release commits it. The track fills the
//! chooser width.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::{black, white, *};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::widget_action::WidgetAction;
use crate::ui::{motion, prefs};

pub(super) struct Stepper {
    options: Vec<String>,
    input_revision: u64,
    selected: Option<usize>,
    empty_label: Option<String>,
    disabled: bool,
    scrub: Option<usize>,
    track: Rc<Cell<Bounds<Pixels>>>,
    thumb: Rc<Cell<Option<f32>>>,
    action: WidgetAction,
}

impl Stepper {
    pub(super) fn disabled(&self) -> bool {
        self.disabled
    }

    pub(super) fn step(&mut self, offset: isize, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        let last = self.options.len().saturating_sub(1);
        self.scrub = Some(
            self.selected
                .map_or(if offset < 0 { last } else { 0 }, |index| {
                    index.saturating_add_signed(offset).min(last)
                }),
        );
        self.finish_scrub(cx);
    }
    pub fn new(
        options: Vec<String>,
        selected: Option<usize>,
        empty_label: Option<String>,
        disabled: bool,
        action: WidgetAction,
    ) -> Self {
        Self {
            options,
            input_revision: 0,
            selected,
            empty_label,
            disabled,
            scrub: None,
            track: Rc::default(),
            thumb: Rc::default(),
            action,
        }
    }
    /// A pending pointer position refers to the option list on which it was chosen.
    pub(super) fn sync_options(
        &mut self,
        options: &[String],
        selected: Option<usize>,
        empty_label: Option<&str>,
        disabled: bool,
        action: &str,
    ) -> bool {
        let action_changed = self.action.rebind(action);
        let options_changed = self.options != options;
        // A listener belongs to the interactive declaration painted in its frame.
        let input_changed = options_changed || action_changed || self.disabled != disabled;
        if input_changed {
            self.input_revision = self.input_revision.wrapping_add(1);
            self.scrub = None;
        }
        if options_changed {
            self.thumb.set(None);
            self.options = options.to_vec();
        }
        let label_changed = self.empty_label.as_deref() != empty_label;
        if label_changed {
            self.empty_label = empty_label.map(str::to_owned);
        }
        if !input_changed && self.selected == selected {
            return label_changed;
        }
        self.selected = selected;
        self.disabled = disabled;
        true
    }
    // Ignore press/move callbacks captured before rebinding this control.
    fn scrub_at(&mut self, revision: u64, x: Pixels, cx: &mut Context<Self>) {
        if self.input_revision == revision {
            let step = nearest(self.track.get(), self.options.len(), x);
            self.scrub_to(step, cx);
        }
    }
    fn scrub_to(&mut self, position: usize, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        // Keep the gesture active even when the pointer stays on the
        // selected step. Only a new displayed step needs another frame.
        let previous = self.scrub.replace(position).or(self.selected);
        if previous != Some(position) {
            cx.notify();
        }
    }
    fn finish_scrub(&mut self, cx: &mut Context<Self>) {
        if let Some(position) = self.scrub.take()
            && !self.disabled
        {
            self.selected = Some(position);
            self.action.emit(serde_json::json!(position), cx);
            cx.notify();
        }
    }
}
impl Render for Stepper {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.options.len();
        let shown = self.scrub.or(self.selected);
        v_flex()
            .w_full()
            .gap_1()
            .child(
                h_flex().w_full().justify_center().text_xs().child(
                    shown
                        .and_then(|index| self.options.get(index))
                        .cloned()
                        .or_else(|| self.empty_label.clone())
                        .unwrap_or_else(|| "Не выбрано".into()),
                ),
            )
            .child(self.pill(count, shown, cx))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let offset = match event.keystroke.key.as_str() {
                    "left" => -1,
                    "right" => 1,
                    _ => return,
                };
                if !this.disabled {
                    this.step(offset, cx);
                    cx.stop_propagation();
                }
            }))
    }
}

/// Height of the track.
const PILL: f32 = 28.;
/// Room between the thumb and the track edge.
const INSET: f32 = 3.;
/// Width and height of a step tick.
const TICK: (f32, f32) = (2., 10.);
/// Share of the way the thumb covers each frame while it moves.
const EASE: f32 = 0.35;

impl Stepper {
    fn pill(&self, count: usize, shown: Option<usize>, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = cx.theme();
        let corner = theme.radius;
        let colors = Colors::from_theme(theme);
        let track = self.track.clone();
        let thumb = self.thumb.clone();
        let this = cx.entity().downgrade();
        let press = this.clone();
        let release = this.clone();
        let revision = self.input_revision;
        let paint = canvas(
            move |bounds, _, _| track.set(bounds),
            move |bounds, _, window, cx| {
                let at = shown.map(|index| glide(&thumb, index as f32, window, cx));
                if at.is_none() {
                    thumb.set(None);
                }
                paint_pill(bounds, count, at, colors, corner, window);
                // The drag follows the pointer even when it leaves the pill.
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.pressed_button != Some(MouseButton::Left)
                    {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| {
                        if this.scrub.is_some() {
                            this.scrub_at(revision, event.position.x, cx);
                        }
                    });
                });
            },
        )
        .absolute()
        .size_full();
        let finish = move |_: &MouseUpEvent, _: &mut Window, cx: &mut App| {
            let _ = release.update(cx, |this, cx| {
                if this.input_revision == revision {
                    this.finish_scrub(cx);
                }
            });
        };
        div()
            .id("effort-pill")
            .relative()
            .w_full()
            .h(prefs::scaled(PILL))
            .when(!self.disabled, |pill| pill.cursor_pointer())
            .child(paint)
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                let _ = press.update(cx, |this, cx| {
                    this.scrub_at(revision, event.position.x, cx);
                });
            })
            .on_mouse_up(MouseButton::Left, finish.clone())
            .on_mouse_up_out(MouseButton::Left, finish)
    }
}

#[derive(Clone, Copy)]
struct Colors {
    rest: Hsla,
    fill: Hsla,
    tick_on: Hsla,
    tick_off: Hsla,
    thumb: Hsla,
}

impl Colors {
    fn from_theme(theme: &Theme) -> Self {
        let window = if theme.is_dark() { black() } else { white() };
        let surface = window.blend(theme.background).blend(theme.popover);
        let rest = surface.blend(theme.foreground.opacity(0.1));
        let fill = rest.blend(readable_on(theme.slider_bar, &[rest], theme.foreground, 3.));
        Self {
            rest,
            fill,
            tick_on: readable_on(theme.slider_thumb.opacity(0.6), &[fill], surface, 3.),
            tick_off: readable_on(
                theme.muted_foreground.opacity(0.65),
                &[rest],
                theme.foreground,
                3.,
            ),
            thumb: readable_on(theme.slider_thumb, &[fill], surface, 3.),
        }
    }
}

/// Where the thumb is drawn: it slides toward the chosen step over a few
/// frames, or jumps there when motion is reduced.
fn glide(thumb: &Rc<Cell<Option<f32>>>, target: f32, window: &mut Window, cx: &App) -> f32 {
    let at = match thumb.get() {
        Some(at) if motion::moves(cx) && (target - at).abs() > 0.01 => {
            window.request_animation_frame();
            at + (target - at) * EASE
        }
        _ => target,
    };
    thumb.set(Some(at));
    at
}

/// Centre of a step along the track; the end steps keep the thumb inside.
fn center(bounds: Bounds<Pixels>, count: usize, step: f32) -> Pixels {
    let edge = bounds.size.height / 2.;
    let run = bounds.size.width - edge * 2.;
    let share = if count > 1 {
        step / (count - 1) as f32
    } else {
        0.
    };
    bounds.left() + edge + run * share
}

fn nearest(bounds: Bounds<Pixels>, count: usize, x: Pixels) -> usize {
    (0..count)
        .min_by(|a, b| {
            let distance = |step: usize| (center(bounds, count, step as f32) - x).abs();
            f32::from(distance(*a)).total_cmp(&f32::from(distance(*b)))
        })
        .unwrap_or(0)
}

fn centered(center: Point<Pixels>, extent: gpui_kit::Size<Pixels>, color: Hsla) -> PaintQuad {
    fill(
        Bounds::new(
            center - point(extent.width / 2., extent.height / 2.),
            extent,
        ),
        color,
    )
}

fn pill_quads(
    bounds: Bounds<Pixels>,
    count: usize,
    at: f32,
    colors: Colors,
    corner: Pixels,
) -> [PaintQuad; 3] {
    let edge = bounds.size.height / 2.;
    let middle = bounds.center().y;
    let thumb_x = center(bounds, count, at);
    let filled = Bounds::new(
        bounds.origin,
        size(thumb_x + edge - bounds.left(), bounds.size.height),
    );
    let inset = bounds.size.height / PILL * INSET;
    let side = bounds.size.height - inset * 2.;
    let thumb = centered(point(thumb_x, middle), size(side, side), colors.thumb);
    let thumb_corners =
        Corners::all((corner - inset).max(px(1.))).clamp_radii_for_quad_size(thumb.bounds.size);
    [
        fill(bounds, colors.rest)
            .corner_radii(Corners::all(corner).clamp_radii_for_quad_size(bounds.size)),
        fill(filled, colors.fill)
            .corner_radii(Corners::all(corner).clamp_radii_for_quad_size(filled.size)),
        thumb.corner_radii(thumb_corners),
    ]
}

fn paint_pill(
    bounds: Bounds<Pixels>,
    count: usize,
    at: Option<f32>,
    colors: Colors,
    corner: Pixels,
    window: &mut Window,
) {
    let thumb = if let Some(at) = at {
        let [track, filled, thumb] = pill_quads(bounds, count, at, colors, corner);
        window.paint_quad(track);
        window.paint_quad(filled);
        Some(thumb)
    } else {
        window.paint_quad(
            fill(bounds, colors.rest)
                .corner_radii(Corners::all(corner).clamp_radii_for_quad_size(bounds.size)),
        );
        None
    };
    let edge = bounds.size.height / 2.;
    let middle = bounds.center().y;
    let thumb_x = thumb.as_ref().map(|thumb| thumb.bounds.center().x);
    let unit = bounds.size.height / PILL;
    let tick = size(unit * TICK.0, unit * TICK.1);
    for step in 0..count {
        let x = center(bounds, count, step as f32);
        if thumb_x.is_some_and(|thumb_x| (x - thumb_x).abs() < edge) {
            continue;
        }
        let color = if thumb_x.is_some_and(|thumb_x| x < thumb_x) {
            colors.tick_on
        } else {
            colors.tick_off
        };
        window.paint_quad(centered(point(x, middle), tick, color).corner_radii(tick.width / 2.));
    }
    if let Some(thumb) = thumb {
        window.paint_quad(thumb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{black, white};

    #[::core::prelude::v1::test]
    fn refreshed_options_invalidate_a_pending_position_but_selection_alone_does_not() {
        let options = ["Low", "Medium", "High"].map(str::to_owned);
        let mut stepper = Stepper::new(
            options.to_vec(),
            Some(0),
            None,
            false,
            WidgetAction::new("step", |_, _, _| {}),
        );
        stepper.scrub = Some(2);
        assert!(!stepper.sync_options(&options, Some(0), None, false, "step"));
        assert!(stepper.sync_options(&options, Some(1), None, false, "step"));
        assert_eq!(stepper.scrub, Some(2));
        let reordered = [options[2].clone(), options[0].clone(), options[1].clone()];
        assert!(stepper.sync_options(&reordered, Some(1), None, false, "step"));
        assert_eq!(stepper.scrub, None);
        stepper.scrub = Some(2);
        assert!(stepper.sync_options(&reordered, None, None, true, "step"));
        assert_eq!(stepper.scrub, None);
        assert!(stepper.disabled());
        assert_eq!(stepper.selected, None);
    }

    #[::core::prelude::v1::test]
    fn refreshing_the_empty_label_updates_an_unselected_stepper() {
        let options = ["Low", "High"].map(str::to_owned);
        let mut stepper = Stepper::new(
            options.to_vec(),
            None,
            None,
            false,
            WidgetAction::new("step", |_, _, _| {}),
        );
        assert!(stepper.sync_options(&options, None, Some("Use preset"), false, "step"));
        assert_eq!(stepper.empty_label.as_deref(), Some("Use preset"));
        assert!(!stepper.sync_options(&options, None, Some("Use preset"), false, "step"));
        assert!(stepper.sync_options(&options, None, None, false, "step"));
    }

    #[::core::prelude::v1::test]
    fn theme_stepper_marks_contrast_against_the_track_they_are_drawn_on() {
        let mut theme = Theme::default();
        for (surface, foreground) in [(rgb(0x212121), white()), (rgb(0xeeeeee), black())] {
            theme.background = surface.into();
            theme.popover = surface.into();
            theme.foreground = foreground;
            theme.muted_foreground = surface.into();
            theme.slider_bar = foreground;
            theme.slider_thumb = foreground;
            let colors = Colors::from_theme(&theme);
            assert!(contrast_ratio(colors.fill, colors.rest) >= 3.);
            assert!(contrast_ratio(colors.thumb, colors.fill) >= 3.);
            assert!(contrast_ratio(colors.tick_on, colors.fill) >= 3.);
            assert!(contrast_ratio(colors.tick_off, colors.rest) >= 3.);
        }
    }

    #[::core::prelude::v1::test]
    fn maximum_surface_radius_keeps_effort_endpoints_round_and_inside_track() {
        let bounds = Bounds::new(point(px(40.), px(20.)), size(px(320.), px(PILL)));
        let colors = Colors {
            rest: black(),
            fill: white(),
            tick_on: white(),
            tick_off: black(),
            thumb: white(),
        };
        // A 32 px surface radius gives compact controls a 16 px radius.
        for (step, filled_width) in [(0., px(PILL)), (5., bounds.size.width)] {
            let [track, filled, thumb] = pill_quads(bounds, 6, step, colors, px(16.));
            assert_eq!(track.bounds, bounds);
            assert_eq!(filled.bounds.origin, bounds.origin);
            assert_eq!(filled.bounds.size.width, filled_width);
            assert_eq!(track.corner_radii, Corners::all(px(14.)));
            assert_eq!(filled.corner_radii, Corners::all(px(14.)));
            assert_eq!(thumb.bounds.size, size(px(22.), px(22.)));
            assert_eq!(thumb.corner_radii, Corners::all(px(11.)));
            assert_eq!(thumb.bounds.center().x, center(bounds, 6, step));
            assert!(thumb.bounds.left() >= bounds.left());
            assert!(thumb.bounds.right() <= bounds.right());
            assert_eq!(thumb.bounds.top(), bounds.top() + px(INSET));
            assert_eq!(thumb.bounds.bottom(), bounds.bottom() - px(INSET));
        }
    }

    #[::core::prelude::v1::test]
    fn pointer_motion_on_the_same_step_keeps_the_drag_without_a_redraw() {
        let app = ::gpui::TestAppContext::single();
        let draws = Rc::new(Cell::new(0));
        let sent = Rc::new(std::cell::RefCell::new(Vec::new()));
        let control = app.update(|cx| {
            let events = sent.clone();
            let control = cx.new(|_| {
                let stepper = Stepper::new(
                    ["Low", "Medium", "High"].map(str::to_owned).into(),
                    Some(0),
                    None,
                    false,
                    WidgetAction::new("effort", move |_, value, _| events.borrow_mut().push(value)),
                );
                stepper
                    .track
                    .set(Bounds::new(point(px(0.), px(0.)), size(px(300.), px(PILL))));
                stepper
            });
            let observed = draws.clone();
            cx.observe(&control, move |_, _| observed.set(observed.get() + 1))
                .detach();
            control
        });
        let scrub = |x| {
            app.update(|cx| control.update(cx, |stepper, cx| stepper.scrub_at(0, px(x), cx)));
        };
        for _ in 0..8 {
            scrub(20.);
        }
        assert_eq!(draws.get(), 0);
        assert!(sent.borrow().is_empty());
        for _ in 0..8 {
            scrub(150.);
        }
        assert_eq!(draws.get(), 1);
        app.update(|cx| control.update(cx, |stepper, cx| stepper.finish_scrub(cx)));
        assert_eq!(&*sent.borrow(), &[serde_json::json!(1)]);
    }

    #[::core::prelude::v1::test]
    fn changing_action_cancels_old_drag_and_routes_new_steps() {
        let app = ::gpui::TestAppContext::single();
        let sent = Rc::new(std::cell::RefCell::new(Vec::new()));
        let events = sent.clone();
        let options = ["Low", "High"].map(str::to_owned);
        app.update(|cx| {
            let control = cx.new(|_| {
                Stepper::new(
                    options.to_vec(),
                    Some(0),
                    None,
                    false,
                    WidgetAction::new("original", move |name, value, _| {
                        events.borrow_mut().push((name, value))
                    }),
                )
            });
            control.update(cx, |control, cx| {
                let old_frame = control.input_revision;
                control.scrub_to(1, cx);
                assert!(control.sync_options(&options, Some(0), None, false, "current"));
                // Input from the old paint can arrive before the new one.
                control.scrub_at(old_frame, px(5.), cx);
                control.finish_scrub(cx);
                assert!(sent.borrow().is_empty());
                control.step(1, cx);
                assert_eq!(
                    &*sent.borrow(),
                    &[("current".to_owned(), serde_json::json!(1))]
                );
            });
        });
    }
}
