//! Prefer the installed bundle, then the matching standalone release asset.
//! Older releases only published the complete Linux archive.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Seek},
    path::Path,
    time::Duration,
};

use super::{
    Locations, Source, git, local_backend, module_root,
    open::OFFICIAL,
    schema::{self, Entry, Kind},
};
use crate::packages::Contents;

pub fn official(source: &Source, entry: &Entry) -> bool {
    entry.kind == Kind::ProcessModule
        && OFFICIAL[0].matches(source)
        && matches!(source.branch.as_deref(), None | Some("main"))
        && entry
            .source
            .as_ref()
            .is_some_and(|src| src.artifact.is_some())
}

pub fn prepare(
    locations: &Locations,
    source: &Source,
    revision: Option<&str>,
    entry: &Entry,
) -> Result<Contents> {
    ensure!(schema::slug(&entry.id), "Неверный id модуля");
    let package = semver::Version::parse(&entry.version).context("Неверная версия модуля")?;
    if let Some(binary) = local_backend()
        && let Some(root) = module_root(&binary)
        && let Some(package) = bundled(root, entry)?
    {
        return Ok(package);
    }
    ensure!(
        cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu"
        )),
        "Для этой системы нет готовой сборки. Исходники доступны в карточке модуля."
    );
    // Do not consult a moving branch or check out the complete workspace.
    let revision = revision.context("Обновите каталог: не выбрана ревизия Modules")?;
    let metadata = git::read_source_file(&locations.cache, source, revision, "Cargo.toml")
        .context("Не удалось прочитать Cargo.toml выбранной ревизии Modules. Обновите каталог.")?;
    let version = workspace_release(&metadata, package)?;
    let cache = locations.cache.join("releases");
    let file = release(&cache, &version.to_string(), &entry.id)
        .with_context(|| format!("Не удалось получить готовую поставку {version}. Обновите источники или скачайте исходники из карточки."))?;
    Contents::release_module(file, &entry.id)
}

// Old catalogs predate the workspace release field and used the package tag.
// A malformed explicit value is never a reason to try another release.
fn workspace_release(data: &[u8], legacy: semver::Version) -> Result<semver::Version> {
    let root: toml::Value = toml::from_str(std::str::from_utf8(data)?)
        .context("Неверный Cargo.toml в выбранной ревизии Modules")?;
    let mut value = &root;
    let invalid = "Неверная версия выпуска Modules в Cargo.toml";
    for key in ["workspace", "metadata", "proteus", "release-version"] {
        let Some(next) = value.as_table().context(invalid)?.get(key) else {
            return Ok(legacy);
        };
        value = next;
    }
    let version = semver::Version::parse(value.as_str().context(invalid)?).context(invalid)?;
    ensure!(version.build.is_empty(), "{invalid}");
    Ok(version)
}

// Never mix a library from one release with an executable from another.
// The normal module validator checks the executable digest before activation.
fn bundled(root: &Path, entry: &Entry) -> Result<Option<Contents>> {
    let dir = root.join("share/modules").join(&entry.id);
    let manifest = dir.join("module.json");
    if !manifest.is_file() {
        return Ok(None);
    }
    let data: serde_json::Value =
        serde_json::from_reader(fs::File::open(manifest)?.take(128 * 1024))?;
    if data["version"] != entry.version {
        return Ok(None);
    }
    Contents::bundled_module(root, &entry.id).map(Some)
}

const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

fn asset(sums: &str, version: &str, id: &str) -> Result<(String, String)> {
    // Only legacy releases may use the full archive. A missing module or
    // invalid checksum in a split release must fail without a second download.
    let prefix = if sums.contains("Proteus-module-") {
        format!("Proteus-module-{id}")
    } else {
        "Proteus".into()
    };
    let name = format!("{prefix}-{version}-linux-x86_64.tar.gz");
    let mut entries = sums.lines().filter_map(|line| {
        let (digest, file) = line.split_once("  ")?;
        (file == name).then_some(digest)
    });
    let digest = entries
        .next()
        .with_context(|| format!("В SHA256SUMS нет {name}"))?;
    ensure!(
        entries.next().is_none()
            && digest.len() == 64
            && digest.bytes().all(|c| c.is_ascii_hexdigit()),
        "Неверная контрольная сумма {name} в SHA256SUMS"
    );
    Ok((name, digest.to_ascii_lowercase()))
}

