//! Render primitives shared verbatim with the Android GPUI client. Only use
//! the common GPUI surface; platform input and interaction stay with callers.
use crate::primitives::control_metrics as metrics;
use gpui_kit::{
    AnyElement, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, Pixels, Rems,
    SharedString, Stateful, Styled, Window, div, px, relative, rems,
};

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

/// Transcript, live tail and composer share one column. The host owns only
/// window safe areas, keyboard insets and the column's optional maximum width.
pub(crate) fn chat_column<T: Styled>(body: T, window: &Window) -> T {
    let body = body.w_full();
    if window.viewport_size().width < window.rem_size() * 30. {
        body.px_3()
    } else {
        body.px_6()
    }
}

/// Short-lived confirmations float above the tail instead of changing the
/// viewport height or making the scroll anchor follow the notification.
pub(crate) fn chat_toast(window: &Window) -> Div {
    chat_column(div().flex().flex_col(), window)
        .absolute()
        .bottom_2()
        .left_0()
        .right_0()
        .items_center()
}

pub(crate) fn chat_status(window: &Window) -> Div {
    chat_column(horizontal(), window).flex_none().justify_center()
}

pub(crate) fn panel_header() -> Div {
    horizontal().flex_none().h_10().pl_4().pr_2().gap_1().text_sm()
}

pub(crate) fn tool_details() -> Div {
    div().flex().flex_col().w_full().min_w_0().pl_5().gap_2()
}

pub(crate) fn code_header() -> Div {
    horizontal().w_full().min_w_0().px_1p5().py_0p5().gap_1()
}

pub(crate) fn code_body() -> Div {
    div().w_full().min_w_0().px_1p5().pb_1p5()
}

