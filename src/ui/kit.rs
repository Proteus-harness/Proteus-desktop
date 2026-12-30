// Адаптировано из Zed: crates/settings_ui/src/components/input_field.rs
// (thin input frames), crates/editor/src/element/mouse.rs (wheel bubbling).
// Popup surfaces follow Zed: crates/ui/src/traits/styled_ext.rs (elevated).
// Filled buttons follow Zed: crates/ui/src/components/button/button_like.rs.
//! gpui-kit controls as the client builds them. A focused control is ringed
//! only while the keyboard drives the window, so one focused by a click or
//! by the client itself stays plain. Hints are the tooltips of controls,
//! shown as the hints preference asks.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::FocusableExt as _;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::{
    App, ElementId, Hsla, MouseButton, Rems, SharedString, StatefulInteractiveElement, Styled,
};

pub(super) use super::keys::{keyboard, keyboard_input};
use super::prefs;
use super::tip::button_hints;
use crate::shortcuts::{self, Command};

mod controls;
mod copy_button;
mod disclosure;
mod frame;
pub(super) mod hover_card;
mod icon_button;
mod prompt;
pub(crate) use prompt::prompt;
mod selection;
mod setting_reset;
mod settings_row;
mod surface;
mod typography;
mod workspace_surface;
pub(crate) use controls::{Clipboard, Switch};
pub(crate) use copy_button::copy_button;
pub(crate) use disclosure::{DisclosureDensity, disclosure_header};
pub(crate) use frame::{
    Frame, RowRule, composer_background, composer_dock_background, surface_hover, surface_selected,
};
pub(crate) use icon_button::icon_button;
pub(crate) use selection::SelectionCopyMenu;
pub(crate) use setting_reset::setting_reset;
pub(crate) use settings_row::{RowFit, SettingsRow, settings_row};
pub(crate) use surface::{surface, surface_highlight};
pub(crate) use typography::MetricText;
pub(crate) use workspace_surface::WorkspaceSurface;

/// Caption and row metrics shared by the chat list and settings navigation.
pub(crate) fn compact_row_line_height() -> Rems {
    prefs::scaled(super::control_metrics::CAPTION_LINE)
}

pub(crate) fn compact_row_height() -> Rems {
    prefs::scaled(super::control_metrics::COMPACT_ROW_HEIGHT)
}

pub(crate) fn compact_row_gap() -> Rems {
    prefs::scaled(super::control_metrics::COMPACT_ROW_GAP)
}

/// Shared button captions and quiet surfaces. Icons, sizes, focus and
/// keyboard behavior stay native.
pub(crate) trait ButtonLabel {
    /// Settings controls use the theme's input fill, with native focus
    /// and disabled behavior.
    fn settings_control(self, cx: &App) -> Self;

    /// A settings dropdown with a quiet edge and the hover fill while open.
    fn settings_selector(self, cx: &App) -> Self;

    /// Transparent at rest; the same hover and committed fill as list rows,
    /// without the native Ghost variant's extra dark-mode attenuation.
    fn quiet(self, cx: &App) -> Self;

    /// Keep the full accessible name while the visible line fades instead
    /// of inserting the component's built-in ellipsis.
    fn faded_label(self, label: impl Into<SharedString>) -> Self;
}

impl ButtonLabel for Button {
    fn settings_control(self, cx: &App) -> Self {
        self.custom(settings_button_variant(cx, false)).border_0()
    }

    fn settings_selector(self, cx: &App) -> Self {
        super::shared::selector_face(
            self.custom(settings_button_variant(cx, true)),
            cx.theme().radius,
        )
        .border_on_hover(true)
    }

    fn quiet(self, cx: &App) -> Self {
        self.custom(
            ButtonCustomVariant::new(cx)
                .hover(cx.theme().list_hover)
                .active(cx.theme().sidebar_accent),
        )
    }

    fn faded_label(self, label: impl Into<SharedString>) -> Self {
        use gpui_kit::{IntoElement as _, ParentElement as _, Styled as _, div};
        let label = label.into();
        self.accessibility_label(label.clone())
            .label(label)
            .px_2p5()
            .min_h(prefs::scaled(26.))
            .render_label(|label, clipped, _, _| {
                div()
                    .text_sm()
                    .min_w_0()
                    .child(super::fade::faded(label).report_clipping(clipped))
                    .into_any_element()
            })
    }
}

