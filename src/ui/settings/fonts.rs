// Адаптировано из Zed: crates/settings_ui/src/components/font_picker.rs
//! Font selectors reuse the application's searchable picker and reversible
//! popup. The installed-family inventory is collected once at startup.

use super::picker_menu::{PickerMenu, PickerOwner};

use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::preferences::{FontPreferences, Preferences};
use crate::ui::kit::ButtonLabel as _;
use crate::ui::picker::{Choice, Picker};
use crate::ui::{fade, kit, motion, prefs, theme};

#[derive(Clone, Copy)]
enum Target {
    Interface,
    Chat,
    UserChat,
}

impl Target {
    fn value(self, fonts: &FontPreferences) -> Option<&str> {
        match self {
            Self::Interface => fonts.interface.as_deref(),
            Self::Chat => fonts.chat.as_deref(),
            Self::UserChat => fonts.user_chat.as_deref(),
        }
    }

    fn apply(self, prefs: &mut Preferences, value: Option<String>) {
        match self {
            Self::Interface => prefs.fonts.interface = value,
            Self::Chat => prefs.fonts.chat = value,
            Self::UserChat => prefs.fonts.user_chat = value,
        }
    }

    /// User-message samples inherit the same agent font as the chat itself.
    fn preview_family(self, requested: Option<&str>, cx: &App) -> Option<SharedString> {
        theme::resolve(requested, cx)
            .or_else(|| matches!(self, Self::UserChat).then(|| prefs::chat_font(cx)))
    }

    fn inherited(self) -> &'static str {
        match self {
            Self::Interface => "Из темы",
            Self::Chat => "Как интерфейс",
            Self::UserChat => "Как у ответов агента",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Interface => "Шрифт интерфейса",
            Self::Chat => super::client::CHAT_FONT.title,
            Self::UserChat => super::client::USER_CHAT_FONT.title,
        }
    }
}

pub(super) struct Fonts {
    pub(super) interface: FontSelector,
    pub(super) chat: FontSelector,
    pub(super) user_chat: FontSelector,
}

impl Fonts {
    pub fn new<V: 'static>(cx: &mut Context<V>) -> Self {
        Self {
            interface: FontSelector::new(Target::Interface, cx),
            chat: FontSelector::new(Target::Chat, cx),
            user_chat: FontSelector::new(Target::UserChat, cx),
        }
    }

    pub fn close(&self, window: &mut Window, cx: &mut App) {
        for selector in [&self.interface, &self.chat, &self.user_chat] {
            selector
                .control
                .update(cx, |state, cx| state.close(window, cx));
        }
    }
}

/// The control and its subscription belong to the same mounted selector.
pub(super) struct FontSelector {
    _changed: Subscription,
    control: Entity<FontControl>,
}

impl FontSelector {
    fn new<V: 'static>(target: Target, cx: &mut Context<V>) -> Self {
        let control = cx.new(|cx| FontControl::new(target, cx));
        let changed = cx.subscribe(&control, |_, _, _: &FontChanged, cx| cx.notify());
        Self {
            _changed: changed,
            control,
        }
    }

    pub(super) fn reset(&self, window: &mut Window, cx: &mut App) {
        self.control.update(cx, |state, cx| {
            state.close(window, cx);
            cx.notify();
        });
    }

    pub(super) fn element(&self) -> AnyElement {
        self.control.clone().into_any_element()
    }
}

/// Keep a missing saved family visible and clearable without rediscovering fonts.
fn choices(
    families: &[SharedString],
    current: Option<&str>,
    inherited: &str,
) -> Vec<Choice<Option<SharedString>>> {
    let mut options = Vec::with_capacity(families.len() + 2);
    options.push(Choice {
        label: inherited.to_owned().into(),
        value: None,
        selected: current.is_none(),
        group: None,
    });
    options.extend(families.iter().map(|family| Choice {
        label: family.clone(),
        value: Some(family.clone()),
        selected: current == Some(family.as_ref()),
        group: None,
    }));
    if let Some(current) = current
        && !families.iter().any(|family| family.as_ref() == current)
    {
        let family: SharedString = current.to_owned().into();
        options.push(Choice {
            label: family.clone(),
            value: Some(family),
            selected: true,
            group: None,
        });
    }
    options
}

struct FontControl {
    target: Target,
    menu: PickerMenu,
}

struct FontChanged;
impl EventEmitter<FontChanged> for FontControl {}

impl FontControl {
    fn new(target: Target, cx: &mut Context<Self>) -> Self {
        Self {
            target,
            menu: PickerMenu::new(cx),
        }
    }
}

