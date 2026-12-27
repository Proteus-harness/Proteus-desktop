// Адаптировано из Zed: crates/settings_ui/src/components/dropdown.rs (intrinsic dropdown width)
//! Building blocks of settings pages: sections, cards, rows, chips, radio
//! cards and select menus.

mod package_item;
pub(super) use package_item::{package_heading, package_heading_with_icon, package_icon};

use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::{Frame as _, RowRule as _};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
pub(super) use gpui_kit::component::IconTone as Tone;
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ui::fade::faded;
use crate::ui::kit::Pressable as _;
use crate::ui::kit::{self, RowFit};
use crate::ui::prefs;

/// Inputs for numbers and other short values.
pub(super) const SHORT_INPUT_WIDTH: f32 = 112.;

pub(super) fn hashed_id(name: &'static str, key: &impl Hash) -> ElementId {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    ElementId::NamedInteger(name.into(), hasher.finish())
}

/// Marks unsaved edits in navigation, headings and rows.
pub(super) fn changed_dot(cx: &App) -> impl IntoElement + use<> {
    div()
        .size(px(6.))
        .flex_none()
        .rounded_full()
        .bg(cx.theme().warning)
}

/// Feedback for async operations. Its fixed space keeps the list viewport
/// stable; long diagnostics scroll within the footer.
pub(super) fn operation_status(
    id: &'static str,
    status: Option<(SharedString, bool)>,
    busy: bool,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    div()
        .flex_none()
        .h(prefs::scaled(48.))
        .px_6()
        .bg(theme.background)
        .child(
            div()
                .id(id)
                .size_full()
                .overflow_y_scroll()
                .children(status.map(|(text, error)| {
                    let pending = busy && !error;
                    h_flex()
                        .min_h(prefs::scaled(48.))
                        .py_2()
                        .gap_2()
                        .items_start()
                        .text_sm()
                        .text_color(if error {
                            crate::ui::theme::danger_text(theme)
                        } else if pending {
                            theme.muted_foreground
                        } else {
                            crate::ui::theme::success_text(theme)
                        })
                        .child(div().flex_none().mt_0p5().child(if pending {
                            crate::ui::motion::Spinner::new().small().into_any_element()
                        } else {
                            Icon::new(if error {
                                IconName::TriangleAlert
                            } else {
                                IconName::Check
                            })
                            .tone(if error {
                                IconTone::Danger
                            } else {
                                IconTone::Success
                            })
                            .small()
                            .into_any_element()
                        }))
                        .child(div().flex_1().min_w_0().child(text))
                }))
                .map(|view| crate::ui::wheel::fades::plain(id, view, theme.background)),
        )
}

/// Titled part of a page: heading with an optional hint and action, then
/// the body.
pub(super) fn section(
    title: impl Into<SharedString>,
    hint: Option<SharedString>,
    action: Option<AnyElement>,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    crate::ui::shared::section()
        .child(
            h_flex()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1p5()
                .items_end()
                .child(
                    v_flex()
                        .flex_1()
                        .flex_basis(prefs::scaled(200.))
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().font_semibold().child(title.into()))
                        .children(hint.map(|hint| {
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(hint)
                        })),
                )
                .children(action.map(|action| div().ml_auto().max_w_full().child(action))),
        )
        .child(body)
}