fn settings_button_variant(cx: &App, selector: bool) -> ButtonCustomVariant {
    let theme = cx.theme();
    let fill = theme.input_background();
    let hover = fill.blend(theme.panel_header_hover);
    let variant = ButtonCustomVariant::new(cx).color(fill).hover(hover);
    if selector {
        variant.active(hover).border(settings_selector_border(cx))
    } else {
        variant.active(fill.blend(theme.list_active))
    }
}

fn settings_selector_border(cx: &App) -> Hsla {
    super::shared::selector_border(cx.theme().foreground)
}

pub(crate) fn button(id: impl Into<ElementId>) -> Button {
    use gpui_kit::IntoElement as _;
    button_hints(
        Button::new(id)
            .secondary()
            .border_0()
            .shadow_none()
            .focus_ring(keyboard())
            .render_label(|label, clipped, _, _| {
                super::fade::faded(label)
                    .report_clipping(clipped)
                    .into_any_element()
            }),
        None,
        None,
    )
}

pub(crate) fn switch(id: impl Into<ElementId>) -> Switch {
    Switch::new(id).focus_ring(keyboard())
}

pub(crate) fn checkbox(id: impl Into<ElementId>) -> Checkbox {
    Checkbox::new(id).focus_ring(keyboard())
}

/// Keep the native field's fill and geometry, with no decorative edge.
/// The theme supplies an independent input background. Hide only this
/// instance's border, preserving that fill and the custom-theme fallback.
pub(crate) fn input(state: &gpui_kit::Entity<InputState>) -> Input {
    Input::new(state)
        .focus_bordered(false)
        .border_color(gpui_kit::transparent_black())
}

/// Own the Unicode-trimmed field value, not a flattened copy of the whole editor.
pub(crate) fn trimmed_input(input: &InputState) -> String {
    let text = input.text();
    if let Some(text) = text.as_str() {
        return text.trim().to_owned();
    }
    fn padding<'a>(chunks: impl Iterator<Item = &'a str>, trim: fn(&str) -> &str) -> usize {
        let mut bytes = 0;
        for chunk in chunks {
            let kept = trim(chunk);
            bytes += chunk.len() - kept.len();
            if !kept.is_empty() {
                break;
            }
        }
        bytes
    }
    let start = padding(text.chunks(), str::trim_start);
    if start == text.len() {
        return String::new();
    }
    let trailing = padding(text.chunks_at(text.len()).0.reversed(), str::trim_end);
    if start == 0 && trailing == 0 {
        return text.into();
    }
    text.slice(start..text.len() - trailing).into()
}

/// Flat surface with clipped child paint for menus and popovers.
pub(crate) fn popup_surface(kind: super::shared::PopupKind, cx: &App) -> gpui_kit::Div {
    let theme = cx.theme();
    super::shared::popup(
        popup_text(cx),
        kind,
        theme.popover,
        theme.foreground,
        theme.radius_lg,
    )
    .text_color(theme.popover_foreground)
    .shadow_none()
    .overflow_hidden()
}

/// Popups can be anchored inside a message with its own font and size.
pub(super) fn popup_text(cx: &App) -> gpui_kit::Div {
    gpui_kit::div()
        .font_family(cx.theme().font_family.clone())
        .text_base()
}

/// Preformatted tool output and request previews share their geometry and
/// typography; callers supply selectable content and semantic error colors.
pub(crate) fn code_surface(cx: &App) -> gpui_kit::Div {
    let theme = cx.theme();
    gpui_kit::div()
        .w_full()
        .px_3()
        .py_2()
        .rounded(theme.radius_lg)
        .bg(theme.muted)
        .font_family(theme.mono_font_family.clone())
        .text_xs()
}

/// Textarea has no public focus-ring opt-out. Keep its native appearance and
/// reserve the shared transparent edge after disabling its bordered focus style.
pub(crate) fn textarea(state: &gpui_kit::Entity<TextareaState>, cx: &App) -> Textarea {
    Textarea::new(state).bordered(false).frame(cx)
}

