//! Lazy directory listing of user-owned agent configurations. Discovery reads
//! directory entries and optional profile labels: loading and validation happen
//! after a choice. No includes, providers or model catalogs are resolved here.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::io::Read as _;
use std::path::{Path, PathBuf};

const MAX_DIRECTORIES: usize = 256;
const MAX_CONFIGS: usize = 1024;
const MAX_DEPTH: usize = 5;
const MAX_ENTRIES: usize = 8192;
const MAX_METADATA_BYTES: usize = 256 * 1024;
const MAX_METADATA_TOTAL: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ConfigFile {
    pub path: PathBuf,
    pub relative: String,
    pub current: bool,
    pub title: Option<String>,
    pub entrypoint: bool,
    pub duplicate_name: bool,
}

impl ConfigFile {
    pub(super) fn name(&self) -> &str {
        // Discovery admits only UTF-8 file names, regardless of parent paths.
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
    }

    pub fn display_name(&self) -> &str {
        self.title.as_deref().unwrap_or_else(|| self.name())
    }
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Metadata {
    profile: ProfileMetadata,
}

#[derive(serde::Deserialize)]
#[serde(default)]
struct ProfileMetadata {
    title: Option<String>,
    entrypoint: bool,
}

impl Default for ProfileMetadata {
    fn default() -> Self {
        Self {
            title: None,
            entrypoint: true,
        }
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    pub files: Vec<ConfigFile>,
    pub problem: Option<String>,
}

pub(super) fn config_home() -> Option<PathBuf> {
    home_from(
        std::env::var_os("PROTEUS_CONFIG_HOME"),
        std::env::var_os("HOME"),
        std::env::var_os("XDG_CONFIG_HOME"),
    )
}

fn home_from(
    configured: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    xdg: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    configured
        .map(PathBuf::from)
        .or_else(|| home.map(|home| PathBuf::from(home).join(".config/Proteus-harness")))
        .or_else(|| xdg.map(|xdg| PathBuf::from(xdg).join("Proteus-harness")))
}

pub(super) fn discover(root: Option<PathBuf>, current: Option<PathBuf>) -> Catalog {
    let Some(root) = root else {
        return Catalog {
            problem: Some("Папка конфигов не определена".into()),
            ..Catalog::default()
        };
    };
    let mut walk = CatalogWalk {
        root: &root,
        current: current.and_then(|path| path.canonicalize().ok()),
        physical_root: None,
        directories: HashMap::new(),
        files: HashSet::new(),
        visited_entries: 0,
        metadata_bytes: 0,
        catalog: Catalog::default(),
    };
    scan(&mut walk, &root, 0);
    let mut catalog = walk.catalog;
    mark_duplicate_names(&mut catalog.files);
    // Stable sorting retains the relative path order for equal folded names.
    // Keep one temporary title per file without cloning paths into sort keys.
    catalog.files.sort_by(|a, b| a.relative.cmp(&b.relative));
    catalog
        .files
        .sort_by_cached_key(|file| file.display_name().to_lowercase());
    catalog
}

fn mark_duplicate_names(files: &mut [ConfigFile]) {
    let mut seen = HashMap::new();
    let mut duplicates = vec![false; files.len()];
    for (index, file) in files.iter().enumerate() {
        if let Some(previous) = seen.insert(file.display_name(), index) {
            duplicates[previous] = true;
            duplicates[index] = true;
        }
    }
    for (file, duplicate) in files.iter_mut().zip(duplicates) {
        file.duplicate_name = duplicate;
    }
}

struct CatalogWalk<'a> {
    root: &'a Path,
    current: Option<PathBuf>,
    physical_root: Option<PathBuf>,
    // True if that directory already had its profile files listed.
    directories: HashMap<PathBuf, bool>,
    files: HashSet<PathBuf>,
    visited_entries: usize,
    metadata_bytes: usize,
    catalog: Catalog,
}

fn scan(walk: &mut CatalogWalk<'_>, directory: &Path, depth: usize) {
    let physical = match directory.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && depth == 0 => return,
        Err(error) => {
            walk.catalog.problem.get_or_insert_with(|| {
                format!("Не удалось прочитать {}: {error}", directory.display())
            });
            return;
        }
    };
    if depth == 0 {
        walk.physical_root = Some(physical.clone());
    }
    let profiles = depth == 0 || directory.file_name().is_some_and(|name| name == "configs");
    let inside_root = walk
        .physical_root
        .as_ref()
        .is_some_and(|root| physical.starts_with(root));
    let room = walk.directories.len() < MAX_DIRECTORIES;
    let revisit = match walk.directories.entry(physical) {
        Entry::Occupied(mut entry) if inside_root && profiles && !*entry.get() => {
            // An earlier, differently named alias only searched for folders.
            // Finish missing profile rows, but never traverse children again.
            entry.insert(true);
            true
        }
        Entry::Occupied(_) => return,
        Entry::Vacant(entry) if room => {
            entry.insert(profiles);
            false
        }
        Entry::Vacant(_) => {
            walk.catalog.problem.get_or_insert_with(|| {
                "Список ограничен; другой файл можно выбрать вручную".into()
            });
            return;
        }
    };
    let children = !revisit && (!profiles || depth == 0);
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            walk.catalog.problem.get_or_insert_with(|| {
                format!("Не удалось прочитать {}: {error}", directory.display())
            });
            return;
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        if walk.visited_entries >= MAX_ENTRIES {
            walk.catalog.problem.get_or_insert_with(|| {
                "Список ограничен; другой файл можно выбрать вручную".into()
            });
            break;
        }
        walk.visited_entries += 1;
        match entry {
            Ok(entry) => {
                let name = entry.file_name();
                let name = Path::new(&name);
                // Profile-only leaves never recurse. Ignore unrelated names
                // before collecting paths, sorting and inspecting symlink targets.
                // The traversal still counts every directory entry above.
                if name.to_str().is_some_and(|name| !ignored(name))
                    && (children || config_format(name).is_some())
                {
                    paths.push(directory.join(name));
                }
            }
            Err(error) => {
                walk.catalog
                    .problem
                    .get_or_insert_with(|| format!("Не удалось прочитать список: {error}"));
            }
        }
    }
    paths.sort_unstable();
    for path in paths {
        // Both branches classify the symlink target from the same lookup.
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        let kind = metadata.file_type();
        if kind.is_dir() {
            // A configs directory contains top-level profiles only. Fragments,
            // prompts and other implementation folders are never a menu tree.
            if !children {
                continue;
            }
            if depth < MAX_DEPTH {
                scan(walk, &path, depth + 1);
            } else {
                walk.catalog.problem.get_or_insert_with(|| {
                    "Глубина списка ограничена; другой файл можно выбрать вручную".into()
                });
            }
        } else if profiles
            && kind.is_file()
            && let Some(format) = config_format(&path)
        {
            let Ok(physical) = path.canonicalize() else {
                continue;
            };
            if revisit
                && !walk
                    .physical_root
                    .as_ref()
                    .is_some_and(|root| physical.starts_with(root))
            {
                // A second pass only recovers local profiles. Keep the original
                // one-pass behavior for paths outside the configuration root.
                continue;
            }
            let is_current = walk.current.as_ref() == Some(&physical);
            if !walk.files.insert(physical) {
                continue;
            }
            let metadata = profile_metadata(
                &path,
                format,
                &mut walk.metadata_bytes,
                &mut walk.catalog.problem,
            );
            walk.catalog.files.push(ConfigFile {
                relative: path
                    .strip_prefix(walk.root)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
                current: is_current,
                title: metadata.title,
                entrypoint: metadata.entrypoint,
                duplicate_name: false,
                path,
            });
        }
        // A child directory may have filled the same catalog.
        if walk.catalog.files.len() >= MAX_CONFIGS {
            walk.catalog.problem.get_or_insert_with(|| {
                "Список ограничен; другой файл можно выбрать вручную".into()
            });
            break;
        }
    }
}

