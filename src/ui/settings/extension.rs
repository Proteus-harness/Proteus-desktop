//! Page of one extension: what it adds, where its widget lives and where it
//! comes from.

use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::*;
use gpui_kit::*;

use super::SettingsView;
use super::widgets::{
    MenuOption, Tone, card, chip, disclosure, hashed_id, item_row, mono, note, row, row_with_reset,
    section, select_menu,
};
use crate::declarative::manifest::Installed;
use crate::preferences::BadgePlace;
use crate::settings::catalog::PageId;
use crate::ui::extensions;
use crate::ui::kit;
use crate::ui::prefs;

pub(super) fn preview_key(id: &str) -> String {
    format!("extension-preview:{id}")
}

const BADGE_PLACES: [(BadgePlace, &str); BadgePlace::SHOWN.len() + 1] = [
    (BadgePlace::ComposerStart, "Над полем ввода, слева"),
    (BadgePlace::ComposerEnd, "Над полем ввода, справа"),
    (
        BadgePlace::ComposerControlsStart,
        "В поле ввода, рядом с «+»",
    ),
    (
        BadgePlace::ComposerControlsEnd,
        "В поле ввода, рядом с отправкой",
    ),
    (BadgePlace::HeaderStart, "В верхней полосе, слева"),
    (BadgePlace::HeaderEnd, "В верхней полосе, справа"),
    (BadgePlace::RailStart, "На боковой полосе, сверху"),
    (BadgePlace::RailEnd, "На боковой полосе, снизу"),
    (BadgePlace::Hidden, "Скрыт"),
];

impl SettingsView {
    /// Switch beside the page title; required pages have none.
    pub(super) fn extension_switch(&self, id: &str, cx: &App) -> Option<AnyElement> {
        let entry = extensions::find(id)?;
        let id = entry.id();
        Some(
            kit::switch("extension-page-enabled")
                .checked(extensions::is_enabled(id, cx))
                .on_click(move |checked: &bool, _, cx| {
                    let checked = *checked;
                    prefs::update_visual(cx, |prefs| prefs.extensions.set_enabled(id, checked));
                })
                .into_any_element(),
        )
    }

