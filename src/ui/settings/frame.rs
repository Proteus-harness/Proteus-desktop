//! Page frame: title with contextual help, scrolled body and the save bar.

use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::changed_dot;
use super::{LoadState, SettingsView};
use crate::declarative::manifest::Installed;
use crate::settings::catalog::{PageId, changed_pages, page_labels, page_text};
use crate::ui::extensions::SettingsSurface;
use crate::ui::fade::{caption, faded};
use crate::ui::floor::floor;
use crate::ui::kit;
use crate::ui::kit::{Hint as _, Pressable as _};
use crate::ui::motion::{Spinner, late_in, switch_in};
use crate::ui::prefs;

impl SettingsView {
    pub(super) fn frame_key(&self) -> String {
        match self.page {
            PageId::Providers if self.creating_provider() => "Providers:new".to_owned(),
            PageId::Providers => format!("Providers:{:?}", self.selected_provider()),
            _ => format!("{:?}", self.page),
        }
    }

    pub(super) fn render_frame(
        &self,
        extension: Option<&'static Installed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.page.is_agent() {
            match &self.state {
                LoadState::Unavailable => {
                    return centered(
                        v_flex()
                            .gap_3()
                            .items_center()
                            .max_w(prefs::scaled(560.))
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Эти параметры относятся к агенту Proteus. Для их изменения откройте чат Proteus. Настройки внешнего вида, чата и расширений доступны для всех агентов."),
                            )
                            .child(
                                kit::button("settings-open-proteus")
                                    .faded_label("Открыть чат Proteus")
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let workspace = this.workspace.clone();
                                        let _ = workspace.update(cx, |workspace, cx| {
                                            workspace.open_proteus_chat(window, cx);
                                        });
                                    })),
                            ),
                    );
                }
                LoadState::Loading => {
                    return centered(late_in(
                        h_flex()
                            .gap_2()
                            .text_color(cx.theme().muted_foreground)
                            .child(Spinner::new())
                            .child("Загружаю профиль агента…"),
                        "settings-loading",
                    ));
                }
                LoadState::Failed(error) => {
                    return centered(
                        v_flex()
                            .gap_3()
                            .items_center()
                            .max_w(prefs::scaled(560.))
                            .child(
                                div()
                                    .text_color(crate::ui::theme::danger_text(cx.theme()))
                                    .child(error.clone()),
                            )
                            .child(
                                kit::button("settings-retry")
                                    .faded_label("Повторить")
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load(cx);
                                        cx.notify();
                                    })),
                            ),
                    );
                }
                LoadState::Ready(_) => {}
            }
        }
        if let PageId::Extension(id) = &self.page
            && let Some((SettingsSurface::FullPage, owner, page)) = &self.extension_view
            && *owner == id
        {
            return self
                .page_keys(
                    v_flex()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .children(self.render_tabs(cx))
                        // The extension owns its scroll container; constrain
                        // the page without adding a second scrolling surface.
                        .child(
                            v_flex()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .items_center()
                                .px(page_gutter())
                                .pt_8()
                                .pb_10()
                                .child(page_column(cx).h_full().min_h_0().child(page.clone())),
                        ),
                )
                .into_any_element();
        }
        if self.page == PageId::Catalog {
            return self.catalog_page(window, cx);
        }
        let snapshot = self.snapshot();
        let handle = self.page_scroll();
        super::reveal::begin(&self.focus_reveal, handle.clone());
        let body = match &self.page {
            PageId::Providers => self.providers_page(cx),
            PageId::Models => self.models_page(cx),
            PageId::Modes => self.modes_page(cx),
            PageId::Slot(slot) => self.slot_page(slot, cx),
            PageId::Tools => self.tools_page(cx),
            PageId::Hooks => self.hooks_page(cx),
            PageId::Modules => self.modules_page(cx),
            PageId::Catalog => Vec::new(),
            PageId::Mcp => self.mcp_page(cx),
            PageId::Skills => self.skills_page(cx),
            PageId::Packages => self.packages_page(cx),
            PageId::Configurations => self.configurations_page(cx),
            PageId::Appearance => self.appearance_page(cx),
            PageId::Chat => self.chat_page(cx),
            PageId::Shortcuts => self.shortcuts_page(cx),
            PageId::Phone => self.phone_page(cx),
            PageId::Extensions => self.extensions_page(cx),
            PageId::Extension(id) => self.extension_page(id, extension, cx),
        };
        let switch = extension.map(|entry| self.extension_switch(entry, cx));
        let (title, description) = extension.map_or_else(
            || page_text(snapshot, &self.page),
            |entry| {
                (
                    entry.manifest.title.as_str(),
                    entry.manifest.description.as_str(),
                )
            },
        );
        // Each connection is its own page for animation and scroll layout,
        // even though all of them share the same sidebar destination.
        let key = self.frame_key();
        let heading = caption("settings-page-title", title.to_owned())
            .description((!description.trim().is_empty()).then(|| description.to_owned()));
        let column = page_column(cx)
            .pb_8()
            .gap(prefs::scaled(20.))
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(self.page == PageId::Providers, |title| {
                                title.flex_basis(prefs::scaled(160.))
                            })
                            .text_xl()
                            .font_semibold()
                            .child(heading),
                    )
                    .children(switch.map(|switch| div().flex_none().pt_1().child(switch)))
                    .when(
                        self.page == PageId::Providers && self.selected_provider().is_some(),
                        |header| {
                            header.child(self.settings_link(
                                "provider-models".into(),
                                "Модели",
                                super::spot::Destination::new(PageId::Models),
                                cx,
                            ))
                        },
                    ),
            )
            .children(
                matches!(self.page, PageId::Providers | PageId::Models)
                    .then(|| self.render_warnings(cx))
                    .flatten(),
            )
            .children(body);
        super::reveal::end();
        let content = v_flex()
            .flex_none()
            .w_full()
            .min_h_full()
            .items_center()
            .px(page_gutter())
            .pt_6()
            // The bottom padding is part of the page, so the floor that
            // keeps the scroll position counts it.
            .child(floor(
                ElementId::Name(format!("settings-floor-{key}").into()),
                switch_in(
                    column,
                    ElementId::Name(format!("settings-page-{key}").into()),
                ),
            ));
        // Own scroll handle per page, so a search hit can move the page.
        let scroll = div()
            .id(ElementId::Name(format!("settings-scroll-{key}").into()))
            .size_full()
            .relative()
            .child(
                div()
                    .id(ElementId::Name(format!("settings-area-{key}").into()))
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .lock_scroll_axis()
                    .child(content),
            )
            .vertical_scrollbar(&handle);
        let scroll = crate::ui::wheel::middle::area(
            SharedString::from(format!("settings-hold-{key}")),
            scroll,
            crate::ui::wheel::middle::Target::Area(handle),
        );
        self.page_keys(v_flex().size_full())
            .children(self.render_tabs(cx))
            .child(div().flex_1().min_h_0().child(scroll))
            .when(self.page.is_agent(), |frame| {
                frame.child(self.render_save_bar(cx))
            })
            .when(self.page == PageId::Extensions, |frame| {
                frame
                    .child(super::widgets::operation_status(
                        "extensions-operation-status",
                        self.extension_notice
                            .as_ref()
                            .map(|notice| (notice.text.clone(), notice.error)),
                        self.catalogs.operation.is_some(),
                        cx,
                    ))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        this.install_archives(paths.paths(), cx)
                    }))
            })
            .into_any_element()
    }

    fn render_warnings(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let snapshot = self.snapshot()?;
        if snapshot.warnings.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let colors = crate::ui::theme::tone_surface(IconTone::Warning, 0.08, theme);
        Some(
            v_flex()
                .gap_1p5()
                .px_4()
                .py_3()
                .surface_frame(cx)
                .border_color(crate::ui::theme::tone_border(IconTone::Warning, theme))
                .bg(colors.fill)
                .children(snapshot.warnings.iter().map(|warning| {
                    h_flex()
                        .gap_2()
                        .items_start()
                        .text_sm()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .small()
                                .flex_none()
                                .mt_0p5()
                                .tone(IconTone::Custom(colors.ink)),
                        )
                        .child(div().flex_1().min_w_0().child(warning.message.clone()))
                }))
                .into_any_element(),
        )
    }

    fn render_save_bar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let snapshot = self.snapshot();
        let dirty = self.dirty();
        // Share validation between status and button for this render only.
        let errors = std::cell::LazyCell::new(|| self.has_errors());
        let (status, tone) = if self.saving {
            (
                "Сохраняю и проверяю сборку…".to_string(),
                theme.muted_foreground,
            )
        } else if let Some(feedback) = self.feedback.as_ref().filter(|feedback| feedback.error) {
            (
                feedback.text.to_string(),
                crate::ui::theme::danger_text(theme),
            )
        } else if let Some(conflict) = &self.profile_conflict {
            (conflict.to_string(), crate::ui::theme::danger_text(theme))
        } else if *errors {
            (
                "Исправьте отмеченные значения".to_string(),
                crate::ui::theme::danger_text(theme),
            )
        } else if dirty {
            let areas = snapshot
                .map(|snapshot| page_labels(snapshot, changed_pages(&self.draft, &self.baseline)))
                .unwrap_or_default();
            (
                format!("Не сохранено: {}", areas.join(", ")),
                theme.foreground,
            )
        } else if let Some(feedback) = &self.feedback {
            (
                feedback.text.to_string(),
                crate::ui::theme::success_text(theme),
            )
        } else if matches!(&self.page, PageId::Slot(slot) if slot == crate::settings::catalog::SESSION_STORAGE_SLOT)
        {
            ("Профиль без изменений".to_string(), theme.muted_foreground)
        } else {
            ("Изменений нет".to_string(), theme.muted_foreground)
        };
        let target = snapshot
            .and_then(|s| s.target_path.as_deref().or(s.config_path.as_deref()))
            .map(|path| path.split_once("#agent=").map_or(path, |(file, _)| file))
            .filter(|path| !path.is_empty());
        let profile = profile_label(target, snapshot.is_some_and(|snapshot| snapshot.writable));
        let profile = if let Some(path) = target {
            let file = std::path::PathBuf::from(path);
            let foreground = theme.foreground;
            h_flex()
                .id("settings-open-profile")
                .min_w_0()
                .gap_1()
                .aria_label(format!("Открыть {profile}"))
                .pressable(cx)
                .cursor_pointer()
                .hover(move |link| link.text_color(foreground))
                .child(caption("settings-profile", profile).description(Some(path)))
                .child(Icon::new(IconName::ExternalLink).xsmall().flex_none())
                .on_click(move |_, _, cx| cx.open_with_system(&file))
                .into_any_element()
        } else {
            div().child(profile).into_any_element()
        };
        let actions = h_flex()
            .flex_none()
            .flex_wrap()
            .max_w_full()
            .ml_auto()
            .justify_end()
            .gap_2()
            .when(!dirty, |bar| {
                bar.child(
                    kit::button("settings-reload")
                        .faded_label("Обновить")
                        .quiet(cx)
                        .small()
                        .loading(self.reloading)
                        .loading_icon(IconName::LoaderCircle)
                        .disabled(self.saving || self.reloading)
                        .hint("Перечитать профиль", cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load(cx);
                            cx.notify();
                        })),
                )
            })
            .when(dirty, |bar| {
                bar.child(
                    kit::button("settings-discard")
                        .faded_label("Сбросить")
                        .quiet(cx)
                        .small()
                        .disabled(self.saving)
                        .hint("Отменить все несохранённые изменения профиля", cx)
                        .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                )
            })
            .child(
                kit::button("settings-save")
                    .faded_label("Сохранить")
                    .primary()
                    .small()
                    .loading(self.saving)
                    .loading_icon(IconName::LoaderCircle)
                    .disabled(!self.save_allowed(|| dirty, || *errors))
                    .hint_keys("Записать изменения в профиль", Some("Ctrl+S"), cx)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            );
        h_flex()
            .flex_none()
            .min_h(prefs::scaled(56.))
            .px(page_gutter())
            .py_2()
            .flex_wrap()
            .gap_x_3()
            .gap_y_1()
            .items_center()
            .border_t_1()
            .border_color(theme.transparent)
            .bg(theme.background)
            .child(
                v_flex()
                    .flex_1()
                    .flex_basis(prefs::scaled(120.))
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_sm()
                            .text_color(tone)
                            .when(dirty && !self.saving, |line| line.child(changed_dot(cx)))
                            .child(div().min_w_0().child(faded(status))),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(profile),
                    ),
            )
            .child(actions)
    }
}

fn profile_label(target: Option<&str>, writable: bool) -> String {
    let Some(name) = target
        .and_then(|path| std::path::Path::new(path).file_name())
        .and_then(|name| name.to_str())
    else {
        return "Профиль недоступен".into();
    };
    if writable {
        format!("Профиль · {name}")
    } else {
        format!("Только чтение · {name}")
    }
}

/// All settings pages share the same responsive content width, including
/// extension-owned pages that provide their own title and scroll container.
pub(super) fn page_column(cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .max_w(prefs::zoomed(prefs::visual(cx).view.settings_width, cx))
}

/// Reserve a smaller gutter when the settings pane itself is narrow.
pub(super) fn page_gutter() -> DefiniteLength {
    relative(0.03)
}

fn centered(content: impl IntoElement) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_8()
        .child(content)
        .into_any_element()
}
