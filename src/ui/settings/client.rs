// Адаптировано из Zed: crates/settings_ui/src/settings_ui.rs (render_settings_item_layout)
//! Client pages: preferences of this device, applied immediately.

use gpui_kit::component::*;
use gpui_kit::*;

use super::SettingsView;
use super::sizes::slider;
use super::widgets::{
    MenuOption, card, hashed_id, reset_mark, row_with_reset, section, select_menu,
};
use crate::preferences::{
    LabelTruncation, MotionPreference, Notifications, Preference, Preferences, SendMode,
    ThemePreference, TitleHint,
};
use crate::shortcuts::{Command, Shortcuts, label};
use crate::ui::kit;
use crate::ui::prefs::{self, ClientPreferences};
use crate::ui::theme::{self, ThemeProblems};

const THEMES: [(ThemePreference, &str); 3] = [
    (ThemePreference::System, "Как в системе"),
    (ThemePreference::Dark, "Тёмная"),
    (ThemePreference::Light, "Светлая"),
];

const MOTIONS: [(MotionPreference, &str); 3] = [
    (MotionPreference::Full, "Полные"),
    (MotionPreference::Reduced, "Уменьшенные"),
    (MotionPreference::Off, "Выключены"),
];

const TRUNCATIONS: [(LabelTruncation, &str); 2] = [
    (LabelTruncation::Fade, "Плавное затемнение"),
    (LabelTruncation::Ellipsis, "Многоточие"),
];

const HINT_TITLES: [(TitleHint, &str); 3] = [
    (TitleHint::Clipped, "Только обрезанное"),
    (TitleHint::Always, "Всегда"),
    (TitleHint::Never, "Никогда"),
];

const SCALES: [(u16, &str); 9] = [
    (75, "75%"),
    (80, "80%"),
    (90, "90%"),
    (100, "100%"),
    (110, "110%"),
    (125, "125%"),
    (150, "150%"),
    (175, "175%"),
    (200, "200%"),
];

const SEND_MODES: [(SendMode, &str); 2] = [
    (SendMode::Enter, "Enter"),
    (SendMode::CtrlEnter, "Ctrl + Enter"),
];

const NOTIFICATIONS: [(Notifications, &str); 2] = [
    (Notifications::Background, "Когда окно в фоне"),
    (Notifications::Off, "Выключены"),
];

/// Title and explanation of a client row, shared with the settings search.
pub(super) struct RowText {
    pub(super) field: Preference,
    pub(super) title: &'static str,
    pub(super) about: Option<&'static str>,
}

const fn text(field: Preference, title: &'static str, about: Option<&'static str>) -> RowText {
    RowText {
        field,
        title,
        about,
    }
}

