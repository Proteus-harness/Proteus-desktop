//! Spin a single open arc in the retained scene. Scrolling, list item reuse and
//! loading a chat do not reset the phase or require a new timer per spinner.
use std::time::Duration;

use gpui_kit::component::{Sizable, Size};
use gpui_kit::*;

const TURN: Duration = Duration::from_millis(1_200);
const ARC: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24"><path d="M12 3a9 9 0 1 0 9 9" fill="none" stroke="black" stroke-linecap="round" stroke-width="3"/></svg>"#;

#[derive(IntoElement)]
pub(in crate::ui) struct Spinner {
    size: Size,
}

impl Spinner {
    pub(in crate::ui) fn new() -> Self {
        Self { size: Size::Medium }
    }
}

impl Sizable for Spinner {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let arc = svg()
            .data(ARC)
            .flex_shrink_0()
            .text_color(window.text_style().color);
        let arc = match self.size {
            Size::XSmall => arc.size_3(),
            Size::Small => arc.size_3p5(),
            Size::Medium => arc.size_4(),
            Size::Large => arc.size_6(),
            Size::Size(px) => arc.size(px),
        };
        if super::plays(cx) && !cx.reduce_motion() {
            arc.with_timed_transformation(
                TimedTransformation::rotation(TURN, Transformation::default()).with_max_fps(30.),
            )
        } else {
            arc
        }
    }
}
