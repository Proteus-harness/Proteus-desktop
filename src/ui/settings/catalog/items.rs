//! Entries of every loaded catalog with their install state, filtered by the
//! search and the toolbar.

use std::sync::Arc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::Icon;

use super::{SettingsView, Show};
use crate::catalog::{
    Installed, Source, install,
    schema::{Catalog, Entry, Kind},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Available,
    /// A package exists but its metadata or required files are broken.
    Broken,
    /// Files and receipt exist, the profile no longer references them.
    Detached,
    Update,
    NewerInstalled,
    Installed,
}

#[derive(Clone, Copy)]
pub(super) struct Item<'a> {
    pub source: &'a Source,
    pub catalog: &'a Arc<Catalog>,
    pub entry: &'a Entry,
    pub installed: Option<&'a Installed>,
    pub present: Option<&'a crate::catalog::inventory::Package>,
    pub bundled: bool,
    pub status: Status,
}

impl Item<'_> {
    pub fn key(&self) -> (&Source, &str) {
        (self.source, &self.entry.id)
    }

    pub fn category(&self) -> Option<&str> {
        category_title(self.catalog, self.entry)
    }

    /// Use the same local version source as the update status: a matching
    /// receipt first, or the already-matched inventory for bundled packages.
    pub(super) fn installed_version(&self) -> Option<&str> {
        self.installed
            .map(|receipt| receipt.version.as_str())
            .or_else(|| self.present.and_then(|package| package.version.as_deref()))
    }
}
fn category_title<'a>(catalog: &'a Catalog, entry: &Entry) -> Option<&'a str> {
    catalog
        .categories
        .iter()
        .find(|category| category.id == entry.category)
        .map(|category| category.title.as_str())
}

fn matches_entry(catalog: &Catalog, entry: &Entry, query: &str) -> bool {
    query.is_empty()
        || crate::settings::catalog::matches_words(
            query,
            &entry.id,
            [
                &entry.title,
                entry.kind.title(),
                category_title(catalog, entry).unwrap_or_default(),
                &catalog.title,
                &entry.description,
            ],
        )
}

pub(super) const KINDS: [Kind; 5] = [
    Kind::ProcessModule,
    Kind::ClientExtension,
    Kind::AgentPlugin,
    Kind::Skill,
    Kind::McpServer,
];

fn kind_presentation(kind: Kind) -> (Lucide, &'static str) {
    match kind {
        Kind::ProcessModule => (Lucide::Boxes, "Модули"),
        Kind::ClientExtension => (Lucide::Blocks, "Расширения"),
        Kind::AgentPlugin => (Lucide::Puzzle, "Пакеты"),
        Kind::Skill => (Lucide::Sparkles, "Навыки"),
        Kind::McpServer => (Lucide::Server, "MCP"),
    }
}

pub(super) fn kind_icon(kind: Kind) -> Icon {
    Icon::new(kind_presentation(kind).0)
}

/// Version as people read it: a git tree id of a skill gets cut to the
/// usual seven characters.
pub(super) fn version_label(version: &str) -> String {
    if version.len() == 40 && version.bytes().all(|c| c.is_ascii_hexdigit()) {
        version[..7].to_string()
    } else {
        version.to_string()
    }
}

/// Short plural for the type filter.
pub(super) fn kind_filter(kind: Kind) -> &'static str {
    kind_presentation(kind).1
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowseFilter {
    None,
    Scope,
    ScopeAndText,
}

impl SettingsView {
    /// Every entry of the loaded catalogs; `installed` are the receipts.
    #[cfg(all(test, unix))]
    pub(super) fn catalog_items<'a>(&'a self, installed: &'a [Installed]) -> Vec<Item<'a>> {
        self.iter_catalog_items(installed, None).collect()
    }

