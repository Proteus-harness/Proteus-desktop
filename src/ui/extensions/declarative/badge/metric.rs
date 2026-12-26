use std::sync::{Arc, LazyLock};

use gpui_kit::component::h_flex;
use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::*;

use crate::declarative::presentation::RingDisplay;
use crate::ui::{motion::Number, prefs};

const RAIL_DIAMETER: f32 = 26.;
const STRIP_DIAMETER: f32 = 18.;
const STROKE_RATIO: f32 = 0.12;
const INNER_DIAMETER_RATIO: f32 = 1. - 2. * STROKE_RATIO;
static TABULAR: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));

/// Keep the narrow rail label within four glyphs. The tooltip retains the
/// exact measurement, including for counts rounded across a magnitude.
pub(super) fn count(value: u32) -> String {
    match value {
        0..=999 => value.to_string(),
        1_000..=999_499 => format!("{}k", (value + 500) / 1_000),
        999_500..=9_949_999 => format!("{:.1}M", value as f64 / 1e6),
        9_950_000..=999_499_999 => format!("{}M", (value + 500_000) / 1_000_000),
        _ => format!("{:.1}B", value as f64 / 1e9),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layout {
    Number,
    Ring,
    Inside { rail: bool },
    Beside,
}

impl Layout {
    pub(super) fn new(display: RingDisplay, rail: bool, inside: bool) -> Self {
        match display {
            RingDisplay::Number => Self::Number,
            RingDisplay::Ring => Self::Ring,
            RingDisplay::RingNumber if rail || inside => Self::Inside { rail },
            RingDisplay::RingNumber => Self::Beside,
        }
    }

    pub(super) fn face(
        self,
        id: ElementId,
        label: SharedString,
        percent: f32,
        ring_color: Hsla,
        text_color: Hsla,
    ) -> AnyElement {
        let number_id = (id.clone(), "number");
        let number = || {
            div()
                .flex_none()
                .whitespace_nowrap()
                .line_height(relative(1.))
                .font_features(TABULAR.clone())
                .text_color(text_color)
                .child(Number::new(number_id.clone(), percent, |value| {
                    format!("{value:.0}%")
                }))
        };
        if self == Self::Number {
            return number().into_any_element();
        }
        let diameter = match self {
            Self::Inside { rail: true } => RAIL_DIAMETER,
            Self::Inside { rail: false } | Self::Beside => STRIP_DIAMETER,
            _ => 20.,
        };
        let ring = ProgressCircle::new(id)
            .value(percent)
            .color(ring_color)
            .stroke_ratio(STROKE_RATIO)
            .accessibility_label(label)
            .relative()
            .size(prefs::scaled(diameter))
            .flex_none();
        match self {
            Self::Beside => h_flex()
                .flex_none()
                .gap_1p5()
                .items_center()
                .child(ring)
                .child(number())
                .into_any_element(),
            Self::Inside { .. } => ring
                .child(RingNumber {
                    number: Number::new(number_id, percent, |value| format!("{value:.0}")),
                    diameter: prefs::scaled(diameter),
                    ink: text_color,
                })
                .into_any_element(),
            _ => ring.into_any_element(),
        }
    }
}

#[derive(IntoElement)]
struct RingNumber {
    number: Number,
    diameter: Rems,
    ink: Hsla,
}

impl RenderOnce for RingNumber {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let text: SharedString = self.number.sample(window, cx).into();
        ring_label(
            text,
            self.diameter.to_pixels(window.rem_size()),
            self.ink,
            window,
        )
    }
}

// Shared GPUI label: scale digits to the existing ring, never the other way around.
fn ring_label(
    text: SharedString,
    diameter: Pixels,
    ink: Hsla,
    window: &Window,
) -> impl IntoElement + use<> {
    let mut style = window.text_style();
    style.color = ink;
    style.font_features = TABULAR.clone();
    style.font_weight = FontWeight::SEMIBOLD;
    let runs = [style.to_run(text.len())];
    let system = window.text_system();
    let mut size = diameter * if text.len() == 1 { 0.52 } else { 0.46 };
    let mut line = system.shape_line(text.clone(), size, &runs, None);
    // Leave a gap even at the outside corners of “100”. Fitting just
    // the baseline width lets those corners touch the circular stroke.
    let mut digit_height = line
        .runs
        .first()
        .map(|run| system.cap_height(run.font_id, size))
        .filter(|height| *height > px(0.))
        .unwrap_or(size * 0.7);
    let inner = diameter * (INNER_DIAMETER_RATIO - 0.08);
    let diagonal = px(line.width().as_f32().hypot(digit_height.as_f32()));
    if diagonal > inner {
        let ratio = inner / diagonal;
        size *= ratio;
        digit_height *= ratio;
        line = system.shape_line(text, size, &runs, None);
    }
    let line_height = size.round();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let origin = centered_origin(&line, bounds.center(), line_height, digit_height);
            let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
        },
    )
    .absolute()
    .inset_0()
}

fn centered_origin(
    line: &LineLayout,
    center: Point<Pixels>,
    line_height: Pixels,
    digit_height: Pixels,
) -> Point<Pixels> {
    let baseline = (line_height + line.ascent - line.descent) / 2.;
    center - point(line.width / 2., baseline - digit_height / 2.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn opted_in_digits_stay_inside_without_changing_single_part_modes() {
        for rail in [false, true] {
            for inside in [false, true] {
                assert_eq!(
                    Layout::new(RingDisplay::Number, rail, inside),
                    Layout::Number
                );
                assert_eq!(Layout::new(RingDisplay::Ring, rail, inside), Layout::Ring);
                assert_eq!(
                    Layout::new(RingDisplay::RingNumber, rail, inside),
                    if rail || inside {
                        Layout::Inside { rail }
                    } else {
                        Layout::Beside
                    }
                );
            }
        }
    }

    #[::core::prelude::v1::test]
    fn narrow_counts_do_not_overflow_the_rail_or_imply_percentages() {
        for (n, expected) in [
            (0, "0"),
            (999, "999"),
            (126274, "126k"),
            (999500, "1.0M"),
            (9950000, "10M"),
            (u32::MAX, "4.3B"),
        ] {
            assert_eq!(count(n), expected);
        }
    }

    #[::core::prelude::v1::test]
    fn cap_height_center_ignores_extra_space_in_a_fonts_line_box() {
        let center = point(px(10.), px(10.));
        let normal = LineLayout {
            width: px(12.),
            ascent: px(7.),
            descent: px(2.),
            ..Default::default()
        };
        let taller = LineLayout {
            width: normal.width,
            ascent: normal.ascent,
            descent: px(4.),
            ..Default::default()
        };
        assert_eq!(
            centered_origin(&normal, center, px(8.), px(5.)),
            point(px(4.), px(6.))
        );
        assert_eq!(
            centered_origin(&taller, center, px(8.), px(5.)),
            point(px(4.), px(7.))
        );
    }
}