pub(crate) fn composer_frame(window: &Window) -> Div {
    chat_column(horizontal().justify_center(), window).pb_4()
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

pub(crate) const TAB_MAX_WIDTH: f32 = 240.;

pub(crate) fn tab_strip<T: Styled>(strip: T, fill: Hsla) -> T {
    strip
        .w_full()
        .min_w_0()
        .flex_none()
        .h(scaled(BAR_HEIGHT))
        .px_1()
        .bg(fill)
}

pub(crate) fn tab_target<T: Styled>(tab: T, pinned: bool, ink: Hsla) -> T {
    tab.relative()
        .h_full()
        .flex_none()
        .max_w(scaled(if pinned { 140. } else { TAB_MAX_WIDTH }))
        .px_3()
        .gap_2()
        .text_sm()
        .text_color(ink)
}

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

pub(crate) fn section_header(
    title: impl Into<SharedString>,
    hint: Option<SharedString>,
    action: Option<impl IntoElement>,
    muted: Hsla,
) -> Div {
    horizontal()
        .flex_wrap()
        .gap_x_3()
        .gap_y_1p5()
        .items_end()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .flex_basis(scaled(200.))
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .children(hint.map(|text| div().text_xs().text_color(muted).child(text))),
        )
        .children(action.map(|a| div().ml_auto().max_w_full().child(a)))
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

pub(crate) fn navigation_heading(title: &'static str, muted: Hsla) -> Div {
    div()
        .px_2()
        .pt_3()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(muted)
        .child(title)
}

/// The row frame stays transparent. Highlight, keyboard focus and a larger
/// mobile hit target belong to the native button, not the label.
pub(crate) fn navigation_item<T: Styled>(item: T, radius: Pixels) -> T {
    item.w_full()
        .h(scaled(metrics::COMPACT_ROW_HEIGHT))
        .flex_none()
        .px_2()
        .gap_2()
        .items_center()
        .rounded(radius)
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .text_sm()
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

/// The native Small button and the painted face on a touch host. In
/// particular, an icon with a custom child must not acquire label padding.
pub(crate) fn square_action<T: Styled>(face: T) -> T {
    face.size(scaled(metrics::FACE_HEIGHT)).p_0()
}

/// Centre the face on the badge pitch, including at the two outside edges.
/// Hit slop is not part of this pitch.
pub(crate) fn action_slot() -> Div {
    horizontal().flex_none().size(scaled(metrics::ACTION_SLOT)).justify_center()
}

/// Each adjacent slot supplies its own half-gap. The outer buttons never
/// scroll. Wrap between groups only when *both* have widgets; a lone strip
/// shrinks into the width between the buttons instead of displacing Send.
pub(crate) fn input_controls(
    attach: Option<Div>,
    start: Option<AnyElement>,
    end: Option<AnyElement>,
    actions: impl IntoElement,
) -> Div {
    let group = || horizontal().min_w_0().max_w_full();
    let mut row = horizontal().relative().w_full().min_w_0().gap_y_1();
    if start.is_some() && end.is_some() {
        row = row.flex_wrap();
    }
    if attach.is_some() || start.is_some() {
        let leading = if start.is_none() { group().flex_none() } else { group() };
        row = row.child(leading.children(attach).children(start));
    }
    let trailing = if end.is_none() { group().flex_none() } else { group() };
    row.child(trailing.ml_auto().children(end).child(actions))
}

pub(crate) fn retained_draft(fill: Hsla, radius: Pixels) -> Div {
    horizontal().min_w_0().gap_2().px_2().py_1().rounded(radius).bg(fill).text_xs()
}

pub(crate) fn turn_line() -> Div {
    horizontal().h(scaled(metrics::COPY_CELL)).gap_1()
}

/// Keep the painted center and caption independent of the platform hit area.
pub(crate) fn copy_cell(button: impl IntoElement) -> Div {
    horizontal()
        .flex_none()
        .size(scaled(metrics::COPY_CELL))
        .justify_center()
        .child(button)
}

pub(crate) fn turn_caption() -> Div {
    div().min_w_0().px_1().text_xs()
}

pub(crate) fn dock_color(background: Hsla, field: Hsla) -> Hsla {
    background.blend(field.opacity(1. / 3.))
}

pub(super) fn scaled(value: f32) -> Rems {
    rems(value / 16.)
}

fn horizontal() -> Div {
    div().flex().flex_row().items_center()
}

/// The common horizontal SettingsRow. Touch hosts put their extra height in
/// the controls' hit slots instead of adding padding to those slots again.
pub(crate) fn setting_line() -> Div {
    setting_row()
        .flex_row()
        .min_h(scaled(metrics::SETTING_HEIGHT))
        .py(scaled(metrics::SETTING_PAD_Y))
        .gap_x_2()
        .items_center()
}

pub(crate) fn setting_title() -> Div {
    horizontal()
        .min_w_0()
        .gap_2()
        .text_sm()
        .line_height(scaled(metrics::CAPTION_LINE))
}

pub(crate) fn item_controls() -> Div {
    horizontal().flex_wrap().gap_2().justify_end()
}

pub(crate) fn package_icon(icon: impl IntoElement) -> Div {
    horizontal()
        .size(scaled(36.))
        .flex_none()
        .justify_center()
        .child(icon)
}

/// An extension or widget: one icon column spanning the name and optional tags.
pub(crate) fn package_heading(
    icon: impl IntoElement,
    title: impl IntoElement,
    tags: Option<Div>,
) -> Div {
    horizontal().flex_1().min_w_0().gap_3().child(icon).child(
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                horizontal()
                    .min_w_0()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .children(tags),
    )
}

pub(crate) fn selector_border(ink: Hsla) -> Hsla {
    ink.opacity(0.14)
}

/// Apply after the generic faded-label minimum. Desktop retains its native
/// Button (including keyboard, focus and clipping); mobile supplies a Div.
pub(crate) fn selector_face<T: Styled>(face: T, radius: Pixels) -> T {
    face.min_w_0()
        .max_w_full()
        .h(scaled(metrics::FACE_HEIGHT))
        .min_h(scaled(metrics::FACE_HEIGHT))
        .px(scaled(metrics::FACE_PAD_X))
        .gap(scaled(metrics::CARET_GAP))
        .text_sm()
        .rounded(radius)
        .border_1()
}

/// Intrinsic width of the custom content, before panel and item padding.
pub(crate) fn menu_option_width(label: SharedString, window: &Window) -> Pixels {
    let rem = window.rem_size();
    let run = window.text_style().to_run(label.len());
    window
        .text_system()
        .shape_line(label, scaled(14.).to_pixels(rem), &[run], None)
        .width()
        .ceil()
        + scaled(metrics::CHECK + metrics::CHECK_GAP).to_pixels(rem)
}

/// One committed value, regardless of option count, query or input method.
/// Compose against the popup, not a transient native hover/press underneath
/// the item. The host supplies its check icon, never a second selection fill.
pub(crate) struct ChoiceMark {
    radius: Pixels,
    fill: Hsla,
    check: AnyElement,
}

impl ChoiceMark {
    pub(crate) fn new(radius: Pixels, popup: Hsla, accent: Hsla, check: impl IntoElement) -> Self {
        Self {
            radius,
            fill: popup.blend(choice_fill(accent)),
            check: check.into_any_element(),
        }
    }

    pub(super) fn layers(self) -> (Div, AnyElement) {
        let surface = div().absolute().inset_0().rounded(self.radius).bg(self.fill);
        (surface, self.check)
    }
}

#[cfg(test)]
#[test]
fn committed_choice_uses_popup_accent_and_masks_transient_hover() {
    let popup: Hsla = gpui_kit::rgb(0x282828).into();
    let hover: Hsla = gpui_kit::rgb(0x303030).into();
    for color in [0x7c93ff, 0xf16baa] {
        let accent = gpui_kit::rgb(color).into();
        let mark = ChoiceMark::new(px(5.), popup, accent, div());
        assert_eq!(mark.fill, popup.blend(choice_fill(accent)));
        assert_eq!(hover.blend(mark.fill), mark.fill);
        assert_ne!(mark.fill, hover);
    }
}

/// Keep the check slot even when empty. Only the committed surface extends
/// through the native row padding; neither caption nor touch hitbox does.
pub(crate) fn menu_option(caption: impl IntoElement, mark: Option<ChoiceMark>) -> Div {
    let mut row = horizontal()
        .relative()
        .gap(scaled(metrics::CHECK_GAP))
        .min_w_0()
        .flex_grow(1.)
        .text_sm()
        .min_h(scaled(metrics::OPTION_HEIGHT));
    let mut slot = div().flex_none().size(scaled(metrics::CHECK));
    if let Some(mark) = mark {
        let (surface, check) = mark.layers();
        row = row.child(
            surface
                .left(scaled(-metrics::OPTION_PAD_X))
                .right(scaled(-metrics::OPTION_PAD_X)),
        );
        slot = slot.child(check);
    }
    row.child(div().flex_1().min_w_0().child(caption)).child(slot)
}

/// Keep the track stationary when the number gains a digit. The caller
/// supplies the platform's tabular numeral feature and the interactive track.
pub(crate) fn settings_slider(
    track: impl IntoElement,
    readout: impl IntoElement,
    reservation: impl IntoElement,
) -> Div {
    horizontal()
        .w(scaled(metrics::SLIDER_WIDTH))
        .min_w_0()
        .max_w_full()
        .gap_3()
        .child(div().flex_1().min_w_0().child(track))
        .child(
            div()
                .relative()
                .flex_none()
                .text_sm()
                .text_right()
                .child(div().invisible().child(reservation))
                .child(div().absolute().right_0().top_0().child(readout)),
        )
}

/// Mark the committed choice without changing hover or keyboard focus.
pub(crate) fn choice_fill(accent: Hsla) -> Hsla {
    accent.opacity(0.22)
}

/// A visible outline belongs to a selector, never to a widget or hover card.
/// Opening, pinning and reversing a popup do not change its role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PopupKind {
    Panel,
    Selector,
}

impl PopupKind {
    fn edge(self, ink: Hsla) -> Hsla {
        match self {
            Self::Panel => gpui_kit::transparent_black(),
            Self::Selector => selector_border(ink),
        }
    }
}

#[cfg(test)]
#[test]
fn only_selectors_paint_a_popup_edge() {
    let ink = gpui_kit::rgb(0xeeeeee).into();
    assert_eq!(PopupKind::Panel.edge(ink).a, 0.);
    assert_eq!(PopupKind::Selector.edge(ink), selector_border(ink));
    assert!(PopupKind::Selector.edge(ink).a > 0.);
}

/// Keep the border in layout even when transparent. The host decides which
/// side has space, where to clip scrolling content and who owns focus.
pub(crate) fn popup<T: Styled>(
    surface: T,
    kind: PopupKind,
    background: Hsla,
    ink: Hsla,
    radius: Pixels,
) -> T {
    surface
        .bg(background)
        .border_1()
        .border_color(kind.edge(ink))
        .rounded(radius)
}

/// Anchored popups never slide or resize as they appear, even in full motion.
pub(crate) fn popup_fade<T: Styled>(surface: T, opacity: f32) -> T {
    surface.opacity(opacity)
}
