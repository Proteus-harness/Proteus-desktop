//! Passive readout of a window's redraw cadence and peak draw time.

use std::time::{Duration, Instant};

use crate::{
    App, Bounds, Font, Hsla, Pixels, SharedString, TextAlign, TextRun, Window, fill, point, size,
};

const IDLE_GAP: Duration = Duration::from_secs(1);
const FIRST_SAMPLE: Duration = Duration::from_millis(120);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(500);

/// Appearance of the passive frame meter centered in a window's title bar.
pub struct FrameMeterStyle {
    /// Laid-out title bar bounds in window coordinates, including frame insets.
    pub bar_bounds: Bounds<Pixels>,
    /// Font used for the readout.
    pub font: Font,
    /// Font size of the readout.
    pub font_size: Pixels,
    /// Text color.
    pub foreground: Hsla,
    /// Background color behind the readout.
    pub background: Hsla,
}

#[derive(Default)]
struct Samples {
    since: Option<Instant>,
    last_finished: Option<Instant>,
    intervals: u32,
    peak: Duration,
    warmed: bool,
}

impl Samples {
    fn record(&mut self, start: Instant, draw: Duration) -> Option<(f64, Duration)> {
        if self
            .last_finished
            .replace(start + draw)
            .is_none_or(|last| start.saturating_duration_since(last) >= IDLE_GAP)
        {
            self.since = Some(start);
            self.intervals = 0;
            self.peak = draw;
            self.warmed = false;
            return None;
        }

        self.intervals += 1;
        self.peak = self.peak.max(draw);
        let elapsed = start - self.since.unwrap_or(start);
        let period = if self.warmed {
            SAMPLE_INTERVAL
        } else {
            FIRST_SAMPLE
        };
        if elapsed < period {
            return None;
        }

        let fps = f64::from(self.intervals) / elapsed.as_secs_f64();
        let peak = std::mem::take(&mut self.peak);
        self.since = Some(start);
        self.intervals = 0;
        self.warmed = true;
        Some((fps, peak))
    }
}

pub(crate) struct FrameMeter {
    style: FrameMeterStyle,
    samples: Samples,
    label: Option<SharedString>,
}

impl FrameMeter {
    pub(crate) fn record(&mut self, start: Instant) {
        if let Some((fps, peak)) = self.samples.record(start, start.elapsed()) {
            let millis = peak.as_secs_f64() * 1000.;
            self.label = Some(format!("{fps:3.0} FPS · {millis:5.1} ms").into());
        }
    }
}

impl Window {
    /// Configures the frame meter. It samples existing draws without invalidating the window.
    pub fn set_frame_meter(&mut self, style: Option<FrameMeterStyle>) {
        match (style, &mut self.frame_meter) {
            (Some(style), Some(meter)) => meter.style = style,
            (Some(style), slot @ None) => {
                *slot = Some(Box::new(FrameMeter {
                    style,
                    samples: Samples::default(),
                    label: None,
                }));
            }
            (None, slot) => *slot = None,
        }
    }

    pub(crate) fn paint_frame_meter(&mut self, cx: &mut App) {
        let Some(meter) = &self.frame_meter else {
            return;
        };
        let style = &meter.style;
        let text = meter
            .label
            .clone()
            .unwrap_or_else(|| "  — FPS ·     — ms".into());
        let run = TextRun {
            len: text.len(),
            font: style.font.clone(),
            color: style.foreground,
            ..Default::default()
        };
        let line = self
            .text_system()
            .shape_line(text, style.font_size, &[run], None);
        let padding = style.font_size * 0.65;
        let bar = style.bar_bounds;
        let line_height = (style.font_size * 1.7).min(bar.size.height);
        let width = line.width() + padding * 2.;
        let origin = point(
            bar.origin.x + (bar.size.width - width) / 2.,
            bar.origin.y + (bar.size.height - line_height) / 2.,
        );
        let bounds = Bounds {
            origin,
            size: size(width, line_height),
        };
        self.paint_quad(fill(bounds, style.background).corner_radii(style.font_size * 0.45));
        let text_origin = point(origin.x + padding, origin.y);
        if let Err(error) = line.paint(text_origin, line_height, TextAlign::Left, None, self, cx) {
            log::debug!("frame meter: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_intervals_and_peak_without_counting_idle_time() {
        let start = Instant::now();
        let mut samples = Samples::default();
        let draw = Duration::from_millis(3);
        let slow_draw = Duration::from_millis(20);
        let at = |ms| start + Duration::from_millis(ms);

        assert_eq!(samples.record(at(0), draw), None);
        assert_eq!(samples.record(at(100), slow_draw), None);
        assert_eq!(samples.record(at(200), draw), Some((10., slow_draw)));
        assert_eq!(samples.record(at(400), draw), None);
        assert_eq!(samples.record(at(700), draw), Some((4., draw)));
        assert_eq!(samples.record(at(1800), draw), None);
        assert_eq!(samples.record(at(2000), draw), Some((5., draw)));
    }

    #[test]
    fn a_slow_draw_is_not_an_idle_gap() {
        let start = Instant::now();
        let mut samples = Samples::default();
        let slow_draw = Duration::from_secs(2);
        let draw = Duration::from_millis(3);

        assert_eq!(samples.record(start, slow_draw), None);
        assert_eq!(
            samples.record(start + slow_draw, draw),
            Some((0.5, slow_draw)),
        );
    }
}
