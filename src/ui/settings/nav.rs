// Адаптировано из Zed: crates/settings_ui/src/settings_ui.rs (render_nav).
//! Settings navigation follows the catalog, then the user's extension order.

use crate::ui::kit::ButtonLabel as _;
use std::collections::HashSet;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot;

use super::SettingsView;
use super::widgets::changed_dot;
use crate::declarative::manifest::Installed;
use crate::settings::catalog::{
    PageId, SESSION_STORAGE_SLOT, area_page, builtin_page_groups, page_description, page_title,
    slot_page,
};
use crate::ui::extensions;
use crate::ui::fade::faded;
use crate::ui::kit;
use crate::ui::kit::Hint as _;
use crate::ui::kit::Pressable as _;
use crate::ui::prefs;
use crate::ui::workspace::SidebarDrag;
use crate::ui::{divider, drag};

pub(super) fn page_icon(page: &PageId) -> Icon {
    Icon::new(page_icon_name(page))
}

fn page_icon_name(page: &PageId) -> Lucide {
    match page {
        PageId::Providers => Lucide::Server,
        PageId::Models => Lucide::Brain,
        PageId::Modes => Lucide::Shield,
        PageId::Slot(slot) => match slot.as_str() {
            "workflow" => Lucide::Workflow,
            "context" => Lucide::Database,
            SESSION_STORAGE_SLOT => Lucide::Archive,
            _ => Lucide::Puzzle,
        },
        PageId::Tools => Lucide::Wrench,
        PageId::Hooks => Lucide::Webhook,
        PageId::Modules => Lucide::Boxes,
        PageId::Catalog => Lucide::Library,
        PageId::Mcp => Lucide::Server,
        PageId::Skills => Lucide::Sparkles,
        PageId::Packages => Lucide::Package,
        PageId::Configurations => Lucide::Files,
        PageId::Appearance => IconName::Palette.into(),
        PageId::Chat => Lucide::MessageSquare,
        PageId::Shortcuts => Lucide::Keyboard,
        PageId::Phone => Lucide::Smartphone,
        PageId::Extensions => Lucide::Blocks,
        PageId::Extension(id) => extensions::find(id).map_or(Lucide::Puzzle, extensions::icon),
    }
}

/// Title of a page in the navigation; extensions are named by their manifests.
pub(super) fn nav_title(snapshot: Option<&ConfigBuilderSnapshot>, page: &PageId) -> String {
    match page {
        PageId::Extension(id) => extensions::find(id).map_or_else(
            || id.clone(),
            |entry| entry.manifest.title.as_str().to_string(),
        ),
        page => page_title(snapshot, page),
    }
}

// A manifest-backed row uses the same catalog entry for its label, hint and glyph.
enum NavSource {
    Builtin(PageId),
    Extension(&'static Installed),
}

impl NavSource {
    fn parts(self, snapshot: Option<&ConfigBuilderSnapshot>) -> (PageId, String, String, Lucide) {
        match self {
            Self::Builtin(page) => {
                let title = nav_title(snapshot, &page);
                let description = page_description(snapshot, &page);
                let icon = page_icon_name(&page);
                (page, title, description, icon)
            }
            Self::Extension(entry) => (
                PageId::Extension(entry.id().to_owned()),
                entry.manifest.title.clone(),
                entry.manifest.description.clone(),
                extensions::icon(entry),
            ),
        }
    }
}

impl SettingsView {
    /// Enabled extensions in the user's order, plus the open page of a
    /// switched off one so it does not vanish under the pointer.
    pub(super) fn extension_page_entries<'a>(
        &'a self,
        cx: &'a App,
    ) -> impl Iterator<Item = &'static Installed> + 'a {
        extensions::ordered(cx).into_iter().filter(move |entry| {
            extensions::is_enabled(entry.id(), cx)
                || matches!(&self.page, PageId::Extension(id) if id.as_str() == entry.id())
        })
    }