const THEME: RowText = text(Preference::Theme, "Тема", None);
const DARK_PALETTE: RowText = text(
    Preference::DarkPalette,
    "Тёмная палитра",
    Some("Готовые палитры Catppuccin, Tokyo Night, Gruvbox, Everforest, Solarized и Ayu."),
);
const LIGHT_PALETTE: RowText = text(
    Preference::LightPalette,
    "Светлая палитра",
    Some(
        "Свои темы в формате gpui-kit кладите в ~/.config/dev.proteus.native/themes/; они читаются при запуске.",
    ),
);
const SCALE: RowText = text(
    Preference::Scale,
    "Масштаб",
    Some("Сочетания клавиш для увеличения, уменьшения и сброса масштаба до 100%."),
);
const SURFACE_RADIUS: RowText = text(
    Preference::SurfaceRadius,
    "Скругление углов",
    Some(
        "Общий радиус поля сообщения, раскрытых виджетов, меню и подсветки. Кнопки и компактные поля используют половину радиуса. Размер указан для масштаба 100%.",
    ),
);
const MOTION: RowText = text(
    Preference::Motion,
    "Анимации",
    Some("Уменьшенные оставляют плавное появление без сдвигов; выключенные показывают всё сразу."),
);
const FRAME_METER: RowText = text(
    Preference::FrameMeter,
    "FPS-метр",
    Some("Частота перерисовки окна и пиковое время отрисовки в верхней панели."),
);
const HINT_DELAY: RowText = text(
    Preference::HintDelay,
    "Задержка подсказок",
    Some("Время до появления подсказки при наведении. При 0 мс она появляется сразу."),
);
const HINT_TITLE: RowText = text(
    Preference::HintTitle,
    "Название в подсказке",
    Some("Показывать полное название при наведении: только если оно обрезано, всегда или никогда."),
);
const HINT_DESCRIPTION: RowText = text(
    Preference::HintDescription,
    "Описание в подсказке",
    Some("Пояснение действия или параметра при наведении."),
);
const HINT_SHORTCUT: RowText = text(
    Preference::HintShortcut,
    "Клавиши в подсказке",
    Some("Сочетание клавиш, если оно назначено этому действию."),
);
const TRUNCATION: RowText = text(
    Preference::LabelTruncation,
    "Длинные подписи",
    Some("Как обрезать названия шрифтов и другие подписи, которые не помещаются в строку."),
);
const SEND: RowText = text(
    Preference::Send,
    "Отправка сообщения",
    Some(
        "Shift+Enter всегда переносит строку. Во время ответа отправка добавляет сообщение в очередь.",
    ),
);
const TEXT_SIZE: RowText = text(
    Preference::ChatText,
    "Размер текста",
    Some("Сообщения диалога и поле ввода."),
);
const INTERFACE_FONT: RowText = text(
    Preference::InterfaceFont,
    "Шрифт интерфейса",
    Some(
        "Установленный шрифт для панелей, меню и настроек. Очистите выбор, чтобы использовать шрифт темы.",
    ),
);
const INTERFACE_TEXT: RowText = text(
    Preference::InterfaceText,
    "Размер шрифта интерфейса",
    Some("Базовый размер текста при масштабе 100%. Кнопки и поля подстраиваются под шрифт."),
);
pub(super) const CHAT_FONT: RowText = text(
    Preference::ChatFont,
    "Шрифт ответов",
    Some(
        "Ответы агента по умолчанию используют шрифт интерфейса. Для кода сохраняется моноширинный шрифт.",
    ),
);
pub(super) const USER_CHAT_FONT: RowText = text(
    Preference::UserChatFont,
    "Шрифт сообщений и ввода",
    Some("Ваши сообщения и поле ввода по умолчанию используют шрифт ответов агента."),
);
const CHAT_WIDTH: RowText = text(
    Preference::ChatWidth,
    "Ширина диалога",
    Some("Наибольшая ширина ленты и поля ввода."),
);
const SETTINGS_WIDTH: RowText = text(Preference::SettingsWidth, "Ширина настроек", None);
const COMPACT_TOOLS: RowText = text(
    Preference::CompactTools,
    "Компактные цепочки инструментов",
    Some("Соседние вызовы и их рассуждения сворачиваются в одну строку."),
);
const AUTOSCROLL: RowText = text(
    Preference::Autoscroll,
    "Автопрокрутка",
    Some("Плавно следовать за ответом, пока лента внизу."),
);
const NOTIFICATIONS_ROW: RowText = text(
    Preference::Notifications,
    "Уведомления",
    Some("Когда окно в фоне: агент закончил, ждёт подтверждения или ответа."),
);
const TURN_TIME: RowText = text(
    Preference::TurnTime,
    "Дата и время ответа",
    Some("Для ответов за прошлые дни видна также дата."),
);
const TURN_MODEL: RowText = text(
    Preference::TurnModel,
    "Модель ответа",
    Some("Показывается, если сервер передал имя модели для этого хода."),
);
const TURN_TPS: RowText = text(
    Preference::TurnTps,
    "Средняя скорость (TPS)",
    Some("Выходные токены за секунду работы модели. Паузы между запросами не учитываются."),
);
const TURN_INFO_ALWAYS: RowText = text(
    Preference::TurnInfoAlways,
    "Показывать сведения постоянно",
    Some("Кнопка копирования по-прежнему появляется при наведении."),
);

pub(super) const TURN_INFO_SECTION: &str = "Подпись ответа";
pub(super) const TURN_INFO_ROWS: [&RowText; 4] =
    [&TURN_TIME, &TURN_MODEL, &TURN_TPS, &TURN_INFO_ALWAYS];

