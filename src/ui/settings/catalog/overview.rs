// Адаптировано из Zed: crates/extensions_ui/src/components/extension_card.rs (shared heading/action grid).
//! Start screen of the catalog: updates and installed entries first, then
//! the sources and their categories. Type selection lives on the tab strip.
//! The whole list only opens once a search, a filter or a scope asks for it.

use crate::ui::kit::ButtonLabel as _;
use crate::ui::kit::Frame as _;
use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::{
    SettingsView,
    widgets::{hashed_id, package_heading},
};
use super::items::{Item, OVERVIEW_ROWS, Overview};
use super::view::catalog_column;
use super::{Scope, Show};
use crate::catalog::{Source, schema::Catalog};
use crate::ui::fade::faded;
use crate::ui::format::plural;
use crate::ui::kit::{self, Pressable as _};
use crate::ui::prefs;

impl SettingsView {
    pub(super) fn catalog_overview(
        &self,
        page: Overview,
        update_count: usize,
        narrow: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let profile = self.profile_blocked();
        let rows = |rows: Vec<Item>| {
            rows.into_iter()
                .map(|item| self.catalog_row(&item, narrow, profile, cx))
                .collect::<Vec<_>>()
        };
        let mut sections = Vec::new();
        if !page.updates.is_empty() {
            sections.push(
                section("Обновления", update_count, Show::Updates, cx)
                    .children(rows(page.updates))
                    .into_any_element(),
            );
        }
        if !page.installed.is_empty() {
            sections.push(
                section("Установленные", page.installed_count, Show::Installed, cx)
                    .children(rows(page.installed))
                    .into_any_element(),
            );
        }
        if sections.is_empty() {
            sections.push(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Ничего не установлено. Выберите вкладку или найдите запись через поиск.",
                    )
                    .into_any_element(),
            );
        }
        sections.push(self.overview_sources(cx).into_any_element());
        div()
            .id("catalog-overview")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                v_flex()
                    .id("catalog-overview-sections")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.catalogs.overview)
                    .lock_scroll_axis()
                    .child(catalog_column(
                        cx,
                        v_flex().pt_2().pb_6().gap_4().children(sections),
                    )),
            )
            .vertical_scrollbar(&self.catalogs.overview)
            .map(|element| {
                crate::ui::wheel::middle::area(
                    "catalog-overview",
                    element,
                    crate::ui::wheel::middle::Target::Area(self.catalogs.overview.clone()),
                )
            })
            .into_any_element()
    }

    fn overview_sources(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let cards = self.catalogs.loaded.iter().map(|(source, catalog)| {
            let count = plural(catalog.entries.len(), "запись", "записи", "записей");
            let name = source.name();
            // A repository without an index is titled by its name already.
            let about = if catalog.title == name {
                count
            } else {
                format!("{name} · {count}")
            };
            let categories = category_chips(catalog);
            let scope = |category: Option<String>| Scope {
                source: source.clone(),
                category,
            };
            let whole = scope(None);
            let source_key = source.key();
            card(hashed_id("catalog-overview-source", &source_key), cx)
                .flex_1()
                .flex_basis(prefs::scaled(280.))
                .child(
                    package_heading(
                        Icon::new(Lucide::GitBranch).tone(IconTone::Muted),
                        div()
                            .min_w_0()
                            .h(prefs::scaled(20.))
                            .child(faded(catalog.title.clone())),
                        [muted(about, cx).into_any_element()],
                    )
                    .flex_none(),
                )
                .when(!categories.is_empty(), |card| {
                    card.child(h_flex().w_full().min_w_0().flex_wrap().gap_2().children(
                        categories.into_iter().map(|(id, title, count)| {
                            let scope = scope(Some(id.to_owned()));
                            kit::button(hashed_id("catalog-overview-category", &(&source_key, id)))
                                .faded_label(format!("{title} · {count}"))
                                .xsmall()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.catalogs.scope = Some(scope.clone());
                                    this.reset_catalog_results(cx);
                                }))
                        }),
                    ))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.catalogs.scope = Some(whole.clone());
                    this.reset_catalog_results(cx);
                }))
        });
        v_flex()
            .child(heading("Источники", cx))
            .child(h_flex().flex_wrap().gap_3().items_stretch().children(cards))
    }

    /// Title of the scope for its chip in the toolbar.
    pub(super) fn catalog_scope_title(&self, scope: &Scope) -> String {
        let Some((_, catalog)) = self
            .catalogs
            .loaded
            .iter()
            .find(|(source, _)| *source == scope.source)
        else {
            return scope.source.name();
        };
        match &scope.category {
            None => catalog.title.clone(),
            Some(id) => format!("{} · {}", catalog.title, category_title(catalog, id)),
        }
    }

    /// Esc steps back from the list to the overview: the scope, the type
    /// and the search go first, then the list itself.
    pub(in crate::ui::settings) fn catalog_back(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let catalogs = &mut self.catalogs;
        if catalogs.scope.take().is_none() && catalogs.kind.take().is_none() {
            if !catalogs.query.is_empty() {
                catalogs.query.clear();
                catalogs
                    .search
                    .update(cx, |search, cx| search.set_value("", window, cx));
            } else if catalogs.show != Show::Overview {
                catalogs.show = Show::Overview;
            } else {
                return false;
            }
        }
        self.reset_catalog_results(cx);
        true
    }

    /// Drops a scope whose source is gone.
    pub(super) fn forget_catalog_scope(&mut self, source: &Source) {
        if self
            .catalogs
            .scope
            .as_ref()
            .is_some_and(|scope| scope.source == *source)
        {
            self.catalogs.scope = None;
        }
    }
}