    pub(super) fn builtin_page_list(&self) -> Vec<PageId> {
        builtin_page_groups(self.snapshot())
            .into_iter()
            .flat_map(|(_, pages)| pages)
            .collect()
    }

    /// Every page of the navigation in its order.
    pub(super) fn page_list(&self, cx: &App) -> Vec<PageId> {
        let mut pages = self.builtin_page_list();
        pages.extend(
            self.extension_page_entries(cx)
                .map(|entry| PageId::Extension(entry.id().to_owned())),
        );
        pages
    }

    /// Moves the selection through the navigation list, wrapping around.
    pub(super) fn step_page(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        let pages = self.page_list(cx);
        let current = pages
            .iter()
            .position(|page| *page == self.page)
            .unwrap_or(0);
        let next = (current as isize + offset).rem_euclid(pages.len() as isize) as usize;
        self.select_page(pages[next].clone(), window, cx);
    }

    pub(super) fn render_nav(
        &self,
        _window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let width = self
            .workspace
            .read_with(cx, |workspace, cx| workspace.sidebar_width(cx))
            .unwrap_or_else(|_| prefs::scaled(prefs::visual(cx).sidebar.width));
        let name = SharedString::from("settings-sidebar-edge");
        let seam = divider::ResizeSeam::vertical(cx.theme().radius_lg, px(0.)).quiet();
        let grip = seam
            .grip(name.clone(), cx)
            .on_drag(SidebarDrag, move |drag, _, _, cx| {
                drag::start(name.clone(), cx);
                cx.new(|_| drag.clone())
            })
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    let _ = this
                        .workspace
                        .update(cx, |workspace, cx| workspace.reset_sidebar_resize(cx));
                    cx.notify();
                }
            }));
        let theme = cx.theme();
        let snapshot = self.snapshot();
        let item = |source: NavSource, changed: &HashSet<PageId>| {
            let (page, title, description, icon) = source.parts(snapshot);
            let selected = self.page == page;
            let dot = changed.contains(&page);
            kit::button(ElementId::Name(format!("settings-nav-{page:?}").into()))
                .faded_label(title)
                .quiet(cx)
                .selected(selected)
                // A roving Tab stop preserves the existing arrow-navigation
                // contract: the focused row is always the selected page.
                .tab_stop(selected)
                .when(selected, |item| item.track_focus(&self.nav_focus))
                .w_full()
                .h(kit::compact_row_height())
                .flex_none()
                .px_2()
                .gap_2()
                .items_center()
                .rounded(theme.radius)
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .text_sm()
                .cursor_pointer()
                .render_label(move |title, clipped, _, cx| {
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .text_color(cx.theme().sidebar_foreground)
                        .child(
                            Icon::new(icon)
                                .small()
                                .flex_none()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .line_height(kit::compact_row_line_height())
                                .child(faded(title).report_clipping(clipped)),
                        )
                        .when(dot, |item| item.child(changed_dot(cx)))
                        .into_any_element()
                })
                .hint(&description, cx)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_page(page.clone(), window, cx)
                }))
        };
        let heading = |text: &'static str| {
            div()
                .px_2()
                .pt_3()
                .pb_1()
                .text_xs()
                .font_semibold()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        v_flex()
            .w_full()
            .h_full()
            .flex_none()
            .bg(theme.sidebar)
            .child(
                v_flex()
                    .px_2()
                    .pt_2()
                    .pb_1()
                    .gap_0p5()
                    .min_w_0()
                    .child(Self::search_keys(
                        h_flex().min_w_0().items_center().child(
                            crate::ui::search::Search::new(
                                "settings-search",
                                self.search.clone(),
                                self.nav_focus.clone(),
                                "Поиск настроек",
                            )
                            .title("Настройки"),
                        ),
                    ))
                    .when(
                        snapshot.is_some_and(|profile| !profile.writable),
                        |header| {
                            header.child(
                                div()
                                    .text_xs()
                                    .text_color(crate::ui::theme::warning_text(&theme))
                                    .child("Только чтение"),
                            )
                        },
                    ),
            )
            .child(if self.query.is_empty() {
                let changed: HashSet<PageId> = self
                    .draft
                    .areas(&self.baseline)
                    .iter()
                    .map(area_page)
                    .chain(self.editors.invalid_parameter_slots().map(slot_page))
                    .collect();
                let builtin = |page| item(NavSource::Builtin(page), &changed);
                let mut list = self
                    .nav_keys(v_flex().id("settings-pages"))
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .pb_3()
                    .gap(kit::compact_row_gap());
                for (title, pages) in builtin_page_groups(snapshot) {
                    list = list
                        .child(heading(title))
                        .children(pages.into_iter().map(&builtin));
                }
                crate::ui::wheel::middle::column(
                    "settings-page-list",
                    list.children(
                        self.extension_page_entries(cx)
                            .map(|entry| item(NavSource::Extension(entry), &changed)),
                    )
                    .overflow_y_scrollbar()
                    .vertical_gutter(rems(0.5), rems(1.)),
                )
                .fade_on(theme.sidebar)
            } else {
                crate::ui::wheel::middle::column(
                    "settings-search-hits",
                    self.render_hits(cx)
                        .overflow_y_scrollbar()
                        .vertical_gutter(rems(0.5), rems(1.)),
                )
                .fade_on(theme.sidebar)
            })
            .map(|nav| {
                h_flex()
                    .w(width)
                    .h_full()
                    .flex_none()
                    .on_drag_move::<SidebarDrag>(cx.listener(
                        |this, event: &DragMoveEvent<SidebarDrag>, _, cx| {
                            let offset = event.event.position.x - event.bounds.left();
                            let _ = this.workspace.update(cx, |workspace, cx| {
                                workspace.move_sidebar_resize(offset, cx);
                            });
                            cx.notify();
                        },
                    ))
                    .child(nav.flex_1().min_w_0().overflow_hidden())
                    .child(seam.render(grip, cx))
            })
    }

    /// Search hits in place of the page list; Enter in the field opens the
    /// first one.
    fn render_hits(&self, cx: &Context<Self>) -> Stateful<Div> {
        let theme = cx.theme();
        let hits = self.search(&self.query, cx);
        let empty = hits.is_empty();
        Self::hits_keys(v_flex().id("settings-hits"))
            .flex_1()
            .min_h_0()
            .px_2()
            .pt_1()
            .pb_3()
            .gap(kit::compact_row_gap())
            .children(hits.into_iter().enumerate().map(|(ix, hit)| {
                let icon = hit.extension.map_or_else(
                    || page_icon(&hit.target.page),
                    |entry| Icon::new(extensions::icon(entry)),
                );
                let (title, place) = (hit.title.clone(), hit.place.clone());
                h_flex()
                    .id(("settings-hit", ix))
                    .flex_none()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(theme.radius)
                    .cursor_pointer()
                    .text_color(theme.sidebar_foreground)
                    .hover(|item| item.bg(theme.list_hover))
                    .pressable(cx)
                    .child(icon.small().flex_none().text_color(theme.muted_foreground))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(faded(title)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(faded(place)),
                            ),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.go_to(&hit.target, window, cx)),
                    )
            }))
            .when(empty, |list| {
                list.child(
                    v_flex()
                        .px_2()
                        .py_2()
                        .gap_1()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Ничего не найдено")
                        .child(div().text_xs().child("Esc очищает поиск")),
                )
            })
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn builtin_navigation_uses_the_page_headings_and_hints() {
    for (_, pages) in builtin_page_groups(None) {
        for page in pages {
            let (page, label, hint, _) = NavSource::Builtin(page).parts(None);
            assert_eq!(label, page_title(None, &page));
            assert!(!hint.trim().is_empty(), "missing hint for {page:?}");
        }
    }
}
