//! The two GPUI hosts deliberately share glyphs, timing and label shading.
//! Tickers, retained views and window visibility belong to each host.
use gpui_kit::{Hsla, TextRun, TextStyle};
use std::{sync::LazyLock, time::Duration};

pub(crate) const PERIOD: Duration = Duration::from_millis(1_200);
// One turn at the shared active cadence. Bound the SVG atlas keys regardless
// of uptime or how many simultaneous sessions are running.
const STEPS: usize = 36;
static FRAMES: LazyLock<[String; STEPS]> = LazyLock::new(|| {
    std::array::from_fn(|step| {
        let angle = step * 360 / STEPS;
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><path transform="rotate({angle} 12 12)" d="M12 3a9 9 0 1 0 9 9" fill="none" stroke="black" stroke-linecap="round" stroke-width="3"/></svg>"#
        )
    })
});

pub(crate) fn spinner_frame(phase: Option<f32>) -> &'static [u8] {
    let frame = (phase.unwrap_or(0.) * STEPS as f32) as usize % STEPS;
    FRAMES[frame].as_bytes()
}

pub(crate) fn strength(position: f32, phase: f32) -> f32 {
    let center = phase * 1.4 - 0.2;
    (1. - (position - center).abs() / 0.2).max(0.)
}

pub(crate) fn caption_runs(
    text: &str,
    style: &TextStyle,
    base: Hsla,
    highlight: Hsla,
    phase: Option<f32>,
) -> Vec<TextRun> {
    if text.is_empty() {
        return Vec::new();
    }
    let run = |len, color| {
        let mut run = style.to_run(len);
        run.color = color;
        run
    };
    let Some(phase) = phase else {
        return vec![run(text.len(), base)];
    };

    let count = text.chars().count() as f32;
    let mut runs: Vec<TextRun> = Vec::new();
    for (index, ch) in text.chars().enumerate() {
        let opacity = strength(index as f32 / count, phase);
        let color = base.blend(highlight.opacity(opacity));
        // GPUI merges equal adjacent styles during shaping. Do it before
        // building the runs, so the unlit text does not clone a font per char.
        if let Some(last) = runs.last_mut()
            && last.color == color
        {
            last.len += ch.len_utf8();
        } else {
            runs.push(run(ch.len_utf8(), color));
        }
    }
    runs
}