/// Rounded card with quiet, inset hairline dividers between rows.
pub(super) fn card(rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> AnyElement {
    kit::surface(
        group_box(cx).children(
            rows.into_iter()
                .enumerate()
                .map(|(ix, row)| card_cell(row, ix > 0, cx)),
        ),
        cx,
    )
}

/// The same divider and keyboard-reveal behavior in fixed and disclosed rows.
pub(super) fn card_cell(row: AnyElement, divider: bool, cx: &App) -> Div {
    super::reveal::cell(cx)
        .when(divider, |cell| cell.row_rule(cx))
        .child(row)
}

/// One surface for cards and every depth of foldable parameter groups.
fn group_box(cx: &App) -> Div {
    crate::ui::shared::card(cx.theme().radius_lg)
}

/// The whole disclosure owns its surface, including its persistent header.
/// The caller retains the common reveal animation around the body.
pub(super) fn nested_group(
    header: impl IntoElement,
    body: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    kit::surface(
        v_flex()
            .disclosure_frame(cx)
            .m_1p5()
            .child(header)
            .children(body),
        cx,
    )
}

/// Equal side insets, without a separate rule under the chevron.
pub(super) fn nested(body: impl IntoElement) -> Div {
    div().px_2().pb_1p5().child(body)
}

/// Muted explanatory text inside a card or under a heading.
pub(super) fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .px_4()
        .py_2()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

/// Title with a compact control or an editor below. Descriptions use the
/// title's tooltip.
pub(super) fn row(
    title: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    vertical: bool,
    cx: &App,
) -> kit::SettingsRow {
    row_with_reset(title, description, control, vertical, None, cx)
}

/// A per-setting reset lives next to the caption, just like module overrides.
pub(super) fn row_with_reset(
    title: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    vertical: bool,
    reset: Option<AnyElement>,
    cx: &App,
) -> kit::SettingsRow {
    let title: SharedString = title.into();
    let id = hashed_id("row-title", &title);
    let title = h_flex()
        .min_w_0()
        .gap_1()
        .items_center()
        .child(described(id, title, description, None, cx))
        .children(reset);
    kit::settings_row(
        title,
        control,
        if vertical {
            RowFit::Below
        } else {
            RowFit::Fixed
        },
    )
}

/// One caption and optional information mark own one tooltip. Title clipping
/// and description preferences apply independently; config keys accompany
/// descriptions as semantic context rather than keyboard shortcuts.
pub(super) fn described(
    id: ElementId,
    title: SharedString,
    about: Option<SharedString>,
    key: Option<SharedString>,
    cx: &App,
) -> AnyElement {
    let about = about.and_then(trim_description);
    let details = about.is_some() || key.is_some();
    crate::ui::fade::caption(id, title)
        .description(about)
        .context(key)
        .when(details, |caption| {
            caption.suffix(
                Icon::new(Lucide::Info)
                    .xsmall()
                    .flex_none()
                    .text_color(cx.theme().muted_foreground.opacity(0.7)),
            )
        })
        .into_any_element()
}

fn trim_description(text: SharedString) -> Option<SharedString> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == text.len() {
        Some(text)
    } else {
        Some(trimmed.into())
    }
}

/// `described` for identifiers: tool, module and skill names.
pub(super) fn named(
    id: ElementId,
    name: impl Into<SharedString>,
    about: Option<SharedString>,
    key: Option<SharedString>,
    cx: &App,
) -> Div {
    div()
        .min_w_0()
        .font_family(cx.theme().mono_font_family.clone())
        .child(described(id, name.into(), about, key, cx))
}

/// Row of a listed item: its name on the left, chips and controls on the
/// right. Controls may wrap their own chips without moving the whole field.
pub(super) fn item_row(
    title: impl IntoElement,
    trailing: impl IntoIterator<Item = AnyElement>,
) -> kit::SettingsRow {
    kit::settings_row(
        title,
        h_flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .justify_end()
            .children(trailing),
        RowFit::Fixed,
    )
}

/// The page owns the draft rule and click handler. Only the row layout is shared.
pub(super) fn switch_row(
    name: Div,
    changed: bool,
    chips: Vec<Div>,
    switch: kit::Switch,
    cx: &App,
) -> kit::SettingsRow {
    let title = h_flex()
        .min_w_0()
        .gap_2()
        .items_center()
        .child(name)
        .when(changed, |line| line.child(changed_dot(cx)));
    let chips = chips.into_iter().map(IntoElement::into_any_element);
    item_row(title, chips.chain([switch.into_any_element()]))
}

/// Undo mark beside a title, for values set in the profile.
pub(super) fn reset_mark(
    id: ElementId,
    hint: &str,
    reset: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    kit::setting_reset(id, hint.to_owned(), reset, cx)
}

