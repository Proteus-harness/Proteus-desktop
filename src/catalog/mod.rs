//! User-supplied git catalogs. Distribution is a client concern; installing
//! an entry never adds a new agent runtime extension path.

pub mod build;
pub mod connections;
pub mod download;
pub mod git;
pub mod install;
pub mod inventory;
pub mod open;
pub mod prebuilt;
pub mod schema;
pub mod skills;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use schema::Kind;

fn local_backend() -> Option<PathBuf> {
    let binary = crate::backend::proteus_binary();
    if binary.components().count() > 1 || binary.is_absolute() {
        return std::fs::canonicalize(binary).ok();
    }
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|directory| {
        let path = directory.join(&binary);
        path.is_file()
            .then(|| std::fs::canonicalize(path).ok())
            .flatten()
    })
}

fn module_root(backend: &Path) -> Option<&Path> {
    let bin = backend.parent()?;
    Some(if bin.file_name().is_some_and(|name| name == "bin") {
        bin.parent().unwrap_or(bin)
    } else {
        bin
    })
}

/// Enumerate package locations without reading any manifest. Catalog inventory
/// and provider discovery each apply their own manifest and executable checks.
fn bundled_modules(root: &Path) -> impl Iterator<Item = (String, PathBuf)> {
    std::fs::read_dir(root.join("share/modules"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let id = path.file_name()?.to_str()?;
            if !schema::slug(id) {
                return None;
            }
            Some((id.to_owned(), path))
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub url: String,
    #[serde(default)]
    pub branch: Option<String>,
}

impl Source {
    /// Stable across client builds; no dependence on Rust's hash algorithm.
    pub fn key(&self) -> String {
        key(&format!(
            "{}\n{}",
            self.url,
            self.branch.as_deref().unwrap_or_default()
        ))
    }

    /// `owner/repo` of the URL; titles a repository without an index.
    pub fn name(&self) -> String {
        let url = self.url.trim_end_matches('/');
        let url = url.strip_suffix(".git").unwrap_or(url);
        let mut parts = url
            .rsplit(['/', ':'])
            .filter(|part| !part.is_empty())
            .take(2)
            .collect::<Vec<_>>();
        parts.reverse();
        parts.join("/")
    }
}

pub fn key(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub sources: Vec<Source>,
    pub installed: Vec<Installed>,
    pub official_sources_initialized: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub source: Source,
    pub entry: String,
    pub version: String,
    pub kind: Kind,
    /// Set for profile-scoped installations (see `Kind::in_profile`).
    pub profile: Option<PathBuf>,
    pub target: Target,
}

impl Installed {
    fn same_receipt_key(&self, other: &Self) -> bool {
        self.source == other.source && self.entry == other.entry && self.profile == other.profile
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    Component {
        path: PathBuf,
        command: Vec<String>,
        exports: std::collections::BTreeMap<String, Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
    },
    Folder {
        path: PathBuf,
    },
    Mcp {
        server: proteus_contracts::domain::ConfiguredMcpServerConfig,
    },
}

impl Preferences {
    pub fn ensure_official_sources(&mut self) {
        if self.official_sources_initialized {
            return;
        }
        for official in &open::OFFICIAL {
            let source = official.source();
            if !self.sources.iter().any(|old| official.matches(old)) {
                self.sources.push(source);
            }
        }
        self.official_sources_initialized = true;
    }

    pub(crate) fn would_replace(&self, candidate: &Installed) -> bool {
        self.installed
            .iter()
            .any(|old| old.same_receipt_key(candidate))
    }

    pub fn remember(&mut self, installed: Installed) {
        self.installed
            .retain(|old| !old.same_receipt_key(&installed));
        self.installed.push(installed);
    }
}

/// All filesystem locations are explicit in the installer, including tests.
#[derive(Clone)]
pub struct Locations {
    pub cache: PathBuf,
    pub extensions: PathBuf,
    pub bundled_extensions: PathBuf,
    pub plugins: PathBuf,
    pub skills: PathBuf,
    pub modules: PathBuf,
}

impl Locations {
    pub fn local() -> Result<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").context("Не задан HOME")?);
        let config = crate::preferences::config_dir().context("Не найдена папка настроек")?;
        let agent_home = std::env::var_os("PROTEUS_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".proteus"));
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".cache"));
        Ok(Self {
            cache: cache.join(crate::APP_ID).join("catalogs"),
            extensions: config.join("extensions"),
            bundled_extensions: crate::declarative::manifest::bundled_root(),
            plugins: agent_home.join("plugins"),
            skills: agent_home.join("skills"),
            modules: agent_home.join("modules"),
        })
    }
}

#[cfg(test)]
mod tests;
