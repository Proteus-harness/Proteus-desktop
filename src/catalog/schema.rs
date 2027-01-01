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
struct Index<T> {
    pub format: u32,
    pub title: String,
    pub categories: Vec<Category>,
    pub entries: Vec<T>,
}

/// The unpublished index needs exactly the same JSON validation as a Value
/// entry, but not its retained object or its later per-entry package checks.
struct CheckedValue;

impl<'de> Deserialize<'de> for CheckedValue {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        // IgnoredAny is not equivalent: an out-of-range JSON number or
        // deeply nested ignored field must still fail the outer index parse.
        drop(serde_json::Value::deserialize(input)?);
        Ok(Self)
    }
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
    let index: Index<serde_json::Value> =
        serde_json::from_str(&text).context("Неверный индекс каталога")?;
    let categories = validate_header(index.format, &index.title, &index.categories)?;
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

fn validate_header<'a>(
    format: u32,
    title: &str,
    declared: &'a [Category],
) -> Result<HashSet<&'a str>> {
    ensure!(format == 1, "Неподдержанная версия каталога: {}", format);
    ensure!(!title.trim().is_empty(), "У каталога нет названия");
    let mut categories = HashSet::new();
    for category in declared {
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
    Ok(categories)
}

/// Admission of a staging checkout. Indexed entry errors are catalog
/// problems, not admission failures. The published checkout is read again
/// and remains the authority for every entry and its filesystem checks.
pub(super) fn validate_publish(
    root: &Path,
    name: &str,
    trees: &BTreeMap<String, String>,
) -> Result<()> {
    if !root.join(INDEX).exists() {
        // The skills discovery walk has its own fatal I/O and count checks.
        return super::skills::read(root, name.to_owned(), trees).map(|_| ());
    }
    let text = std::fs::read_to_string(root.join(INDEX))
        .context("Не удалось прочитать proteus-catalog.json")?;
    let index: Index<CheckedValue> =
        serde_json::from_str(&text).context("Неверный индекс каталога")?;
    validate_header(index.format, &index.title, &index.categories).map(|_| ())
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

#[cfg(test)]
mod publish_validation_tests {
    use super::*;
    use serde_json::{Value, json};

    mod legacy {
        use super::Category;
        use serde::Deserialize;

        // Exact former outer schema, including its name in diagnostics.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct Index {
            pub format: u32,
            pub title: String,
            pub categories: Vec<Category>,
            pub entries: Vec<serde_json::Value>,
        }
    }

    fn header_shape(
        format: u32,
        title: String,
        categories: Vec<Category>,
        entries: usize,
    ) -> (u32, String, Vec<(String, String)>, usize) {
        (
            format,
            title,
            categories.into_iter().map(|c| (c.id, c.title)).collect(),
            entries,
        )
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "proteus-index-admission-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(root.join("packages/valid")).unwrap();
            Self(root)
        }

        fn write(&self, bytes: impl AsRef<[u8]>) {
            std::fs::write(self.0.join(INDEX), bytes).unwrap();
        }

        fn check(&self) {
            self.check_with_trees(&BTreeMap::new());
        }

        fn check_with_trees(&self, trees: &BTreeMap<String, String>) {
            if let Ok(text) = std::fs::read_to_string(self.0.join(INDEX)) {
                let legacy = serde_json::from_str::<legacy::Index>(&text)
                    .map(|i| header_shape(i.format, i.title, i.categories, i.entries.len()))
                    .map_err(|e| e.to_string());
                let full = serde_json::from_str::<Index<Value>>(&text)
                    .map(|i| header_shape(i.format, i.title, i.categories, i.entries.len()))
                    .map_err(|e| e.to_string());
                let checked = serde_json::from_str::<Index<CheckedValue>>(&text)
                    .map(|i| header_shape(i.format, i.title, i.categories, i.entries.len()))
                    .map_err(|e| e.to_string());
                assert_eq!(legacy, full);
                assert_eq!(legacy, checked);
            }
            let before = read(&self.0, "fixture", trees)
                .map(|_| ())
                .map_err(|error| format!("{error:#}"));
            let after = validate_publish(&self.0, "fixture", trees)
                .map_err(|error| format!("{error:#}"));
            assert_eq!(before, after);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn index(entries: Value) -> Value {
        json!({"format":1,"title":"Fixture","categories":[{"id":"skills","title":"Skills"}],
            "entries":entries})
    }

    #[test]
    fn staged_index_admission_matches_full_read_fatal_errors() {
        let fixture = Fixture::new();
        assert_eq!(std::mem::size_of::<CheckedValue>(), 0);
        let valid = index(json!([]));
        fixture.write(valid.to_string());
        fixture.check();
        for field in ["format", "title", "categories", "entries"] {
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(field);
            fixture.write(missing.to_string());
            fixture.check();
            for invalid in [Value::Null, json!({}), json!(true), json!("wrong"), json!(2)] {
                let mut changed = valid.clone();
                changed[field] = invalid;
                fixture.write(changed.to_string());
                fixture.check();
            }
            let mut duplicate = valid.to_string();
            duplicate.pop();
            fixture.write(format!("{duplicate},\"{field}\":null}}"));
            fixture.check();
        }
        for wire in [
            "{bad",
            r#"[1,"Fixture",[],[]]"#,
            r#"[1,"Fixture",[]]"#,
            r#"[1,"Fixture",[],[],null]"#,
            r#"{"format":1,"title":"Fixture","categories":[],"entries":[],"unknown":null}"#,
            r#"{"format":1,"title":"Fixture","categories":[],"entries":[{"unknown":1e999}]}"#,
            r#"{"format":1,"title":"Fixture","categories":[{"id":"dup","title":"a"},{"id":"dup","title":"b"}],"entries":[]}"#,
            r#"{"format":1,"title":"Fixture","categories":[{"id":"Bad","title":"a"}],"entries":[]}"#,
            r#"{"format":1,"title":"Fixture","categories":[{"id":"ok","title":""}],"entries":[]}"#,
            r#"{"format":1,"title":"Fixture","categories":[{"id":"ok","id":"ok","title":"a"}],"entries":[]}"#,
            r#"{"entries":[null,1,true,"not an entry",{"id":"x","id":"y","kind":"unknown"}],"format":1,"title":"Fixture","categories":[]}"#,
            r#"{"format":2,"title":"Fixture","categories":[],"entries":[]}"#,
            r#"{"format":1,"title":" ","categories":[],"entries":[]}"#,
        ] {
            fixture.write(wire);
            fixture.check();
        }
        let deep = "[".repeat(130) + "0" + &"]".repeat(130);
        fixture.write(format!(
            r#"{{"format":1,"title":"Fixture","categories":[],"entries":[{{"unknown":{deep}}}]}}"#
        ));
        fixture.check();
        fixture.write([0xff, 0x00]);
        fixture.check();
        std::fs::remove_file(fixture.0.join(INDEX)).unwrap();
        std::fs::create_dir(fixture.0.join(INDEX)).unwrap();
        fixture.check();
    }

    #[test]
    fn staged_index_admission_leaves_entry_problems_to_the_published_read() {
        let fixture = Fixture::new();
        let entry = |id: &str, path: &str| json!({"id":id,"kind":"skill","title":"Skill",
            "category":"skills","version":"1.0","path":path});
        let wire = index(json!([
            entry("good","packages/valid"),
            entry("missing","packages/absent"),
            entry("duplicate","packages/valid"),
            entry("duplicate","packages/valid"),
            {"id":"wrong-kind","kind":"unknown"},
            {"id":"bad-category","kind":"skill","title":"Skill","category":"absent",
                "version":"1.0","path":"packages/valid"},
            null,
            {"id":"bad-path","kind":"skill","title":"Skill","category":"skills",
                "version":"1.0","path":"../outside"}
        ]));
        fixture.write(wire.to_string());
        let trees = BTreeMap::new();
        validate_publish(&fixture.0, "fixture", &trees).unwrap();
        let published = read(&fixture.0, "fixture", &trees).unwrap();
        assert_eq!(
            published.entries.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(),
            ["good"]
        );
        for problem in [
            "Запись 2:",
            "Запись 5:",
            "Запись 6:",
            "Запись 7:",
            "Запись 8:",
            "Повторный id: duplicate",
        ] {
            assert!(
                published.problems.iter().any(|actual| actual.starts_with(problem)),
                "{problem}"
            );
        }
        // A typed entry error or a failed isolated directory check is never
        // an outer admission rejection, and the later read can see changes.
        std::fs::create_dir(fixture.0.join("packages/absent")).unwrap();
        let published = read(&fixture.0, "fixture", &trees).unwrap();
        assert!(published.entries.iter().any(|entry| entry.id == "missing"));

        // JSON Value collapses duplicate object keys before typed entry
        // parsing. The indexed admission must continue to accept that shape.
        fixture.write(
            r#"{"format":1,"title":"Fixture","categories":[{"id":"skills","title":"Skills"}],
            "entries":[{"id":"bad","id":"good","kind":"skill","title":"Skill","category":"skills",
                "version":"1.0","path":"packages/valid"}]}"#,
        );
        fixture.check();
        assert_eq!(read(&fixture.0, "fixture", &trees).unwrap().entries[0].id, "good");
    }

    #[test]
    fn staged_legacy_skills_admission_keeps_discovery_errors() {
        let fixture = Fixture::new();
        let mut trees = BTreeMap::new();
        // No index and no skill is a fatal skills-discovery result.
        fixture.check();
        assert!(validate_publish(&fixture.0, "fixture", &trees).is_err());
        let dir = fixture.0.join("example");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "invalid frontmatter").unwrap();
        trees.insert("example".into(), "fixture-tree".into());
        // Existing discovery admits a catalogue of problems; it is not an
        // indexed header, and this path still runs its original full reader.
        fixture.check_with_trees(&trees);
        let published = read(&fixture.0, "fixture", &trees).unwrap();
        assert!(published.entries.is_empty());
        assert_eq!(published.problems.len(), 1);
        assert!(published.problems[0].contains("Нет YAML frontmatter"));

        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: example\ndescription: Example skill\n---\n# Instructions\n",
        )
        .unwrap();
        fixture.check_with_trees(&trees);
        let published = read(&fixture.0, "fixture", &trees).unwrap();
        assert!(published.problems.is_empty());
        assert_eq!(published.entries.len(), 1);
        assert_eq!(published.entries[0].id, "example");
        assert_eq!(published.entries[0].version, "fixture-tree");
    }
}