/// Let the descendant editor consume wheel motion first. At either edge,
/// contain its unconsumed bubble instead of scrolling the surrounding page.
/// No default prevention: native scrolling, selection and drag are unchanged.
pub(crate) fn contain_scroll(content: impl gpui_kit::IntoElement) -> gpui_kit::Div {
    use gpui_kit::{InteractiveElement as _, ParentElement as _, div};
    div()
        .w_full()
        .min_w_0()
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(content)
}

/// A clickable row or card that Tab reaches like a button: Enter or Space
/// presses it, and it is marked while the keyboard holds focus on it. A
/// mouse press leaves focus where it was, as with buttons.
pub(crate) trait Pressable: StatefulInteractiveElement + Styled {
    /// Quiet tool headings brighten their text without adding a fill; child
    /// status/error colors and the expanded body keep their own appearance.
    fn disclosure(self, cx: &App) -> Self {
        let theme = cx.theme();
        self.pressable(cx)
            .cursor_pointer()
            .rounded(theme.radius)
            .text_color(theme.muted_foreground)
            .hover(|style| style.text_color(theme.foreground))
    }

    /// Text-sized chat headings keep hover, focus and click on the visible
    /// trigger. The surrounding row may fill the transcript without making
    /// its unused width an interactive disclosure.
    fn inline_disclosure(self, cx: &App) -> Self {
        self.disclosure(cx).flex_initial().self_start().max_w_full()
    }

    /// Operational chat labels are quieter than settings labels. Keep their
    /// foreground hover and hit region on the compact caption, not the row.
    fn chat_disclosure(self, cx: &App) -> Self {
        self.inline_disclosure(cx)
            .text_color(cx.theme().chat_secondary_foreground)
    }

    /// The header shares its panel's painted curve, including at large radii.
    fn disclosure_surface(self, cx: &App) -> Self
    where
        Self: gpui_kit::ParentElement,
    {
        let theme = cx.theme();
        let row = self
            .disclosure(cx)
            .relative()
            .rounded(theme.radius_lg)
            .text_color(theme.foreground);
        let row = if keyboard() {
            // Focus is a text marker: a separate header quad would escape
            // the panel's larger curve, and the canvas would cover its fill.
            row.focus(move |style| {
                style
                    .bg(theme.transparent)
                    .text_color(theme.foreground)
                    .underline()
            })
        } else {
            row
        };
        row.group("disclosure-surface")
            .child(surface::surface_header("disclosure-surface", cx))
    }

    fn pressable(self, cx: &App) -> Self {
        let ring = cx.theme().ring;
        let row = self.focusable().tab_stop(true);
        let row = if keyboard() {
            row.focus(move |style| pressable_focus(style, ring))
        } else {
            row
        };
        row.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
    }
}

impl<E: StatefulInteractiveElement + Styled> Pressable for E {}

/// The focus marker composes over a control's current state. In particular,
/// focusing a selected card must not replace its fill, foreground or border.
/// A zero-blur inset stroke stays inside the existing rounded bounds and does
/// not change layout, including on rows without a reserved border.
fn pressable_focus(
    style: gpui_kit::StyleRefinement,
    ring: gpui_kit::Hsla,
) -> gpui_kit::StyleRefinement {
    style.shadow(vec![
        gpui_kit::BoxShadow::new(gpui_kit::px(0.), gpui_kit::px(0.), ring)
            .spread_radius(gpui_kit::px(1.))
            .inset(),
    ])
}

/// Moves focus to the next or the previous stop inside `container`, coming
/// round from its end to its start.
pub(crate) fn cycle_focus(
    container: &gpui_kit::FocusHandle,
    forward: bool,
    window: &mut gpui_kit::Window,
    cx: &mut App,
) {
    let start = window.focused(cx);
    // The container itself is no stop, so a walk from it never comes back
    // to it when it holds no stops either.
    for _ in 0..256 {
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        let focused = window.focused(cx);
        if container.contains_focused(window, cx) || focused == start {
            return;
        }
    }
}

