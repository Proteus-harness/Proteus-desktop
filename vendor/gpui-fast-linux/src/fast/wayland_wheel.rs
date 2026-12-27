// Modified by Longbridge for gpui-fast.
//! Scrolls a wheel by its motion when the compositor's count of notches leaves motion out.
//!
//! Before `wl_seat` 8 a wheel frame carries `wl_pointer.axis_discrete`, a whole count of notches,
//! beside `wl_pointer.axis`, the motion itself. Upstream drops the `axis` of every wheel frame
//! and scrolls by the count alone, so a frame whose count is 0 scrolls nothing. Some
//! compositors send such frames: a high-resolution wheel reports parts of a notch with a count
//! of 0, and WSLg's weston (`wl_seat` 7, no `axis_source`, no `axis_value120`) derives the count
//! from a running remainder it keeps across changes of direction, so it reports some whole
//! notches, the first one after the wheel turns the other way among them, as 0.
//!
//! Here the count stays the measure until a frame shows wheel motion that its count left out;
//! from then on the motion is, at [`WHEEL_AXIS_STEP`] axis units a notch, so no part of a notch
//! is lost or scrolled twice. `axis_value120` is exact and still wins, and a compositor whose
//! frames always count their notches scrolls exactly as upstream.

use gpui::{Point, point};
use wayland_client::protocol::wl_pointer::AxisSource;

use crate::linux::SCROLL_LINES;

/// Axis units a compositor reports for one wheel notch before `wl_seat` 8: weston's and
/// mutter's `DEFAULT_AXIS_STEP_DISTANCE`, and the step GTK 3 and Xwayland divide `axis` by.
const WHEEL_AXIS_STEP: f32 = 10.0;

/// One frame of wheel events, and whether the compositor has reported motion its count left out.
#[derive(Default)]
pub(crate) struct WheelScroll {
    /// This frame carried `axis_discrete` or `axis_value120`.
    notches: bool,
    /// This frame carried `axis_value120`.
    value120: bool,
    /// The compositor has reported wheel motion that its count of notches left out.
    motion_is_the_measure: bool,
}

/// Notes that this frame carried `axis_discrete`, or `axis_value120` when `value120` is set.
pub(crate) fn notches(wheel: &mut WheelScroll, value120: bool) {
    wheel.notches = true;
    wheel.value120 |= value120;
}

