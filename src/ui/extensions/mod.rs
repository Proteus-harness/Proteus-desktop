//! Client extensions: compact icons, panels and document tabs.
//!
//! Every extension is described by a [`Installed`] and talks to the client
//! only through [`Host`], so built-in extensions follow the same contract a
//! separately shipped one would. Users switch extensions on and off and
//! arrange their icons; the choice is a client preference.

mod badge;
mod declarative;
mod host;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::*;
use std::path::Path;
use std::sync::Arc;

pub(super) use badge::DraggedBadge;
pub(in crate::ui) use declarative::content;
pub(in crate::ui) use declarative::{ActivityContribution, ActivitySummary};
pub(super) use declarative::{
    build_badge, build_document, build_panel, build_settings_surface, catalog, find, folder,
    folder_of, problems, rescan as rescan_files, set_panel_hidden,
};
pub(super) use host::{Host, HostEvent, OpenDocument};

use super::prefs;
use crate::declarative::manifest::Installed;
use crate::preferences::BadgePlace;

/// Content-size estimates can outlive their native renderer views. Keep their
/// generation separate from process/view lifetime so hidden chats invalidate
/// old measurements when a renderer's behavior changes.
#[derive(Default)]
struct RenderGeneration(u64);
impl Global for RenderGeneration {}

#[derive(Default, Clone)]
struct VisualRenderGeneration(u64);
impl Global for VisualRenderGeneration {}

pub(in crate::ui) fn register_visual_globals(cx: &mut App) {
    cx.set_global(VisualRenderGeneration::default());
    cx.register_window_global::<VisualRenderGeneration>();
}

pub(in crate::ui) fn bump_visual_render_generation(cx: &mut App) {
    // A transferred chat must invalidate measurements even if both owners
    // performed the same number of edits. Only identity allocation is shared.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    cx.set_global(VisualRenderGeneration(next));
}

pub(in crate::ui) fn render_generation(cx: &App) -> u64 {
    cx.try_global::<RenderGeneration>()
        .map_or(0, |epoch| epoch.0)
        .wrapping_add(
            cx.try_global::<VisualRenderGeneration>()
                .map_or(0, |epoch| epoch.0.rotate_left(32)),
        )
}

/// Reuses the registry's source revision. No filesystem scan or process launch.
pub(in crate::ui) fn scalar_layout_fingerprint(cx: &App) -> Vec<(Arc<str>, u64)> {
    ordered(cx)
        .into_iter()
        .filter(|entry| is_enabled(entry.id(), cx))
        .map(|entry| (entry.manifest.id.clone(), entry.revision))
        .collect()
}

pub(in crate::ui) fn bump_render_generation(cx: &mut App) {
    let next = cx
        .try_global::<RenderGeneration>()
        .map_or(1, |generation| generation.0.wrapping_add(1));
    cx.set_global(RenderGeneration(next));
}

/// A built view and the focus it takes when shown, so its own keyboard
/// shortcuts work right away.
#[derive(Clone)]
pub(super) struct SurfaceView {
    pub view: AnyView,
    pub focus: FocusHandle,
    pub rehost:
        std::rc::Rc<dyn Fn(WeakEntity<crate::ui::workspace::Workspace>, &mut Window, &mut App)>,
}

impl SurfaceView {
    pub(in crate::ui) fn rehost(
        &self,
        workspace: WeakEntity<crate::ui::workspace::Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        (self.rehost)(workspace, window, cx);
    }
}