pub(super) fn chip(text: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let theme = cx.theme();
    let colors = crate::ui::theme::tone_surface(tone, 0.1, theme);
    div()
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .rounded(theme.radius / 2.)
        .text_xs()
        .text_color(colors.ink)
        .bg(colors.fill)
        .child(text.into())
}

pub(super) fn mono(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .font_family(cx.theme().mono_font_family.clone())
        .child(text.into())
}

/// Monospace label on one line that fades out where it runs out of room.
pub(super) fn mono_line(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .min_w_0()
        .font_family(cx.theme().mono_font_family.clone())
        .child(faded(text))
}

/// Selectable card of a radio group.
pub(super) fn radio_card(
    id: ElementId,
    selected: bool,
    title: impl IntoElement,
    hint: Option<SharedString>,
    badge: Option<Div>,
    select: impl Fn(&mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let background = theme.background;
    let indicator = if selected {
        readable_on(
            theme.primary,
            &[background.blend(kit::surface_selected(cx))],
            theme.foreground,
            3.,
        )
    } else {
        readable_on(
            theme.input,
            &[
                background.blend(theme.group_box),
                background.blend(kit::surface_hover(cx)),
            ],
            theme.foreground,
            3.,
        )
    };
    let dot = div()
        .mt(px(2.))
        .size(prefs::scaled(16.))
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(indicator)
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |dot| {
            dot.child(div().size(px(8.)).rounded_full().bg(indicator))
        });
    h_flex()
        .id(id)
        .gap_3()
        .items_start()
        .px_4()
        .min_h(kit::compact_row_height())
        .py_1()
        .surface_frame(cx)
        .cursor_pointer()
        .pressable(cx)
        .text_color(theme.group_box_foreground)
        .map(|card| {
            if selected {
                card.bg(kit::surface_selected(cx))
            } else {
                card.bg(theme.group_box)
            }
        })
        // Keep hover tracking registered while selected so leaving the card
        // clears GPUI's cached pointer state before another card is chosen.
        .hover(|card| {
            if selected {
                card
            } else {
                card.bg(kit::surface_hover(cx))
            }
        })
        .child(dot)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_sm().font_medium().child(title))
                .children(hint.map(|hint| {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(hint)
                }))
                .when_some(badge, |text, badge| {
                    text.child(h_flex().flex_wrap().gap_1().child(badge))
                }),
        )
        .on_click(move |_, _, cx| select(cx))
}