    /// Lists may stop at the end of their visible range. For a single action,
    /// match the key before receipt lookups and filesystem checks on other rows.
    pub(super) fn iter_catalog_items<'a>(
        &'a self,
        installed: &'a [Installed],
        key: Option<(&'a Source, &'a str)>,
    ) -> impl Iterator<Item = Item<'a>> + 'a {
        self.catalog_items_in(installed, key, BrowseFilter::None)
    }

    /// Browse only matching rows. In the full list, exclude by text before
    /// receipt lookups and path checks. Status-only views still avoid searching
    /// descriptions of entries they would never show.
    pub(super) fn shown_catalog_items<'a>(
        &'a self,
        installed: &'a [Installed],
    ) -> impl Iterator<Item = Item<'a>> + 'a {
        let status_filter = matches!(self.catalogs.show, Show::Installed | Show::Updates);
        let filter = if status_filter {
            BrowseFilter::Scope
        } else {
            BrowseFilter::ScopeAndText
        };
        self.catalog_items_in(installed, None, filter)
            .filter(move |item| {
                self.shows_status(item.status)
                    && (!status_filter
                        || matches_entry(item.catalog, item.entry, self.catalogs.query.trim()))
            })
    }

    fn catalog_items_in<'a>(
        &'a self,
        installed: &'a [Installed],
        key: Option<(&'a Source, &'a str)>,
        filter: BrowseFilter,
    ) -> impl Iterator<Item = Item<'a>> + 'a {
        let profile = self
            .snapshot()
            .and_then(|snapshot| snapshot.target_path.as_deref())
            .map(std::path::Path::new)
            .unwrap_or(std::path::Path::new(""));
        self.catalogs
            .loaded
            .iter()
            .filter(move |(source, _)| {
                key.is_none_or(|(target, _)| source == target)
                    && (filter == BrowseFilter::None
                        || self
                            .catalogs
                            .scope
                            .as_ref()
                            .is_none_or(|scope| scope.source == *source))
            })
            .flat_map(move |(source, catalog)| {
                let entries = catalog.entries.iter().filter(move |entry| {
                    key.is_none_or(|(_, id)| entry.id == id)
                        && (filter == BrowseFilter::None || self.matches_catalog_scope(entry))
                        && (filter != BrowseFilter::ScopeAndText
                            || matches_entry(catalog, entry, self.catalogs.query.trim()))
                });
                entries.map(move |entry| {
                    let bundled = entry.kind == Kind::ClientExtension
                        && self.catalogs.inventory.is_bundled_extension(&entry.id);
                    let present = self
                        .catalogs
                        .inventory
                        .find(source, entry.kind, &entry.id)
                        .filter(|package| !installed_elsewhere(installed, entry, package));
                    let installed = if bundled {
                        None
                    } else {
                        install::receipt(installed, source, entry, profile)
                    };
                    let status = match installed {
                        None => presence_status(present, &entry.version),
                        Some(_)
                            if entry.kind == Kind::ClientExtension
                                && present.is_some_and(|package| package.problem.is_some()) =>
                        {
                            Status::Broken
                        }
                        Some(old) if !install::connected(old, &self.baseline) => Status::Detached,
                        Some(old) if !self.catalog_module_connected(old) => Status::Detached,
                        Some(old) => version_status(&old.version, &entry.version),
                    };
                    Item {
                        source,
                        catalog,
                        entry,
                        installed,
                        present,
                        bundled,
                        status,
                    }
                })
            })
    }

    fn catalog_module_connected(&self, installed: &Installed) -> bool {
        let crate::catalog::Target::Component {
            command, exports, ..
        } = &installed.target
        else {
            return true;
        };
        if crate::catalog::connections::model_templates_only(exports) {
            // The file-presence check already ran; templates need no binding.
            return true;
        }
        command.first().is_some_and(|command| {
            self.snapshot().is_some_and(|snapshot| {
                snapshot
                    .plugins
                    .iter()
                    .any(|plugin| plugin.command == *command)
            })
        })
    }

    fn shows_status(&self, status: Status) -> bool {
        match self.catalogs.show {
            Show::Overview | Show::All => true,
            Show::Installed => matches!(
                status,
                Status::Installed | Status::NewerInstalled | Status::Update | Status::Broken
            ),
            Show::Updates => status == Status::Update,
        }
    }

    fn matches_catalog_scope(&self, entry: &Entry) -> bool {
        self.catalogs.kind.is_none_or(|kind| entry.kind == kind)
            && self
                .catalogs
                .scope
                .as_ref()
                .and_then(|scope| scope.category.as_ref())
                .is_none_or(|category| entry.category == *category)
    }

    /// The overview stands in for the list until something narrows it.
    pub(super) fn catalog_browsing(&self) -> bool {
        self.catalogs.active_filter() != Show::Overview
    }
}

/// A third-party receipt identifies its installation even if the official
/// catalog has the same ID.
fn installed_elsewhere(
    receipts: &[Installed],
    entry: &Entry,
    package: &crate::catalog::inventory::Package,
) -> bool {
    entry.kind == Kind::ClientExtension
        && receipts.iter().any(|receipt| {
            receipt.kind == entry.kind
                && receipt.entry == entry.id
                && !crate::catalog::open::EXTENSIONS.matches(&receipt.source)
                && matches!(&receipt.target, crate::catalog::Target::Folder { path } if *path == package.path)
        })
}

// Git tree hashes and custom version labels have no ordering.
pub(super) fn version_status(local: &str, offered: &str) -> Status {
    if local == offered {
        return Status::Installed;
    }
    if let (Ok(local), Ok(offered)) = (
        semver::Version::parse(local),
        semver::Version::parse(offered),
    ) {
        return match local.cmp_precedence(&offered) {
            std::cmp::Ordering::Greater => Status::NewerInstalled,
            std::cmp::Ordering::Equal => Status::Installed,
            std::cmp::Ordering::Less => Status::Update,
        };
    }
    Status::Update
}

