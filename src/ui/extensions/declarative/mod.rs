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
use std::sync::{Arc, RwLock};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::*;

use super::{Host, SettingsSurface, SurfaceView};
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

static LOADED: RwLock<Option<Arc<Loaded>>> = RwLock::new(None);
static SCANS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Reads shipped and user-installed packages on first use.
fn with_loaded<T>(read: impl FnOnce(&Loaded) -> T) -> T {
    if let Some(loaded) = LOADED.read().unwrap().as_ref() {
        return read(loaded);
    }
    read(&scan(Scan::FirstRead))
}

/// Reads the extensions folder again. Entries that did not change are kept,
/// so their surfaces and processes stay as they are.
pub(in crate::ui) fn rescan() {
    scan(Scan::Refresh);
}

enum Scan {
    FirstRead,
    Refresh,
}

fn scan(reason: Scan) -> Arc<Loaded> {
    let _scan = SCANS.lock().unwrap();
    let previous = LOADED.read().unwrap().clone();
    // Cold callers that waited for the same discovery reuse its publication.
    if matches!(reason, Scan::FirstRead)
        && let Some(loaded) = previous
    {
        return loaded;
    }
    // Keep the previous immutable registry readable throughout filesystem I/O.
    let (found, problems) =
        manifest::discover_sources(&manifest::bundled_root(), manifest::root().as_deref());
    let entries = reuse_installations(
        previous
            .as_deref()
            .map_or(&[], |loaded| loaded.entries.as_slice()),
        found,
    );
    let loaded = Arc::new(Loaded { entries, problems });
    *LOADED.write().unwrap() = Some(loaded.clone());
    loaded
}

fn reuse_installations(
    previous: &[&'static Installed],
    found: Vec<Installed>,
) -> Vec<&'static Installed> {
    let previous: HashMap<_, _> = previous
        .iter()
        .copied()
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

/// Shipped packages reserve their ids; user installations add their own ids.
pub(in crate::ui) fn catalog() -> Vec<&'static Installed> {
    with_catalog(<[_]>::to_vec)
}

pub(in crate::ui) fn find(id: &str) -> Option<&'static Installed> {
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
pub(in crate::ui) fn problems() -> Vec<Problem> {
    with_loaded(|loaded| loaded.problems.clone())
}

/// Folder of an extension installed by the user; built-in ones have none.
pub(in crate::ui) fn folder(id: &str) -> Option<&'static Path> {
    folder_of(find(id)?)
}

pub(in crate::ui) fn folder_of(entry: &'static Installed) -> Option<&'static Path> {
    (manifest::root().as_deref() == entry.dir.parent()).then_some(entry.dir.as_path())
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

/// A shared host key addresses a workspace or bound chat; a view key
/// addresses an isolated settings/preview tree. Neither keeps a process alive.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RuntimeOwner {
    SharedHost(EntityId),
    View(super::host::ViewOwner),
}

impl RuntimeOwner {
    fn of(host: &Host) -> Self {
        host.runtime_scope()
            .owner
            .map_or_else(|| Self::SharedHost(host.identity()), Self::View)
    }
}

/// Lookup reads the same binding as launch, without borrowing a Runtime that
/// may already be updating an attached surface.
struct LiveRuntime {
    entity: WeakEntity<Runtime>,
    package: std::rc::Weak<std::cell::Cell<runtime::PackageBinding>>,
}

impl LiveRuntime {
    fn new(runtime: &Entity<Runtime>, cx: &App) -> Self {
        Self {
            entity: runtime.downgrade(),
            package: runtime.read(cx).weak_package(),
        }
    }

    fn accepts(&self, expected: &Installed) -> bool {
        self.package
            .upgrade()
            .is_some_and(|package| package.get().accepts(expected))
    }

    fn recipient(&self, extension: Option<&str>) -> Option<Entity<Runtime>> {
        if let Some(id) = extension
            && id != self.package.upgrade()?.get().installed().id()
        {
            return None;
        }
        self.entity.upgrade()
    }
}

#[derive(Default)]
struct Runtimes {
    // Rehosting moves the destination default, not every existing surface.
    defaults: HashMap<(RuntimeOwner, &'static str), EntityId>,
    // Each process is registered once, even with multiple or no defaults.
    // A displaced or retired process can still serve its existing surfaces.
    live: HashMap<EntityId, LiveRuntime>,
}

impl Global for Runtimes {}

/// Snapshot recipients before callbacks, without borrowing individual runtimes.
/// None selects every package for reload; Some preserves package-local fanout.
fn live_runtimes(extension: Option<&str>, cx: &App) -> Vec<Entity<Runtime>> {
    cx.try_global::<Runtimes>()
        .map(|runtimes| {
            runtimes
                .live
                .values()
                .filter_map(|runtime| runtime.recipient(extension))
                .collect()
        })
        .unwrap_or_default()
}

fn registered_runtime<'a>(host: &Host, cx: &'a App) -> Option<&'a LiveRuntime> {
    let runtimes = cx.try_global::<Runtimes>()?;
    let id = runtimes
        .defaults
        .get(&(RuntimeOwner::of(host), host.extension()))?;
    runtimes.live.get(id)
}

