//! Page of one extension: what it adds, where its widget lives and where it
//! comes from.

use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::*;
use gpui_kit::*;

use super::SettingsView;
use super::widgets::{
    Tone, card, chip, choice_rows, disclosure, hashed_id, item_row, mono, note, row,
    row_with_reset, section, select_menu,
};
use crate::declarative::manifest::Installed;
use crate::preferences::BadgePlace;
use crate::settings::catalog::PageId;
use crate::ui::extensions::{self, SettingsSurface};
use crate::ui::kit;
use crate::ui::prefs;

pub(super) fn preview_key(id: &str) -> String {
    format!("extension-preview:{id}")
}

// Both settings entry points write the same window-local extension preference.
// Keep their control identities and surrounding click handling at the call sites.
pub(super) fn extension_enabled_switch(
    control: impl Into<ElementId>,
    id: &'static str,
    enabled: bool,
) -> kit::Switch {
    kit::switch(control)
        .checked(enabled)
        .on_click(move |checked: &bool, _, cx| {
            prefs::update_visual(cx, |prefs| prefs.extensions.set_enabled(id, *checked));
        })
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

pub(super) type SurfaceSlot = Option<(SettingsSurface, &'static str, AnyView)>;

fn sync_surface(
    slot: &mut SurfaceSlot,
    next: Option<(SettingsSurface, &'static Installed)>,
    build: impl FnOnce(SettingsSurface, &'static Installed) -> AnyView,
) {
    // A new revision can keep an open surface, but a different layout owns a
    // different runtime and must not reuse that surface.
    if slot.as_ref().map(|(kind, id, _)| (*kind, *id))
        != next.map(|(kind, entry)| (kind, entry.id()))
    {
        *slot = next.map(|(kind, entry)| (kind, entry.id(), build(kind, entry)));
    }
}

impl SettingsView {
    pub(super) fn sync_extension_surfaces(
        &mut self,
        selected: Option<&'static Installed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = |id| extensions::Host::new(self.workspace.clone(), id);
        let page = selected.and_then(|entry| {
            let kind = SettingsSurface::page(entry)?;
            (kind == SettingsSurface::Embedded || extensions::is_enabled(entry.id(), cx))
                .then_some((kind, entry))
        });
        sync_surface(&mut self.extension_view, page, |kind, entry| {
            extensions::build_settings_surface(host(entry.id()), entry, kind, window, cx)
        });

        let preview = selected.filter(|entry| {
            let key = preview_key(entry.id());
            let open = self.is_open(&key);
            entry.manifest.surfaces.preview.is_some()
                && (open
                    || (self
                        .extension_preview
                        .as_ref()
                        .is_some_and(|(_, old, _)| *old == entry.id())
                        && crate::ui::motion::moving(&super::reveal_key(&key), open, cx)))
        });
        let preview = preview.map(|entry| (SettingsSurface::Preview, entry));
        sync_surface(&mut self.extension_preview, preview, |kind, entry| {
            extensions::build_settings_surface(host(entry.id()), entry, kind, window, cx)
        });
    }

    /// Switch beside the page title.
    pub(super) fn extension_switch(&self, entry: &'static Installed, cx: &App) -> AnyElement {
        let id = entry.id();
        extension_enabled_switch("extension-page-enabled", id, extensions::is_enabled(id, cx))
            .into_any_element()
    }

    pub(super) fn extension_page(
        &self,
        id: &str,
        entry: Option<&'static Installed>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(entry) = entry else {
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
        if let Some((SettingsSurface::Embedded, page_id, page)) = &self.extension_view
            && *page_id == id
        {
            details.push(page.clone().into_any_element());
        }
        Self::append_surface_rows(&mut details, entry, cx);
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
            let toggle = disclosure(
                hashed_id("extension-preview-toggle", &key),
                open,
                "Предпросмотр",
                false,
                Self::toggler(key.clone(), cx),
                cx,
            );
            let body = crate::ui::motion::reveal(super::reveal_key(&key), open, cx, || {
                self.extension_preview
                    .as_ref()
                    .filter(|(_, preview_id, _)| *preview_id == id)
                    .map(|(_, _, preview)| {
                        div()
                            .px_4()
                            .pb_3()
                            .child(preview.clone())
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

    fn append_surface_rows(rows: &mut Vec<AnyElement>, entry: &'static Installed, cx: &App) {
        let surfaces = &entry.manifest.surfaces;
        let info = |title: SharedString, about: &'static str, control: Div| {
            row(title, Some(about.into()), control, false, cx).into_any_element()
        };
        if surfaces.activity.is_some() {
            rows.push(info(
                "Панель над полем ввода".into(),
                "Раскрываемое содержимое рядом с запросами и состоянием чата.",
                div(),
            ));
        }
        if let Some(panel) = &surfaces.panel {
            rows.push(info(
                format!("Панель «{}»", panel.title).into(),
                "Открывается вкладкой рядом с чатами.",
                div(),
            ));
        }
        if surfaces.document.is_some() {
            rows.push(info(
                "Вкладки".into(),
                "Открывает свои документы во вкладках.",
                div(),
            ));
        }
        if let Some(content) = &surfaces.content {
            for (values, title, about) in [
                (
                    &content.formats,
                    "Форматы сообщений",
                    "Типы содержимого, которые обрабатывает расширение.",
                ),
                (
                    &content.languages,
                    "Языки блоков",
                    "Метки языков в блоках кода, которые обрабатывает расширение.",
                ),
            ] {
                if !values.is_empty() {
                    rows.push(info(title.into(), about, mono(values.join(", "), cx)));
                }
            }
        }
        if let Some(widget) = &surfaces.badge {
            let id = entry.id();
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
        if SettingsSurface::page(entry) == Some(SettingsSurface::FullPage) {
            rows.push(info(
                "Страница".into(),
                "Показывается здесь, пока расширение включено.",
                div(),
            ));
        }
    }

    fn origin_section(&self, entry: &'static Installed, cx: &Context<Self>) -> Div {
        let id = entry.id();
        let mut rows = match extensions::folder_of(entry) {
            None => {
                let repository = crate::catalog::open::EXTENSIONS
                    .url
                    .trim_end_matches(".git");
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
                let control = if confirming {
                    h_flex()
                        .gap_2()
                        .children(Self::extension_removal_confirmation(
                            id,
                            "extension-page-remove-yes",
                            "extension-page-remove-no",
                            false,
                            cx,
                        ))
                } else {
                    h_flex().child(
                        kit::button("extension-page-remove")
                            .faded_label("Удалить…")
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.request_extension_removal(id, cx);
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
    let fits = |place| extensions::fits(place, entry);
    let (label, options) = choice_rows(&BADGE_PLACES, current, fits);
    let id = entry.id();
    select_menu(
        "extension-page-badge".into(),
        label.unwrap_or("Скрыт"),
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
