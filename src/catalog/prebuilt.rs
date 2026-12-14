//! Official modules travel inside one Linux release. Reuse the installed
//! bundle first. A different release is downloaded once for all its modules.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Seek},
    path::Path,
    time::Duration,
};

use super::{
    Locations, Source, local_backend, module_root,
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

pub fn prepare(locations: &Locations, entry: &Entry) -> Result<Contents> {
    ensure!(schema::slug(&entry.id), "Неверный id модуля");
    let version = semver::Version::parse(&entry.version).context("Неверная версия поставки")?;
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
    let cache = locations.cache.join("releases");
    let file = release(&cache, &version.to_string())
        .with_context(|| format!("Не удалось получить готовую поставку {version}. Обновите источники или скачайте исходники из карточки."))?;
    Contents::release_module(file, &entry.id)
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

fn checksum(text: &str, name: &str) -> Result<String> {
    text.lines()
        .find_map(|line| {
            let (digest, file) = line.split_once("  ")?;
            (file == name && digest.len() == 64 && digest.bytes().all(|ch| ch.is_ascii_hexdigit()))
                .then(|| digest.to_ascii_lowercase())
        })
        .context("В SHA256SUMS нет нужного архива")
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

fn release(cache: &Path, version: &str) -> Result<fs::File> {
    let name = format!("Proteus-{version}-linux-x86_64.tar.gz");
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
    let expected = checksum(&sums, &name)?;
    fs::create_dir_all(cache)?;
    let archive = cache.join(&name);
    if let Ok(mut file) = fs::File::open(&archive)
        && verified(&mut file, &expected)?
    {
        return Ok(file);
    }
    let mut download = tempfile::NamedTempFile::new_in(cache)?;
    let mut body = client
        .get(format!("{base}/{name}"))
        .call()?
        .into_body()
        .into_reader();
    let len = io::copy(
        &mut body.by_ref().take(MAX_DOWNLOAD + 1),
        download.as_file_mut(),
    )?;
    ensure!(
        len <= MAX_DOWNLOAD && verified(download.as_file_mut(), &expected)?,
        "Контрольная сумма архива Proteus не совпала с SHA256SUMS"
    );
    Ok(download.persist(archive)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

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
    fn checksum_is_for_the_exact_archive_and_cache_bytes() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"test").unwrap();
        let digest = format!("{:x}", Sha256::digest(b"test"));
        let list = format!("{}  debug.tar.gz\n{digest}  linux.tar.gz\n", "0".repeat(64));
        assert!(checksum(&list, "unknown").is_err());
        assert!(verified(&mut file, &checksum(&list, "linux.tar.gz").unwrap()).unwrap());
        file.write_all(b"changed").unwrap();
        assert!(!verified(&mut file, &digest).unwrap());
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
    let file = release(temp.path(), "0.2.0")?;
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
