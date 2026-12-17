//! Strict index, with per-entry diagnostics so one broken item does not
//! hide the rest of a catalog. Paths are always relative to the checkout.

use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub const INDEX: &str = "proteus-catalog.json";
const MAX_DOCUMENT_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    ProcessModule,
    ClientExtension,
    AgentPlugin,
    Skill,
    McpServer,
}

impl Kind {
    /// Whether catalog operations and installation receipts belong to one profile.
    pub(crate) fn in_profile(self) -> bool {
        match self {
            Self::ProcessModule | Self::AgentPlugin | Self::McpServer => true,
            Self::ClientExtension | Self::Skill => false,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::ProcessModule => "Модуль",
            Self::ClientExtension => "Расширение клиента",
            Self::AgentPlugin => "Agent Plugin",
            Self::Skill => "Skill",
            Self::McpServer => "MCP-сервер",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Category {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub category: String,
    pub version: String,
    pub path: PathBuf,
    /// A buildable source workspace, never an installable package folder.
    #[serde(default)]
    pub source: Option<SourcePackage>,
}

impl Entry {
    /// A declared build output, not an assertion that its path or bytes are valid.
    pub(crate) fn has_build_artifact(&self) -> bool {
        self.source.as_ref().is_some_and(|s| s.artifact.is_some())
    }

    pub(crate) fn manual_build_only(&self) -> bool {
        self.source.is_some() && !self.has_build_artifact()
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcePackage {
    pub path: PathBuf,
    /// Explicit argv executed in the exported workspace for installation.
    pub build: Vec<String>,
    /// ZIP produced by `build`, relative to the source workspace. Missing for
    /// source-only entries which can still be downloaded for a manual build.
    #[serde(default)]
    pub(super) artifact: Option<PathBuf>,
    #[serde(default)]
    pub requirements: Vec<String>,
}

impl SourcePackage {
    pub fn command(&self) -> String {
        self.build
            .iter()
            .map(|arg| {
                if !arg.is_empty()
                    && arg
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-._/:=".contains(&byte))
                {
                    arg.clone()
                } else {
                    format!("'{}'", arg.replace('\'', "'\\''"))
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    pub format: u32,
    pub title: String,
    pub categories: Vec<Category>,
    pub entries: Vec<serde_json::Value>,
}

pub struct Catalog {
    pub root: PathBuf,
    /// Frozen Git snapshot selected by the user, assigned by the Git loader.
    pub revision: Option<String>,
    pub title: String,
    pub categories: Vec<Category>,
    pub entries: Vec<Entry>,
    pub problems: Vec<String>,
}

impl Catalog {
    /// Resolve the identity captured by a menu against this snapshot.
    pub(super) fn current_entry(&self, selected: &Entry) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.id == selected.id && entry.kind == selected.kind)
    }
}

pub fn slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// Reject absolute paths, parent traversal and repository metadata.
pub fn relative(path: &Path) -> Result<()> {
    ensure!(!path.as_os_str().is_empty(), "Пустой путь");
    ensure!(
        path.components().all(|part| match part {
            Component::Normal(name) => name != ".git",
            Component::CurDir => true,
            _ => false,
        }),
        "Путь должен оставаться внутри каталога: {}",
        path.display()
    );
    Ok(())
}

pub fn directory(root: &Path, entry: &Entry) -> Result<PathBuf> {
    relative(&entry.path)?;
    let root = root.canonicalize()?;
    let path = root.join(&entry.path).canonicalize()?;
    ensure!(
        path.starts_with(&root) && path.is_dir(),
        "Папка выходит за пределы каталога"
    );
    Ok(path)
}

/// A repository without the index is read as an Agent Skills repository;
/// `name` titles it then and `trees` versions its folders: a git tree id by
/// the folder path relative to `root`, the root itself being empty.
pub fn read(root: &Path, name: &str, trees: &BTreeMap<String, String>) -> Result<Catalog> {
    if !root.join(INDEX).exists() {
        return super::skills::read(root, name.to_owned(), trees);
    }
    let text = std::fs::read_to_string(root.join(INDEX))
        .context("Не удалось прочитать proteus-catalog.json")?;
    let index: Index = serde_json::from_str(&text).context("Неверный индекс каталога")?;
    ensure!(
        index.format == 1,
        "Неподдержанная версия каталога: {}",
        index.format
    );
    ensure!(!index.title.trim().is_empty(), "У каталога нет названия");
    let mut categories = HashSet::new();
    for category in &index.categories {
        ensure!(
            slug(&category.id) && !category.title.trim().is_empty(),
            "Неверная категория"
        );
        ensure!(
            categories.insert(category.id.as_str()),
            "Повторная категория: {}",
            category.id
        );
    }
    let mut entries = Vec::new();
    let mut problems = Vec::new();
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for (ix, value) in index.entries.into_iter().enumerate() {
        let parsed = (|| -> Result<Entry> {
            let entry: Entry = serde_json::from_value(value)?;
            ensure!(slug(&entry.id), "Неверный id");
            if !seen.insert(entry.id.clone()) {
                duplicates.insert(entry.id.clone());
            }
            ensure!(
                !entry.title.trim().is_empty() && !entry.version.trim().is_empty(),
                "Нужны title и version"
            );
            ensure!(
                categories.contains(entry.category.as_str()),
                "Неизвестная категория: {}",
                entry.category
            );
            let package = directory(root, &entry)?;
            // Refresh materializes the Git directory tree, not its files.
            // The installer validates the actual manifest and executable later.
            if entry.kind == Kind::ProcessModule && entry.source.is_none() {
                ensure!(
                    package.join("share/modules").join(&entry.id).is_dir(),
                    "Нужен готовый пакет с share/modules/<id>/module.json или source с командой сборки"
                );
            }
            if let Some(source) = &entry.source {
                relative(&source.path)?;
                let workspace = root.join(&source.path).canonicalize()?;
                ensure!(
                    workspace.starts_with(root.canonicalize()?) && workspace.is_dir(),
                    "Папка исходников выходит за пределы каталога"
                );
                ensure!(
                    package.starts_with(&workspace),
                    "Папка записи должна находиться внутри source.path"
                );
                ensure!(
                    !source.build.is_empty()
                        && source.build.len() <= 64
                        && source
                            .build
                            .iter()
                            .all(|arg| !arg.is_empty() && !arg.contains(['\0', '\n', '\r'])),
                    "Нужна непустая команда сборки"
                );
                if let Some(artifact) = &source.artifact {
                    relative(artifact)?;
                    ensure!(
                        artifact
                            .extension()
                            .is_some_and(|extension| extension == "zip"),
                        "Результат сборки должен быть ZIP-пакетом"
                    );
                }
                ensure!(
                    source.requirements.len() <= 32
                        && source
                            .requirements
                            .iter()
                            .all(|text| !text.trim().is_empty()),
                    "Неверные требования сборки"
                );
            }
            Ok(entry)
        })();
        match parsed {
            Ok(entry) => entries.push(entry),
            Err(error) => problems.push(format!("Запись {}: {error:#}", ix + 1)),
        }
    }
    for id in &duplicates {
        problems.push(format!("Повторный id: {id}"));
    }
    entries.retain(|entry| !duplicates.contains(&entry.id));
    Ok(Catalog {
        root: root.to_owned(),
        revision: None,
        title: index.title,
        categories: index.categories,
        entries,
        problems,
    })
}

/// README.md of the entry; a skill without one shows its instructions.
pub fn readme(root: &Path, entry: &Entry) -> Result<Option<String>> {
    let dir = directory(root, entry)?;
    let skill = entry.kind == Kind::Skill && !dir.join("README.md").exists();
    let mut path = dir.join(if skill { "SKILL.md" } else { "README.md" });
    if !path.exists()
        && let Some(source) = &entry.source
    {
        path = root.join(&source.path).join("README.md");
    }
    if !path.exists() {
        return Ok(None);
    }
    let text = read_document(root, &path)?;
    Ok(Some(if skill {
        super::skills::body(&text).to_owned()
    } else {
        text
    }))
}

/// Packaged agent instructions, using the same bounded reader and Markdown
/// body as a skill shown in the catalog. Merely viewing it installs nothing.
pub fn read_skill(package: &Path, directory: &Path) -> Result<String> {
    relative(directory)?;
    let text = read_document(package, &package.join(directory).join("SKILL.md"))?;
    Ok(super::skills::body(&text).to_owned())
}

fn read_document(root: &Path, path: &Path) -> Result<String> {
    let resolved = path.canonicalize()?;
    ensure!(
        resolved.starts_with(root.canonicalize()?),
        "Файл выходит за пределы каталога"
    );
    let file = std::fs::File::open(resolved)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "Нужен обычный файл");
    ensure!(metadata.len() <= MAX_DOCUMENT_BYTES, "Файл больше 512 КиБ");
    // A replacement or a concurrent write after metadata cannot grow the read
    // beyond the same budget.
    let mut bytes = Vec::new();
    file.take(MAX_DOCUMENT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_DOCUMENT_BYTES,
        "Файл больше 512 КиБ"
    );
    String::from_utf8(bytes).context("Файл не в UTF-8")
}

#[cfg(test)]
mod skill_document_tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("proteus-skill-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(path.join("skills/example")).unwrap();
            Self(path)
        }

        fn write(&self, bytes: impl AsRef<[u8]>) {
            std::fs::write(self.0.join("skills/example/SKILL.md"), bytes).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn packaged_skill_uses_catalog_frontmatter_and_document_budget() {
        let fixture = Fixture::new();
        let path = Path::new("skills/example");
        assert!(read_skill(&fixture.0, path).is_err());
        fixture.write("---\r\nname: example\r\ndescription: test\r\n---\r\n# Instructions\n");
        assert_eq!(read_skill(&fixture.0, path).unwrap(), "# Instructions");
        fixture.write(vec![b'x'; MAX_DOCUMENT_BYTES as usize]);
        assert_eq!(
            read_skill(&fixture.0, path).unwrap().len(),
            MAX_DOCUMENT_BYTES as usize
        );
        fixture.write(vec![b'x'; MAX_DOCUMENT_BYTES as usize + 1]);
        assert!(read_skill(&fixture.0, path).is_err());
        fixture.write([0xff]);
        assert!(read_skill(&fixture.0, path).is_err());
        assert!(read_skill(&fixture.0, Path::new("../example")).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn packaged_skill_does_not_follow_a_document_outside_its_package() {
        let fixture = Fixture::new();
        let external = Fixture::new();
        external.write("# Outside");
        std::os::unix::fs::symlink(
            external.0.join("skills/example/SKILL.md"),
            fixture.0.join("skills/example/SKILL.md"),
        )
        .unwrap();
        assert!(read_skill(&fixture.0, Path::new("skills/example")).is_err());
    }
}
