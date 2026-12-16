//! Per-kind installation and draft binding. Files of Agent Plugins are
//! immutable versions: unsaved profile edits never remove a saved package.

mod component;
mod plugin;
pub use plugin::{ZipImport, import_zip};

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use proteus_contracts::domain::ConfiguredMcpServerConfig;

use super::{
    Installed, Locations, Source, Target, key,
    schema::{self, Catalog, Entry, Kind},
};
use crate::{packages::Contents, settings::Draft};

pub fn receipt<'a>(
    installed: &'a [Installed],
    source: &Source,
    entry: &Entry,
    profile: &Path,
) -> Option<&'a Installed> {
    installed.iter().find(|item| {
        item.source == *source
            && item.entry == entry.id
            && item.kind == entry.kind
            && (!entry.kind.in_profile() || item.profile.as_deref() == Some(profile))
    })
}

pub fn connected(installed: &Installed, draft: &Draft) -> bool {
    match &installed.target {
        Target::Mcp { server } => draft.configured_mcp(&server.name).is_some(),
        Target::Folder { path } if installed.kind == Kind::AgentPlugin => draft
            .addons
            .addons
            .plugins
            .iter()
            .any(|plugin| plugin.path == *path),
        Target::Folder { path } => path.is_dir(),
        Target::Component { path, .. } => path.is_dir(),
    }
}

/// Evidence from the selected row and runtime registry, not a catalog receipt.
#[derive(Default)]
pub(crate) struct ObservedExtension {
    pub occupied: bool,
    pub repair_path: Option<PathBuf>,
}

/// Runs on a worker thread; source packages are built before any installation is replaced.
pub(crate) fn prepare(
    locations: &Locations,
    source: &Source,
    catalog: &Catalog,
    entry: &Entry,
    previous: Option<&Installed>,
    profile: &Path,
    extension: ObservedExtension,
) -> Result<Installed> {
    let entry = if entry.source.is_some() {
        catalog
            .entries
            .iter()
            .find(|current| current.id == entry.id && current.kind == entry.kind)
            .ok_or_else(|| anyhow::anyhow!("Запись изменилась; обновите выбор"))?
    } else {
        entry
    };
    if entry.kind == Kind::ClientExtension {
        crate::declarative::manifest::ensure_user_install_id(
            &locations.bundled_extensions,
            &entry.id,
        )?;
    }
    let dir = schema::directory(&catalog.root, entry)?;
    let files = if super::prebuilt::official(source, entry) {
        super::prebuilt::prepare(locations, source, catalog.revision.as_deref(), entry)?
    } else if entry.source.is_some() {
        super::build::prepare(locations, source, catalog, entry)?
    } else {
        Contents::folder(&dir)?
    };
    let target = match entry.kind {
        Kind::ProcessModule => component::prepare(locations, entry, &files)?,
        Kind::McpServer => {
            let server: ConfiguredMcpServerConfig =
                serde_json::from_str(files.text("server.json")?)?;
            ensure!(
                !server.name.trim().is_empty() && !server.command.trim().is_empty(),
                "Нужны имя и команда MCP-сервера"
            );
            ensure!(
                server.cwd.as_ref().is_none_or(|path| path.is_absolute()),
                "cwd сервера должен быть абсолютным; для файлов сервера используйте Agent Plugin"
            );
            Target::Mcp { server }
        }
        Kind::ClientExtension => {
            let manifest = crate::declarative::manifest::parse(
                files.text(crate::declarative::manifest::MANIFEST)?,
            )?;
            ensure!(
                manifest.id == entry.id,
                "id каталога должен совпадать с extension.json"
            );
            let root = &locations.extensions;
            let path = root.join(&entry.id);
            let replace = match previous {
                Some(old) => matches!(&old.target, Target::Folder { path: old } if *old == path),
                None => {
                    super::open::OFFICIAL[1].matches(source)
                        && extension.repair_path.as_deref() == Some(path.as_path())
                }
            };
            ensure!(replace || !extension.occupied, "Имя расширения занято");
            crate::declarative::package::install_catalog(root, &entry.id, &files, replace)?;
            Target::Folder { path }
        }
        Kind::Skill | Kind::AgentPlugin => {
            let (root, id) = match entry.kind {
                Kind::Skill => {
                    ensure!(
                        !files.text("SKILL.md")?.trim().is_empty(),
                        "Пустой SKILL.md"
                    );
                    (&locations.skills, entry.id.clone())
                }
                Kind::AgentPlugin => {
                    plugin::name(files.text("plugin.json")?)?;
                    let reusable = previous
                        .filter(|old| old.version == entry.version)
                        .and_then(|old| match &old.target {
                            Target::Folder { path }
                                if path.parent() == Some(locations.plugins.as_path())
                                    && path.is_dir() =>
                            {
                                path.file_name().and_then(|name| name.to_str())
                            }
                            _ => None,
                        });
                    // Discarded drafts may leave an unreferenced version on disk.
                    // A fresh installation never overwrites or adopts it silently.
                    let id = reusable.map(str::to_string).unwrap_or_else(|| {
                        format!(
                            "{}-{}-{}",
                            source.key(),
                            key(&entry.id),
                            uuid::Uuid::new_v4()
                        )
                    });
                    (&locations.plugins, id)
                }
                Kind::ClientExtension | Kind::McpServer | Kind::ProcessModule => unreachable!(),
            };
            let path = root.join(&id);
            let managed = previous.is_some_and(
                |old| matches!(&old.target, Target::Folder { path: old } if *old == path),
            );
            // An existing immutable plugin version may only be reused by its receipt.
            if !(entry.kind == Kind::AgentPlugin && managed && path.exists()) {
                files.install(root, &id, managed)?;
            }
            Target::Folder { path }
        }
    };
    Ok(Installed {
        source: source.clone(),
        entry: entry.id.clone(),
        version: entry.version.clone(),
        kind: entry.kind,
        profile: entry.kind.in_profile().then(|| profile.to_owned()),
        target,
    })
}