/// Deserialize only the launcher's presentation keys. Invalid or oversized
/// documents remain ordinary visible entries, rather than disappearing because
/// discovery tried to validate an agent configuration.
fn profile_metadata(
    path: &Path,
    format: ConfigFormat,
    bytes: &mut usize,
    problem: &mut Option<String>,
) -> ProfileMetadata {
    let limit = MAX_METADATA_BYTES.min(MAX_METADATA_TOTAL.saturating_sub(*bytes));
    if limit == 0 {
        problem
            .get_or_insert_with(|| "Часть подписей не прочитана; файлы доступны в списке".into());
        return ProfileMetadata::default();
    }
    let Some(mut file) = std::fs::File::open(path)
        .ok()
        .map(|file| file.take((limit + 1) as u64))
    else {
        return ProfileMetadata::default();
    };
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        return ProfileMetadata::default();
    }
    *bytes += data.len();
    if data.len() > limit {
        problem
            .get_or_insert_with(|| "Часть подписей не прочитана; файлы доступны в списке".into());
        return ProfileMetadata::default();
    }
    let Ok(source) = std::str::from_utf8(&data) else {
        return ProfileMetadata::default();
    };
    let parsed = match format {
        ConfigFormat::Json => serde_json::from_str::<Metadata>(source).ok(),
        ConfigFormat::Toml => toml::from_str::<Metadata>(source).ok(),
    };
    drop(data);
    let mut profile = parsed.unwrap_or_default().profile;
    profile.title = profile.title.and_then(|title| {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            None
        } else if trimmed.len() == title.capacity() {
            // Reuse the parsed string only if it has no outer whitespace or spare capacity.
            Some(title)
        } else {
            Some(trimmed.to_owned())
        }
    });
    profile
}

enum ConfigFormat {
    Json,
    Toml,
}

fn config_format(path: &Path) -> Option<ConfigFormat> {
    let name = path.file_name()?.to_str()?;
    if name.contains(".example.") || name.starts_with("example.") {
        return None;
    }
    match path.extension()?.to_str()? {
        "json" => Some(ConfigFormat::Json),
        "toml" => Some(ConfigFormat::Toml),
        _ => None,
    }
}

fn ignored(name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with("configs-backup-")
        || name.starts_with("configs.broken-link-")
        || matches!(
            name,
            "secrets"
                | "sessions"
                | "fragments"
                | "prompts"
                | "cache"
                | "runtime"
                | "target"
                | "node_modules"
                | "backups"
                | "archive"
                | "configs.bak"
                | "config-history"
                | "model-selections"
                | "logs"
                | "sdk"
                | "skills"
                | "themes"
        )
}

#[cfg(test)]
mod tests;