pub(super) fn icon(extension: &Installed) -> Lucide {
    declarative::icon(extension.manifest.icon.as_deref())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsSurface {
    FullPage,
    Embedded,
    Preview,
}

impl SettingsSurface {
    pub(super) fn page(extension: &Installed) -> Option<Self> {
        extension.manifest.surfaces.page.as_ref().map(|page| {
            if page.embedded {
                Self::Embedded
            } else {
                Self::FullPage
            }
        })
    }
}

/// Archive, filesystem and catalog discovery work belongs on a worker.
pub(super) fn install_files(archive: &Path) -> anyhow::Result<String> {
    let root = crate::declarative::manifest::root()
        .ok_or_else(|| anyhow::anyhow!("Не найдена папка настроек"))?;
    let bundled = crate::declarative::manifest::bundled_root();
    let package = crate::declarative::package::install(&root, &bundled, archive)?;
    declarative::rescan();
    find(&package.id)
        .map(|entry| entry.manifest.title.clone())
        .ok_or_else(|| anyhow::anyhow!("Расширение `{}` не загрузилось", package.id))
}

pub(super) struct RemovedExtension {
    user_path: std::path::PathBuf,
    restored: Option<(std::path::PathBuf, u64)>,
}

fn installed_identity(id: &str) -> Option<(std::path::PathBuf, u64)> {
    declarative::installed(id).map(|entry| (entry.dir.clone(), entry.revision))
}

pub(super) fn remove_files(id: &str) -> anyhow::Result<RemovedExtension> {
    let root = crate::declarative::manifest::root()
        .ok_or_else(|| anyhow::anyhow!("Не найдена папка настроек"))?;
    crate::declarative::package::remove_with(&root, id, || {
        declarative::rescan();
        RemovedExtension {
            user_path: root.join(id),
            restored: installed_identity(id),
        }
    })
}

/// No blocking filesystem operation runs here. Busy publication is retried by
/// the async owner; a replacement installed since deletion keeps its prefs.
pub(super) fn finish_removal(
    id: &str,
    removed: &RemovedExtension,
    cx: &mut App,
) -> anyhow::Result<Option<bool>> {
    let Some(guard) = crate::packages::try_change_guard()? else {
        return Ok(None);
    };
    let current = !removed.user_path.try_exists()? && installed_identity(id) == removed.restored;
    // Visual sources belong to their windows. Physical package removal must
    // preserve enable/order/pin choices, including for a future reinstall.
    drop(guard);
    packages_changed(cx);
    Ok(Some(current))
}

pub(super) async fn settle_removal(
    id: &str,
    receipt: &RemovedExtension,
    cx: &mut AsyncApp,
) -> anyhow::Result<bool> {
    loop {
        match cx.update(|cx| finish_removal(id, receipt, cx)) {
            Ok(Some(applied)) => return Ok(applied),
            Ok(None) => {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(10))
                    .await
            }
            Err(error) => return Err(error),
        }
    }
}

/// Rebind native state only after the worker has published/scanned packages.
pub(super) fn packages_changed(cx: &mut App) {
    bump_render_generation(cx);
    declarative::reload_runtimes(cx);
    cx.refresh_windows();
}

pub(super) fn is_enabled(id: &str, cx: &App) -> bool {
    prefs::visual(cx).extensions.is_enabled(id)
}

/// Every extension in the user's order.
pub(super) fn ordered(cx: &App) -> Vec<Arc<Installed>> {
    let saved = &prefs::visual(cx).extensions.order;
    declarative::with_catalog(|catalog| {
        crate::order::saved_then_rest(saved, catalog.iter(), |entry| entry.id(), |entry| Some(Arc::clone(entry)))
    })
}

/// Ids of every extension, in catalog order.
pub(super) fn ids() -> Vec<SharedString> {
    declarative::with_catalog(|catalog| catalog.iter().map(|entry| SharedString::from(&entry.manifest.id)).collect())
}

fn badge_ids_in(catalog: &[Arc<Installed>]) -> impl Iterator<Item = &Arc<str>> {
    catalog
        .iter()
        .filter(|entry| entry.manifest.surfaces.badge.is_some())
        .map(|entry| &entry.manifest.id)
}

/// Ids of extensions with an icon, in catalog order.
pub(super) fn badge_ids() -> Vec<SharedString> {
    declarative::with_catalog(|catalog| badge_ids_in(catalog).map(SharedString::from).collect())
}

/// Resolve a single dragged badge without copying either catalog.
pub(super) fn badge_id(id: &str) -> Option<SharedString> {
    declarative::with_catalog(|catalog| badge_ids_in(catalog).find(|known| known.as_ref() == id).map(SharedString::from))
}

pub(super) fn badge_place(entry: &Installed, cx: &App) -> BadgePlace {
    let default = entry
        .manifest
        .surfaces
        .badge
        .as_ref()
        .map_or(BadgePlace::Hidden, |badge| badge.place);
    prefs::visual(cx)
        .extensions
        .badge_place(entry.id(), default)
}

