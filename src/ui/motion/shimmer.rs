//! A focused moving highlight within a status caption. Uses the shared ticker;
//! reduced motion leaves a static caption and schedules no animation frames.
use super::busy_indicator::{self, caption_runs};
#[cfg(test)]
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

pub(in crate::ui) struct Shimmer {
    text: SharedString,
    animated: bool,
    hovered: bool,
}

impl Shimmer {
    pub(in crate::ui) fn phase(window: &mut Window, cx: &mut App) -> Option<f32> {
        (super::moves(cx) && !cx.reduce_motion()).then(|| {
            super::ticker::next_tick(window, cx);
            super::ticker::phase(busy_indicator::PERIOD)
        })
    }

    pub(in crate::ui) fn running_runs(
        text: &str,
        style: &TextStyle,
        phase: Option<f32>,
        cx: &App,
    ) -> Vec<TextRun> {
        let theme = cx.theme();
        caption_runs(
            text,
            style,
            theme.chat_secondary_foreground,
            theme.foreground,
            phase,
        )
    }

    pub(in crate::ui) fn strength(position: f32, phase: f32) -> f32 {
        busy_indicator::strength(position, phase)
    }

    pub(in crate::ui) fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            animated: true,
            hovered: false,
        }
    }

    pub(in crate::ui) fn set_caption(
        &mut self,
        text: &str,
        animated: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.text.as_ref() != text || self.animated != animated {
            self.text = text.to_owned().into();
            self.animated = animated;
            cx.notify();
            return true;
        }
        false
    }
}

/// The ticker invalidates this small retained view, not its containing chat.
/// Chat rendering prepares diffs and the virtual list and must not run merely
/// because one status caption changed its paint. Store its Entity directly:
/// use_keyed_state observes child changes and would invalidate the parent too.
impl Render for Shimmer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let phase = if self.animated && !self.hovered {
            Self::phase(window, cx)
        } else {
            None
        };
        let theme = cx.theme();
        let base = if self.hovered {
            theme.foreground
        } else {
            theme.chat_secondary_foreground
        };
        let runs = caption_runs(
            &self.text,
            &window.text_style(),
            base,
            theme.foreground,
            phase,
        );
        div()
            .id("chat-status-caption")
            .debug_selector(|| "chat-status-caption".into())
            .flex_initial()
            .self_start()
            .min_w_0()
            .max_w_full()
            .truncate()
            .on_hover(cx.listener(|this, hovered, _, cx| {
                if this.hovered != *hovered {
                    this.hovered = *hovered;
                    cx.notify();
                }
            }))
            .child(StyledText::new(self.text.clone()).with_runs(runs))
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn caption_runs_keep_the_original_utf8_colors() {
    let style = TextStyle::default();
    let base = Hsla {
        h: 0.28,
        s: 0.6,
        l: 0.19,
        a: 0.85,
    };
    let foreground = Hsla {
        h: 0.8,
        s: 0.7,
        l: 0.9,
        a: 1.,
    };
    for text in ["", "…", "Думаю 🧠 e\u{301} français\n行を読む"] {
        let count = text.chars().count();
        for (resting, phase) in [
            (foreground, None),
            (base, None),
            (base, Some(0.)),
            (base, Some(0.12)),
            (base, Some(0.55)),
            (base, Some(0.88)),
            (base, Some(1.)),
        ] {
            let runs = caption_runs(text, &style, resting, foreground, phase);
            if phase.is_none() {
                assert_eq!(runs.len(), usize::from(!text.is_empty()));
            }
            assert!(runs.windows(2).all(|pair| pair[0].color != pair[1].color));
            let mut end = 0;
            for run in &runs {
                end += run.len;
                assert!(text.is_char_boundary(end));
            }
            assert_eq!(end, text.len());
            let actual: Vec<_> = runs
                .iter()
                .flat_map(|run| std::iter::repeat_n(run.color, run.len))
                .collect();
            let original: Vec<_> = text
                .chars()
                .enumerate()
                .flat_map(|(index, ch)| {
                    let distance = (index as f32 / count.max(1) as f32
                        - (phase.unwrap_or(0.) * 1.4 - 0.2))
                        .abs();
                    let opacity = if phase.is_some() {
                        (1. - distance / 0.2).max(0.)
                    } else {
                        0.
                    };
                    std::iter::repeat_n(resting.blend(foreground.opacity(opacity)), ch.len_utf8())
                })
                .collect();
            assert_eq!(actual, original, "{phase:?}: {text}");
        }
    }
}

#[cfg(test)]
#[path = "shimmer/tests.rs"]
mod tests;
