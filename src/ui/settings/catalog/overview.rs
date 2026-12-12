// Адаптировано из Zed: crates/extensions_ui/src/components/extension_card.rs (shared heading/action grid).
//! Start screen of the catalog: updates and installed entries first, then
//! the types and the sources with their categories to narrow the list by.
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
use super::items::{Item, KINDS, OVERVIEW_ROWS, Status, kind_filter, kind_icon, overview_rows};
use super::{Scope, Show};
use crate::catalog::{Source, schema::Catalog};
use crate::settings::catalog::plural;
use crate::ui::fade::faded;
use crate::ui::kit::{self, Pressable as _};
use crate::ui::prefs;

impl SettingsView {
    pub(super) fn catalog_overview(
        &self,
        items: &[Item],
        narrow: bool,
        width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (updates, installed) = overview_rows(items);
        let count = |status| items.iter().filter(|item| item.status == status).count();
        let profile = self.profile_blocked();
        let rows = |rows: Vec<&Item>| {
            rows.into_iter()
                .map(|item| self.catalog_row(item, narrow, profile, cx))
                .collect::<Vec<_>>()
        };
        let mut sections = Vec::new();
        if !updates.is_empty() {
            sections.push(
                section("Обновления", count(Status::Update), Show::Updates, cx)
                    .children(rows(updates))
                    .into_any_element(),
            );
        }
        if !installed.is_empty() {
            sections.push(
                section(
                    "Установленные",
                    items
                        .iter()
                        .filter(|item| item.status.in_overview_installed())
                        .count(),
                    Show::Installed,
                    cx,
                )
                .children(rows(installed))
                .into_any_element(),
            );
        }
        if sections.is_empty() {
            sections.push(
                div()
                    .px_6()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Ничего не установлено. Найдите запись поиском или выберите тип или источник.",
                    )
                    .into_any_element(),
            );
        }
        // The page padding takes its share before the columns.
        let columns = |least: f32, most: u16| {
            // Two equal 24px gutters and the 12px card gap share this width.
            ((width - 48. + 12.) / (least + 12.)).clamp(1., most as f32) as u16
        };
        sections.extend(self.overview_kinds(items, columns(200., 4), cx));
        sections.push(
            self.overview_sources(columns(280., 3), cx)
                .into_any_element(),
        );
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
                    .pt_4()
                    .pb_6()
                    .gap_6()
                    .overflow_y_scroll()
                    .track_scroll(&self.catalogs.overview)
                    .children(sections),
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

    fn overview_kinds(
        &self,
        items: &[Item],
        columns: u16,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let kinds = KINDS
            .into_iter()
            .map(|kind| {
                let count = items.iter().filter(|item| item.entry.kind == kind).count();
                (kind, count)
            })
            .filter(|(_, count)| *count > 0)
            .collect::<Vec<_>>();
        // A single type narrows nothing; «Все» already lists it.
        if kinds.len() < 2 {
            return None;
        }
        let columns = columns.min(kinds.len() as u16);
        let cards = kinds.into_iter().map(|(kind, count)| {
            card(
                ElementId::Name(format!("catalog-overview-kind-{kind:?}").into()),
                cx,
            )
            .child(
                package_heading(
                    kind_icon(kind).text_color(cx.theme().muted_foreground),
                    div()
                        .min_w_0()
                        .h(prefs::scaled(20.))
                        .child(faded(kind_filter(kind))),
                    [muted(plural(count, "запись", "записи", "записей"), cx).into_any_element()],
                )
                .flex_none(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.catalogs.kind = Some(kind);
                cx.notify();
            }))
        });
        Some(
            v_flex()
                .child(heading("Типы", cx))
                .child(
                    div()
                        .px_6()
                        .grid()
                        .grid_cols(columns)
                        .gap_3()
                        .items_stretch()
                        .children(cards),
                )
                .into_any_element(),
        )
    }

    fn overview_sources(&self, columns: u16, cx: &Context<Self>) -> impl IntoElement + use<> {
        let columns = usize::from(columns).min(self.catalogs.loaded.len()).max(1) as u16;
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
                                    cx.notify();
                                }))
                        }),
                    ))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.catalogs.scope = Some(whole.clone());
                    cx.notify();
                }))
        });
        v_flex().child(heading("Источники", cx)).child(
            div()
                .px_6()
                .grid()
                .grid_cols(columns)
                .gap_3()
                .items_stretch()
                .children(cards),
        )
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
        cx.notify();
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
        .px_6()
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
            .px_6()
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
                            cx.notify();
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
