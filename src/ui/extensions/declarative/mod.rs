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
use std::path::{Path, PathBuf};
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
    entries: Vec<Arc<Installed>>,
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
    previous: &[Arc<Installed>],
    found: Vec<Installed>,
) -> Vec<Arc<Installed>> {
    let previous: HashMap<_, _> = previous
        .iter()
        .map(|entry| (entry.dir.as_path(), entry))
        .collect();
    found
        .into_iter()
        .map(|extension| {
            previous
                .get(extension.dir.as_path())
                .copied()
                .filter(|entry| entry.as_ref() == &extension)
                .cloned()
                .unwrap_or_else(|| Arc::new(extension))
        })
        .collect()
}

pub(super) fn with_catalog<T>(read: impl FnOnce(&[Arc<Installed>]) -> T) -> T {
    with_loaded(|loaded| read(&loaded.entries))
}

/// Shipped packages reserve their ids; user installations add their own ids.
pub(in crate::ui) fn catalog() -> Vec<Arc<Installed>> {
    with_catalog(<[_]>::to_vec)
}

pub(in crate::ui) fn find(id: &str) -> Option<Arc<Installed>> {
    with_loaded(|loaded| find_in(loaded, id))
}

fn find_in(loaded: &Loaded, id: &str) -> Option<Arc<Installed>> {
    loaded
        .entries
        .iter()
        .find(|entry| entry.id() == id)
        .cloned()
}

/// Folders that look like extensions but did not load.
pub(in crate::ui) fn problems() -> Vec<Problem> {
    with_loaded(|loaded| loaded.problems.clone())
}

/// Folder of an extension installed by the user; built-in ones have none.
pub(in crate::ui) fn folder(id: &str) -> Option<PathBuf> {
    let entry = find(id)?;
    folder_of(&entry).map(Path::to_path_buf)
}

pub(in crate::ui) fn folder_of(entry: &Installed) -> Option<&Path> {
    (manifest::root().as_deref() == entry.dir.parent()).then_some(entry.dir.as_path())
}

pub(super) fn installed(id: &str) -> Option<Arc<Installed>> {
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
    package: std::rc::Weak<std::cell::RefCell<runtime::PackageBinding>>,
    retained: Vec<super::host::RetainedProcessOwner>,
}

impl LiveRuntime {
    fn new(runtime: &Entity<Runtime>, cx: &App) -> Self {
        Self {
            entity: runtime.downgrade(),
            package: runtime.read(cx).weak_package(),
            retained: Vec::new(),
        }
    }

    fn accepts(&self, expected: &Installed) -> bool {
        self.package
            .upgrade()
            .is_some_and(|package| package.borrow().accepts(expected))
    }

    fn recipient(&self, extension: Option<&str>) -> Option<Entity<Runtime>> {
        if let Some(id) = extension
            && id != self.package.upgrade()?.borrow().installed().id()
        {
            return None;
        }
        self.entity.upgrade()
    }
}

