use gpui_kit::base::{Align, HoverCard, Placement};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::*;

use crate::ui::{kit, tip};

pub(in crate::ui) fn row(id: ElementId, trigger: impl IntoElement, cx: &App) -> HoverCard {
    HoverCard::new(id)
        .side(Placement::Right, Align::Start)
        .dismiss_on_press()
        .open_delay(tip::show_delay(cx))
        .close_delay(std::time::Duration::from_millis(130))
        .w_full()
        .trigger(trigger)
}

pub(in crate::ui) fn surface(
    title: impl Into<SharedString>,
    action: Option<AnyElement>,
    detail: impl IntoIterator<Item = String>,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let width = rems(21.)
        .to_pixels(window.rem_size())
        .min((window.viewport_size().width - px(16.)).max(px(0.)));
    kit::popup_surface(cx)
        .id("sidebar-hover-card")
        .tab_group()
        .w(width)
        .p_2()
        .text_sm()
        .whitespace_normal()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .child(div().flex_1().min_w_0().child(title.into()))
                .children(action),
        )
        .child(
            v_flex()
                .gap_0p5()
                .pt_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .children(detail.into_iter().map(|line| div().child(line))),
        )
}
