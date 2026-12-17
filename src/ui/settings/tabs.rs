//! Local tabs: connections come from the profile; extension pages open on
//! demand. Only the current page mounts editors and extension surfaces.
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{SettingsView, nav::page_icon, widgets::hashed_id};
use crate::settings::catalog::{MODEL_SLOT, PageId};
use crate::ui::{
    extensions,
    kit::{self, ButtonLabel as _, Hint as _},
    prefs,
};

#[derive(Default)]
pub(super) struct Tabs {
    extensions: Vec<String>,
    provider: Option<String>,
    creating: bool,
    strip: ScrollHandle,
    shown: Option<(PageId, Option<String>, usize)>,
}

impl SettingsView {
    pub(super) fn selected_provider(&self) -> Option<&str> {
        if self.creating_provider() {
            return None;
        }
        let providers = &self.snapshot()?.model_modules;
        self.tabs
            .provider
            .as_deref()
            .filter(|id| providers.iter().any(|m| m.id == *id))
            .or_else(|| providers.first().map(|m| m.id.as_str()))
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
                (None, self.snapshot().map_or(0, |s| s.model_modules.len()))
            }
            PageId::Providers => {
                let provider = self.selected_provider().map(str::to_owned);
                let index = self
                    .snapshot()
                    .and_then(|s| {
                        s.model_modules
                            .iter()
                            .position(|m| Some(&m.id) == provider.as_ref())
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

    pub(super) fn render_tabs(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let strip = h_flex()
            .id("settings-tabs")
            .w_full()
            .min_w_0()
            .flex_none()
            .h(prefs::scaled(crate::ui::tabs::BAR_HEIGHT))
            .px_1()
            .gap_0p5()
            .bg(cx.theme().sidebar)
            .overflow_x_scroll()
            .track_scroll(&self.tabs.strip);
        let strip = match &self.page {
            PageId::Extensions | PageId::Extension(_) => strip
                .child(self.settings_tab(PageId::Extensions, "Расширения", cx))
                .children(self.tabs.extensions.iter().map(|id| {
                    let label = extensions::find(id)
                        .map_or(id.as_str(), |entry| entry.manifest.title.as_str());
                    self.settings_tab(PageId::Extension(id.clone()), label, cx)
                })),
            PageId::Providers => {
                let strip = strip
                    .flex_1()
                    .children(
                        self.snapshot()?
                            .model_modules
                            .iter()
                            .map(|module| self.settings_tab(PageId::Providers, &module.id, cx)),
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
        let close = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if this.catalogs.busy() {
                return;
            }
            this.close_creation_tab(cx);
            if active {
                this.page_focus.focus(window, cx);
            }
        };
        h_flex()
            .flex_none()
            .pr_1()
            .rounded(cx.theme().radius)
            .when(active, |tab| tab.bg(cx.theme().tab_active))
            .when(!active, |tab| {
                tab.hover(|tab| tab.bg(cx.theme().list_hover))
            })
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| close(this, window, cx)),
            )
            .child(
                kit::button("provider-draft-tab")
                    .quiet(cx)
                    .small()
                    .faded_label("Новое подключение")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.show_creation_tab(window, cx)),
                    ),
            )
            .child(
                kit::button("provider-draft-close")
                    .quiet(cx)
                    .xsmall()
                    .icon(IconName::Close)
                    .disabled(self.catalogs.busy())
                    .hint("Закрыть вкладку", cx)
                    .on_click(cx.listener(move |this, _, window, cx| close(this, window, cx))),
            )
            .into_any_element()
    }

    fn settings_tab(&self, page: PageId, label: &str, cx: &Context<Self>) -> AnyElement {
        let provider = (page == PageId::Providers).then(|| label.to_owned());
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
        let theme = cx.theme();
        let mut tab = h_flex()
            .flex_none()
            .max_w(prefs::scaled(240.))
            .rounded(theme.radius)
            .when(active, |tab| tab.bg(theme.tab_active))
            .when(!active, |tab| tab.hover(|tab| tab.bg(theme.list_hover)))
            .child(
                kit::button(hashed_id("settings-tab", &(&page, &provider)))
                    .quiet(cx)
                    .small()
                    .min_w_0()
                    .icon(page_icon(&page))
                    .faded_label(label.to_owned())
                    .hint(label, cx)
                    .on_click(cx.listener({
                        let page = page.clone();
                        move |this, _, window, cx| {
                            if let Some(id) = &provider {
                                this.select_provider(id);
                            }
                            this.select_page(page.clone(), window, cx);
                        }
                    })),
            )
            .when(changed, |tab| {
                tab.pr_2().child(super::widgets::changed_dot(cx))
            });
        if let PageId::Extension(id) = page {
            let close_id = hashed_id("settings-tab-close", &id);
            let close = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.forget_extension_tab(&id, cx);
                if active {
                    this.page_focus.focus(window, cx);
                }
            };
            let middle = close.clone();
            tab = tab
                .pr_1()
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| middle(this, window, cx)),
                )
                .child(
                    kit::button(close_id)
                        .quiet(cx)
                        .xsmall()
                        .icon(IconName::Close)
                        .hint("Закрыть вкладку", cx)
                        .on_click(cx.listener(move |this, _, window, cx| close(this, window, cx))),
                );
        }
        tab.into_any_element()
    }
}
