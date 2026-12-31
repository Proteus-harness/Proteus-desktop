//! Horizontal widget strips. Keep the scroll mask inside the drop zone;
//! hosts add gestures and any extra touch area to the slot, not the face.
use super::controls::scaled;
use crate::primitives::control_metrics::{COMPACT_ROW_HEIGHT, DROP_ZONE, WidgetBar};
use gpui_kit::{Div, Hsla, Pixels, Styled, div, px};

impl WidgetBar {
    pub(crate) fn face(self, scale: f32) -> Div {
        let height = scaled(COMPACT_ROW_HEIGHT * scale);
        let face = div()
            .flex()
            .items_center()
            .justify_center()
            .h(height)
            .px(scaled(4. * scale))
            .gap(scaled(4. * scale))
            .text_size(scaled(self.font() * scale));
        match self {
            Self::Header => face.min_w(height),
            Self::Composer => face,
        }
    }

    pub(crate) fn slot(self, scale: f32) -> Div {
        div().flex_none().px(scaled(self.inset() * scale))
    }
}

pub(crate) fn drop_zone(
    vertical: bool,
    hovered: bool,
    fill: Hsla,
    edge: Hsla,
    radius: Pixels,
) -> Div {
    let (along, across) = DROP_ZONE;
    let (x, y) = if vertical {
        (across, along)
    } else {
        (along, across)
    };
    div()
        .absolute()
        .top(px(-y))
        .bottom(px(-y))
        .left(px(-x))
        .right(px(-x))
        .rounded(radius)
        .border_1()
        .border_color(if hovered { edge } else { edge.opacity(0.45) })
        .bg(fill.opacity(if hovered { 0.35 } else { 0.12 }))
}

/// Clip the full-size face while neighbours part. Fading a scaled face would
/// change text shaping and the ring diameter during a drag.
pub(crate) fn gap(width: Pixels, share: f32) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .w(width * share)
        .overflow_hidden()
        .opacity(share * share)
}

pub(crate) fn lifted(face: Div, background: Hsla, ink: Hsla, radius: Pixels) -> Div {
    face.border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(radius)
        .bg(background)
        .text_color(ink)
        .shadow_lg()
        .opacity(0.95)
}
