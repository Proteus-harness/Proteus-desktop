//! Local tabs: connections come from the profile; extension pages open on
//! demand. Only the current page mounts editors and extension surfaces.
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{SettingsView, nav::page_icon, widgets::hashed_id};
use crate::settings::catalog::{MODEL_SLOT, PageId};
use crate::ui::tabs::{BAR_HEIGHT, StripTab};
use crate::ui::{extensions, prefs};

#[derive(Default)]
pub(super) struct Tabs {
    extensions: Vec<String>,
    provider: Option<String>,
    creating: bool,
    strip: ScrollHandle,
    shown: Option<(PageId, Option<String>, usize)>,
}

// Runtime modules omit disabled connections. The source plugin declarations
// still name them; keep their tabs in the same order for re-enabling.
pub(super) fn provider_ids(
    snapshot: &proteus_contracts::app_protocol::config_builder::ConfigBuilderSnapshot,
) -> Vec<&str> {
    let mut ids: Vec<_> = snapshot
        .model_modules
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    // Core sorts its catalogue by ID. Insert only missing entries, leaving
    // existing module order untouched for hosts with a custom ordering.
    for id in snapshot
        .plugins
        .iter()
        .flat_map(|p| &p.exports)
        .filter(|export| export.slot == MODEL_SLOT)
        .map(|export| export.id.as_str())
    {
        if !ids.contains(&id) {
            let at = ids.iter().position(|key| *key > id).unwrap_or(ids.len());
            ids.insert(at, id);
        }
    }
    ids
}

impl SettingsView {
    pub(super) fn selected_provider(&self) -> Option<&str> {
        if self.creating_provider() {
            return None;
        }
        let providers = provider_ids(self.snapshot()?);
        self.tabs
            .provider
            .as_deref()
            .filter(|id| providers.contains(id))
            .or_else(|| providers.first().copied())
    }

    pub(super) fn select_provider(&mut self, id: &str) {
        if self.selected_provider() != Some(id) {
            self.scrolls.remove(&PageId::Providers);
            self.spot = None;
        }
        self.tabs.creating = false;
        self.tabs.provider = Some(id.to_owned());
    }

    pub(super) fn creating_provider(&self) -> bool {
        self.tabs.creating && self.provider_creation.is_some()
    }

