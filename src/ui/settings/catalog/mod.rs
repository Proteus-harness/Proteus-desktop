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

use std::{cell::Cell, rc::Rc, sync::Arc};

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
    /// Workers pin the selected revision without copying the whole index.
    pub loaded: Vec<(Source, Arc<Catalog>)>,
    pub inventory: Inventory,
    pub inventory_generation: u64,
    details: Option<Details>,
    pub(super) operation: Option<Operation>,
    /// Sources being downloaded; each shows up as soon as it is ready.
    pub loading: CatalogLoads,
    /// Errors of the downloads still running together.
    pub failures: Vec<String>,
    first_load: FirstLoad,
    pub message: Option<(bool, String)>,
    /// The entry list; the arrows work while focus is on the page.
    pub focus: FocusHandle,
    pub scroll: UniformListScrollHandle,
    pub overview: ScrollHandle,
    /// Width of the list with the details as last laid out, in the units
    /// of `prefs::scaled`; 0 before the first layout.
    pub width: Rc<Cell<f32>>,
}

/// Deduplicate by URL and branch, but accept results only from the exact
/// request. Re-adding a forgotten source always creates a fresh allocation.
#[derive(Default)]
pub(super) struct CatalogLoads(Vec<Arc<Source>>);

impl CatalogLoads {
    pub(super) fn contains(&self, source: &Source) -> bool {
        self.iter().any(|current| current == source)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &Source> {
        self.0.iter().map(Arc::as_ref)
    }

    fn start(&mut self, source: Source) -> Option<Arc<Source>> {
        if self.contains(&source) {
            return None;
        }
        let request = Arc::new(source);
        self.0.push(request.clone());
        Some(request)
    }

    fn finish(&mut self, request: Arc<Source>) -> Option<Source> {
        let index = self
            .0
            .iter()
            .position(|current| Arc::ptr_eq(current, &request))?;
        self.0.remove(index);
        Some(Arc::unwrap_or_clone(request))
    }

    fn forget(&mut self, source: &Source) {
        self.0.retain(|current| current.as_ref() != source);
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

/// One pane keeps its content through the closing animation. Each opening
/// gets its own key allocation, even when reopening the same catalog entry.
struct Details {
    key: std::sync::Arc<(Source, String)>,
    closing: bool,
    readme: Option<Readme>,
}

/// The first cache read can start while another page is changing a package.
/// Neither completion may release the other task's guard.
enum FirstLoad {
    New,
    Reading,
    Finished,
}

/// Only an entry operation owns a row indicator. ZIP imports and other
/// global work block edits without inheriting the last package's address.
pub(super) enum Operation {
    Global,
    Entry(Source, String),
}

impl State {
    pub(super) fn tab_index(&self) -> usize {
        items::KINDS
            .iter()
            .position(|kind| Some(*kind) == self.kind)
            .map_or(0, |index| index + 1)
    }

    fn active_filter(&self) -> Show {
        if self.show == Show::Overview
            && (self.kind.is_some() || self.scope.is_some() || !self.query.trim().is_empty())
        {
            Show::All
        } else {
            self.show
        }
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self.first_load, FirstLoad::Reading) || self.operation.is_some()
    }

    pub(super) fn selected(&self) -> Option<&(Source, String)> {
        let pane = self.details.as_ref()?;
        (!pane.closing).then_some(pane.key.as_ref())
    }

    /// Replacing a source can remove the owner of its details pane outright,
    /// so there is no row left to animate out or README to retain.
    fn replace_loaded(&mut self, source: Source, catalog: Catalog) {
        if self.details.as_ref().is_some_and(|pane| {
            let (owner, id) = pane.key.as_ref();
            owner == &source && !catalog.entries.iter().any(|entry| &entry.id == id)
        }) {
            self.details = None;
        }
        self.loaded.retain(|(old, _)| *old != source);
        self.loaded.push((source, Arc::new(catalog)));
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
                    this.set_catalog_query(state.read(cx).value().to_lowercase(), cx);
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
                details: None,
                operation: None,
                loading: CatalogLoads::default(),
                failures: Vec::new(),
                first_load: FirstLoad::New,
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
    fn select_catalog_kind(&mut self, kind: Option<Kind>, cx: &mut Context<Self>) {
        if self.catalogs.kind != kind {
            self.catalogs.kind = kind;
            // A source category can be exclusive to the previous type.
            self.catalogs.scope = None;
            self.reset_catalog_results(cx);
        }
    }

    // Programmatic input resets don't emit InputEvent::Change.
    pub(super) fn set_catalog_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.catalogs.query = query;
        self.reset_catalog_results(cx);
    }

    // A filter change invalidates both the old row index and the action
    // target of Enter, even if a details panel is still animating out.
    fn reset_catalog_results(&mut self, cx: &mut Context<Self>) {
        self.catalogs.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.deselect_catalog_entry(cx);
    }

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
        self.reset_catalog_results(cx);
        self.select_page(crate::settings::catalog::PageId::Catalog, window, cx);
    }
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
        let old = loading.start(source.clone()).unwrap();
        assert!(loading.start(source.clone()).is_none());
        let other = Source {
            branch: None,
            ..source.clone()
        };
        let parallel = loading.start(other.clone()).unwrap();
        loading.forget(&source);
        let current = loading.start(source.clone()).unwrap();
        assert!(loading.finish(old).is_none());
        assert_eq!(loading.iter().collect::<Vec<_>>(), [&other, &source]);
        assert_eq!(loading.finish(current.clone()).as_ref(), Some(&source));
        assert!(loading.finish(current).is_none());
        assert!(loading.contains(&other));
        assert_eq!(loading.finish(parallel), Some(other));
        assert!(loading.is_empty());
        assert!(loading.start(source).is_some());
    }