pub(super) const APPEARANCE_ROWS: [&RowText; 15] = [
    &THEME,
    &DARK_PALETTE,
    &LIGHT_PALETTE,
    &INTERFACE_FONT,
    &INTERFACE_TEXT,
    &SCALE,
    &SURFACE_RADIUS,
    &SETTINGS_WIDTH,
    &MOTION,
    &FRAME_METER,
    &TRUNCATION,
    &HINT_DELAY,
    &HINT_TITLE,
    &HINT_DESCRIPTION,
    &HINT_SHORTCUT,
];
pub(super) const CHAT_ROWS: [&RowText; 8] = [
    &SEND,
    &CHAT_FONT,
    &USER_CHAT_FONT,
    &TEXT_SIZE,
    &CHAT_WIDTH,
    &COMPACT_TOOLS,
    &AUTOSCROLL,
    &NOTIFICATIONS_ROW,
];

impl SettingsView {
    fn reset_preference(&mut self, field: Preference, window: &mut Window, cx: &mut Context<Self>) {
        prefs::update_settings(cx, |prefs| field.reset(prefs));
        match field {
            Preference::InterfaceFont => self.fonts.interface.reset(window, cx),
            Preference::ChatFont => self.fonts.chat.reset(window, cx),
            Preference::UserChatFont => self.fonts.user_chat.reset(window, cx),
            _ => self.sizes.reset(field, window, cx),
        }
        cx.notify();
    }

