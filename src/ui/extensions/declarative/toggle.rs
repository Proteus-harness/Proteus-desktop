// Адаптировано из Zed: crates/ui/src/components/toggle.rs, crates/ui/src/components/diff_stat.rs, crates/ui/src/components/chip.rs
//! Small pieces of rows: a three-state checkbox, a diff stat and counter
//! and label chips, sized like their Zed counterparts.

use crate::declarative::tree::Check;
use crate::ui::prefs;
use crate::ui::tip::{Tip as _, TooltipAnchor};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// A 16 px box in a 20 px hit area: a check when on, a dash when mixed.
pub(super) fn checkbox(id: impl Into<ElementId>, state: Check, cx: &App) -> Stateful<Div> {
    let id = id.into();
    let theme = cx.theme();
    let group = SharedString::from(format!("check-{id}"));
    let sidebar = theme.background.blend(theme.sidebar);
    let surface = sidebar.blend(theme.secondary);
    let surroundings = [
        sidebar,
        sidebar.blend(theme.sidebar_accent),
        sidebar.blend(theme.list_hover),
        surface,
    ];
    let mark = readable_on(theme.primary, &[surface], theme.foreground, 3.);
    let outline = readable_on(theme.input, &surroundings, theme.foreground, 3.);
    let selected_outline = readable_on(mark, &surroundings, theme.foreground, 3.);
    let icon = match state {
        Check::On => Some(Lucide::Check),
        Check::Mixed => Some(Lucide::Minus),
        Check::Off => None,
    };
    h_flex()
        .id(id)
        .group(group.clone())
        .flex_none()
        .size(prefs::scaled(20.))
        .justify_center()
        .cursor_pointer()
        .child(
            h_flex()
                .flex_none()
                .justify_center()
                .size(prefs::scaled(16.))
                .rounded(px(3.))
                .border_1()
                .border_color(outline)
                .bg(theme.secondary)
                .when(state != Check::Off, |check| {
                    check.border_color(selected_outline)
                })
                .group_hover(group, move |check| check.border_color(selected_outline))
                .children(icon.map(|icon| Icon::new(icon).xsmall().tone(IconTone::Custom(mark)))),
        )
}

/// `+added −deleted` in the success and danger colors.
pub(super) fn diff_stat(added: u64, deleted: u64, cx: &App) -> Div {
    crate::ui::diff::stat(added as usize, deleted as usize, cx)
}

/// A muted number on the same flat fill as label chips.
pub(super) fn chip(count: usize, cx: &App) -> Div {
    frame(cx).flex_none().child(count.to_string())
}

/// A muted label on the same fill, such as a tag; like Zed's truncating
/// `Chip` it gives way when the row is short of room.
pub(super) fn label_chip(label: impl Into<SharedString>, cx: &App) -> Div {
    let anchor = TooltipAnchor::default();
    frame(cx)
        .tip_anchor(anchor.clone())
        .min_w_0()
        .overflow_hidden()
        .child(crate::ui::fade::caption("chip-caption", label.into()).anchor(anchor))
}

fn frame(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .px_1()
        .rounded(px(3.))
        .border_1()
        .border_color(theme.transparent)
        .bg(theme.secondary)
        .text_xs()
        .line_height(prefs::scaled(14.))
        .text_color(theme.muted_foreground)
}