/// Show category filters only when they distinguish entries. Declared categories
/// follow the manifest; unlisted ones keep the order in which entries use them.
fn category_chips(catalog: &Catalog) -> Vec<(&str, &str, usize)> {
    let Some((first, rest)) = catalog.entries.split_first() else {
        return Vec::new();
    };
    let Some(next) = rest
        .iter()
        .position(|entry| entry.category != first.category)
    else {
        return Vec::new();
    };

    let mut counts = std::collections::BTreeMap::new();
    counts.insert(first.category.as_str(), next + 1);
    for entry in &rest[next..] {
        *counts.entry(entry.category.as_str()).or_default() += 1;
    }

    let mut chips = Vec::with_capacity(counts.len());
    for category in &catalog.categories {
        if let Some(count) = counts.remove(category.id.as_str()) {
            chips.push((category.id.as_str(), category.title.as_str(), count));
        }
    }
    if !counts.is_empty() {
        for entry in &catalog.entries {
            if let Some(count) = counts.remove(entry.category.as_str()) {
                chips.push((entry.category.as_str(), entry.category.as_str(), count));
            }
        }
    }
    chips
}

fn category_title(catalog: &Catalog, id: &str) -> String {
    catalog
        .categories
        .iter()
        .find(|category| category.id == id)
        .map_or_else(|| id.to_string(), |category| category.title.clone())
}

fn heading(title: &'static str, cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .h_6()
        .mb_3()
        .items_center()
        .text_xs()
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
        .child(title)
}

/// Heading with a count and a link to the full list when it does not fit.
fn section(title: &'static str, count: usize, show: Show, cx: &Context<SettingsView>) -> Div {
    let theme = cx.theme();
    v_flex().child(
        h_flex()
            .h_6()
            .mb_3()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child(format!("{title} · {count}")),
            )
            .when(count > OVERVIEW_ROWS, |row| {
                row.child(
                    kit::button(hashed_id("catalog-overview-more", &title))
                        .faded_label("Показать все")
                        .quiet(cx)
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.catalogs.show = show;
                            this.reset_catalog_results(cx);
                        })),
                )
            }),
    )
}

fn card(id: ElementId, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    v_flex()
        .id(id)
        .min_w_0()
        .px_4()
        .py_3()
        .gap_3()
        .surface_frame(cx)
        .bg(theme.group_box)
        .cursor_pointer()
        .hover(|card| card.bg(kit::surface_hover(cx)))
        .pressable(cx)
}

fn muted(text: String, cx: &App) -> Div {
    div()
        .w_full()
        .min_w_0()
        .h(prefs::scaled(20.))
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(faded(text))
}

#[cfg(test)]
mod tests {
    use super::category_chips;
    use crate::catalog::schema::Category;
    use crate::ui::settings::catalog::tests::catalog;

    #[test]
    fn category_chips_count_entries_in_display_order_and_hide_trivial_filters() {
        let mut listing = catalog(&["one", "two", "three", "four", "five", "six"]);
        assert!(category_chips(&listing).is_empty());
        for (entry, id) in listing
            .entries
            .iter_mut()
            .zip(["c", "x", "a", "c", "b", "x"])
        {
            entry.category = id.to_owned();
        }
        listing.categories = [("a", "Alpha"), ("c", "Charlie"), ("d", "Unused")]
            .into_iter()
            .map(|(id, title)| Category {
                id: id.to_owned(),
                title: title.to_owned(),
            })
            .collect();
        assert_eq!(
            category_chips(&listing),
            [
                ("a", "Alpha", 1),
                ("c", "Charlie", 2),
                ("x", "x", 2),
                ("b", "b", 1)
            ]
        );
    }
}