#[derive(Default)]
struct Runtimes {
    // Rehosting moves the destination default, not every existing surface.
    defaults: HashMap<(RuntimeOwner, SharedString), EntityId>,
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
        .get(&(RuntimeOwner::of(host), host.extension_key()))?;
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

/// Register the exact slot only after the workspace actually took ownership.
/// Rehosted runtimes can occupy slots in more than one workspace.
fn retain_runtime_process(runtime: &Entity<Runtime>, host: &Host, cx: &mut App) {
    let Some(owner) = host.retain_process(runtime.clone().into(), cx) else {
        return;
    };
    let Some(entry) = cx.global_mut::<Runtimes>().live.get_mut(&runtime.entity_id()) else {
        // All production callers register the runtime before retaining it.
        // If that invariant ever changes, don't leave an untracked owner.
        owner.release(runtime.entity_id(), cx);
        return;
    };
    entry.retained.retain(|known| known.is_alive() && !known.same_slot(&owner));
    entry.retained.push(owner);
}

/// Run after the retiring Runtime/Workspace updates have finished. A restart
/// or newly attached view before this callback must preserve its ownership.
fn release_retired_processes(runtime: WeakEntity<Runtime>, cx: &mut App) {
    let Some(runtime) = runtime.upgrade() else {
        return;
    };
    if !runtime.read(cx).retired_and_idle() {
        return;
    }
    let id = runtime.entity_id();
    if cx.try_global::<Runtimes>().is_none() {
        return;
    }
    let Some(entry) = cx.global_mut::<Runtimes>().live.get_mut(&id) else {
        return;
    };
    let owners = std::mem::take(&mut entry.retained);
    for owner in owners {
        owner.release(id, cx);
    }
}

fn runtime(host: &Host, window: &Window, cx: &mut App) -> Option<Entity<Runtime>> {
    let extension = installed(host.extension())?;
    Some(runtime_for(host, &extension, window, cx))
}

fn runtime_for(
    host: &Host,
    extension: &Arc<Installed>,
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
        RuntimeOwner::SharedHost(_) => SharedString::from(&extension.manifest.id),
        RuntimeOwner::View(_) => host.extension_key(),
    };
    runtimes.defaults.insert((owner, package), id);
    if let RuntimeOwner::SharedHost(_) = owner {
        let (owner, process) = (host.clone(), runtime.clone());
        cx.defer(move |cx| {
            if installed(owner.extension())
                .and_then(|package| runtime_for_package(&owner, &package, cx))
                .is_some_and(|runtime| runtime.entity_id() == process.entity_id())
            {
                retain_runtime_process(&process, &owner, cx);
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
        (RuntimeOwner::SharedHost(host.identity()), host.extension_key()),
        runtime.entity_id(),
    );
    retain_runtime_process(runtime, host, cx);
}

/// Only embedded settings pages and previews use isolated runtimes.
fn mount_view(
    host: Host,
    extension: Arc<Installed>,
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
    let runtime = runtime_for(&host, &extension, window, cx);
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
    extension: Arc<Installed>,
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

fn refresh_runtimes(current: impl Fn(&str) -> Option<Arc<Installed>>, cx: &mut App) {
    let mut retired = HashSet::new();
    for runtime in live_runtimes(None, cx) {
        let accepts_views = runtime.update(cx, |runtime, cx| {
            let next = current(runtime.extension_id());
            runtime.package_changed(next, cx);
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

#[cfg(test)]
mod installation_ownership_tests {
    use super::*;

    fn fixture(revision: u64) -> Installed {
        let value = serde_json::json!({
            "protocol": 1, "id": "ownership-fixture", "title": "Ownership fixture",
            "command": ["never-start"], "surfaces": {"content":{"languages":["diagram"]}},
            "_meta": {"org.example/stress": "x".repeat(64 * 1024)}
        });
        Installed {
            dir: "/synthetic-ownership-fixture".into(),
            revision,
            manifest: manifest::parse(&value.to_string()).unwrap(),
        }
    }

    #[::core::prelude::v1::test]
    fn unchanged_installation_keeps_identity_and_old_revision_lives_only_with_its_owner() {
        let original = reuse_installations(&[], vec![fixture(1)]);
        let unchanged = reuse_installations(&original, vec![fixture(1)]);
        assert!(Arc::ptr_eq(&original[0], &unchanged[0]));
        let active = unchanged[0].clone();
        let previous = Arc::downgrade(&active);
        let changed = reuse_installations(&unchanged, vec![fixture(2)]);
        assert!(!Arc::ptr_eq(&active, &changed[0]));
        drop(original);
        drop(unchanged);
        assert_eq!(active.revision, 1);
        assert_eq!(previous.upgrade().unwrap().revision, 1);
        assert_eq!(changed[0].revision, 2);
        drop(active);
        assert!(previous.upgrade().is_none());

        let last = Arc::downgrade(&changed[0]);
        let removed = reuse_installations(&changed, vec![]);
        assert!(removed.is_empty());
        drop(changed);
        assert!(last.upgrade().is_none());
    }

    #[::core::prelude::v1::test]
    fn repeated_legal_large_manifest_revisions_release_each_previous_generation() {
        let mut catalog = reuse_installations(&[], vec![fixture(0)]);
        let mut expired = Vec::new();
        for revision in 1..100 {
            let active = catalog[0].clone();
            let previous = Arc::downgrade(&active);
            let next = reuse_installations(&catalog, vec![fixture(revision)]);
            assert!(!Arc::ptr_eq(&active, &next[0]));
            catalog = next;
            assert_eq!(previous.upgrade().unwrap().revision, revision - 1);
            drop(active);
            assert!(previous.upgrade().is_none());
            expired.push(previous);
        }
        let current = Arc::downgrade(&catalog[0]);
        drop(catalog);
        assert!(current.upgrade().is_none());
        assert!(expired.into_iter().all(|entry| entry.upgrade().is_none()));
    }
}
