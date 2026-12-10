//! Extensions installed as folders: an `extension.json` and a process that
//! draws its surfaces with widget trees (see [`crate::declarative`]).
//!
//! Shipped and user-installed packages share this renderer and [`Host`].

mod activity;
pub(in crate::ui) use activity::{ActivityContribution, ActivitySummary};
mod badge;
pub(in crate::ui) use badge::build as build_badge;
mod bar;
mod button;
mod cells;
mod code_block;
mod code_geometry;
pub(in crate::ui) mod content;
mod fields;
mod graph;
mod images;
mod inline_content;
mod lanes;
mod lanes_paint;
mod layout;
mod list;
mod menu;
mod person;
mod plain_code;
mod popup;
mod prompt;
mod render;
mod rich_text;
mod rows;
mod runtime;
mod steps;
mod terminal;
mod toggle;
mod tone;
mod tree;
mod tree_row;
mod view;
mod widget_action;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::RwLock;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::*;

use super::{Host, SurfaceView};
use crate::declarative::manifest::{self, Installed, Problem};
use crate::declarative::protocol::SurfaceKind;
use runtime::Lifetime;
use runtime::Runtime;
use view::DeclarativeView;

struct Loaded {
    // Retain installations for existing surfaces across a rescan.
    entries: Vec<&'static Installed>,
    problems: Vec<Problem>,
}

static LOADED: RwLock<Option<Loaded>> = RwLock::new(None);
static SCANS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Reads shipped and user-installed packages on first use.
fn with_loaded<T>(read: impl FnOnce(&Loaded) -> T) -> T {
    if let Some(loaded) = LOADED.read().unwrap().as_ref() {
        return read(loaded);
    }
    rescan();
    read(LOADED.read().unwrap().as_ref().expect("just scanned"))
}

/// Reads the extensions folder again. Entries that did not change are kept,
/// so their surfaces and processes stay as they are.
pub(super) fn rescan() {
    let _scan = SCANS.lock().unwrap();
    // Keep the previous immutable registry readable throughout filesystem I/O.
    let (found, problems) =
        manifest::discover_sources(&manifest::bundled_root(), manifest::root().as_deref());
    let mut loaded = LOADED.write().unwrap();
    let previous = loaded.take().map_or_else(Vec::new, |loaded| loaded.entries);
    let entries = reuse_installations(previous, found);
    *loaded = Some(Loaded { entries, problems });
}

fn reuse_installations(
    previous: Vec<&'static Installed>,
    found: Vec<Installed>,
) -> Vec<&'static Installed> {
    let previous: HashMap<_, _> = previous
        .into_iter()
        .map(|entry| (entry.dir.as_path(), entry))
        .collect();
    found
        .into_iter()
        .map(|extension| {
            previous
                .get(extension.dir.as_path())
                .copied()
                .filter(|entry| **entry == extension)
                .unwrap_or_else(|| Box::leak(Box::new(extension)))
        })
        .collect()
}

pub(super) fn with_catalog<T>(read: impl FnOnce(&[&'static Installed]) -> T) -> T {
    with_loaded(|loaded| read(&loaded.entries))
}

pub(super) fn catalog() -> Vec<&'static Installed> {
    with_catalog(<[_]>::to_vec)
}

pub(super) fn find(id: &str) -> Option<&'static Installed> {
    with_loaded(|loaded| find_in(loaded, id))
}

fn find_in(loaded: &Loaded, id: &str) -> Option<&'static Installed> {
    loaded
        .entries
        .iter()
        .copied()
        .find(|entry| entry.id() == id)
}

/// Folders that look like extensions but did not load.
pub(super) fn problems() -> Vec<Problem> {
    with_loaded(|loaded| loaded.problems.clone())
}

pub(super) fn folder(id: &str) -> Option<&'static Path> {
    find(id)
        .filter(|entry| manifest::root().as_deref() == entry.dir.parent())
        .map(|entry| entry.dir.as_path())
}

pub(super) fn installed(id: &str) -> Option<&'static Installed> {
    find_in(LOADED.read().unwrap().as_ref()?, id)
}

/// Icons an extension may name in its manifest or on a control: any bundled
/// Lucide icon by its file name.
pub(super) fn icon(name: Option<&str>) -> Lucide {
    name.and_then(crate::declarative::icons::lucide)
        .unwrap_or(Lucide::Puzzle)
}

