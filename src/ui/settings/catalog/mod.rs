//! Catalog screen state. Git and filesystem work stay off the UI thread.

mod actions;
mod apply;
mod component;
mod details;
mod download;
mod items;
mod keys;
mod overview;
mod sources;
mod toolbar;
mod view;
mod zip;

pub(in crate::ui) use keys::bind_keys;

use std::{cell::Cell, rc::Rc};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use super::SettingsView;
use crate::catalog::{
    Source,
    inventory::Inventory,
    schema::{Catalog, Kind},
};
use crate::ui::extensions::content::FormattedText;

struct Readme {
    view: Entity<FormattedText>,
    _changes: Subscription,
}

impl Readme {
    fn new(view: Entity<FormattedText>, cx: &mut Context<SettingsView>) -> Self {
        let changes = cx.observe(&view, |_, _, cx| cx.notify());
        Self {
            view,
            _changes: changes,
        }
    }
}

pub(super) struct State {
    pub url: Entity<InputState>,
    pub branch: Entity<InputState>,
    pub search: Entity<InputState>,
    pub query: String,
    pub show: Show,
    pub kind: Option<Kind>,
    /// One catalog, or one category of it, picked on the overview.
    pub scope: Option<Scope>,
    pub loaded: Vec<(Source, Catalog)>,
    pub inventory: Inventory,
    pub inventory_generation: u64,
    pub selected: Option<(Source, String)>,
    /// A single outgoing pane stays alive only until its closing animation ends.
    pub closing: Option<(Source, String)>,
    /// Each open owns its README and closing animation, even for the same entry.
    details_generation: u64,
    readme: Option<Readme>,
    pub busy: bool,
    /// The entry whose install or removal holds `busy`.
    pub working: Option<(Source, String)>,
    /// Sources being downloaded; each shows up as soon as it is ready.
    pub loading: CatalogLoads,
    /// Errors of the downloads still running together.
    pub failures: Vec<String>,
    pub opened: bool,
    pub message: Option<(bool, String)>,
    /// The entry list; the arrows work while focus is on the page.
    pub focus: FocusHandle,
    pub scroll: UniformListScrollHandle,
    pub overview: ScrollHandle,
    /// Width of the list with the details as last laid out, in the units
    /// of `prefs::scaled`; 0 before the first layout.
    pub width: Rc<Cell<f32>>,
}

/// Each in-flight refresh owns a token, not just the source address. Forgetting
/// an address invalidates the token even if the same URL and branch are added again.
#[derive(Default)]
pub(super) struct CatalogLoads(Vec<(Source, Rc<()>)>);

impl CatalogLoads {
    pub(super) fn contains(&self, source: &Source) -> bool {
        self.iter().any(|current| current == source)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Source> {
        self.0.iter().map(|(source, _)| source)
    }

    fn start(&mut self, source: &Source) -> Option<Rc<()>> {
        if self.contains(source) {
            return None;
        }
        let request = Rc::new(());
        self.0.push((source.clone(), request.clone()));
        Some(request)
    }

    fn finish(&mut self, source: &Source, request: &Rc<()>) -> bool {
        let Some(index) = self
            .0
            .iter()
            .position(|(current, token)| current == source && Rc::ptr_eq(token, request))
        else {
            return false;
        };
        self.0.remove(index);
        true
    }

    fn forget(&mut self, source: &Source) {
        self.0.retain(|(current, _)| current != source);
    }
}

/// Which entries the list shows. The overview gives way to the list as
/// soon as a search, a type or a scope narrows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Show {
    Overview,
    All,
    Installed,
    Updates,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub source: Source,
    pub category: Option<String>,
}

impl State {
    fn release_detail_content(&mut self) {
        self.closing = None;
        self.readme = None;
    }

    /// Replacing a source can remove the owner of its details pane outright,
    /// so there is no row left to animate out or README to retain.
    fn replace_loaded(&mut self, source: Source, catalog: Catalog) {
        if self
            .selected
            .as_ref()
            .or(self.closing.as_ref())
            .is_some_and(|(owner, id)| {
                owner == &source && !catalog.entries.iter().any(|entry| &entry.id == id)
            })
        {
            self.selected = None;
            self.release_detail_content();
        }
        self.loaded.retain(|(old, _)| *old != source);
        self.loaded.push((source, catalog));
    }