    pub(super) fn show_creation_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.creating_provider() {
            self.scrolls.remove(&PageId::Providers);
        }
        self.tabs.creating = true;
        self.select_page(PageId::Providers, window, cx);
    }

    pub(super) fn close_creation_tab(&mut self, cx: &mut Context<Self>) {
        if self.creating_provider() {
            self.scrolls.remove(&PageId::Providers);
        }
        self.tabs.creating = false;
        self.provider_creation = None;
        cx.notify();
    }

    pub(super) fn forget_extension_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.extensions.iter().position(|tab| tab == id) else {
            return;
        };
        let closed = PageId::Extension(self.tabs.extensions.remove(index));
        self.scrolls.remove(&closed);
        if self.page == closed {
            let tabs = &self.tabs.extensions;
            let next = tabs
                .get(index)
                .or_else(|| tabs.last())
                .cloned()
                .map_or(PageId::Extensions, PageId::Extension);
            self.set_page(next, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn sync_tabs(&mut self) {
        let (provider, index) = match &self.page {
            PageId::Catalog => (None, self.catalogs.tab_index()),
            PageId::Extensions => (None, 0),
            PageId::Extension(id) => {
                let tabs = &mut self.tabs.extensions;
                let index = tabs.iter().position(|tab| tab == id).unwrap_or_else(|| {
                    tabs.push(id.clone());
                    tabs.len() - 1
                });
                (None, index + 1)
            }
            PageId::Providers if self.creating_provider() => {
                (None, self.snapshot().map_or(0, |s| provider_ids(s).len()))
            }
            PageId::Providers => {
                let provider = self.selected_provider().map(str::to_owned);
                let index = self
                    .snapshot()
                    .and_then(|s| {
                        provider_ids(s)
                            .into_iter()
                            .position(|id| Some(id) == provider.as_deref())
                    })
                    .unwrap_or_default();
                self.tabs.provider.clone_from(&provider);
                (provider, index)
            }
            _ => {
                self.tabs.shown = None;
                return;
            }
        };
        let target = (self.page.clone(), provider, index);
        if self.tabs.shown.as_ref() != Some(&target) {
            self.tabs.strip.scroll_to_item(index);
            self.tabs.shown = Some(target);
        }
    }

    pub(super) fn tab_strip(&self, cx: &App) -> Stateful<Div> {
        h_flex()
            .id("settings-tabs")
            .w_full()
            .min_w_0()
            .flex_none()
            .h(prefs::scaled(BAR_HEIGHT))
            .px_1()
            .bg(cx.theme().sidebar)
            .overflow_x_scroll()
            .track_scroll(&self.tabs.strip)
    }

    pub(super) fn render_tabs(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let strip = self.tab_strip(cx);
        let strip = match &self.page {
            PageId::Extensions | PageId::Extension(_) => strip
                .child(self.settings_tab(PageId::Extensions, "Расширения", cx))
                .children(self.tabs.extensions.iter().map(|id| {
                    let entry = extensions::find(id);
                    let label = entry.as_ref().map_or(id.as_str(), |entry| entry.manifest.title.as_str());
                    self.settings_tab(PageId::Extension(id.clone()), label, cx)
                })),
            PageId::Providers => {
                let strip = strip
                    .flex_1()
                    .children(
                        provider_ids(self.snapshot()?)
                            .into_iter()
                            .map(|id| self.settings_tab(PageId::Providers, id, cx)),
                    )
                    .when_some(self.provider_creation.as_ref(), |strip, _| {
                        strip.child(self.creation_tab(cx))
                    });
                // The add button stays reachable even when the tabs scroll.
                return Some(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_none()
                        .items_center()
                        .pr_1()
                        .bg(cx.theme().sidebar)
                        .child(strip)
                        .child(self.provider_add_button(cx))
                        .into_any_element(),
                );
            }
            _ => return None,
        };
        Some(strip.into_any_element())
    }

    fn creation_tab(&self, cx: &Context<Self>) -> AnyElement {
        let active = self.creating_provider();
        StripTab::local("provider-draft-tab", "Новое подключение", active)
            .on_click(cx.listener(|this, _, window, cx| this.show_creation_tab(window, cx)))
            .on_close(
                "provider-draft-close",
                self.catalogs.busy(),
                None,
                cx,
                move |this, window, cx| {
                    if this.catalogs.busy() {
                        return;
                    }
                    this.close_creation_tab(cx);
                    if active {
                        this.page_focus.focus(window, cx);
                    }
                },
            )
            .into_any_element()
    }

    fn settings_tab(&self, page: PageId, label: &str, cx: &Context<Self>) -> AnyElement {
        let provider_tab = page == PageId::Providers;
        let provider = provider_tab.then(|| label.to_owned());
        let active = self.page == page
            && provider
                .as_deref()
                .is_none_or(|id| self.selected_provider() == Some(id));
        let changed = provider.as_deref().is_some_and(|id| {
            self.editors.form_error(MODEL_SLOT, id)
                || self.json_error(MODEL_SLOT, id)
                || self.draft.module_config(MODEL_SLOT, id)
                    != self.baseline.module_config(MODEL_SLOT, id)
        });
        let id = hashed_id("settings-tab", &(&page, &provider));
        let name = provider
            .as_deref()
            .and_then(|id| Self::provider_label(id, cx))
            .unwrap_or(label);
        let mut tab = StripTab::local(id, name.to_owned(), active)
            .icon(page_icon(&page).small())
            .when(changed, |tab| tab.marker(super::widgets::changed_dot(cx)))
            .on_click(cx.listener({
                let page = page.clone();
                move |this, _, window, cx| {
                    if let Some(id) = &provider {
                        this.select_provider(id);
                    }
                    this.select_page(page.clone(), window, cx);
                }
            }));
        if let PageId::Extension(id) = page {
            let close_id = hashed_id("settings-tab-close", &id);
            tab = tab.on_close(close_id, false, None, cx, move |this, window, cx| {
                this.forget_extension_tab(&id, cx);
                if active {
                    this.page_focus.focus(window, cx);
                }
            });
        }
        if provider_tab {
            use crate::ui::context::RightClickMenu as _;
            use gpui_kit::component::menu::PopupMenuItem;
            let id = label.to_owned();
            return tab
                .right_click_menu(move |menu, _, _| {
                    let id = id.clone();
                    menu.item(PopupMenuItem::new("Переименовать…").on_click(
                        move |_, window, cx| {
                            Self::rename_provider(&id, window, cx);
                        },
                    ))
                })
                .trigger_style(StyleRefinement::default().h_full().flex_none())
                .into_any_element();
        }
        tab.into_any_element()
    }
}