    pub(super) fn extension_page(&self, id: &str, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(entry) = extensions::find(id) else {
            return vec![
                card(
                    [
                        note(format!("Расширения `{id}` больше нет."), cx).into_any_element(),
                        div()
                            .px_4()
                            .pb_3()
                            .child(
                                kit::button("extension-back")
                                    .faded_label("К списку расширений")
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.select_page(PageId::Extensions, window, cx)
                                    })),
                            )
                            .into_any_element(),
                    ],
                    cx,
                )
                .into_any_element(),
            ];
        };
        let enabled = extensions::is_enabled(entry.id(), cx);
        let mut parts = Vec::new();
        if !enabled {
            let text = if entry.manifest.surfaces.badge.is_some() {
                "Расширение выключено. Можно заранее настроить расположение и закрепление виджета."
            } else {
                "Расширение выключено."
            };
            parts.push(card([note(text, cx).into_any_element()], cx).into_any_element());
        }
        if entry.manifest.tags().next().is_some() {
            parts.push(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(entry.manifest.tags().map(|tag| chip(tag, Tone::Muted, cx)))
                    .into_any_element(),
            );
        }
        let mut details = Vec::new();
        if crate::ui::extensions::page_embedded(entry)
            && let Some((page_id, page)) = &self.extension_view
            && page_id == id
        {
            details.push(page.view.clone().into_any_element());
        }
        details.extend(self.surface_rows(entry, cx));
        if !details.is_empty() {
            parts.push(card(details, cx));
        }
        if !entry.manifest.dependencies.tools.is_empty() {
            let snapshot = self.snapshot();
            let rows = entry.manifest.dependencies.tools.iter().map(|name| {
                let tool = snapshot
                    .and_then(|snapshot| crate::settings::catalog::find_tool(snapshot, name));
                let (status, has_settings_row) = match tool {
                    Some(tool) => {
                        let state = super::tools::tool_state(tool, &self.draft, &self.baseline);
                        (dependency_status(state), true)
                    }
                    None if snapshot.is_none() => (("Статус неизвестен", Tone::Muted), false),
                    // Draft entries unknown to the profile appear in the
                    // Tools page's list of unavailable tools.
                    None => (
                        ("Не подключён", Tone::Warning),
                        self.draft.tools.contains(name),
                    ),
                };
                let title = if has_settings_row {
                    self.settings_link(
                        hashed_id("extension-tool-dependency", name),
                        name.to_owned(),
                        super::tools::tool_target(name),
                        cx,
                    )
                } else {
                    mono(name.to_owned(), cx).into_any_element()
                };
                item_row(title, [chip(status.0, status.1, cx).into_any_element()])
                    .into_any_element()
            });
            parts.push(
                section("Использует инструменты", None, None, card(rows, cx), cx)
                    .into_any_element(),
            );
        }
        if !entry.manifest.agent_instructions.is_empty() {
            parts.push(self.extension_instructions_section(entry, cx));
        }
        parts.push(self.origin_section(entry, cx).into_any_element());
        if entry.manifest.surfaces.preview.is_some() {
            let key = preview_key(id);
            let open = self.is_open(&key);
            let target = cx.weak_entity();
            let toggle_key = key.clone();
            let toggle = disclosure(
                hashed_id("extension-preview-toggle", &key),
                open,
                "Предпросмотр",
                false,
                move |cx| {
                    let _ = target.update(cx, |this, cx| this.toggle_open(&toggle_key, cx));
                },
                cx,
            );
            let body = crate::ui::motion::reveal(super::reveal_key(&key), open, cx, || {
                self.extension_preview
                    .as_ref()
                    .filter(|(preview_id, _)| preview_id == id)
                    .map(|(_, preview)| {
                        div()
                            .px_4()
                            .pb_3()
                            .child(preview.view.clone())
                            .into_any_element()
                    })
                    .unwrap_or_else(|| div().into_any_element())
            });
            let example = kit::surface(
                v_flex()
                    .w_full()
                    .disclosure_frame(cx)
                    .child(toggle)
                    .children(body)
                    .into_any_element(),
                cx,
            );
            parts.push(self.spotted(&key, example, cx));
        }
        parts
    }

    fn surface_rows(&self, entry: &'static Installed, cx: &App) -> Vec<AnyElement> {
        let id = entry.id();
        let mut rows = Vec::new();
        if entry.manifest.surfaces.activity.is_some() {
            rows.push(
                row(
                    "Панель над полем ввода",
                    Some("Раскрываемое содержимое рядом с запросами и состоянием чата.".into()),
                    div(),
                    false,
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(panel) = &entry.manifest.surfaces.panel {
            rows.push(
                row(
                    format!("Панель «{}»", panel.title),
                    Some("Открывается вкладкой рядом с чатами.".into()),
                    div(),
                    false,
                    cx,
                )
                .into_any_element(),
            );
        }
        if entry.manifest.surfaces.document.is_some() {
            rows.push(
                row(
                    "Вкладки",
                    Some("Открывает свои документы во вкладках.".into()),
                    div(),
                    false,
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(content) = &entry.manifest.surfaces.content {
            if !content.formats.is_empty() {
                rows.push(
                    row(
                        "Форматы сообщений",
                        Some("Типы содержимого, которые обрабатывает расширение.".into()),
                        mono(content.formats.join(", "), cx),
                        false,
                        cx,
                    )
                    .into_any_element(),
                );
            }
            if !content.languages.is_empty() {
                rows.push(
                    row(
                        "Языки блоков",
                        Some("Метки языков в блоках кода, которые обрабатывает расширение.".into()),
                        mono(content.languages.join(", "), cx),
                        false,
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }
        if let Some(widget) = &entry.manifest.surfaces.badge {
            let saved = &prefs::visual(cx).extensions;
            // A saved placement can equal the package default today but
            // still override a different default after an update.
            let place_reset = saved.badges.contains_key(id).then(|| {
                kit::setting_reset(
                    "extension-widget-place-reset".into(),
                    "Вернуть расположение из расширения",
                    move |_, cx| {
                        prefs::update_visual(cx, |prefs| {
                            prefs.extensions.badges.remove(id);
                        });
                    },
                    cx,
                )
            });
            let pin_reset = saved.is_pinned(id).then(|| {
                kit::setting_reset(
                    "extension-widget-pin-reset".into(),
                    "Разрешить перенос виджета",
                    move |_, cx| {
                        prefs::update_visual(cx, |prefs| prefs.extensions.set_pinned(id, false))
                    },
                    cx,
                )
            });
            rows.push(
                row_with_reset(
                    "Расположение виджета",
                    Some(if widget.initially_hidden {
                        "Контекстный виджет появляется, когда у расширения есть содержимое. \
                         Расположение и закрепление не делают его постоянно видимым."
                            .into()
                    } else {
                        "Виджет можно перетащить мышью между полосами чата и окна.".into()
                    }),
                    badge_select(entry, cx),
                    false,
                    place_reset,
                    cx,
                )
                .into_any_element(),
            );
            rows.push(
                row_with_reset(
                    "Закрепить виджет",
                    Some("Запрещает перенос мышью. Не меняет условия появления виджета.".into()),
                    kit::switch("extension-page-pinned")
                        .checked(prefs::visual(cx).extensions.is_pinned(id))
                        .on_click(move |checked: &bool, _, cx| {
                            let checked = *checked;
                            prefs::update_visual(cx, |prefs| {
                                prefs.extensions.set_pinned(id, checked)
                            });
                        }),
                    false,
                    pin_reset,
                    cx,
                )
                .into_any_element(),
            );
        }
        if entry.manifest.surfaces.page.is_some() && !crate::ui::extensions::page_embedded(entry) {
            rows.push(
                row(
                    "Страница",
                    Some("Показывается здесь, пока расширение включено.".into()),
                    div(),
                    false,
                    cx,
                )
                .into_any_element(),
            );
        }
        rows
    }

    fn origin_section(&self, entry: &'static Installed, cx: &Context<Self>) -> Div {
        let id = entry.id();
        let mut rows = match extensions::folder(id) {
            None => {
                let repository =
                    crate::catalog::open::EXTENSIONS_REPOSITORY.trim_end_matches(".git");
                let url = format!("{repository}/tree/main/packages/{id}");
                let link = kit::button("extension-package-source")
                    .faded_label(format!("Proteus-desktop-extensions/packages/{id}"))
                    .quiet(cx)
                    .small()
                    .child(Icon::new(IconName::ExternalLink).xsmall())
                    .on_click(move |_, _, cx| cx.open_url(&url));
                vec![item_row(link, []).into_any_element()]
            }
            Some(folder) => {
                let confirming = self.removing.as_deref() == Some(id);
                let control =
                    if confirming {
                        h_flex()
                            .gap_2()
                            .child(
                                kit::button("extension-page-remove-yes")
                                    .faded_label("Удалить")
                                    .danger()
                                    .small()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_extension(id, cx)
                                    })),
                            )
                            .child(
                                kit::button("extension-page-remove-no")
                                    .faded_label("Отмена")
                                    .quiet(cx)
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.removing = None;
                                        cx.notify();
                                    })),
                            )
                    } else {
                        h_flex().child(
                            kit::button("extension-page-remove")
                                .faded_label("Удалить…")
                                .small()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.removing = Some(id.to_string());
                                    cx.notify();
                                })),
                        )
                    };
                vec![
                    row("Установлено из папки", None, control, false, cx).into_any_element(),
                    div()
                        .px_4()
                        .pb_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(mono(folder.display().to_string(), cx))
                        .into_any_element(),
                ]
            }
        };
        if !entry.manifest.author.is_empty() {
            rows.insert(
                0,
                note(format!("Автор: {}", entry.manifest.author), cx).into_any_element(),
            );
        }
        section("Источник", None, None, card(rows, cx), cx)
    }
}