/// Row that opens or closes a nested block.
pub(super) fn disclosure(
    id: ElementId,
    open: bool,
    label: impl IntoElement,
    changed: bool,
    toggle: impl Fn(&mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let chevron_id = ElementId::Name(format!("{id}-chevron").into());
    kit::disclosure_header(id, kit::DisclosureDensity::Settings, cx)
        .child(crate::ui::motion::chevron(
            chevron_id,
            open,
            theme.muted_foreground,
            cx,
        ))
        .child(label)
        .when(changed && !open, |row| row.child(changed_dot(cx)))
        .on_click(move |_, _, cx| toggle(cx))
}

pub(super) struct MenuOption<T> {
    pub label: SharedString,
    pub value: T,
    pub checked: bool,
}

/// A saved value still names the button even if it can no longer be picked.
pub(super) fn choice_rows<T: Copy + PartialEq>(
    choices: &[(T, &'static str)],
    current: T,
    allowed: impl Fn(T) -> bool,
) -> (Option<&'static str>, Vec<MenuOption<T>>) {
    let mut selected = None;
    let mut rows = Vec::with_capacity(choices.len());
    for &(value, label) in choices {
        let checked = value == current;
        if checked {
            selected.get_or_insert(label);
        }
        if allowed(value) {
            rows.push(MenuOption {
                label: label.into(),
                value,
                checked,
            });
        }
    }
    (selected, rows)
}

/// Filled button opening a single-choice list; `select` receives its value.
pub(super) fn select_menu<T: Clone + 'static>(
    id: ElementId,
    label: impl Into<SharedString>,
    options: Vec<MenuOption<T>>,
    select: impl Fn(T, &mut App) + 'static,
) -> AnyElement {
    select_menu_in(id, label, options, move |choice, _, cx| select(choice, cx))
}

/// A choice that reveals a text editor can hand focus to it in the same window.
pub(super) fn select_menu_in<T: Clone + 'static>(
    id: ElementId,
    label: impl Into<SharedString>,
    options: Vec<MenuOption<T>>,
    select: impl Fn(T, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let select = Rc::new(select);
    let options = Rc::new(options);
    if options.len() > crate::ui::picker::VISIBLE {
        return super::picker_menu::Searchable {
            id,
            label: label.into(),
            options: Rc::new(move |_| options.clone()),
            select,
        }
        .into_any_element();
    }
    selector_menu(id, label, move |menu: PopupMenu, _, _| {
        // Intrinsic width and viewport bounds come from the common menu.
        options.iter().fold(menu, |menu, option| {
            let (select, value) = (select.clone(), option.value.clone());
            menu.item(
                crate::ui::selection::menu_option(option.label.clone(), option.checked)
                    .on_click(move |_, window, cx| select(value.clone(), window, cx)),
            )
        })
    })
}

/// Project the catalog only when the searchable model picker is opened.
pub(super) fn select_menu_on_open<T: Clone + 'static>(
    id: ElementId,
    label: impl Into<SharedString>,
    options: impl Fn(&App) -> Vec<MenuOption<T>> + 'static,
    select: impl Fn(T, &mut Window, &mut App) + 'static,
) -> AnyElement {
    super::picker_menu::Searchable {
        id,
        label: label.into(),
        options: Rc::new(move |cx| Rc::new(options(cx))),
        select: Rc::new(select),
    }
    .into_any_element()
}

/// The same trigger, anchored popup and motion for single and multiple choices.
pub(super) fn selector_menu(
    id: ElementId,
    label: impl Into<SharedString>,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> AnyElement {
    crate::ui::context::menu_button(
        ElementId::Name(format!("settings-menu-{id:?}").into()),
        kit::button(id)
            .faded_label(label)
            .px_1p5()
            .small()
            .min_w_0()
            .max_w_full(),
        true,
        build,
    )
    .settings_selector()
    .min_w_0()
    .max_w_full()
    .into_any_element()
}

// Адаптировано из Zed: crates/settings_ui/src/settings_ui.rs (SubPageLink).
// The same text action opens a settings destination or its local instructions.
pub(super) fn settings_action(
    id: ElementId,
    label: impl Into<SharedString>,
    cx: &App,
) -> gpui_kit::component::button::Button {
    kit::button(id).faded_label(label).quiet(cx).xsmall().child(
        Icon::new(Lucide::ChevronRight)
            .xsmall()
            .tone(IconTone::Muted),
    )
}

// Every internal link follows the same exact destination.
impl super::SettingsView {
    pub(super) fn settings_link(
        &self,
        id: ElementId,
        label: impl Into<SharedString>,
        target: super::spot::Destination,
        cx: &Context<Self>,
    ) -> AnyElement {
        settings_action(id, label, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.go_to(&target, window, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn description_trimming_keeps_existing_text_when_already_normalized() {
    let text = SharedString::new_static("Описание инструмента, которое уже не требует обрезки");
    let bytes = text.as_ptr();
    assert_eq!(trim_description(text).unwrap().as_ptr(), bytes);
    assert_eq!(
        trim_description("\u{a0}  Заголовок с пробелом \u{2003}\n".into()).as_deref(),
        Some("Заголовок с пробелом")
    );
    assert!(trim_description("\u{2003}\n".into()).is_none());
    assert!(trim_description("".into()).is_none());
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn choice_rows_keep_the_saved_label_without_checking_a_substitute() {
    let places = [(1, "Слева"), (2, "Сверху")];
    let (label, rows) = choice_rows(&places, 2, |v| v == 1);
    assert_eq!(label, Some("Сверху"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value, 1);
    assert!(!rows[0].checked);
}
