//! Render primitives shared verbatim with the Android GPUI client. Only use
//! the common GPUI surface; platform input and interaction stay with callers.
use gpui_kit::{Div, ElementId, Hsla, InteractiveElement, Stateful, Styled, div, px, relative};

pub(crate) const OUTSIDE_CONTEXT_OPACITY: f32 = 0.65;

pub(crate) fn user_surface(
    id: ElementId,
    background: Hsla,
    ink: Hsla,
    radius: gpui_kit::Pixels,
) -> Stateful<Div> {
    div()
        .flex()
        .flex_col()
        .id(id)
        .px_3()
        .py_2()
        .gap_1()
        .rounded(radius)
        .bg(background)
        .text_color(ink)
        .max_w(relative(0.85))
}

/// The recessed strip slides under the top edge of the editor.
pub(crate) fn dock(background: Hsla, radius: gpui_kit::Pixels) -> Div {
    div()
        .mx_3()
        .pb_2()
        .mb_neg_2()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(radius)
        .rounded_b(px(0.))
        .bg(background)
}

pub(crate) fn writing_surface(background: Hsla, radius: gpui_kit::Pixels) -> Div {
    div()
        .relative()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(radius)
        .bg(background)
}

pub(crate) fn tool_count(count: usize, reasoning: usize) -> String {
    if reasoning == 0 {
        format!("Tools · {count}")
    } else {
        format!("Tools · {count}   Reasoning · {reasoning}")
    }
}

// Geometry uses GPUI's rem scale (16 logical pixels at 100%). Touch targets
// may be taller than the surface painted inside them.
pub(crate) const BAR_HEIGHT: f32 = 38.;
pub(crate) const SURFACE_INSET_Y: f32 = 4.;

pub(crate) fn tab_surface(radius: gpui_kit::Pixels) -> Div {
    let inset = gpui_kit::rems(SURFACE_INSET_Y / 16.);
    div()
        .absolute()
        .top(inset)
        .bottom(inset)
        .left(gpui_kit::rems(2. / 16.))
        .right(gpui_kit::rems(2. / 16.))
        .rounded(radius)
}

pub(crate) fn section() -> Div {
    div().flex().flex_col().gap_1p5()
}

pub(crate) fn card(radius: gpui_kit::Pixels) -> Div {
    div()
        .flex()
        .flex_col()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .rounded(radius)
        .overflow_hidden()
}

pub(crate) fn setting_row() -> Div {
    div().flex().min_w_0().px_4()
}

pub(crate) fn activity_strip() -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .gap_1()
        .px_2()
        .py_1()
}

pub(crate) fn input_body() -> Div {
    div().flex().flex_col().w_full().gap_1().p_2()
}

pub(crate) fn dock_color(background: Hsla, field: Hsla) -> Hsla {
    background.blend(field.opacity(1. / 3.))
}