/// Bind the prepared result to the current draft. Name collisions never
/// replace an independently configured server.
pub fn connect(
    draft: &mut Draft,
    installed: &Installed,
    previous: Option<&Installed>,
) -> Result<()> {
    match &installed.target {
        Target::Folder { path } if installed.kind == Kind::AgentPlugin => {
            let previous = previous
                .and_then(|old| match &old.target {
                    Target::Folder { path } => draft
                        .addons
                        .addons
                        .plugins
                        .iter()
                        .find(|plugin| plugin.path == *path),
                    _ => None,
                })
                .or_else(|| {
                    draft
                        .addons
                        .addons
                        .plugins
                        .iter()
                        .find(|plugin| plugin.path == *path)
                })
                .cloned();
            let binding = plugin::binding(path.clone(), previous.as_ref())?;
            plugin::connect(draft, binding, previous.as_ref());
        }
        Target::Mcp { server } => {
            let old = previous.and_then(|old| match &old.target {
                Target::Mcp { server } => Some(server),
                _ => None,
            });
            if let Some(old) = old
                && let Some(current) = draft.configured_mcp(&old.name)
            {
                ensure!(
                    same_mcp_binding(current, old),
                    "Сервер изменён вручную; сначала удалите его на странице MCP"
                );
            }
            if let Some(current) = draft.configured_mcp(&server.name) {
                ensure!(
                    old.is_some_and(|old| same_mcp_binding(current, old)),
                    "Имя MCP-сервера уже занято: {}",
                    server.name
                );
            }
            // Preserve the effective switch of an existing binding, not the
            // new manifest's default. A stale receipt only carries an explicit
            // disabled tombstone; an absent binding is not implicitly enabled.
            let enabled = old.and_then(|old| {
                let enabled = draft.mcp_enabled(&old.name);
                (draft.configured_mcp(&old.name).is_some() || !enabled).then_some(enabled)
            });
            if let Some(old) = old {
                if let Some(ix) = draft
                    .addons
                    .mcp_servers
                    .iter()
                    .position(|item| item.name == old.name)
                {
                    draft.remove_mcp(ix);
                }
            }
            draft.addons.mcp_servers.push(server.clone());
            if let Some(enabled) = enabled {
                draft.set_mcp(&server.name, enabled);
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn disconnect(draft: &mut Draft, installed: &Installed) -> Result<()> {
    match &installed.target {
        Target::Mcp { server } => {
            if let Some(ix) = draft
                .addons
                .mcp_servers
                .iter()
                .position(|item| item.name == server.name)
            {
                ensure!(
                    same_mcp_binding(&draft.addons.mcp_servers[ix], server),
                    "Сервер изменён вручную; удалите его на странице MCP"
                );
                draft.remove_mcp(ix);
            }
        }
        Target::Folder { path } if installed.kind == Kind::AgentPlugin => {
            draft.remove_package(path)
        }
        _ => {}
    }
    Ok(())
}

/// A receipt owns the exact binding, apart from its user-controlled switch.
/// Normalize only that field so every other current or future field still
/// participates in the derived equality check.
fn same_mcp_binding(
    current: &ConfiguredMcpServerConfig,
    receipt: &ConfiguredMcpServerConfig,
) -> bool {
    let mut expected = receipt.clone();
    expected.enabled = current.enabled;
    current == &expected
}

/// Only immediate, receipted children of the applicable managed root.
pub fn remove_files(locations: &Locations, installed: &Installed) -> Result<()> {
    let Target::Folder { path } = &installed.target else {
        return Ok(());
    };
    let root = match installed.kind {
        Kind::ClientExtension => {
            ensure!(
                *path == locations.extensions.join(&installed.entry),
                "Установка находится вне управляемой папки"
            );
            return crate::declarative::package::remove(&locations.extensions, &installed.entry);
        }
        Kind::Skill => &locations.skills,
        // Profile references may exist elsewhere; keep immutable plugin versions.
        _ => return Ok(()),
    };
    ensure!(
        path.parent() == Some(root.as_path()),
        "Установка находится вне управляемой папки"
    );
    if path.exists() {
        std::fs::remove_dir_all(path)?;
    }
    Ok(())
}
