//! Selection shared by navigation and data rows: an inset rounded surface,
//! independent of table rules and the keyboard-only focus outline.
use super::{control_metrics, prefs, shared};
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(crate) fn background(
    selected: bool,
    cursor: bool,
    group: &'static str,
    inset: bool,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let hover = theme.tokens.list_hover;
    div()
        .absolute()
        .inset_0()
        .when(inset, |s| {
            s.left(prefs::scaled(3.))
                .right(prefs::scaled(3.))
                .top(prefs::scaled(2.))
                .bottom(prefs::scaled(2.))
        })
        .rounded(theme.radius)
        .when(selected, |s| s.bg(theme.tokens.sidebar_accent))
        .when(!selected && cursor, |s| s.bg(hover))
        .when(!selected, |s| s.group_hover(group, move |s| s.bg(hover)))
}

pub(crate) fn focus(cx: &App) -> Div {
    div()
        .absolute()
        .left(prefs::scaled(3.))
        .right(prefs::scaled(3.))
        .top(prefs::scaled(2.))
        .bottom(prefs::scaled(2.))
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().ring)
}

/// Both native menu options and searchable rows resolve the same theme roles.
pub(crate) fn menu_mark(theme: &Theme) -> shared::ChoiceMark {
    shared::ChoiceMark::new(
        theme.radius,
        theme.background.blend(theme.popover),
        theme.list_active_border,
        Icon::new(IconName::Check)
            .size(prefs::scaled(control_metrics::CHECK))
            .text_color(theme.foreground),
    )
}

/// A committed single-choice value, independent of the menu's hover/keyboard
/// cursor. The menu retains its native navigation and intrinsic text width;
/// the selected value uses the same inset surface as rows and model choices.
pub(crate) fn menu_option(label: impl Into<SharedString>, selected: bool) -> PopupMenuItem {
    menu_option_with_color(label, selected, |_| None)
}

pub(crate) fn menu_option_with_color(
    label: impl Into<SharedString>,
    selected: bool,
    foreground: impl Fn(&Theme) -> Option<Hsla> + 'static,
) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |window, cx| {
        let theme = cx.theme();
        let width = shared::menu_option_width(label.clone(), window);
        shared::menu_option(
            super::fade::caption("menu-option-caption", label.clone()),
            selected.then(|| menu_mark(theme)),
        )
        .id("menu-option")
        .aria_label(label.clone())
        .aria_selected(selected)
        .w(width)
        .when_some(foreground(theme), |row, color| row.text_color(color))
    })
}
