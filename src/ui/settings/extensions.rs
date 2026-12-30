// Адаптировано из Zed: crates/extensions_ui/src/components/extension_card.rs
//! Extension manager: order, switch on and off, open the page of an
//! extension, install one from a ZIP archive or delete it.

use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::extension::extension_enabled_switch;
use super::widgets::{
    Tone, card, chip, disclosure, item_row, mono, nested_group, package_heading, section,
};
use super::{Feedback, SettingsView, catalog::Operation};
use crate::declarative::manifest::Installed;
use crate::settings::catalog::PageId;
use crate::ui::extensions;
use crate::ui::fade::caption;
use crate::ui::kit;
use crate::ui::kit::Hint as _;
use crate::ui::kit::Pressable as _;
use crate::ui::prefs;
use crate::ui::reorder;
use crate::ui::tip::{Tip as _, TooltipAnchor};

const ZIP_KEY: &str = "extensions-zip";

impl SettingsView {
    pub(super) fn extensions_page(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let rows = extensions::ordered(cx)
            .into_iter()
            .map(|entry| {
                let id: SharedString = entry.manifest.id.clone().into();
                reorder::Row::new(
                    id.clone(),
                    entry.manifest.title.as_str(),
                    self.extension_row(&entry, cx),
                )
                .preview({
                    let view = cx.weak_entity();
                    move |cx| {
                        // A drag can outlive the installed snapshot of this row.
                        let entry = extensions::find(id.as_ref())?;
                        view.update(cx, |this, cx| {
                            this.extension_row(&entry, cx).into_any_element()
                        })
                        .ok()
                    }
                })
            })
            .collect::<Vec<_>>();
        let mut parts = super::client::preferences_problems(cx);
        parts.push(
            section(
                "Установленные",
                Some("Чтобы изменить порядок, удерживайте строку и перетащите её.".into()),
                Some(
                    kit::button("extensions-catalog")
                        .faded_label("Каталог")
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_extension_catalog(window, cx);
                        }))
                        .into_any_element(),
                ),
                reorder::List::new("settings-extension-order", rows, |id, before, _, cx| {
                    let known = extensions::ids();
                    let known: Vec<&str> = known.iter().map(|id| id.as_ref()).collect();
                    prefs::update_visual(cx, |prefs| {
                        prefs
                            .extensions
                            .move_extension(&known, &id, before.as_deref())
                    });
                })
                .separated(),
                cx,
            )
            .into_any_element(),
        );
        parts.push(self.install_section(cx).into_any_element());
        parts
    }

    /// Installs every dropped or picked ZIP archive and reports the result.
    pub(super) fn install_archives(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.catalogs.busy() {
            return;
        }
        let archives: Vec<PathBuf> = paths.iter().filter(|path| is_zip(path)).cloned().collect();
        if archives.is_empty() {
            self.extension_notice = Some(Feedback {
                text: "Нужен ZIP-архив расширения".into(),
                error: true,
            });
            cx.notify();
            return;
        }
        self.catalogs.operation = Some(Operation::Global);
        self.extension_notice = Some(Feedback {
            text: "Установка расширений…".into(),
            error: false,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (installed, errors) = cx
                .background_executor()
                .spawn(async move {
                    let mut installed = Vec::new();
                    let mut errors = Vec::new();
                    for archive in archives {
                        match extensions::install_files(&archive) {
                            Ok(title) => installed.push(title),
                            Err(error) => {
                                errors.push(format!("{}: {error:#}", file_name(&archive)))
                            }
                        }
                    }
                    (installed, errors)
                })
                .await;
            // File publication is complete even if this settings view closed.
            let _ = cx.update(|cx| extensions::packages_changed(cx));
            let _ = this.update(cx, |this, cx| {
                this.catalogs.operation = None;
                this.extension_notice = Some(archive_install_feedback(&installed, &errors));
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_archive(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Установить".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            this.update(cx, |this, cx| this.install_archives(&paths, cx))
                .ok();
        })
        .detach();
    }

    pub(super) fn request_extension_removal(&mut self, id: &str, cx: &mut Context<Self>) {
        self.removing = Some(id.to_owned());
        cx.notify();
    }

    pub(super) fn extension_removal_confirmation(
        id: SharedString,
        confirm: impl Into<ElementId>,
        cancel: impl Into<ElementId>,
        disable_confirm: bool,
        cx: &Context<Self>,
    ) -> [Button; 2] {
        [
            kit::button(confirm)
                .disabled(disable_confirm)
                .faded_label("Удалить")
                .danger()
                .small()
                .on_click(cx.listener(move |this, _, _, cx| this.remove_extension(id.as_ref(), cx))),
            kit::button(cancel)
                .faded_label("Отмена")
                .quiet(cx)
                .small()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.removing = None;
                    cx.notify();
                })),
        ]
    }

    pub(super) fn remove_extension(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.catalogs.busy() {
            return;
        }
        self.removing = None;
        self.catalogs.operation = Some(Operation::Global);
        self.extension_notice = Some(Feedback {
            text: "Удаление расширения…".into(),
            error: false,
        });
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let removed_id = id.clone();
            let mut result = cx
                .background_executor()
                .spawn(async move { extensions::remove_files(&removed_id) })
                .await;
            let finalized = if let Ok(receipt) = &result {
                extensions::settle_removal(&id, receipt, cx).await
            } else {
                Ok(false)
            };
            let applied = match finalized {
                Ok(applied) => applied,
                Err(error) => {
                    result = Err(error);
                    false
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.catalogs.operation = None;
                if result.is_ok() && applied {
                    this.forget_extension_tab(&id, cx);
                }
                this.extension_notice = Some(match result {
                    Ok(_) => Feedback {
                        text: if applied {
                            "Пользовательское расширение удалено"
                        } else {
                            "Удаление завершено; более новое состояние расширения сохранено"
                        }
                        .into(),
                        error: false,
                    },
                    Err(error) => Feedback {
                        text: format!("Не удалено: {error:#}").into(),
                        error: true,
                    },
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn extension_row(&self, entry: &Installed, cx: &Context<Self>) -> Stateful<Div> {
        let theme = cx.theme();
        let id: SharedString = entry.manifest.id.clone().into();
        let enabled = extensions::is_enabled(id.as_ref(), cx);
        let removable = extensions::folder(id.as_ref()).is_some();
        let confirming = self.removing.as_deref() == Some(id.as_ref());
        let anchor = TooltipAnchor::default();
        let mut tags = surface_chips(entry, cx);
        tags.push(if removable {
            chip("из профиля", Tone::Accent, cx)
        } else {
            chip("из сборки", Tone::Muted, cx)
        });
        let text = package_heading(
            Icon::new(crate::ui::extensions::icon(entry)).tone(if enabled {
                IconTone::Normal
            } else {
                IconTone::Muted
            }),
            caption("extension-title", entry.manifest.title.as_str())
                .description(
                    (!entry.manifest.description.as_str().trim().is_empty())
                        .then_some(entry.manifest.description.as_str()),
                )
                .anchor(anchor.clone()),
            tags.into_iter().map(IntoElement::into_any_element),
        )
        .tip_anchor(anchor);
        let controls = h_flex().flex_none().gap_2().items_center().map(|controls| {
            if confirming {
                controls.children(Self::extension_removal_confirmation(
                    id.clone(),
                    ElementId::Name(format!("extension-remove-yes-{id}").into()),
                    ElementId::Name(format!("extension-remove-no-{id}").into()),
                    self.catalogs.busy(),
                    cx,
                ))
            } else {
                controls
                    .child(extension_enabled_switch(
                        ElementId::Name(format!("extension-enabled-{id}").into()),
                        id.clone(),
                        enabled,
                    ))
                    .when(removable, |controls| {
                        let id = id.clone();
                        controls.child(
                            kit::button(ElementId::Name(format!("extension-remove-{id}").into()))
                                .disabled(self.catalogs.busy())
                                .icon(Lucide::Trash)
                                .quiet(cx)
                                .small()
                                .hint("Удалить", cx)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_extension_removal(id.as_ref(), cx);
                                })),
                        )
                    })
            }
        });
        let row = item_row(
            text,
            [reorder::controls(controls)
                .id(ElementId::Name(format!("extension-controls-{id}").into()))
                .on_click(|_, _, cx| cx.stop_propagation())
                .into_any_element()],
        );
        h_flex()
            .id(ElementId::Name(format!("extension-row-{id}").into()))
            .w_full()
            .min_w_0()
            .relative()
            .surface_frame(cx)
            .bg(theme.group_box)
            .cursor_pointer()
            .pressable(cx)
            .hover(|card| card.bg(kit::surface_hover(cx)))
            .child(row.w_full().min_w_0())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_page(PageId::Extension(id.to_string()), window, cx)
            }))
    }

    fn install_section(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let open = self.is_open(ZIP_KEY);
        let folder = crate::declarative::manifest::root().map_or_else(
            || "папка настроек не найдена".to_string(),
            |root| root.display().to_string(),
        );
        let content = self.reveal(ZIP_KEY, cx, || {
            v_flex()
                .px_4()
                .pb_4()
                .gap_3()
                .child(
                    v_flex()
                        .id("extensions-zip-drop")
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_5()
                        .surface_frame(cx)
                        .border_dashed()
                        .border_color(theme.border)
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .drag_over::<ExternalPaths>(|zone, _, _, cx| {
                            zone.border_color(cx.theme().drag_border)
                                .bg(cx.theme().drop_target)
                        })
                        .child(Icon::new(Lucide::FileArchive).tone(IconTone::Muted))
                        .child(
                            "Перетащите ZIP сюда или в любое место этой страницы. \
                             extension.json и все файлы расширения должны лежать в архиве.",
                        )
                        .child(
                            kit::button("extensions-zip-choose")
                                .disabled(self.catalogs.busy())
                                .faded_label("Выбрать ZIP…")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| this.choose_archive(cx))),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Расширения распаковываются в папку")
                        .child(mono(folder.clone(), cx)),
                )
                .into_any_element()
        });
        // The toggle and what it opens share one cell, so no divider is
        // left over while it closes.
        let mut rows = vec![nested_group(
            disclosure(
                "extensions-zip-toggle".into(),
                open,
                "Установить из ZIP",
                false,
                Self::toggler(ZIP_KEY, cx),
                cx,
            ),
            content,
            cx,
        )];
        rows.extend(extensions::problems().into_iter().map(|problem| {
            v_flex()
                .px_4()
                .py_3()
                .gap_1()
                .child(chip(problem.dir.display().to_string(), Tone::Danger, cx))
                .child(div().text_sm().child(problem.error))
                .into_any_element()
        }));
        section(
            "Новое расширение",
            Some("ZIP устанавливает и обновляет сторонние расширения.".into()),
            None,
            card(rows, cx),
            cx,
        )
    }
}

