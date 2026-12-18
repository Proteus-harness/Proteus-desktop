// Адаптировано из Zed: crates/extensions_ui/src/extensions_ui.rs (shared header/filter gutters).
//! Catalog title and filters share one content axis and control sizes.
use super::items::{KINDS, kind_filter, kind_icon};
use super::{SettingsView, Show};
use crate::settings::catalog::{PageId, page_text};
use crate::ui::kit::{ButtonLabel as _, Hint as _};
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
        let theme = cx.theme();
        let loading = !self.catalogs.loading.is_empty();
        let (title, description) = page_text(self.snapshot(), &PageId::Catalog);
        h_flex()
            .pt_6()
            .pb_4()
            .gap_4()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_xl().font_semibold().child(title.to_owned()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(description.to_owned()),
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
        updates: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let current = if self.catalogs.show == Show::Overview && self.catalog_browsing() {
            Show::All
        } else {
            self.catalogs.show
        };
        let tabs = [
            ("overview", Show::Overview, "Обзор"),
            ("all", Show::All, "Все"),
            ("installed", Show::Installed, "Установленные"),
            ("updates", Show::Updates, "Обновления"),
        ];
        let selected = tabs
            .iter()
            .position(|(_, show, _)| *show == current)
            .unwrap_or_default();
        let strip = self.tab_strip(cx);
        if self.catalogs.tab.replace(selected) != selected {
            self.scroll_to_tab(selected);
        }
        strip.children(tabs.into_iter().map(|(id, show, title)| {
            let label = if show == Show::Updates && updates > 0 {
                format!("{title} · {updates}")
            } else {
                title.to_owned()
            };
            crate::ui::tabs::StripTab::local(format!("catalog-show-{id}"), label, current == show)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.deselect_catalog_entry(cx);
                    this.catalogs.show = show;
                    if show == Show::Overview {
                        this.catalogs.kind = None;
                        this.catalogs.scope = None;
                        this.catalogs.query.clear();
                        this.catalogs
                            .search
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    this.catalogs.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }))
        }))
    }

    pub(super) fn catalog_toolbar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let kind = |id: ElementId, kind: Option<_>, label: &'static str| {
            kit::button(id)
                .faded_label(label)
                .when_some(kind, |button, kind| button.icon(kind_icon(kind)))
                .quiet(cx)
                .xsmall()
                .selected(self.catalogs.kind == kind)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.catalogs.kind = kind;
                    cx.notify();
                }))
        };
        v_flex()
            .pb_3()
            .gap_2()
            .child(
                h_flex().gap_3().items_center().child(
                    Self::catalog_search_keys(div()).flex_1().min_w_0().child(
                        crate::ui::search::field(&self.catalogs.search)
                            .small()
                            .cleanable(true),
                    ),
                ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(kind("catalog-kind-all".into(), None, "Все типы"))
                    .children(KINDS.into_iter().map(|item| {
                        kind(
                            ElementId::Name(format!("catalog-kind-{item:?}").into()),
                            Some(item),
                            kind_filter(item),
                        )
                    }))
                    .children(self.catalogs.scope.as_ref().map(|scope| {
                        kit::button("catalog-scope")
                            .faded_label(self.catalog_scope_title(scope))
                            .icon(Icon::new(IconName::Close))
                            .xsmall()
                            .ml_2()
                            .hint("Показать все источники", cx)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.catalogs.scope = None;
                                cx.notify();
                            }))
                    })),
            )
    }
}