/// Ends a frame: the lines it scrolls, given the lines its notch events added up to.
pub(crate) fn frame(
    wheel: &mut WheelScroll,
    source: Option<AxisSource>,
    motion: Option<Point<f32>>,
    notch_lines: Option<Point<f32>>,
) -> Option<Point<f32>> {
    let (notches, value120) = (
        std::mem::take(&mut wheel.notches),
        std::mem::take(&mut wheel.value120),
    );
    // Wait for the whole frame: the source may arrive after the motion, or
    // be omitted. A notch then identifies a wheel; bare motion stays pixels.
    let is_wheel = source == Some(AxisSource::Wheel) || (source.is_none() && notches);
    let Some(motion) = motion.filter(|_| is_wheel && !value120) else {
        return notch_lines;
    };
    let counted = notches && notch_lines.is_some_and(|lines| lines.x != 0.0 || lines.y != 0.0);
    if !counted && (motion.x != 0.0 || motion.y != 0.0) {
        wheel.motion_is_the_measure = true;
    }
    if wheel.motion_is_the_measure {
        Some(point(
            motion.x / WHEEL_AXIS_STEP * SCROLL_LINES,
            motion.y / WHEEL_AXIS_STEP * SCROLL_LINES,
        ))
    } else {
        notch_lines
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Point, point};

    use super::{AxisSource, WheelScroll, frame, notches};
    use crate::linux::SCROLL_LINES;

    /// One wheel frame as the client's handlers see it: `axis_discrete` (or `axis_value120`),
    /// then `axis`, then `frame`, on the vertical axis, whose modifier is -1.
    fn wheel_frame(
        wheel: &mut WheelScroll,
        discrete: Option<i32>,
        value120: Option<i32>,
        value: f64,
    ) -> Option<Point<f32>> {
        let mut lines = None;
        if let Some(discrete) = discrete {
            lines = Some(point(0.0, discrete as f32 * -1.0 * SCROLL_LINES));
            notches(wheel, false);
        }
        if let Some(value120) = value120 {
            lines = Some(point(0.0, value120 as f32 / 120.0 * -1.0 * SCROLL_LINES));
            notches(wheel, true);
        }
        let motion = (value != 0.0).then(|| point(0.0, -value as f32));
        frame(wheel, Some(AxisSource::Wheel), motion, lines)
    }

    #[test]
    fn every_wslg_wheel_notch_scrolls_even_when_its_count_is_zero() {
        // Frames logged from WSLg's weston, a plain wheel turned one notch a second: the first
        // notch, and the first after the wheel turns the other way, count 0.
        let frames = [
            (0, -10.0),
            (-1, -10.0),
            (-1, -10.0),
            (0, 9.0),
            (1, 10.0),
            (1, 10.0),
            (1, 9.0),
            (1, 10.0),
        ];
        let mut wheel = WheelScroll::default();
        for (discrete, value) in frames {
            let lines = wheel_frame(&mut wheel, Some(discrete), None, value)
                .expect("a wheel frame scrolls");
            // Wayland's down is positive and GPUI's negative; 10 axis units are a notch, 3 lines.
            assert!(
                (lines.y + value as f32 * 0.3).abs() < 1e-4,
                "notch {discrete}/{value} scrolled {lines:?}"
            );
        }
    }

    #[test]
    fn a_high_resolution_wheel_scrolls_each_part_of_a_notch_once() {
        // A wheel reporting tenths of a notch before wl_seat 8: the frame where the compositor's
        // count reaches a whole notch carries only its own part, and the notch is not scrolled
        // twice.
        let mut wheel = WheelScroll::default();
        let total: f32 = [(0, 3.0), (0, 3.0), (0, 2.0), (1, 2.0)]
            .into_iter()
            .filter_map(|(discrete, value)| wheel_frame(&mut wheel, Some(discrete), None, value))
            .map(|lines| lines.y)
            .sum();
        assert!(
            (total + SCROLL_LINES).abs() < 1e-4,
            "one notch down scrolled {total} lines"
        );
    }

    #[test]
    fn whole_notches_keep_their_count() {
        // libinput through an older wlroots reports 15 axis units a notch: the count, three
        // lines, stays the measure.
        let mut wheel = WheelScroll::default();
        for _ in 0..3 {
            assert_eq!(
                wheel_frame(&mut wheel, Some(1), None, 15.0),
                Some(point(0.0, -SCROLL_LINES))
            );
        }
        // axis_value120 is exact, whatever the motion says.
        let mut wheel = WheelScroll::default();
        assert_eq!(
            wheel_frame(&mut wheel, None, Some(60), 7.5),
            Some(point(0.0, -SCROLL_LINES / 2.0))
        );
        assert_eq!(
            wheel_frame(&mut wheel, None, Some(0), 1.0),
            Some(point(0.0, 0.0))
        );
    }

    #[test]
    fn missing_source_needs_a_notch_to_distinguish_a_wheel_from_pixel_motion() {
        let mut wheel = WheelScroll::default();
        let motion = Some(point(-5.0, 0.0));
        // A zero count still identifies a wheel, even without axis_source.
        notches(&mut wheel, false);
        assert_eq!(
            frame(&mut wheel, None, motion, Some(point(0.0, 0.0))),
            Some(point(-SCROLL_LINES / 2.0, 0.0))
        );
        // The wheel's fallback must not claim a later touchpad frame.
        for source in [Some(AxisSource::Finger), None, Some(AxisSource::Continuous)] {
            assert_eq!(frame(&mut wheel, source, motion, None), None);
        }
        // An exact value120 reading wins even after switching to motion.
        let exact = Some(point(-SCROLL_LINES / 4.0, 0.0));
        notches(&mut wheel, true);
        assert_eq!(frame(&mut wheel, None, motion, exact), exact);
    }
}