impl PickerOwner for FontControl {
    fn menu(&mut self) -> &mut PickerMenu {
        &mut self.menu
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = choices(
            theme::installed(cx),
            self.target.value(&prefs::visual(cx).fonts),
            self.target.inherited(),
        );
        let owner = cx.weak_entity();
        let target = self.target;
        let picker = cx.new(|cx| {
            Picker::new(
                options,
                "".into(),
                "Шрифты не найдены".into(),
                window,
                cx,
                move |value: Option<SharedString>, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        let value = value.map(|value| value.to_string());
                        prefs::update_settings(cx, |prefs| this.target.apply(prefs, value));
                        this.close(window, cx);
                        // The settings page owns the reset marker and save-error
                        // notice; refresh it after this child commits a choice.
                        cx.emit(FontChanged);
                    });
                },
            )
            .height_limit(|window| {
                // The outer font popup has 6 scaled px of padding on each side.
                (motion::popup_inner_height(window)
                    - prefs::scaled(12.).to_pixels(window.rem_size()))
                .max(px(0.))
            })
            .search_label("Поиск шрифтов")
            .render_label(move |option, _, cx| {
                div()
                    .min_w_0()
                    .when_some(
                        target.preview_family(option.value.as_deref(), cx),
                        |label, family| label.font_family(family),
                    )
                    .child(fade::caption("caption", option.label.clone()))
                    .into_any_element()
            })
        });
        let focus = picker.read(cx).focus(cx);
        focus.focus(window, cx);
        let search = picker.read(cx).search_focus(cx);
        self.menu.show(picker.into(), focus, search, cx);
    }
}

impl Render for FontControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        motion::drive(window, cx);
        let selected = self.target.value(&prefs::visual(cx).fonts);
        let value = SharedString::from(selected.unwrap_or(self.target.inherited()));
        let family = self.target.preview_family(selected, cx);
        let mut style = window.text_style();
        if let Some(family) = &family {
            style.font_family = family.clone();
        }
        let font_size = prefs::scaled(14.).to_pixels(window.rem_size());
        let width = window
            .text_system()
            .shape_line(value.clone(), font_size, &[style.to_run(value.len())], None)
            .width();
        let root = div()
            .id("font-selector")
            .relative()
            .min_w_0()
            .max_w_full()
            .w(width + prefs::scaled(32.).to_pixels(window.rem_size()));
        let button = kit::button("font-trigger")
            .settings_selector(cx)
            .small()
            .faded_label(value)
            .render_label(move |label, clipped, _, _| {
                div()
                    .text_sm()
                    .min_w_0()
                    .when_some(family.clone(), |label, family| label.font_family(family))
                    .child(fade::faded(label).report_clipping(clipped))
                    .into_any_element()
            })
            .accessibility_label(self.target.label())
            .px_1p5()
            .min_w_0()
            .w_full();
        self.render_menu(root, button, 300., window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn unavailable_font_stays_selected_and_inheritance_is_a_separate_choice() {
        let families = vec!["Inter".into(), "Noto Sans".into()];
        let options = choices(&families, Some("Missing font"), "Из темы");
        assert_eq!(options.len(), 4);
        assert_eq!(options.iter().filter(|option| option.selected).count(), 1);
        assert_eq!(
            options.last().unwrap().value.as_deref(),
            Some("Missing font")
        );
        assert!(options.last().unwrap().selected);
        let inherited = choices(&families, None, "Как интерфейс");
        assert!(inherited[0].selected);
        assert_eq!(inherited[0].value, None);
        assert_eq!(choices(&families, Some("Inter"), "Из темы").len(), 3);
    }

    #[::core::prelude::v1::test]
    fn interface_and_chat_changes_and_resets_are_independent() {
        let mut prefs = Preferences::default();
        Target::Interface.apply(&mut prefs, Some("Interface font".into()));
        Target::Chat.apply(&mut prefs, Some("Chat font".into()));
        Target::UserChat.apply(&mut prefs, Some("User font".into()));
        Target::Interface.apply(&mut prefs, None);
        assert_eq!(prefs.fonts.interface, None);
        assert_eq!(prefs.fonts.chat.as_deref(), Some("Chat font"));
        Target::Interface.apply(&mut prefs, Some("Another interface font".into()));
        Target::Chat.apply(&mut prefs, None);
        assert_eq!(
            prefs.fonts.interface.as_deref(),
            Some("Another interface font")
        );
        assert_eq!(prefs.fonts.chat, None);
        assert_eq!(prefs.fonts.user_chat.as_deref(), Some("User font"));
        Target::UserChat.apply(&mut prefs, None);
        assert_eq!(prefs.fonts.user_chat, None);
    }
}
