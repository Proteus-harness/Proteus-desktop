//! Hosts supply focus, touch targets, timers and copy actions. Only direct
//! action feedback has a floating surface. All other messages are in flow.
use super::controls::{PopupKind, popup};
use gpui_kit::{Div, Hsla, Pixels, Styled, div};

/// Shrink the caption, not the retry / dismiss controls to its right.
pub(crate) fn activity() -> Div {
    div().flex().flex_row().items_center().min_w_0()
}

pub(crate) fn status(ink: Hsla) -> Div {
    activity()
        .flex_none()
        .w_full()
        .px_2()
        .pb_1()
        .gap_1()
        .text_xs()
        .text_color(ink)
}

pub(crate) fn toast(background: Hsla, ink: Hsla, radius: Pixels) -> Div {
    popup(activity(), PopupKind::Panel, background, ink, radius)
        .gap_1()
        .pl_3()
        .pr_1()
        .py_0p5()
        .text_xs()
        .text_color(ink)
}

/// A system message is transcript text, not an alert over the composer.
pub(crate) fn system_note(ink: Hsla) -> Div {
    div()
        .self_start()
        .max_w_full()
        .min_w_0()
        .whitespace_normal()
        .text_xs()
        .text_color(ink)
}

pub(crate) fn timer(ink: Hsla) -> Div {
    div().flex_none().text_sm().text_color(ink)
}