    pub fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> (Self, Subscription) {
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("URL git-репозитория"));
        let branch = cx.new(|cx| InputState::new(window, cx).placeholder("Ветка (необязательно)"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Поиск в каталоге"));
        let changes = cx.subscribe_in(
            &search,
            window,
            |this, state, event, window, cx| match event {
                InputEvent::Change => {
                    this.catalogs.query = state.read(cx).value().to_lowercase();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.enter_catalog_list(window, cx),
                _ => {}
            },
        );
        (
            Self {
                url,
                branch,
                search,
                query: String::new(),
                show: Show::Overview,
                kind: None,
                scope: None,
                loaded: Vec::new(),
                inventory: Inventory::default(),
                inventory_generation: 0,
                selected: None,
                closing: None,
                details_generation: 0,
                readme: None,
                busy: false,
                working: None,
                loading: CatalogLoads::default(),
                failures: Vec::new(),
                opened: false,
                message: None,
                focus: cx.focus_handle().tab_stop(true),
                scroll: UniformListScrollHandle::new(),
                overview: ScrollHandle::new(),
                width: Rc::default(),
            },
            changes,
        )
    }
}

impl SettingsView {
    /// The installed-extension manager and catalog are two views of the
    /// same package kind. Enter the catalog with a fresh, explicit filter.
    pub(in crate::ui::settings) fn open_extension_catalog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalogs.show = Show::All;
        self.catalogs.kind = Some(Kind::ClientExtension);
        self.catalogs.scope = None;
        self.catalogs.query.clear();
        self.catalogs.search.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.deselect_catalog_entry(cx);
        self.select_page(crate::settings::catalog::PageId::Catalog, window, cx);
    }
}

/// Agent Plugins and MCP servers live in the profile; the rest in client
/// folders.
pub(super) fn in_profile(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::AgentPlugin | Kind::McpServer | Kind::ProcessModule
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::settings::SettingsContext;

    pub(super) fn catalog(ids: &[&str]) -> Catalog {
        Catalog {
            root: "/fixture/catalog".into(),
            revision: None,
            title: "Fixture".into(),
            categories: Vec::new(),
            entries: ids
                .iter()
                .map(|id| {
                    serde_json::from_value(serde_json::json!({
                        "id": id, "kind": "client_extension", "title": id, "category": "fixture",
                        "version": "1.0", "path": id
                    }))
                    .unwrap()
                })
                .collect(),
            problems: Vec::new(),
        }
    }

    #[::core::prelude::v1::test]
    fn readded_source_does_not_accept_the_previous_refresh_ticket() {
        let source = Source {
            url: "https://example.invalid/a".into(),
            branch: Some("main".into()),
        };
        let mut loading = CatalogLoads::default();
        let old = loading.start(&source).unwrap();
        assert!(loading.start(&source).is_none());
        loading.forget(&source);
        let current = loading.start(&source).unwrap();
        assert!(!loading.finish(&source, &old));
        assert!(loading.contains(&source));
        assert!(loading.finish(&source, &current));
        assert!(!loading.finish(&source, &current));
        assert!(loading.start(&source).is_some());
    }

    #[::core::prelude::v1::test]
    fn refreshing_a_catalog_drops_details_only_when_their_owner_disappears() {
        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        app.add_empty_window().update(|window, cx| {
            let view = cx.new(|cx| {
                SettingsView::new(
                    WeakEntity::new_invalid(),
                    SettingsContext::for_chat(None, || None),
                    window,
                    cx,
                )
            });
            view.update(cx, |view, cx| {
                let a = Source {
                    url: "https://example.invalid/a".into(),
                    branch: None,
                };
                let b = Source {
                    url: "https://example.invalid/b".into(),
                    branch: None,
                };
                for closing in [false, true] {
                    let state = &mut view.catalogs;
                    state.replace_loaded(a.clone(), catalog(&["picked"]));
                    state.replace_loaded(b.clone(), catalog(&["picked"]));
                    let key = (a.clone(), "picked".to_string());
                    state.selected = (!closing).then(|| key.clone());
                    state.closing = closing.then(|| key.clone());
                    let readme = cx.new(|_| {
                        crate::ui::extensions::content::FormattedText::new(
                            WeakEntity::new_invalid(),
                            "text/markdown",
                            "fixture".to_string(),
                        )
                    });
                    let id = readme.entity_id();
                    state.readme = Some(Readme::new(readme, cx));
                    state.replace_loaded(b.clone(), catalog(&[]));
                    state.replace_loaded(a.clone(), catalog(&["other", "picked"]));
                    assert_eq!(
                        state.selected.as_ref().or(state.closing.as_ref()),
                        Some(&key)
                    );
                    assert_eq!(state.readme.as_ref().unwrap().view.entity_id(), id);

                    // Another source containing the same ID is not its owner.
                    state.replace_loaded(b.clone(), catalog(&["picked"]));
                    state.replace_loaded(a.clone(), catalog(&["other"]));
                    assert!(state.selected.is_none() && state.closing.is_none());
                    assert!(state.readme.is_none());
                }
            });
        });
    }
}