fn verified(file: &mut fs::File, expected: &str) -> Result<bool> {
    ensure!(
        file.metadata()?.len() <= MAX_DOWNLOAD,
        "Слишком большой архив"
    );
    file.rewind()?;
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    file.rewind()?;
    Ok(format!("{:x}", hash.finalize()) == expected)
}

fn release(cache: &Path, version: &str, id: &str) -> Result<fs::File> {
    let base =
        format!("https://github.com/Proteus-harness/Proteus-desktop/releases/download/v{version}");
    let client: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into();
    let sums = client
        .get(format!("{base}/SHA256SUMS"))
        .call()?
        .into_body()
        .into_with_config()
        .limit(64 * 1024)
        .read_to_string()?;
    let (name, expected) = asset(&sums, version, id)?;
    cached(cache, &name, &expected, || {
        Ok(client
            .get(format!("{base}/{name}"))
            .call()?
            .into_body()
            .into_reader())
    })
}

fn cached<R: Read>(
    cache: &Path,
    name: &str,
    expected: &str,
    fetch: impl FnOnce() -> Result<R>,
) -> Result<fs::File> {
    fs::create_dir_all(cache)?;
    let archive = cache.join(name);
    if let Ok(mut file) = fs::File::open(&archive)
        && verified(&mut file, expected)?
    {
        return Ok(file);
    }
    let mut download = tempfile::NamedTempFile::new_in(cache)?;
    let mut body = fetch()?;
    let len = io::copy(
        &mut body.by_ref().take(MAX_DOWNLOAD + 1),
        download.as_file_mut(),
    )?;
    ensure!(
        len <= MAX_DOWNLOAD && verified(download.as_file_mut(), expected)?,
        "Контрольная сумма архива Proteus не совпала с SHA256SUMS"
    );
    Ok(download.persist(archive)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_entry() -> Entry {
        serde_json::from_value(serde_json::json!({
            "id":"hook-pack","kind":"process_module","title":"Hooks","version":"0.2.0",
            "category":"hook","path":"package",
            "source":{"path":".","build":["do-not-run"],"artifact":"hook-pack.zip"}
        }))
        .unwrap()
    }

    #[test]
    fn only_default_official_modules_use_release_binaries() {
        let mut source = OFFICIAL[0].source();
        assert!(official(&source, &index_entry()));
        source.branch = Some("development".into());
        assert!(!official(&source, &index_entry()));
        assert!(!official(&OFFICIAL[1].source(), &index_entry()));
    }

    #[test]
    fn release_tag_is_independent_of_package_version() {
        let tag = |data: &[u8]| workspace_release(data, semver::Version::new(0, 2, 0));
        let current = b"[workspace.metadata.proteus]\nrelease-version='0.3.1-beta.2'";
        let version = tag(current).unwrap().to_string();
        assert_eq!(version, "0.3.1-beta.2");
        let file = "Proteus-module-hook-pack-0.3.1-beta.2-linux-x86_64.tar.gz";
        let sums = format!("{}  {file}\n", "a".repeat(64));
        assert_eq!(asset(&sums, &version, "hook-pack").unwrap().0, file);
        assert_eq!(tag(b"[workspace]").unwrap().to_string(), "0.2.0");
        for value in ["42", "'not-a-version'", "'0.3.1+local'"] {
            assert!(
                tag(format!("[workspace.metadata.proteus]\nrelease-version={value}").as_bytes())
                    .is_err()
            );
        }
    }

    #[test]
    fn matching_module_takes_priority_over_legacy_archive() {
        let full = "Proteus-0.2.0-linux-x86_64.tar.gz";
        let module = "Proteus-module-hook-pack-0.2.0-linux-x86_64.tar.gz";
        let digest = "a".repeat(64);
        let legacy = format!("{}  {full}\n", "0".repeat(64));
        let select = |list: &str| asset(list, "0.2.0", "hook-pack");
        assert_eq!(select(&legacy).unwrap().0, full);
        assert!(select(&legacy.replace(full, "debug.tar.gz")).is_err());
        let sums = format!("{legacy}{digest}  {module}\n");
        assert_eq!(select(&sums).unwrap(), (module.into(), digest));
        assert!(select(&format!("{legacy}bad  {module}")).is_err());
        assert!(select(&sums.repeat(2)).is_err());
        assert!(asset(&sums, "0.2.1", "hook-pack").is_err());
        assert!(asset(&sums, "0.2.0", "missing").is_err());
    }

    #[test]
    fn module_cache_verifies_downloads_and_rechecks_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let name = "Proteus-module-hook-pack-0.2.0-linux-x86_64.tar.gz";
        let digest = format!("{:x}", Sha256::digest(b"test"));
        let path = temp.path().join(name);
        let get = |bytes: &'static [u8]| cached(temp.path(), name, &digest, || Ok(bytes));
        assert!(get(b"wrong").is_err());
        assert!(!path.exists());
        get(b"test").unwrap();
        let mut hit = cached::<&[u8]>(temp.path(), name, &digest, || panic!("cache miss")).unwrap();
        let mut data = String::new();
        hit.read_to_string(&mut data).unwrap();
        assert_eq!(data, "test");
        fs::write(&path, b"changed").unwrap();
        get(b"test").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"test");
    }

    #[test]
    fn bundle_and_release_select_one_module_with_the_same_files() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bundle");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("share/modules/hook-pack")).unwrap();
        let bin = "bin/proteus-hook-pack-module";
        fs::write(root.join(bin), b"example").unwrap();
        fs::set_permissions(root.join(bin), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join("bin/other"), b"ignore").unwrap();
        let manifest = "share/modules/hook-pack/module.json";
        fs::write(root.join(manifest), r#"{"version":"0.2.0"}"#).unwrap();
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        tar.append_dir_all("Proteus", &root).unwrap();
        let bytes = tar.into_inner().unwrap().finish().unwrap();
        let entry = index_entry();
        let ready = bundled(&root, &entry).unwrap().unwrap();
        let downloaded = Contents::release_module(&bytes[..], &entry.id).unwrap();
        assert!(Contents::release_module(&bytes[..], "missing").is_err());
        for files in [ready, downloaded] {
            assert_eq!(files.text(bin).unwrap(), "example");
            assert!(files.text("bin/other").is_err());
            assert!(files.text(manifest).is_ok());
        }
        let newer = Entry {
            version: "0.2.1".into(),
            ..entry
        };
        assert!(bundled(&root, &newer).unwrap().is_none());
    }
}

#[cfg(test)]
#[test]
#[ignore = "downloads the public Linux 0.2.0 release in an isolated directory"]
fn published_archive_supplies_a_module_without_compiling() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let file = release(temp.path(), "0.2.0", "hook-pack")?;
    let files = Contents::release_module(file, "hook-pack")?;
    let manifest: super::connections::ModuleManifest =
        serde_json::from_str(files.text("share/modules/hook-pack/module.json")?)?;
    assert_eq!(manifest.version, "0.2.0");
    assert_eq!(manifest.command, ["bin/proteus-hook-pack-module"]);
    let root = files.install(temp.path(), "hook-pack", false)?;
    let mut binary = fs::File::open(root.join(&manifest.command[0]))?;
    assert!(verified(&mut binary, &manifest.sha256)?);
    assert!(!root.join("bin/proteus").exists());
    Ok(())
}
