//! Alternative names for the same destination. Keep these folded, including
//! е for ё. Never put values, profile contents or provider-specific rules here.

use crate::preferences::Preference;
use crate::settings::catalog::{CONTEXT_SLOT, PageId, SESSION_STORAGE_SLOT};
use crate::settings::models::ModelText;

pub(super) fn model_field(field: ModelText) -> &'static [&'static str] {
    match field {
        ModelText::Model => &[
            "модель",
            "model",
            "id модели",
            "model id",
            "точный id модели",
        ],
        ModelText::Effort => &["reasoning.effort", "effort", "уровень рассуждений"],
        ModelText::Budget => &["reasoning.budget_tokens", "бюджет рассуждения"],
        ModelText::Efforts => &["reasoning_efforts", "доступные уровни effort"],
    }
}

pub(super) fn page(page: &PageId) -> &'static [&'static str] {
    match page {
        PageId::Phone => &[
            "android",
            "удаленный доступ",
            "телефон",
            "подключения",
            "другой пк",
            "компьютер",
            "pc",
            "qr",
            "remote",
            "p2p",
            "связка",
        ],
        PageId::Configurations => &[
            "configurations",
            "config",
            "profile",
            "desktop",
            "default",
            "конфиг",
            "файл профиля",
            "визуальный профиль",
            "привязка",
            "переключение",
        ],
        PageId::Providers => &[
            "providers",
            "connections",
            "подключение",
            "вход",
            "ключ api",
            "api key",
        ],
        PageId::Models => &[
            "models",
            "модель",
            "effort",
            "reasoning",
            "preset",
            "наследование",
            "роли",
        ],
        PageId::Modes => &[
            "policy",
            "modes",
            "permissions",
            "permission_mode",
            "политика",
            "режим поведения",
            "доступ",
        ],
        PageId::Slot(slot) => match slot.as_str() {
            SESSION_STORAGE_SLOT => &[
                "session storage",
                "session_storage",
                "история чатов",
                "история сессий",
            ],
            "workflow" => &["workflow", "рабочий цикл", "рабочий процесс", "шаги"],
            CONTEXT_SLOT => &[
                "context",
                "context_provider",
                "context providers",
                "поставщики контекста",
            ],
            _ => &[],
        },
        PageId::Tools => &["tools", "тулы"],
        PageId::Hooks => &["hooks", "обработчики"],
        PageId::Modules => &["modules", "компоненты"],
        PageId::Mcp => &[
            "mcp",
            "tools.mcp_servers",
            "mcp servers",
            "model context protocol",
        ],
        PageId::Skills => &["skills", "скиллы", "скилы"],
        PageId::Packages => &["packages", "agent plugins", "плагины"],
        PageId::Catalog => &["catalog", "репозитории", "установка пакетов"],
        PageId::Appearance => &["appearance", "оформление", "интерфейс"],
        PageId::Chat => &["chat", "диалог", "сообщения"],
        PageId::Shortcuts => &[
            "shortcuts",
            "hotkeys",
            "keybindings",
            "горячие клавиши",
            "быстрые клавиши",
            "клавиатура",
        ],
        PageId::Extensions => &["extensions", "расширения", "виджеты"],
        PageId::Extension(_) => &[],
    }
}

pub(super) fn preference(field: Preference) -> &'static [&'static str] {
    match field {
        Preference::Theme => &["theme", "системная тема"],
        Preference::DarkPalette => &["themes.dark", "темная тема", "dark theme"],
        Preference::LightPalette => &["themes.light", "светлая тема", "light theme"],
        Preference::InterfaceFont => &["fonts.interface", "interface font", "ui font"],
        Preference::InterfaceText => &["view.interface_text", "ui font size"],
        Preference::Scale => &["view.scale", "zoom", "зум"],
        Preference::SurfaceRadius => &["view.surface_radius", "радиус"],
        Preference::Motion => &["motion", "animations", "анимация"],
        Preference::FrameMeter => &["show_frame_meter", "fps", "кадры в секунду"],
        Preference::MemoryMeter => &["show_memory_meter", "память", "озу", "ram", "pss"],
        Preference::HintDelay => &["hints.show_delay_ms", "tooltip delay", "подсказки"],
        Preference::HintTitle => &["hints.title", "tooltip title", "подсказки"],
        Preference::HintDescription => &["hints.description", "tooltip description", "подсказки"],
        Preference::HintShortcut => &["hints.shortcut", "tooltip shortcut", "подсказки"],
        Preference::LabelTruncation => &["label_truncation", "многоточие", "затухание"],
        Preference::Send => &["send", "ctrl+enter", "отправить сообщение"],
        Preference::ChatFont => &["fonts.chat", "chat font", "шрифт чата", "шрифт агента"],
        Preference::UserChatFont => &[
            "fonts.user_chat",
            "user font",
            "шрифт пользователя",
            "мой шрифт",
        ],
        Preference::ChatText => &["view.chat_text", "chat font size", "размер шрифта чата"],
        Preference::ChatWidth => &["view.chat_width", "ширина чата"],
        Preference::SettingsWidth => &["view.settings_width"],
        Preference::CompactTools => &[
            "view.compact_tools",
            "группировка инструментов",
            "свернуть вызовы",
        ],
        Preference::TurnMarkers => &[
            "view.turn_markers",
            "метки слева",
            "шкала сообщений",
            "закладки",
            "timeline",
        ],
        Preference::Autoscroll => &["view.autoscroll", "прокрутка чата"],
        Preference::Notifications => &["notifications", "оповещения"],
        Preference::TurnTime => &["view.turn_time", "время сообщения"],
        Preference::TurnModel => &["view.turn_model", "название модели"],
        Preference::TurnTps => &[
            "view.turn_tps",
            "tps",
            "tokens per second",
            "токены в секунду",
            "токенов в секунду",
            "скорость генерации",
        ],
        Preference::TurnCache => &["view.turn_cache", "кэш", "кеш", "cache hit"],
        Preference::TurnInput => &["view.turn_input", "input tokens"],
        Preference::TurnOutput => &["view.turn_output", "output tokens"],
        Preference::TurnInfoAlways => &["view.turn_info_always", "всегда показывать"],
    }
}