/// Moves focus to the next or the previous stop inside `container`; at its
/// end the focus stays where it was, and the result says whether it moved.
pub(crate) fn step_focus(
    container: &gpui_kit::FocusHandle,
    forward: bool,
    window: &mut gpui_kit::Window,
    cx: &mut App,
) -> bool {
    let start = window.focused(cx);
    if forward {
        window.focus_next(cx);
    } else {
        window.focus_prev(cx);
    }
    if container.contains_focused(window, cx) && window.focused(cx) != start {
        return true;
    }
    if let Some(start) = start {
        window.focus(&start, cx);
    }
    false
}

/// The first shortcut of a window command, as people read it.
pub(crate) fn command_keys(command: Command, cx: &App) -> Option<String> {
    let chords = prefs::current(cx).shortcuts.chords(command);
    chords.first().map(|chord| shortcuts::label(chord))
}

pub(crate) trait Hint: Sized {
    /// A tooltip saying what the control does and how to reach it from
    /// the keyboard, filtered by the hints preference.
    fn hint_keys(self, text: &str, keys: Option<&str>, cx: &App) -> Self;

    fn hint(self, text: &str, cx: &App) -> Self {
        self.hint_keys(text, None, cx)
    }
}

impl Hint for Button {
    fn hint_keys(self, text: &str, keys: Option<&str>, _: &App) -> Self {
        let text = SharedString::from(text);
        button_hints(self.named_icon(&text), Some(text), keys.map(Into::into))
    }
}

#[cfg(test)]
mod hint_tests {
    use crate::preferences::{Hints, TitleHint};
    use crate::ui::tip::{TooltipContent, button_title};

    fn content(
        title: Option<&str>,
        description: Option<&str>,
        shortcut: Option<&str>,
    ) -> TooltipContent {
        TooltipContent::expected(title, description, shortcut, None)
    }

    #[test]
    fn tooltip_parts_can_be_enabled_independently() {
        for (title, description, shortcut) in [
            (false, false, false),
            (false, false, true),
            (false, true, false),
            (false, true, true),
            (true, false, false),
            (true, false, true),
            (true, true, false),
            (true, true, true),
        ] {
            let parts = TooltipContent::filtered(
                Hints {
                    title: if title {
                        TitleHint::Always
                    } else {
                        TitleHint::Never
                    },
                    description,
                    shortcut,
                    ..Hints::default()
                },
                Some(("Сохранить", false)),
                Some("Сохранить настройки"),
                Some("Ctrl+Enter"),
                None,
            );
            if !title && !description && !shortcut {
                assert_eq!(parts, None);
                continue;
            }
            assert_eq!(
                parts,
                Some(content(
                    title.then_some("Сохранить"),
                    description.then_some("Сохранить настройки"),
                    shortcut.then_some("Ctrl+Enter"),
                ))
            );
        }
    }

    #[test]
    fn icon_names_remain_discoverable_without_overriding_visible_labels() {
        let name = button_title(None, false, Some("Новый чат"));
        assert_eq!(
            TooltipContent::filtered(Hints::default(), name, None, None, None),
            Some(content(Some("Новый чат"), None, None))
        );
        assert_eq!(
            TooltipContent::filtered(
                Hints {
                    title: TitleHint::Never,
                    ..Hints::default()
                },
                name,
                None,
                None,
                None
            ),
            None
        );
        assert_eq!(
            button_title(Some("Сохранить"), false, Some("Сохранить изменения")),
            Some(("Сохранить", false))
        );
        assert_eq!(button_title(None, false, None), None);
    }

    #[test]
    fn setting_context_follows_description_and_not_shortcut() {
        let hints = Hints {
            title: TitleHint::Never,
            description: true,
            shortcut: false,
            ..Hints::default()
        };
        assert_eq!(
            TooltipContent::filtered(
                hints,
                Some(("Модель", false)),
                Some("Выбор модели"),
                None,
                Some("model.name")
            ),
            Some(TooltipContent::expected(
                None,
                Some("Выбор модели"),
                None,
                Some("model.name")
            ))
        );
        assert_eq!(
            TooltipContent::filtered(
                Hints {
                    description: false,
                    shortcut: true,
                    ..hints
                },
                Some(("Модель", true)),
                Some("Выбор модели"),
                None,
                Some("model.name")
            ),
            None
        );
        assert_eq!(
            TooltipContent::filtered(
                Hints {
                    title: TitleHint::Always,
                    description: false,
                    ..hints
                },
                Some(("Модель", false)),
                Some("Выбор модели"),
                None,
                Some("model.name")
            ),
            Some(content(Some("Модель"), None, None))
        );
    }

