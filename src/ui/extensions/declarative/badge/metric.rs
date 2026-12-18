use std::sync::{Arc, LazyLock};

use gpui_kit::component::progress::ProgressCircle;
use gpui_kit::*;

use crate::declarative::presentation::RingDisplay;
use crate::ui::{motion::Number, prefs};

const DIAMETER: f32 = 20.;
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

pub(super) fn face(
    id: ElementId,
    label: SharedString,
    percent: f32,
    color: Hsla,
    display: RingDisplay,
) -> AnyElement {
    let number_id = (id.clone(), "number");
    if display == RingDisplay::Number {
        return div()
            .line_height(relative(1.))
            .font_features(TABULAR.clone())
            .text_color(color)
            .child(Number::new(number_id, percent, |value| {
                format!("{value:.0}%")
            }))
            .into_any_element();
    }
    ProgressCircle::new(id)
        .value(percent)
        .color(color)
        .stroke_ratio(STROKE_RATIO)
        .accessibility_label(label)
        .relative()
        .size(prefs::scaled(DIAMETER))
        .children((display == RingDisplay::RingNumber).then(|| {
            RingNumber(Number::new(number_id, percent, |value| {
                format!("{value:.0}")
            }))
        }))
        .into_any_element()
}

#[derive(IntoElement)]
struct RingNumber(Number);

impl RenderOnce for RingNumber {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let text: SharedString = self.0.sample(window, cx).into();
        let mut style = window.text_style();
        style.font_features = TABULAR.clone();
        style.font_weight = FontWeight::SEMIBOLD;
        let runs = [style.to_run(text.len())];
        let system = window.text_system();
        let rem = window.rem_size();
        let mut size = prefs::scaled(8.).to_pixels(rem);
        let mut line = system.shape_line(text.clone(), size, &runs, None);
        // Fit the centered digits inside the same stroke used by the ring.
        let inner = prefs::scaled(DIAMETER).to_pixels(rem) * INNER_DIAMETER_RATIO;
        if line.width() > inner {
            size *= inner / line.width();
            line = system.shape_line(text, size, &runs, None);
        }
        let digit_height = line
            .runs
            .first()
            .map(|run| system.cap_height(run.font_id, size))
            .filter(|height| *height > px(0.))
            .unwrap_or(size * 0.7);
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