fn dependency_status(state: super::tools::ToolState) -> (&'static str, Tone) {
    match (state.on, state.changed) {
        (true, true) => ("Включён в черновике", Tone::Accent),
        (false, true) => ("Выключен в черновике", Tone::Warning),
        (false, false) => ("Выключен", Tone::Warning),
        (true, false) if state.unavailable => ("Недоступен", Tone::Warning),
        (true, false) => ("Доступен", Tone::Muted),
    }
}

/// Where the extension widget lives; it can also be dragged or hidden from
/// its context menu.
fn badge_select(entry: &'static Installed, cx: &App) -> AnyElement {
    let current = extensions::badge_place(entry, cx);
    let label = BADGE_PLACES
        .iter()
        .find(|(place, _)| *place == current)
        .map_or("Скрыт", |(_, label)| label);
    let options = BADGE_PLACES
        .iter()
        .filter(|(place, _)| extensions::fits(*place, entry))
        .map(|(place, label)| MenuOption {
            label: (*label).into(),
            value: *place,
            checked: *place == current,
        })
        .collect();
    let id = entry.id();
    select_menu(
        "extension-page-badge".into(),
        label,
        options,
        move |place, cx| {
            prefs::update_visual(cx, |prefs| prefs.extensions.set_badge_place(id, place))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::dependency_status;
    use crate::settings::Draft;
    use crate::ui::settings::tools::tool_state;
    use proteus_contracts::app_protocol::config_builder::ConfigBuilderTool;

    #[test]
    fn extension_dependency_distinguishes_registration_from_pending_switch_changes() {
        let mut tool = ConfigBuilderTool {
            name: "fixture".into(),
            ..Default::default()
        };
        let mut enabled = Draft::default();
        enabled.set_tool("fixture", true);
        let off = Draft::default();
        let label = |tool: &ConfigBuilderTool, draft, baseline| {
            dependency_status(tool_state(tool, draft, baseline)).0
        };
        assert_eq!(label(&tool, &enabled, &enabled), "Недоступен");
        assert_eq!(label(&tool, &enabled, &off), "Включён в черновике");
        assert_eq!(label(&tool, &off, &enabled), "Выключен в черновике");
        assert_eq!(label(&tool, &off, &off), "Выключен");
        tool.runtime_managed = true;
        assert_eq!(label(&tool, &off, &off), "Недоступен");
        tool.registered = true;
        assert_eq!(label(&tool, &off, &off), "Доступен");
    }
}
