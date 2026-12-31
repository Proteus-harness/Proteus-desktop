//! The provider list is a single row of controls, not a link to another form.
//! Hosts supply fonts, native buttons, menu anchors and gesture delivery.
use super::controls::scaled;
use crate::primitives::control_metrics as metrics;
use gpui_kit::{Div, Hsla, IntoElement, ParentElement, Styled, div};

pub(crate) const TITLE: &str = "Модели провайдера";
pub(crate) const EMPTY: &str = "Для этого подключения пока нет известных моделей.";
pub(crate) const HINT: &str =
    "Перетащите строку, чтобы изменить порядок. Переключатели меняют только список в чате.";
pub(crate) const COPY: &str = "Скопировать ID модели";
pub(crate) const VISIBLE: &str = "Показывать в списке моделей чата";
pub(crate) const EFFORT_WIDTH: f32 = 176.;
pub(crate) const ROW_INSET_Y: f32 = 6.;
pub(crate) const ROW_HEIGHT: f32 = metrics::FACE_HEIGHT + 2. * ROW_INSET_Y;

pub(crate) fn effort_label(visible: usize, total: usize) -> String {
    format!("Effort · {visible}/{total}")
}

fn line() -> Div {
    div().flex().flex_row().items_center()
}

pub(crate) fn model_row(label: Div, controls: impl IntoElement, visible: bool, muted: Hsla) -> Div {
    let label = label.min_w_0().flex_1().text_sm();
    line()
        .w_full()
        .min_w_0()
        .px_4()
        .py(scaled(ROW_INSET_Y))
        .min_h(scaled(ROW_HEIGHT))
        .gap_2()
        .child(if visible {
            label
        } else {
            label.text_color(muted)
        })
        .child(controls)
}

pub(crate) fn model_controls(
    copy: impl IntoElement,
    effort: Option<impl IntoElement>,
    switch: impl IntoElement,
) -> Div {
    line()
        .gap_2()
        .flex_none()
        .child(copy)
        .children(effort)
        .child(switch)
}

pub(crate) fn effort_row(label: Div, switch: impl IntoElement) -> Div {
    line()
        .w(scaled(EFFORT_WIDTH))
        .max_w_full()
        .gap_3()
        .min_h(scaled(metrics::OPTION_HEIGHT))
        .child(label.min_w_0().flex_1().text_sm())
        .child(switch)
}
