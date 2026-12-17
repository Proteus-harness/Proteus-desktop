//! Local package files shared by client extensions, git catalogs and ZIP
//! imports. No manifest semantics here: each consumer validates its format.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    io::{BufReader, Read, Seek},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_FILES: usize = 4096;

struct File {
    content: Vec<u8>,
    mode: Option<u32>,
}
pub struct Contents(BTreeMap<PathBuf, File>);

#[derive(Default)]
struct PackageReader {
    files: BTreeMap<PathBuf, File>,
    bytes: u64,
}

impl PackageReader {
    /// The same budget applies to archives, local folders and bundled workers.
    /// Bound the read too: a local file can change after we inspect its metadata.
    fn add(
        &mut self,
        path: PathBuf,
        mode: Option<u32>,
        size: u64,
        source: impl Read,
    ) -> Result<()> {
        ensure!(
            self.files.len() < MAX_FILES && size <= MAX_BYTES - self.bytes,
            "Слишком большой пакет: не более {MAX_FILES} файлов и 128 МиБ"
        );
        let Entry::Vacant(slot) = self.files.entry(path) else {
            bail!("Повтор пути файла в пакете");
        };
        // Reserve only after checking the shared budget; do not round a
        // decompressed worker up to the next power of two.
        let mut content = Vec::new();
        content.try_reserve_exact(size as usize)?;
        source.take(size + 1).read_to_end(&mut content)?;
        ensure!(
            content.len() as u64 == size,
            "Неверный размер файла: {}",
            slot.key().display()
        );
        slot.insert(File { content, mode });
        self.bytes += size;
        Ok(())
    }

    fn local(&mut self, relative: PathBuf, path: &Path, metadata: std::fs::Metadata) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        self.add(
            relative,
            Some(metadata.permissions().mode()),
            metadata.len(),
            std::fs::File::open(path)?,
        )
    }

    fn collect(&mut self, root: &Path, parent: &Path) -> Result<()> {
        for entry in std::fs::read_dir(root.join(parent))? {
            let entry = entry?;
            ensure!(
                entry.file_name() != ".git",
                "Метаданные .git не входят в пакет"
            );
            let relative = parent.join(entry.file_name());
            let metadata = std::fs::symlink_metadata(entry.path())?;
            ensure!(
                !metadata.is_symlink(),
                "Ссылки в пакетах не поддерживаются: {}",
                relative.display()
            );
            if metadata.is_dir() {
                self.collect(root, &relative)?;
                continue;
            }
            ensure!(metadata.is_file(), "Ожидался обычный файл");
            self.local(relative, &entry.path(), metadata)?;
        }
        Ok(())
    }
}

impl Contents {
    pub fn zip(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let before = file.metadata()?;
        ensure!(before.len() <= 64 * 1024 * 1024, "ZIP превышает 64 МиБ");
        let contents = Self::read_zip(BufReader::new(&file))?;
        let after = file.metadata()?;
        ensure!(
            after.len() == before.len() && after.modified()? == before.modified()?,
            "ZIP изменился во время чтения"
        );
        Ok(contents)
    }

    #[cfg(test)]
    pub fn zip_bytes(bytes: &[u8]) -> Result<Self> {
        Self::read_zip(std::io::Cursor::new(bytes))
    }

    fn read_zip(source: impl Read + Seek) -> Result<Self> {
        let mut archive = zip::ZipArchive::new(source).context("Не удалось прочитать ZIP")?;
        ensure!(
            archive.len() <= MAX_FILES,
            "В ZIP больше {MAX_FILES} записей"
        );
        let mut contents = PackageReader::default();
        for ix in 0..archive.len() {
            let entry = archive.by_index(ix)?;
            let path = relative(entry.name())?;
            let mode = entry.unix_mode();
            ensure!(
                mode.is_none_or(|mode| mode & 0o170000 != 0o120000),
                "Ссылки в ZIP не поддерживаются"
            );
            if entry.is_dir() {
                continue;
            }
            contents.add(path, mode, entry.size(), entry)?;
        }
        Ok(Self(contents.files))
    }

    /// Read only one native package; never walk the bundle's other binaries.
    pub(crate) fn bundled_module(root: &Path, id: &str) -> Result<Self> {
        let binary = PathBuf::from(format!("bin/proteus-{id}-module"));
        let path = root.join(&binary);
        let metadata = std::fs::symlink_metadata(&path)?;
        ensure!(metadata.is_file(), "Неверный файл модуля");
        let mut contents = PackageReader::default();
        contents.local(binary, &path, metadata)?;
        contents.collect(root, &Path::new("share/modules").join(id))?;
        Ok(Self(contents.files))
    }

