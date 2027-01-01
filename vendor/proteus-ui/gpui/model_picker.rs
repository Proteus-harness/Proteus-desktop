//! Chat model picker. Adapted from Zed's crates/picker/src/picker.rs and
//! crates/agent_ui/src/language_model_selector.rs. Hosts own input, focus,
//! captions/tooltips, the catalog and its source indices, not the row layout.
use super::controls::{choice_fill, scaled};
use crate::primitives::control_metrics as metrics;
use gpui_kit::*;

pub(crate) const VISIBLE: usize = metrics::PICKER_ROWS;
pub(crate) const BACK: &str = "Назад";
pub(crate) const GROUP: &str = "picker-selection";

pub(crate) fn popup_padding() -> Rems {
    scaled(metrics::PICKER_PAD)
}

pub(crate) fn row_height(window: &Window) -> Pixels {
    // Snap a single item, just like UniformList, not the whole column.
    window.pixel_snap(
        scaled(metrics::COMPACT_ROW_HEIGHT)
            .to_pixels(window.rem_size()),
    )
}

pub(crate) fn list_height(height: Pixels, rows: usize) -> Pixels {
    height * rows.min(VISIBLE)
}

pub(crate) fn body() -> Div {
    div().flex().flex_col().w_full().min_w_0().gap(scaled(metrics::PICKER_GAP))
}

fn row() -> Div {
    div().flex().flex_row().items_center().w_full().min_w_0()
}

pub(crate) fn header() -> Div {
    row().gap(scaled(metrics::PICKER_GAP))
}

pub(crate) fn search_slot() -> Div {
    div().flex_1().min_w_0()
}

pub(crate) fn hint<'a>(title: Option<&'a str>, placeholder: &'a str) -> &'a str {
    title.filter(|s| !s.is_empty()).unwrap_or(placeholder)
}

pub(crate) fn heading(
    index: usize,
    height: Pixels,
    title: SharedString,
    caption: impl IntoElement,
    muted: Hsla,
    border: Hsla,
) -> Stateful<Div> {
    let mut heading = row()
        .id(("picker-heading", index))
        .role(Role::Heading)
        .aria_label(title)
        .h(height)
        .px_2()
        .text_xs()
        .text_color(muted);
    if index > 0 {
        heading = heading.border_t_1().border_color(border);
    }
    heading.child(caption)
}

/// A committed choice never takes the hover fill. The keyboard cursor and
/// focus ring are independent of this surface.
pub(crate) fn marked_background(radius: Pixels, accent: Hsla) -> Div {
    cursor_background(radius, choice_fill(accent))
}

pub(crate) fn cursor_background(radius: Pixels, fill: Hsla) -> Div {
    div()
        .absolute()
        .inset_0()
        .left(scaled(3.))
        .right(scaled(3.))
        .top(scaled(2.))
        .bottom(scaled(2.))
        .rounded(radius)
        .bg(fill)
}

pub(crate) fn choice(
    index: usize,
    height: Pixels,
    title: SharedString,
    selected: bool,
    background: Option<Div>,
    caption: impl IntoElement,
    check: Option<impl IntoElement>,
) -> Stateful<Div> {
    row()
        .id(("picker-row", index))
        .role(Role::ListBoxOption)
        .aria_label(title)
        .aria_selected(selected)
        .relative()
        .group(GROUP)
        .h(height)
        .px_2()
        .gap(scaled(metrics::CHECK_GAP))
        .text_sm()
        .cursor_pointer()
        .children(background)
        .child(div().flex_1().min_w_0().child(caption))
        .children(check)
}

pub(crate) fn empty(label: impl IntoElement, muted: Hsla) -> Div {
    div().px_2().py_2().text_sm().text_color(muted).child(label)
}

pub(crate) fn steps(label: impl IntoElement, track: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap_1()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .justify_center()
                .text_xs()
                .child(label),
        )
        .child(track)
}