fn presence_status(package: Option<&crate::catalog::inventory::Package>, version: &str) -> Status {
    match package {
        None => Status::Available,
        Some(package) if package.problem.is_some() => Status::Broken,
        Some(package) => package
            .version
            .as_deref()
            .map_or(Status::Installed, |old| version_status(old, version)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::inventory::Package;

    #[test]
    fn old_catalog_does_not_offer_a_downgrade() {
        assert_eq!(
            version_status("0.2.0", "0.1.0-alpha.3"),
            Status::NewerInstalled
        );
        assert_eq!(
            version_status("0.2.0", "0.2.0-rc.2"),
            Status::NewerInstalled
        );
        assert_eq!(version_status("0.2.0+abc", "0.2.0+xyz"), Status::Installed);
        assert_eq!(version_status("0.2.9", "0.2.10"), Status::Update);
        assert_eq!(version_status("fff1111", "aaa9999"), Status::Update);
    }

    #[test]
    fn overview_surfaces_broken_packages_and_search_matches_words_across_fields() {
        let source = Source {
            url: "https://example.invalid/extensions".into(),
            branch: None,
        };
        let entry: Entry = serde_json::from_value(serde_json::json!({
            "id": "mermaid-render",
            "kind": "client_extension",
            "title": "Диаграммы Mermaid",
            "description": "Диаграмма в Markdown",
            "category": "content",
            "version": "1.0",
            "path": "packages/mermaid"
        }))
        .unwrap();
        let catalog = Arc::new(Catalog {
            root: "/extensions".into(),
            revision: None,
            title: "Extensions".into(),
            categories: Vec::new(),
            entries: vec![entry],
            problems: Vec::new(),
        });
        let items = [Item {
            source: &source,
            catalog: &catalog,
            entry: &catalog.entries[0],
            installed: None,
            present: None,
            bundled: false,
            status: Status::Broken,
        }];
        let (updates, installed) = overview_rows(items);
        assert!(updates.is_empty());
        assert_eq!(installed.len(), 1);
        assert_eq!(installed[0].status, Status::Broken);
        assert!(matches_entry(&catalog, &catalog.entries[0], "диаграмма"));
        assert!(matches_entry(
            &catalog,
            &catalog.entries[0],
            "mermaid markdown"
        ));
        assert!(!matches_entry(
            &catalog,
            &catalog.entries[0],
            "mermaid terminal"
        ));
    }

    #[test]
    fn unknown_extension_version_is_installed_without_fabricating_update() {
        let mut package = Package {
            version: None,
            path: "extension".into(),
            problem: None,
        };
        assert_eq!(presence_status(Some(&package), "2.0"), Status::Installed);
        package.version = Some("1.0".into());
        assert_eq!(presence_status(Some(&package), "2.0"), Status::Update);
        package.problem = Some("broken".into());
        assert_eq!(presence_status(Some(&package), "2.0"), Status::Broken);
        assert_eq!(presence_status(None, "2.0"), Status::Available);
    }

    #[test]
    fn third_party_override_does_not_claim_official_installation() {
        let package = Package {
            version: None,
            path: "/extensions/terminal".into(),
            problem: None,
        };
        let entry: Entry = serde_json::from_value(serde_json::json!({
            "id":"terminal", "kind":"client_extension", "title":"Terminal", "category":"panels",
            "version":"1.0", "path":"terminal"
        }))
        .unwrap();
        let mut receipt = Installed {
            source: Source {
                url: "https://example.invalid/other/extensions".into(),
                branch: None,
            },
            entry: entry.id.clone(),
            version: "1.0".into(),
            kind: entry.kind,
            profile: None,
            target: crate::catalog::Target::Folder {
                path: package.path.clone(),
            },
        };
        assert!(installed_elsewhere(&[receipt.clone()], &entry, &package));
        receipt.source = crate::catalog::open::EXTENSIONS.source();
        assert!(!installed_elsewhere(&[receipt], &entry, &package));
    }
}

/// Rows the overview lists in full before linking to the rest.
pub(super) const OVERVIEW_ROWS: usize = 5;

#[derive(Default)]
pub(super) struct Overview<'a> {
    pub updates: Vec<Item<'a>>,
    pub installed: Vec<Item<'a>>,
    pub installed_count: usize,
}

impl<'a> Overview<'a> {
    pub(super) fn new(items: impl Iterator<Item = Item<'a>>) -> Self {
        let mut page = Self::default();
        (page.updates, page.installed) = overview_rows(items.inspect(|item| {
            page.installed_count += usize::from(matches!(
                item.status,
                Status::Installed | Status::NewerInstalled | Status::Broken
            ));
        }));
        page
    }
}

/// Keep both groups in display order for the page and the arrow keys.
/// A late broken package displaces the last healthy one, never another repair.
pub(super) fn overview_rows<'a>(
    items: impl IntoIterator<Item = Item<'a>>,
) -> (Vec<Item<'a>>, Vec<Item<'a>>) {
    let mut updates = Vec::new();
    let mut installed = Vec::new();
    let mut repairs = 0;
    for item in items {
        match item.status {
            Status::Update if updates.len() < OVERVIEW_ROWS => updates.push(item),
            Status::Broken if repairs < OVERVIEW_ROWS => {
                installed.insert(repairs, item);
                installed.truncate(OVERVIEW_ROWS);
                repairs += 1;
            }
            Status::Installed | Status::NewerInstalled if installed.len() < OVERVIEW_ROWS => {
                installed.push(item)
            }
            _ => {}
        }
    }
    (updates, installed)
}