    fn text_row(
        &self,
        current: &Preferences,
        text: &RowText,
        control: impl IntoElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let field = text.field;
        let reset = (!field.is_default(current)).then(|| {
            let view = cx.entity().downgrade();
            let hint = match field {
                Preference::InterfaceFont => "Вернуть шрифт темы",
                Preference::ChatFont => "Наследовать шрифт интерфейса",
                Preference::UserChatFont => "Как у ответов агента",
                _ => "Вернуть значение по умолчанию",
            };
            reset_mark(
                hashed_id("reset-preference", &text.title),
                hint,
                move |window, cx| {
                    let _ = view.update(cx, |view, cx| view.reset_preference(field, window, cx));
                },
                cx,
            )
        });
        self.spotted(
            &super::spot::row(text.title),
            row_with_reset(
                text.title,
                match field {
                    Preference::Scale => Some(scale_help(&current.shortcuts).into()),
                    _ => text.about.map(Into::into),
                },
                control,
                false,
                reset,
                cx,
            )
            .minimum_control_width(match field {
                Preference::SurfaceRadius
                | Preference::InterfaceText
                | Preference::ChatText
                | Preference::HintDelay
                | Preference::ChatWidth
                | Preference::SettingsWidth => 120.,
                Preference::InterfaceFont | Preference::ChatFont | Preference::UserChatFont => 64.,
                _ => 36.,
            }),
            cx,
        )
    }
    pub(super) fn appearance_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let current = &prefs::settings(cx);
        let themes = [
            self.text_row(
                current,
                &THEME,
                choice("pref-theme", &THEMES, current.theme, |prefs, value| {
                    prefs.theme = value
                }),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &DARK_PALETTE,
                theme_choice(
                    "pref-dark-theme",
                    true,
                    &current.themes.dark,
                    cx,
                    |prefs, name| prefs.themes.dark = name,
                ),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &LIGHT_PALETTE,
                theme_choice(
                    "pref-light-theme",
                    false,
                    &current.themes.light,
                    cx,
                    |prefs, name| prefs.themes.light = name,
                ),
                cx,
            )
            .into_any_element(),
        ];
        let typography = [
            self.text_row(current, &INTERFACE_FONT, self.fonts.interface.element(), cx)
                .into_any_element(),
            self.text_row(
                current,
                &INTERFACE_TEXT,
                slider(&self.sizes.interface_text, "px", cx),
                cx,
            ),
            self.text_row(
                current,
                &SCALE,
                choice("pref-scale", &SCALES, current.view.scale, |prefs, value| {
                    prefs.view.scale = value
                }),
                cx,
            )
            .into_any_element(),
        ];
        let interface = [
            self.text_row(
                current,
                &SETTINGS_WIDTH,
                slider(&self.sizes.settings_width, "px", cx),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &SURFACE_RADIUS,
                slider(&self.sizes.surface_radius, "px", cx),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &MOTION,
                choice("pref-motion", &MOTIONS, current.motion, |prefs, value| {
                    prefs.motion = value
                }),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &FRAME_METER,
                kit::switch("pref-frame-meter")
                    .checked(current.show_frame_meter)
                    .on_click(|checked, _, cx| {
                        prefs::update(cx, |prefs| prefs.show_frame_meter = *checked);
                    }),
                cx,
            ),
            self.text_row(
                current,
                &TRUNCATION,
                choice(
                    "pref-truncation",
                    &TRUNCATIONS,
                    current.label_truncation,
                    |prefs, value| prefs.label_truncation = value,
                ),
                cx,
            )
            .into_any_element(),
        ];
        let hints = [
            self.text_row(
                current,
                &HINT_DELAY,
                slider(&self.sizes.hint_delay, "мс", cx),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &HINT_TITLE,
                choice(
                    "pref-hint-title",
                    &HINT_TITLES,
                    current.hints.title,
                    |prefs, value| prefs.hints.title = value,
                ),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &HINT_DESCRIPTION,
                kit::switch("pref-hint-description")
                    .checked(current.hints.description)
                    .on_click(|checked, _, cx| {
                        let checked = *checked;
                        prefs::update_settings(cx, move |prefs| prefs.hints.description = checked)
                    }),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &HINT_SHORTCUT,
                kit::switch("pref-hint-shortcut")
                    .checked(current.hints.shortcut)
                    .on_click(|checked, _, cx| {
                        let checked = *checked;
                        prefs::update_settings(cx, move |prefs| prefs.hints.shortcut = checked)
                    }),
                cx,
            )
            .into_any_element(),
        ];
        let mut parts = self.preferences_problem(cx);
        let theme_problems = cx.global::<ThemeProblems>();
        parts.extend(theme_problems.unreadable.iter().map(|problem| {
            div()
                .text_sm()
                .text_color(crate::ui::theme::danger_text(cx.theme()))
                .child(format!("Тема не прочитана: {problem}"))
                .into_any_element()
        }));
        if let Some(problem) = theme_problems.contrast(cx.theme().theme_name()) {
            parts.push(
                div()
                    .text_sm()
                    .text_color(crate::ui::theme::warning_text(cx.theme()))
                    .child(problem)
                    .into_any_element(),
            );
        }
        parts.extend([
            section("Тема", None, None, card(themes, cx), cx).into_any_element(),
            section("Шрифт и масштаб", None, None, card(typography, cx), cx).into_any_element(),
            section("Интерфейс", None, None, card(interface, cx), cx).into_any_element(),
            section("Подсказки", None, None, card(hints, cx), cx).into_any_element(),
        ]);
        parts
    }

    pub(super) fn chat_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let current = &prefs::settings(cx);
        let rows = [self
            .text_row(
                current,
                &SEND,
                choice("pref-send", &SEND_MODES, current.send, |prefs, value| {
                    prefs.send = value
                }),
                cx,
            )
            .into_any_element()];
        let sizes = [
            self.text_row(current, &CHAT_FONT, self.fonts.chat.element(), cx)
                .into_any_element(),
            self.text_row(current, &USER_CHAT_FONT, self.fonts.user_chat.element(), cx)
                .into_any_element(),
            self.text_row(
                current,
                &TEXT_SIZE,
                slider(&self.sizes.chat_text, "px", cx),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &CHAT_WIDTH,
                slider(&self.sizes.chat_width, "px", cx),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &COMPACT_TOOLS,
                kit::switch("pref-compact-tools")
                    .checked(current.view.compact_tools)
                    .on_click(|checked, _, cx| {
                        let checked = *checked;
                        prefs::update_settings(cx, move |prefs| prefs.view.compact_tools = checked)
                    })
                    .into_any_element(),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &AUTOSCROLL,
                kit::switch("pref-autoscroll")
                    .checked(current.view.autoscroll)
                    .on_click(|checked, _, cx| {
                        let checked = *checked;
                        prefs::update_settings(cx, move |prefs| prefs.view.autoscroll = checked)
                    })
                    .into_any_element(),
                cx,
            )
            .into_any_element(),
            self.text_row(
                current,
                &NOTIFICATIONS_ROW,
                choice(
                    "pref-notifications",
                    &NOTIFICATIONS,
                    current.notifications,
                    |prefs, value| prefs.notifications = value,
                ),
                cx,
            )
            .into_any_element(),
        ];
        let turn_info = [
            self.text_row(
                current,
                &TURN_TIME,
                setting_switch(
                    "pref-turn-time",
                    current.view.turn_time,
                    |prefs, checked| prefs.view.turn_time = checked,
                ),
                cx,
            ),
            self.text_row(
                current,
                &TURN_MODEL,
                setting_switch(
                    "pref-turn-model",
                    current.view.turn_model,
                    |prefs, checked| prefs.view.turn_model = checked,
                ),
                cx,
            ),
            self.text_row(
                current,
                &TURN_TPS,
                setting_switch("pref-turn-tps", current.view.turn_tps, |prefs, checked| {
                    prefs.view.turn_tps = checked
                }),
                cx,
            ),
            self.text_row(
                current,
                &TURN_INFO_ALWAYS,
                setting_switch(
                    "pref-turn-info-always",
                    current.view.turn_info_always,
                    |prefs, checked| prefs.view.turn_info_always = checked,
                ),
                cx,
            ),
        ];
        let mut parts = self.preferences_problem(cx);
        parts.push(section("Диалог", None, None, card(sizes, cx), cx).into_any_element());
        parts.push(
            section(TURN_INFO_SECTION, None, None, card(turn_info, cx), cx).into_any_element(),
        );
        parts.push(section("Поле ввода", None, None, card(rows, cx), cx).into_any_element());
        parts
    }

    pub(super) fn preferences_problem(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        [
            cx.global::<ClientPreferences>().problem.clone(),
            cx.global::<prefs::WindowVisualPreferences>()
                .problem
                .clone(),
        ]
        .into_iter()
        .flatten()
        .map(|problem| {
            div()
                .text_sm()
                .text_color(crate::ui::theme::danger_text(cx.theme()))
                .child(problem)
                .into_any_element()
        })
        .collect()
    }
}