#[cfg(test)]
fn runtime_of(host: &Host, cx: &App) -> Option<Entity<Runtime>> {
    registered_runtime(host, cx)?.entity.upgrade()
}

fn runtime_for_package(host: &Host, expected: &Installed, cx: &App) -> Option<Entity<Runtime>> {
    let entry = registered_runtime(host, cx)?;
    if !entry.accepts(expected) {
        return None;
    }
    entry.entity.upgrade()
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
    if let Some(runtime) = runtime_for_package(host, extension, cx) {
        return runtime;
    }
    let runtime = cx.new(|cx| Runtime::new(extension, host.clone(), window, cx));
    let owner = RuntimeOwner::of(host);
    let id = runtime.entity_id();
    let entry = LiveRuntime::new(&runtime, cx);
    let runtimes = cx.default_global::<Runtimes>();
    runtimes
        .live
        .retain(|_, runtime| runtime.entity.upgrade().is_some());
    runtimes
        .defaults
        .retain(|_, id| runtimes.live.contains_key(id));
    runtimes.live.insert(id, entry);
    let package = match owner {
        RuntimeOwner::SharedHost(_) => extension.id(),
        RuntimeOwner::View(_) => host.extension(),
    };
    runtimes.defaults.insert((owner, package), id);
    if let RuntimeOwner::SharedHost(_) = owner {
        let (owner, process) = (host.clone(), runtime.clone());
        cx.defer(move |cx| {
            if installed(owner.extension())
                .and_then(|package| runtime_for_package(&owner, package, cx))
                .is_some_and(|runtime| runtime.entity_id() == process.entity_id())
            {
                owner.retain_process(process.into(), cx);
            }
        });
    }
    runtime
}

/// Register the existing process in a new window, so newly opened sibling
/// surfaces join it rather than spawning another extension process.
fn rehost_runtime(
    runtime: &Entity<Runtime>,
    host: &Host,
    current: Option<&Installed>,
    cx: &mut App,
) {
    if !current.is_some_and(|package| runtime.read(cx).accepts_package(package)) {
        return;
    }
    cx.global_mut::<Runtimes>().defaults.insert(
        (RuntimeOwner::SharedHost(host.identity()), host.extension()),
        runtime.entity_id(),
    );
    host.retain_process(runtime.clone().into(), cx);
}

/// Only embedded settings pages and previews use isolated runtimes.
fn mount_view(
    host: Host,
    extension: &'static Installed,
    kind: SurfaceKind,
    argument: Option<String>,
    isolated: Option<Lifetime>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<DeclarativeView> {
    let host = match isolated {
        Some(lifetime) => host.isolated(lifetime),
        None => host,
    };
    let runtime = runtime_for(&host, extension, window, cx);
    cx.new(|cx| {
        let mut view = DeclarativeView::new(runtime, host, kind, argument, window, cx);
        view.embedded = isolated.is_some();
        view
    })
}

fn workspace_surface(
    host: Host,
    kind: SurfaceKind,
    argument: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> SurfaceView {
    let extension = installed(host.extension()).expect("catalog lists installed extensions only");
    let view = mount_view(host, extension, kind, argument, None, window, cx);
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
    workspace_surface(host, SurfaceKind::Panel, None, window, cx)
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
    workspace_surface(host, SurfaceKind::Document, Some(argument), window, cx)
}

/// Mount from the same discovered package used to compose this settings page.
/// User package generation checks still happen at process launch.
pub(in crate::ui) fn build_settings_surface(
    host: Host,
    extension: &'static Installed,
    surface_kind: SettingsSurface,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let (kind, isolated) = match surface_kind {
        SettingsSurface::FullPage => (SurfaceKind::Page, None),
        SettingsSurface::Embedded => (SurfaceKind::Page, Some(Lifetime::Settings)),
        SettingsSurface::Preview => (SurfaceKind::Preview, Some(Lifetime::Preview)),
    };
    mount_view(host, extension, kind, None, isolated, window, cx).into()
}

/// Switch the defaults for new surfaces while retaining attached old views.
pub(super) fn reload_runtimes(cx: &mut App) {
    // This pass uses one publication even if a worker rescans during an update.
    // Don't keep the registry lock while invoking runtime callbacks.
    let loaded = LOADED.read().unwrap().clone();
    refresh_runtimes(|id| find_in(loaded.as_deref()?, id), cx);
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
    if !retired.is_empty() {
        cx.global_mut::<Runtimes>()
            .defaults
            .retain(|_, id| !retired.contains(id));
    }
}