    /// Stream only the selected files out of the verified archive, without
    /// extracting unrelated programs or following archive links.
    pub(crate) fn release_module(reader: impl Read, id: &str) -> Result<Self> {
        let binary = PathBuf::from(format!("bin/proteus-{id}-module"));
        let directory = Path::new("share/modules").join(id);
        let stream = flate2::read::GzDecoder::new(reader).take(2 * 1024 * 1024 * 1024);
        let mut archive = tar::Archive::new(stream);
        let mut contents = PackageReader::default();
        for item in archive.entries()? {
            let item = item?;
            if item.header().entry_type().is_dir() {
                continue;
            }
            let path = item.path()?;
            let Ok(path) = path.strip_prefix("Proteus") else {
                continue;
            };
            if path != binary && !path.starts_with(&directory) {
                continue;
            }
            let path = relative(path.to_str().context("Путь модуля не в UTF-8")?)?;
            ensure!(
                item.header().entry_type().is_file(),
                "Ожидался обычный файл модуля"
            );
            let mode = Some(item.header().mode()?);
            contents.add(path, mode, item.size(), item)?;
        }
        ensure!(
            contents.files.contains_key(&binary)
                && contents.files.contains_key(&directory.join("module.json")),
            "В поставке нет модуля {id}"
        );
        Ok(Self(contents.files))
    }

    pub fn folder(path: &Path) -> Result<Self> {
        let mut contents = PackageReader::default();
        contents.collect(path, Path::new(""))?;
        Ok(Self(contents.files))
    }

    pub fn text(&self, name: &str) -> Result<&str> {
        let file = self
            .0
            .get(Path::new(name))
            .with_context(|| format!("В корне пакета нужен {name}"))?;
        std::str::from_utf8(&file.content).with_context(|| format!("{name} не в UTF-8"))
    }

    /// Validated contents are written to a hidden sibling before publication.
    pub fn install(&self, root: &Path, id: &str, replace: bool) -> Result<PathBuf> {
        self.install_checked(root, id, replace, |_| Ok(()))
    }

    /// Check the complete staged package before touching an existing installation.
    /// Its directory has the final id so normal on-disk validators can be reused.
    pub fn install_checked(
        &self,
        root: &Path,
        id: &str,
        replace: bool,
        validate: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        ensure!(
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
            "Неверное имя папки пакета"
        );
        let destination = root.join(id);
        ensure!(
            replace || !destination.exists(),
            "Папка уже существует: {}",
            destination.display()
        );
        std::fs::create_dir_all(root)?;
        let temporary = root.join(format!(".install-{}", uuid::Uuid::new_v4()));
        let result = (|| {
            std::fs::create_dir(&temporary)?;
            let staged = temporary.join(id);
            std::fs::create_dir(&staged)?;
            for (path, file) in &self.0 {
                let target = staged.join(path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, &file.content)?;
                if let Some(mode) = file.mode {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(
                        target,
                        std::fs::Permissions::from_mode(mode & 0o755 | 0o600),
                    )?;
                }
            }
            validate(&staged)?;
            publish(&staged, &destination, replace)?;
            Ok(destination)
        })();
        // On success publication moved the child; on failure discard only staging.
        let _ = std::fs::remove_dir_all(temporary);
        result
    }
}

fn relative(name: &str) -> Result<PathBuf> {
    let mut path = PathBuf::new();
    for part in Path::new(name).components() {
        match part {
            Component::Normal(name) if name != ".git" => path.push(name),
            Component::CurDir => {}
            _ => bail!("Путь выходит за пределы пакета: {name}"),
        }
    }
    ensure!(!path.as_os_str().is_empty(), "Пустой путь в ZIP");
    Ok(path)
}

static CHANGES: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn try_change_guard() -> Result<Option<std::sync::MutexGuard<'static, ()>>> {
    match CHANGES.try_lock() {
        Ok(guard) => Ok(Some(guard)),
        Err(std::sync::TryLockError::WouldBlock) => Ok(None),
        Err(std::sync::TryLockError::Poisoned(_)) => {
            anyhow::bail!("Предыдущая операция с пакетом прервана")
        }
    }
}

/// Package workers may run for different windows. Serialize publication and
/// removal so a failed replacement cannot restore over another operation.
pub(crate) fn change_guard() -> Result<std::sync::MutexGuard<'static, ()>> {
    CHANGES
        .lock()
        .map_err(|_| anyhow::anyhow!("Предыдущая операция с пакетом прервана"))
}

pub fn publish(temporary: &Path, destination: &Path, replace: bool) -> Result<()> {
    let _guard = change_guard()?;
    let backup = destination.with_file_name(format!(".previous-{}", uuid::Uuid::new_v4()));
    let exists = destination.exists();
    ensure!(
        !exists || replace,
        "Папка уже существует: {}",
        destination.display()
    );
    if exists {
        std::fs::rename(destination, &backup)?;
    }
    if let Err(error) = std::fs::rename(temporary, destination) {
        if exists {
            let _ = std::fs::rename(&backup, destination);
        }
        return Err(error.into());
    }
    if exists {
        let _ = std::fs::remove_dir_all(backup);
    }
    Ok(())
}

#[test]
fn changed_package_entry_is_bounded_and_not_committed() -> Result<()> {
    let mut reader = PackageReader::default();
    let mut grown = std::io::Cursor::new(b"abcdef");
    assert!(reader.add("file".into(), None, 3, &mut grown).is_err());
    assert_eq!(grown.position(), 4);
    assert!(reader.add("file".into(), None, 3, &b"ab"[..]).is_err());
    reader.add("file".into(), None, 3, &b"abc"[..])?;
    assert_eq!(reader.bytes, 3);
    assert_eq!(reader.files[Path::new("file")].content, b"abc");
    Ok(())
}