fn setting_switch(
    id: &'static str,
    checked: bool,
    apply: fn(&mut Preferences, bool),
) -> kit::Switch {
    kit::switch(id)
        .checked(checked)
        .on_click(move |checked, _, cx| {
            prefs::update_settings(cx, |prefs| apply(prefs, *checked));
        })
}

fn scale_help(shortcuts: &Shortcuts) -> String {
    let bindings = [
        (Command::ZoomIn, "Увеличить"),
        (Command::ZoomOut, "Уменьшить"),
        (Command::ZoomReset, "Вернуть 100%"),
    ]
    .into_iter()
    .filter_map(|(command, title)| {
        let chords = shortcuts.chords(command);
        (!chords.is_empty()).then(|| {
            let keys = chords.iter().map(|chord| label(chord)).collect::<Vec<_>>();
            format!("{title}: {}", keys.join(" / "))
        })
    })
    .collect::<Vec<_>>();
    if bindings.is_empty() {
        "Для масштаба сочетания клавиш не назначены.".into()
    } else {
        bindings.join("; ")
    }
}

fn theme_choice(
    id: &'static str,
    dark: bool,
    current: &str,
    cx: &App,
    apply: fn(&mut Preferences, String),
) -> AnyElement {
    let names = theme::names(dark, cx);
    let current = names
        .iter()
        .find(|name| name.as_ref() == current)
        .or_else(|| names.first())
        .map_or(current, |name| name.as_ref());
    let items = names
        .iter()
        .cloned()
        .map(|name| MenuOption {
            label: theme::label(&name),
            checked: name.as_ref() == current,
            value: name,
        })
        .collect();
    select_menu(id.into(), theme::label(current), items, move |name, cx| {
        prefs::update_settings(cx, |prefs| apply(prefs, name.to_string()))
    })
}

fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, &'static str)],
    current: T,
    apply: fn(&mut Preferences, T),
) -> AnyElement {
    let label = options
        .iter()
        .find(|(value, _)| *value == current)
        .map(|(_, label)| *label)
        .unwrap_or_default();
    let items = options
        .iter()
        .map(|(value, label)| MenuOption {
            label: (*label).into(),
            value: *value,
            checked: *value == current,
        })
        .collect();
    select_menu(id.into(), label, items, move |value, cx| {
        prefs::update_settings(cx, |prefs| apply(prefs, value))
    })
}