    #[test]
    fn fitting_caption_drops_only_the_repeated_hint() {
        let hints = Hints::default();
        let title = Some(("Сохранить", false));
        let same = Some("Сохранить");
        assert_eq!(
            TooltipContent::filtered(hints, title, same, None, None),
            None
        );
        assert_eq!(
            TooltipContent::filtered(hints, title, same, Some("Ctrl+S"), None),
            Some(content(None, None, Some("Ctrl+S")))
        );
        assert_eq!(
            TooltipContent::filtered(hints, title, Some("Записать изменения"), None, None),
            Some(content(None, Some("Записать изменения"), None))
        );
        let icon = button_title(None, false, same);
        assert_eq!(
            TooltipContent::filtered(hints, icon, same, None, None),
            Some(content(same, None, None))
        );
        assert_eq!(
            TooltipContent::filtered(
                Hints {
                    title: TitleHint::Never,
                    ..hints
                },
                icon,
                same,
                None,
                None
            ),
            Some(content(None, same, None))
        );
    }

    #[test]
    fn clipped_title_and_matching_description_form_one_tooltip() {
        let hints = Hints::default();
        assert_eq!(
            TooltipContent::filtered(hints, Some(("Сохранить", false)), None, None, None),
            None
        );
        assert_eq!(
            TooltipContent::filtered(hints, Some(("Сохранить", true)), None, None, None),
            Some(content(Some("Сохранить"), None, None))
        );
        assert_eq!(
            TooltipContent::filtered(
                hints,
                Some(("Сохранить", true)),
                Some("Сохранить"),
                Some("Ctrl+S"),
                None
            ),
            Some(content(Some("Сохранить"), None, Some("Ctrl+S")))
        );
        assert_eq!(
            TooltipContent::filtered(hints, Some(("", true)), Some(""), Some(""), None),
            None
        );
        assert_eq!(
            TooltipContent::filtered(
                Hints {
                    title: TitleHint::Never,
                    description: false,
                    shortcut: true,
                    ..Hints::default()
                },
                None,
                Some("Сохранить"),
                None,
                None
            ),
            None
        );
    }

    #[test]
    fn multiline_description_remains_description_rather_than_becoming_a_title() {
        assert_eq!(
            TooltipContent::filtered(
                Hints {
                    title: TitleHint::Always,
                    ..Hints::default()
                },
                Some(("Модель", false)),
                Some("Первая строка\nВторая строка"),
                Some("Ctrl+M"),
                None
            ),
            Some(content(
                Some("Модель"),
                Some("Первая строка\nВторая строка"),
                Some("Ctrl+M")
            ))
        );
    }
}

#[cfg(test)]
mod pressable_tests {
    use super::pressable_focus;
    use gpui_kit::{BoxShadow, StyleRefinement, Styled, px, rgb};

    #[::core::prelude::v1::test]
    fn focus_keeps_selected_fill_text_border_and_geometry() {
        let ring = rgb(0x77bbee).into();
        let selected = StyleRefinement::default()
            .bg(rgb(0x303844))
            .text_color(rgb(0xf0cc77))
            .border_1()
            .border_color(rgb(0x558855))
            .rounded(px(12.));
        let focused = pressable_focus(selected.clone(), ring);

        assert_eq!(focused.background, selected.background);
        assert_eq!(focused.text, selected.text);
        assert_eq!(focused.border_color, selected.border_color);
        assert_eq!(focused.border_widths, selected.border_widths);
        assert_eq!(focused.corner_radii, selected.corner_radii);
        assert_eq!(
            focused.box_shadow,
            Some(vec![
                BoxShadow::new(px(0.), px(0.), ring)
                    .spread_radius(px(1.))
                    .inset(),
            ])
        );
    }
}