/// Whether the icon of `manifest` can be put into `place`.
pub(super) fn fits(place: BadgePlace, entry: &Installed) -> bool {
    !place.is_rail()
        || entry
            .manifest
            .surfaces
            .badge
            .as_ref()
            .is_some_and(|badge| badge.narrow)
}

/// Enabled, non-hidden badge placements in saved order, from one catalog snapshot.
pub(super) fn visible_badges(cx: &App) -> Vec<(BadgePlace, SharedString)> {
    let extensions = &prefs::visual(cx).extensions;
    declarative::with_catalog(|catalog| {
        let badges = catalog
            .iter()
            .filter(|entry| entry.manifest.surfaces.badge.is_some());
        let unique_sorted = catalog.windows(2).all(|pair| pair[0].id() < pair[1].id());
        crate::order::saved_then_rest(&extensions.badge_order, badges, |entry| entry.id(), |entry| {
            // Keep first-ID lookup in an ambiguous snapshot: a later badge
            // declaration can qualify the ID, but cannot replace its owner.
            let entry = if unique_sorted {
                entry
            } else {
                catalog
                    .iter()
                    .find(|candidate| candidate.id() == entry.id())
                    .unwrap_or(entry)
            };
            let id = entry.id();
            if !extensions.is_enabled(id) {
                return None;
            }
            let place = badge_place(entry, cx);
            (place != BadgePlace::Hidden).then(|| (place, SharedString::from(&entry.manifest.id)))
        })
    })
}

/// Enabled extensions with a panel, in catalog order.
pub(super) fn visible_panels(cx: &App) -> impl Iterator<Item = Arc<Installed>> + '_ {
    catalog()
        .into_iter()
        .filter(move |entry| entry.manifest.surfaces.panel.is_some() && is_enabled(entry.id(), cx))
}

/// Panel surface of an enabled extension.
pub(super) fn panel(id: &str, cx: &App) -> Option<Arc<Installed>> {
    find(id).filter(|entry| entry.manifest.surfaces.panel.is_some() && is_enabled(entry.id(), cx))
}

/// One resolved presentation of an extension-owned document address.
pub(super) struct Document<'a> {
    pub entry: Arc<Installed>,
    pub argument: &'a str,
}

impl Document<'_> {
    pub(super) fn title(&self) -> SharedString {
        self.entry
            .manifest
            .surfaces
            .document
            .as_ref()
            .and_then(|surface| surface.label.as_deref())
            .unwrap_or("{argument}")
            .replace("{argument}", self.argument)
            .replace(
                "{filename}",
                self.argument.rsplit('/').next().unwrap_or(self.argument),
            )
            .into()
    }
}

/// Document surface of an enabled extension for a tab id.
pub(super) fn document<'a>(tab: &'a str, cx: &App) -> Option<Document<'a>> {
    let (extension, argument) = crate::tabs::split_document(tab)?;
    let entry = find(extension).filter(|entry| is_enabled(entry.id(), cx))?;
    entry.manifest.surfaces.document.as_ref()?;
    Some(Document { entry, argument })
}

#[cfg(test)]
mod tests {
    use crate::preferences::SESSIONS_PANEL;
    use crate::tabs;

    #[test]
    fn documents_never_look_like_chats_and_panels_not_like_sessions() {
        for entry in super::catalog() {
            let id = tabs::document(entry.id(), "x");
            assert!(!tabs::is_chat(&id), "extension `{}`", entry.id());
            assert_ne!(entry.id(), SESSIONS_PANEL);
        }
    }
}

pub(super) fn next_document(
    command: &str,
    max_tab_suffix: impl FnOnce(&str) -> Option<u32>,
    cx: &App,
) -> Option<String> {
    let entry = ordered(cx).into_iter().find(|entry| {
        is_enabled(entry.id(), cx)
            && entry
                .manifest
                .surfaces
                .document
                .as_ref()
                .is_some_and(|document| document.command.as_deref() == Some(command))
    })?;
    let prefix = format!("{}:", entry.id());
    let last = max_tab_suffix(&prefix).unwrap_or(0);
    Some(format!("{prefix}{}", last + 1))
}
#[cfg(test)]
mod package_tests;
