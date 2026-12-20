// Адаптировано из Zed: crates/extensions_ui/src/extensions_ui.rs (shared header/filter gutters).
//! Catalog title and filters share one content axis and control sizes.
use super::items::{KINDS, kind_filter, kind_icon};
use super::{SettingsView, Show};
use crate::catalog::schema::Kind;
use crate::settings::catalog::{PageId, page_text};
use crate::ui::fade::caption;
use crate::ui::kit::{ButtonLabel as _, Hint as _};
use crate::ui::tabs::StripTab;
use crate::ui::{kit, prefs};
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl SettingsView {
    pub(super) fn catalog_header(
        &self,
        sources: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let loading = !self.catalogs.loading.is_empty();
        let (title, description) = page_text(self.snapshot(), &PageId::Catalog);
        h_flex()
            .pt_5()
            .pb_3()
            .gap_4()
            .items_center()
            .child(
                div().flex_1().min_w_0().text_xl().font_semibold().child(
                    caption("catalog-heading", title.to_owned())
                        .description(Some(description.to_owned())),
                ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .child(
                        kit::button("catalog-refresh-all")
                            .icon(Icon::new(Lucide::RefreshCw))
                            .quiet(cx)
                            .small()
                            .loading(loading)
                            .loading_icon(IconName::LoaderCircle)
                            .disabled(loading || sources == 0 || !self.catalog_idle())
                            .hint("Скачать источники заново", cx)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let sources = prefs::current(cx).catalogs.sources.clone();
                                this.refresh_catalog_inventory(cx);
                                this.refresh_catalogs(sources, cx)
                            })),
                    )
                    .child(
                        kit::button("catalog-sources")
                            .icon(Icon::new(Lucide::GitBranch))
                            .faded_label(if sources == 0 {
                                "Источники".to_string()
                            } else {
                                format!("Источники · {sources}")
                            })
                            .small()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_catalog_sources(window, cx)
                            })),
                    ),
            )
    }

    pub(super) fn catalog_tabs(
        &self,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let tab = |kind: Option<Kind>| {
            let label = kind.map_or(if compact { "Все" } else { "Все типы" }, kind_filter);
            StripTab::local(
                format!("catalog-kind-{kind:?}"),
                label,
                self.catalogs.kind == kind,
            )
            .when_some(kind.filter(|_| !compact), |tab, kind| {
                tab.icon(kind_icon(kind).small())
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_catalog_kind(kind, cx);
            }))
        };
        self.tab_strip(cx)
            .child(tab(None))
            .children(KINDS.into_iter().map(|kind| tab(Some(kind))))
    }

    pub(super) fn catalog_toolbar(
        &self,
        updates: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let current = self.catalogs.active_filter();
        let filters = [
            ("overview", Show::Overview, "Обзор"),
            ("all", Show::All, "Все записи"),
            ("installed", Show::Installed, "Установленные"),
            ("updates", Show::Updates, "Обновления"),
        ];
        let statuses = filters
            .into_iter()
            .filter(|(_, show, _)| *show != Show::Overview || self.catalogs.kind.is_none())
            .map(|(id, show, label)| {
                let label = if show == Show::Updates && updates > 0 {
                    format!("{label} · {updates}")
                } else {
                    label.to_owned()
                };
                kit::button(SharedString::from(format!("catalog-show-{id}")))
                    .faded_label(label)
                    .quiet(cx)
                    .xsmall()
                    .selected(current == show)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.catalogs.show = show;
                        if show == Show::Overview {
                            this.catalogs.scope = None;
                            this.catalogs.query.clear();
                            this.catalogs
                                .search
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        this.reset_catalog_results(cx);
                    }))
            });
        v_flex()
            .gap_2()
            .pb_2()
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Self::catalog_search_keys(div())
                            .flex_1()
                            .flex_basis(prefs::scaled(180.))
                            .min_w_0()
                            .child(
                                crate::ui::search::field(&self.catalogs.search)
                                    .small()
                                    .cleanable(true),
                            ),
                    )
                    .child(h_flex().max_w_full().flex_wrap().gap_1().children(statuses)),
            )
            .children(self.catalogs.scope.as_ref().map(|scope| {
                h_flex().child(
                    kit::button("catalog-scope")
                        .faded_label(self.catalog_scope_title(scope))
                        .icon(Icon::new(IconName::Close))
                        .xsmall()
                        .max_w_full()
                        .hint("Показать все источники", cx)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.catalogs.scope = None;
                            this.reset_catalog_results(cx);
                        })),
                )
            }))
    }
}