/// Kinds of surfaces an extension adds, as short chips.
fn surface_chips(entry: &Installed, cx: &App) -> Vec<Div> {
    let mut chips = Vec::new();
    if let Some(panel) = &entry.manifest.surfaces.panel {
        chips.push(chip(format!("Панель · {}", panel.title), Tone::Muted, cx));
    }
    if entry.manifest.surfaces.document.is_some() {
        chips.push(chip("Вкладки", Tone::Muted, cx));
    }
    if entry.manifest.surfaces.badge.is_some() {
        chips.push(chip("Виджет", Tone::Muted, cx));
    }
    if entry.manifest.surfaces.page.is_some() {
        chips.push(chip("Страница", Tone::Muted, cx));
    }
    chips.extend(entry.manifest.tags().map(|tag| chip(tag, Tone::Muted, cx)));
    chips
}

/// Each archive is independent; a failed item does not undo earlier imports.
fn archive_install_feedback(installed: &[String], errors: &[String]) -> Feedback {
    let text = if errors.is_empty() {
        format!("Установлено: {}", installed.join(", "))
    } else if installed.is_empty() {
        errors.join("\n")
    } else {
        format!(
            "Установлено: {}\nОшибки при установке:\n{}",
            installed.join(", "),
            errors.join("\n"),
        )
    };
    Feedback {
        text: text.into(),
        error: !errors.is_empty(),
    }
}

fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().to_string(),
    )
}