    #[::core::prelude::v1::test]
    fn type_tabs_keep_the_query_and_status_but_release_the_old_action_target() {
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
                assert_eq!(view.catalogs.tab_index(), 0);
                assert!(!view.catalog_browsing());
                for (index, kind) in items::KINDS.into_iter().enumerate() {
                    view.select_catalog_kind(Some(kind), cx);
                    assert_eq!(view.catalogs.tab_index(), index + 1);
                    assert_eq!(view.catalogs.active_filter(), Show::All);
                }
                let source = Source {
                    url: "https://example.invalid/catalog".into(),
                    branch: None,
                };
                view.catalogs.scope = Some(Scope {
                    source: source.clone(),
                    category: None,
                });
                view.catalogs.details = Some(Details {
                    key: (source, "selected".to_owned()).into(),
                    closing: false,
                    readme: None,
                });
                view.catalogs.query = "read".into();
                view.catalogs.show = Show::Installed;
                view.select_catalog_kind(Some(Kind::Skill), cx);
                assert!(view.catalogs.selected().is_none());
                assert!(view.catalogs.scope.is_none());
                assert_eq!(view.catalogs.query, "read");
                assert_eq!(view.catalogs.active_filter(), Show::Installed);
                view.select_catalog_kind(None, cx);
                assert_eq!(view.catalogs.active_filter(), Show::Installed);
                view.catalogs.show = Show::Overview;
                assert_eq!(view.catalogs.active_filter(), Show::All);
                view.catalogs.query.clear();
                assert_eq!(view.catalogs.active_filter(), Show::Overview);
            });
        });
    }

    #[::core::prelude::v1::test]
    fn escaping_a_focused_catalog_query_releases_the_previous_selection() {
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
                view.page = crate::settings::catalog::PageId::Catalog;
                view.catalogs.show = Show::All;
                view.catalogs.query = "focused filter".to_owned();
                let source = Source {
                    url: "https://example.invalid/catalog".into(),
                    branch: None,
                };
                view.catalogs.details = Some(Details {
                    key: (source, "selected".to_owned()).into(),
                    closing: false,
                    readme: None,
                });
                view.catalogs.search.update(cx, |input, cx| {
                    input.set_value("Focused filter", window, cx);
                    input.focus(window, cx);
                });
                assert!(view.catalogs.selected().is_some());
                view.dismiss(window, cx);
                assert!(view.catalogs.query.is_empty());
                assert_eq!(view.catalogs.search.read(cx).text().len(), 0);
                assert!(view.catalogs.selected().is_none());
                assert!(view.catalogs.details.as_ref().unwrap().closing);
                assert_eq!(view.catalogs.show, Show::All);
            });
        });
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
                    let readme = cx.new(|_| {
                        crate::ui::extensions::content::FormattedText::new(
                            WeakEntity::new_invalid(),
                            "text/markdown",
                            "fixture".to_string(),
                        )
                    });
                    let id = readme.entity_id();
                    state.details = Some(Details {
                        key: key.clone().into(),
                        closing,
                        readme: Some(Readme::new(readme, cx)),
                    });
                    state.replace_loaded(b.clone(), catalog(&[]));
                    state.replace_loaded(a.clone(), catalog(&["other", "picked"]));
                    let pane = state.details.as_ref().unwrap();
                    assert_eq!(pane.key.as_ref(), &key);
                    assert_eq!(state.selected(), (!closing).then_some(&key));
                    assert_eq!(pane.readme.as_ref().unwrap().view.entity_id(), id);

                    // Another source containing the same ID is not its owner.
                    state.replace_loaded(b.clone(), catalog(&["picked"]));
                    state.replace_loaded(a.clone(), catalog(&["other"]));
                    assert!(state.details.is_none());
                }
            });
        });
    }
}