/// Default runtime selected for new surfaces in a host. Rehosting can replace
/// a default while existing surfaces still retain the previous runtime.
#[derive(Default)]
struct Runtimes(HashMap<(EntityId, &'static str), WeakEntity<Runtime>>);

impl Global for Runtimes {}

/// Weak registration supports package reloads without extending a settings
/// page's lifetime or sharing its process with production surfaces.
#[derive(Default)]
struct ViewRuntimes(HashMap<(super::host::ViewOwner, &'static str), WeakEntity<Runtime>>);
impl Global for ViewRuntimes {}

/// Live recipients created by runtime(), independent of host default selection.
/// Weak entries do not extend surface/workspace ownership; later registrations
/// remove expired entries. Entity identity also removes rehost aliases.
#[derive(Default)]
struct LiveRuntimes(HashMap<EntityId, (&'static str, WeakEntity<Runtime>)>);
impl Global for LiveRuntimes {}

fn register_runtime(extension: &'static str, runtime: &Entity<Runtime>, cx: &mut App) {
    let runtimes = &mut cx.default_global::<LiveRuntimes>().0;
    runtimes.retain(|_, (_, runtime)| runtime.upgrade().is_some());
    runtimes.insert(runtime.entity_id(), (extension, runtime.downgrade()));
}

/// Snapshot recipients before callbacks, without borrowing individual runtimes.
/// None selects every package for reload; Some preserves package-local fanout.
fn live_runtimes(extension: Option<&str>, cx: &App) -> Vec<Entity<Runtime>> {
    cx.try_global::<LiveRuntimes>()
        .map(|runtimes| {
            runtimes
                .0
                .values()
                .filter(|(owner, _)| extension.is_none_or(|extension| *owner == extension))
                .filter_map(|(_, runtime)| runtime.upgrade())
                .collect()
        })
        .unwrap_or_default()
}

fn runtime_of(host: &Host, cx: &App) -> Option<Entity<Runtime>> {
    if let Some(owner) = host.runtime_scope().owner {
        return cx
            .try_global::<ViewRuntimes>()?
            .0
            .get(&(owner, host.extension()))?
            .upgrade();
    }
    cx.try_global::<Runtimes>()?
        .0
        .get(&(host.identity(), host.extension()))?
        .upgrade()
}

fn runtime(host: &Host, window: &Window, cx: &mut App) -> Option<Entity<Runtime>> {
    let extension = installed(host.extension())?;
    Some(runtime_for(host, extension, window, cx))
}

fn runtime_for(
    host: &Host,
    extension: &'static Installed,
    window: &Window,
    cx: &mut App,
) -> Entity<Runtime> {
    if let Some(runtime) = runtime_of(host, cx) {
        return runtime;
    }
    let runtime = cx.new(|cx| Runtime::new(extension, host.clone(), window, cx));
    register_runtime(&extension.manifest.id, &runtime, cx);
    if let Some(owner) = host.runtime_scope().owner {
        let runtimes = &mut cx.default_global::<ViewRuntimes>().0;
        runtimes.retain(|_, runtime| runtime.upgrade().is_some());
        runtimes.insert((owner, host.extension()), runtime.downgrade());
        return runtime;
    }
    cx.default_global::<Runtimes>()
        .0
        .retain(|_, runtime| runtime.upgrade().is_some());
    cx.default_global::<Runtimes>().0.insert(
        (host.identity(), &extension.manifest.id),
        runtime.downgrade(),
    );
    let (owner, process) = (host.clone(), runtime.clone());
    cx.defer(move |cx| {
        if process.read(cx).accepts_views() {
            owner.retain_process(process.into(), cx);
        }
    });
    runtime
}

/// Register the existing process in a new window, so newly opened sibling
/// surfaces join it rather than spawning another extension process.
fn rehost_runtime(runtime: &Entity<Runtime>, host: &Host, cx: &mut App) {
    if !runtime.read(cx).accepts_views() {
        return;
    }
    cx.default_global::<Runtimes>()
        .0
        .insert((host.identity(), host.extension()), runtime.downgrade());
    host.retain_process(runtime.clone().into(), cx);
}

pub(super) fn surface(
    host: Host,
    kind: SurfaceKind,
    argument: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> SurfaceView {
    let runtime = runtime(&host, window, cx).expect("catalog lists installed extensions only");
    let view = cx.new(|cx| DeclarativeView::new(runtime, host, kind, argument, window, cx));
    surface_view(view, cx)
}

/// Production surface composed into a host scroller (for example Activity).
/// It keeps the normal shared runtime and session routing.
pub(super) fn embedded_surface(
    host: Host,
    kind: SurfaceKind,
    argument: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> SurfaceView {
    let runtime = runtime(&host, window, cx).expect("catalog lists installed extensions only");
    let view = cx.new(|cx| {
        let mut view = DeclarativeView::new(runtime, host, kind, argument, window, cx);
        view.embedded = true;
        view
    });
    surface_view(view, cx)
}

/// Shared native focus and rehost adapter. Host isolation and runtime choice
/// stay with the caller that constructs the declarative view.
fn surface_view(view: Entity<DeclarativeView>, cx: &App) -> SurfaceView {
    let focus = view.read(cx).focus();
    let moved = view.downgrade();
    SurfaceView {
        view: view.into(),
        focus,
        rehost: std::rc::Rc::new(move |workspace, window, cx| {
            let _ = moved.update(cx, |view, cx| view.rehost(workspace, window, cx));
        }),
    }
}

pub(in crate::ui) fn build_panel(host: Host, window: &mut Window, cx: &mut App) -> SurfaceView {
    surface(host, SurfaceKind::Panel, None, window, cx)
}

pub(in crate::ui) fn set_panel_hidden(surface: &SurfaceView, hidden: bool, cx: &mut App) {
    if let Ok(view) = surface.view.clone().downcast::<DeclarativeView>() {
        view.update(cx, |view, cx| view.set_panel_hidden(hidden, cx));
    }
}

pub(in crate::ui) fn build_document(
    host: Host,
    argument: String,
    window: &mut Window,
    cx: &mut App,
) -> SurfaceView {
    surface(host, SurfaceKind::Document, Some(argument), window, cx)
}

pub(in crate::ui) fn build_page(host: Host, window: &mut Window, cx: &mut App) -> SurfaceView {
    let embedded = installed(host.extension()).is_some_and(super::page_embedded);
    if embedded {
        settings_surface(host, SurfaceKind::Page, true, window, cx)
    } else {
        surface(host, SurfaceKind::Page, None, window, cx)
    }
}

/// Explicitly selected extension demo, released when its settings view closes.
pub(in crate::ui) fn preview(host: Host, window: &mut Window, cx: &mut App) -> SurfaceView {
    settings_surface(host, SurfaceKind::Preview, true, window, cx)
}

fn settings_surface(
    host: Host,
    kind: SurfaceKind,
    embedded: bool,
    window: &mut Window,
    cx: &mut App,
) -> SurfaceView {
    let lifetime = if kind == SurfaceKind::Preview {
        Lifetime::Preview
    } else {
        Lifetime::Settings
    };
    let host = host.isolated(lifetime);
    let runtime = runtime(&host, window, cx).expect("catalog lists installed extensions only");
    let view = cx.new(|cx| {
        let mut view = DeclarativeView::new(runtime, host, kind, None, window, cx);
        view.embedded = embedded;
        view
    });
    surface_view(view, cx)
}

/// Switch the defaults for new surfaces while retaining attached old views.
pub(super) fn reload_runtimes(cx: &mut App) {
    refresh_runtimes(installed, cx);
}

fn refresh_runtimes(current: impl Fn(&str) -> Option<&'static Installed>, cx: &mut App) {
    let mut retired = HashSet::new();
    for runtime in live_runtimes(None, cx) {
        let accepts_views = runtime.update(cx, |runtime, cx| {
            runtime.package_changed(current(runtime.extension_id()), cx);
            runtime.accepts_views()
        });
        if !accepts_views {
            retired.insert(runtime.entity_id());
        }
    }
    if !retired.is_empty() && cx.has_global::<Runtimes>() {
        cx.global_mut::<Runtimes>()
            .0
            .retain(|_, runtime| !retired.contains(&runtime.entity_id()));
    }
    if !retired.is_empty() && cx.has_global::<ViewRuntimes>() {
        cx.global_mut::<ViewRuntimes>()
            .0
            .retain(|_, runtime| !retired.contains(&runtime.entity_id()));
    }
}
