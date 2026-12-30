// Адаптировано из Zed: crates/settings_ui/src/settings_ui.rs (render_settings_item_layout)
//! Client pages: preferences of this device, applied immediately.

use gpui_kit::component::*;
use gpui_kit::*;

use super::SettingsView;
use super::sizes::slider;
use super::widgets::{
    MenuOption, card, choice_rows, hashed_id, reset_mark, row_with_reset, section, select_menu,
};
use crate::preferences::{
    LabelTruncation, MotionPreference, Notifications, Preference, Preferences, SendMode,
    ThemePreference, TitleHint, TurnField,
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
#[cfg(target_os = "linux")]
const MEMORY_METER: RowText = text(
    Preference::MemoryMeter,
    "ОЗУ-метр",
    Some(
        "На верхней панели показана память Proteus, после «+» — запущенных команд. Нажмите на счётчик, чтобы увидеть сумму и разбивку по процессам.",
    ),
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
const TURN_MARKERS: RowText = text(
    Preference::TurnMarkers,
    "Метки сообщений",
    Some(
        "Показывать слева шкалу перехода к сообщениям и закладкам. В длинных чатах её можно листать стрелками или колёсиком.",
    ),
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
    TurnField::Time.title(),
    Some("Для ответов за прошлые дни видна также дата."),
);
const TURN_MODEL: RowText = text(
    Preference::TurnModel,
    TurnField::Model.title(),
    Some("Показывается, если сервер передал имя модели для этого хода."),
);
const TURN_TPS: RowText = text(
    Preference::TurnTps,
    TurnField::Tps.title(),
    Some("Выходные токены за секунду работы модели. Паузы между запросами не учитываются."),
);
const TURN_CACHE: RowText = text(
    Preference::TurnCache,
    TurnField::Cache.title(),
    Some("Доля закэшированных входных токенов за весь ответ. Только при полных данных от модели."),
);
const TURN_INPUT: RowText = text(
    Preference::TurnInput,
    TurnField::Input.title(),
    Some("Сумма по запросам модели за ответ, включая кэш."),
);
const TURN_OUTPUT: RowText = text(
    Preference::TurnOutput,
    TurnField::Output.title(),
    Some("Сумма по запросам модели за ответ."),
);
const TURN_INFO_ALWAYS: RowText = text(
    Preference::TurnInfoAlways,
    "Показывать сведения постоянно",
    Some("Кнопка копирования по-прежнему появляется при наведении."),
);

pub(super) const TURN_INFO_SECTION: &str = "Подпись ответа";
pub(super) const TURN_INFO_ROWS: [&RowText; 7] = [
    &TURN_TIME,
    &TURN_TPS,
    &TURN_MODEL,
    &TURN_CACHE,
    &TURN_INPUT,
    &TURN_OUTPUT,
    &TURN_INFO_ALWAYS,
];

fn turn_row(
    field: TurnField,
) -> (
    &'static RowText,
    &'static str,
    fn(&mut crate::preferences::ViewPreferences) -> &mut bool,
) {
    match field {
        TurnField::Time => (&TURN_TIME, "pref-turn-time", |v| &mut v.turn_time),
        TurnField::Tps => (&TURN_TPS, "pref-turn-tps", |v| &mut v.turn_tps),
        TurnField::Model => (&TURN_MODEL, "pref-turn-model", |v| &mut v.turn_model),
        TurnField::Cache => (&TURN_CACHE, "pref-turn-cache", |v| &mut v.turn_cache),
        TurnField::Input => (&TURN_INPUT, "pref-turn-input", |v| &mut v.turn_input),
        TurnField::Output => (&TURN_OUTPUT, "pref-turn-output", |v| &mut v.turn_output),
    }
}

pub(super) const APPEARANCE_ROWS: &[&RowText] = &[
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
    #[cfg(target_os = "linux")]
    &MEMORY_METER,
    &TRUNCATION,
    &HINT_DELAY,
    &HINT_TITLE,
    &HINT_DESCRIPTION,
    &HINT_SHORTCUT,
];
pub(super) const CHAT_ROWS: [&RowText; 9] = [
    &SEND,
    &CHAT_FONT,
    &USER_CHAT_FONT,
    &TEXT_SIZE,
    &CHAT_WIDTH,
    &COMPACT_TOOLS,
    &TURN_MARKERS,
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
        let row = |text: &RowText, control: AnyElement| self.text_row(current, text, control, cx);
        let themes = [
            row(
                &THEME,
                choice("pref-theme", &THEMES, current.theme, |prefs, value| {
                    prefs.theme = value
                }),
            ),
            row(
                &DARK_PALETTE,
                theme_choice(
                    "pref-dark-theme",
                    true,
                    &current.themes.dark,
                    cx,
                    |prefs, name| prefs.themes.dark = name,
                ),
            ),
            row(
                &LIGHT_PALETTE,
                theme_choice(
                    "pref-light-theme",
                    false,
                    &current.themes.light,
                    cx,
                    |prefs, name| prefs.themes.light = name,
                ),
            ),
        ];
        let typography = [
            row(&INTERFACE_FONT, self.fonts.interface.element()),
            row(
                &INTERFACE_TEXT,
                slider(&self.sizes.interface_text, "px", cx),
            ),
            row(
                &SCALE,
                choice("pref-scale", &SCALES, current.view.scale, |prefs, value| {
                    prefs.view.scale = value
                }),
            ),
        ];
        let interface = [
            row(
                &SETTINGS_WIDTH,
                slider(&self.sizes.settings_width, "px", cx),
            ),
            row(
                &SURFACE_RADIUS,
                slider(&self.sizes.surface_radius, "px", cx),
            ),
            row(
                &MOTION,
                choice("pref-motion", &MOTIONS, current.motion, |prefs, value| {
                    prefs.motion = value
                }),
            ),
            row(
                &FRAME_METER,
                kit::switch("pref-frame-meter")
                    .checked(current.show_frame_meter)
                    .on_click(|checked, _, cx| {
                        prefs::update(cx, |prefs| prefs.show_frame_meter = *checked);
                    })
                    .into_any_element(),
            ),
            #[cfg(target_os = "linux")]
            row(
                &MEMORY_METER,
                kit::switch("pref-memory-meter")
                    .checked(current.show_memory_meter)
                    .on_click(|checked, _, cx| {
                        prefs::update(cx, |prefs| prefs.show_memory_meter = *checked);
                    })
                    .into_any_element(),
            ),
            row(
                &TRUNCATION,
                choice(
                    "pref-truncation",
                    &TRUNCATIONS,
                    current.label_truncation,
                    |prefs, value| prefs.label_truncation = value,
                ),
            ),
        ];
        let hints = [
            row(&HINT_DELAY, slider(&self.sizes.hint_delay, "мс", cx)),
            row(
                &HINT_TITLE,
                choice(
                    "pref-hint-title",
                    &HINT_TITLES,
                    current.hints.title,
                    |prefs, value| prefs.hints.title = value,
                ),
            ),
            row(
                &HINT_DESCRIPTION,
                setting_switch(
                    "pref-hint-description",
                    current.hints.description,
                    |prefs, checked| prefs.hints.description = checked,
                ),
            ),
            row(
                &HINT_SHORTCUT,
                setting_switch(
                    "pref-hint-shortcut",
                    current.hints.shortcut,
                    |prefs, checked| prefs.hints.shortcut = checked,
                ),
            ),
        ];
        let mut parts = preferences_problems(cx);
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
        let row = |text: &RowText, control: AnyElement| self.text_row(current, text, control, cx);
        let rows = [row(
            &SEND,
            choice("pref-send", &SEND_MODES, current.send, |prefs, value| {
                prefs.send = value
            }),
        )];
        let sizes = [
            row(&CHAT_FONT, self.fonts.chat.element()),
            row(&USER_CHAT_FONT, self.fonts.user_chat.element()),
            row(&TEXT_SIZE, slider(&self.sizes.chat_text, "px", cx)),
            row(&CHAT_WIDTH, slider(&self.sizes.chat_width, "px", cx)),
            row(
                &COMPACT_TOOLS,
                setting_switch(
                    "pref-compact-tools",
                    current.view.compact_tools,
                    |prefs, checked| prefs.view.compact_tools = checked,
                ),
            ),
            row(
                &TURN_MARKERS,
                setting_switch(
                    "pref-turn-markers",
                    current.view.turn_markers,
                    |prefs, checked| prefs.view.turn_markers = checked,
                ),
            ),
            row(
                &AUTOSCROLL,
                setting_switch(
                    "pref-autoscroll",
                    current.view.autoscroll,
                    |prefs, checked| prefs.view.autoscroll = checked,
                ),
            ),
            row(
                &NOTIFICATIONS_ROW,
                choice(
                    "pref-notifications",
                    &NOTIFICATIONS,
                    current.notifications,
                    |prefs, value| prefs.notifications = value,
                ),
            ),
        ];
        use crate::ui::reorder;
        let mut view = current.view;
        let fields = view
            .turn_order
            .into_iter()
            .map(|field| {
                let (text, id, flag) = turn_row(field);
                let checked = *flag(&mut view);
                let toggle = setting_switch(id, checked, move |prefs, value| {
                    *flag(&mut prefs.view) = value
                });
                reorder::Row::new(
                    id,
                    text.title,
                    row(text, reorder::controls(toggle).into_any_element()),
                )
            })
            .collect();
        let ordered = reorder::List::new("turn-info-order", fields, |from, before, _, cx| {
            let lookup = |id: &SharedString| {
                TurnField::DEFAULT
                    .into_iter()
                    .find(|f| turn_row(*f).1 == id.as_ref())
            };
            let Some(field) = lookup(&from) else {
                return;
            };
            let target = before.as_ref().and_then(lookup);
            prefs::update_settings(cx, |prefs| {
                crate::order::move_before(&mut prefs.view.turn_order, &field, target.as_ref());
            });
        })
        .revision(prefs::visual_revision(cx));
        let reset = (current.view.turn_order != TurnField::DEFAULT).then(|| {
            reset_mark(
                "turn-order-reset".into(),
                "Вернуть порядок по умолчанию",
                |_, cx| {
                    prefs::update_settings(cx, |prefs| prefs.view.turn_order = TurnField::DEFAULT)
                },
                cx,
            )
        });
        let turn_info = [
            ordered.into_any_element(),
            row(
                &TURN_INFO_ALWAYS,
                setting_switch(
                    "pref-turn-info-always",
                    current.view.turn_info_always,
                    |prefs, checked| prefs.view.turn_info_always = checked,
                ),
            ),
        ];
        let mut parts = preferences_problems(cx);
        parts.push(section("Диалог", None, None, card(sizes, cx), cx).into_any_element());
        parts.push(
            section(
                TURN_INFO_SECTION,
                Some("Удерживайте строку и перетащите её, чтобы изменить порядок.".into()),
                reset,
                card(turn_info, cx),
                cx,
            )
            .into_any_element(),
        );
        parts.push(section("Поле ввода", None, None, card(rows, cx), cx).into_any_element());
        parts
    }
}

pub(super) fn preferences_problems(cx: &App) -> Vec<AnyElement> {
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

fn setting_switch(
    id: &'static str,
    checked: bool,
    apply: impl Fn(&mut Preferences, bool) + 'static,
) -> AnyElement {
    kit::switch(id)
        .checked(checked)
        .on_click(move |checked, _, cx| {
            prefs::update_settings(cx, |prefs| apply(prefs, *checked));
        })
        .into_any_element()
}

fn scale_help(shortcuts: &Shortcuts) -> String {
    let mut help = String::new();
    for (command, title) in [
        (Command::ZoomIn, "Увеличить"),
        (Command::ZoomOut, "Уменьшить"),
        (Command::ZoomReset, "Вернуть 100%"),
    ] {
        let chords = shortcuts.chords(command);
        let Some((first, rest)) = chords.split_first() else {
            continue;
        };
        if !help.is_empty() {
            help.push_str("; ");
        }
        help.push_str(title);
        help.push_str(": ");
        help.push_str(&label(first));
        for chord in rest {
            help.push_str(" / ");
            help.push_str(&label(chord));
        }
    }
    if help.is_empty() {
        help.push_str("Для масштаба сочетания клавиш не назначены.");
    }
    help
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
    let (label, items) = choice_rows(options, current, |_| true);
    let label = label.unwrap_or_default();
    select_menu(id.into(), label, items, move |value, cx| {
        prefs::update_settings(cx, |prefs| apply(prefs, value))
    })
}
