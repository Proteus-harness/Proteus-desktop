//! User packages keep a stable catalogue path and a separate physical directory
//! for each installed version. A child leases its physical directory until exit.

use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::{DirBuilderExt, OpenOptionsExt, symlink},
    },
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, ensure};
use uuid::Uuid;

use super::manifest::{self, Installed};
use crate::packages::Contents;

const PREFIX: &str = ".proteus-extension-version-";
const LEASE: &str = ".lease";

/// A directory lock avoids leaving extra files in the public catalogue.
/// Install, remove and launch all participate, even from another Desktop.
pub(super) fn lock_root(root: &Path) -> Result<File> {
    let lock = File::open(root)?;
    lock.lock()?;
    Ok(lock)
}

pub(super) fn publish(
    root: &Path,
    id: &str,
    files: &Contents,
    replace: bool,
    validate: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let current = root.join(id);
    let exists = match current.symlink_metadata() {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    ensure!(
        replace || !exists,
        "Папка уже существует: {}",
        current.display()
    );

    let generation = new_generation(root)?;
    let result = (|| {
        files.install_checked(&generation, id, false, validate)?;
        let selector = generation.join(".select");
        symlink(
            Path::new(generation.file_name().unwrap()).join(id),
            &selector,
        )?;
        let _guard = crate::packages::change_guard()?;
        if exists && current.symlink_metadata()?.is_dir() {
            // Linux exchanges the legacy directory and the new selector in one
            // rename. Readers opening the catalogue never see a missing path.
            exchange(&selector, &current)?;
            let _ = fs::remove_dir_all(selector);
        } else {
            fs::rename(selector, &current)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(generation);
    }
    collect(root);
    result
}

fn exchange(first: &Path, second: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt as _};

    let first = CString::new(first.as_os_str().as_bytes())?;
    let second = CString::new(second.as_os_str().as_bytes())?;
    // SAFETY: both arguments are valid C paths. They reside on the same
    // filesystem because staging is a child of the installation root.
    let status = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            first.as_ptr(),
            libc::AT_FDCWD,
            second.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn new_generation(root: &Path) -> Result<PathBuf> {
    let path = root.join(format!("{PREFIX}{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path.join(LEASE))
    {
        Ok(_) => Ok(path),
        Err(error) => {
            let _ = fs::remove_dir(&path);
            Err(error.into())
        }
    }
}

fn is_generation(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix(PREFIX))
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

/// Only selectors created by this installer select a managed generation.
pub(super) fn selected(root: &Path, current: &Path) -> Option<PathBuf> {
    let link = current.read_link().ok()?;
    let mut parts = link.components();
    let Component::Normal(generation) = parts.next()? else {
        return None;
    };
    if !is_generation(generation)
        || parts.next() != current.file_name().map(Component::Normal)
        || parts.next().is_some()
    {
        return None;
    }
    let generation = root.join(generation);
    if generation.symlink_metadata().ok()?.is_dir() {
        Some(generation)
    } else {
        None
    }
}

fn lease(generation: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(generation.join(LEASE))
}

/// Try another open description. An inherited shared file lock survives a
/// client crash, and Linux only releases it when the last owner exits.
fn collect_generation(generation: &Path) {
    match lease(generation) {
        Ok(file) if file.try_lock().is_ok() => {
            let _ = fs::remove_dir_all(generation);
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // Interrupted after mkdir and before creating the lease.
            let _ = fs::remove_dir_all(generation);
        }
        _ => {}
    }
}

/// Runs with the root locked, so an interrupted installation can be collected
/// without mistaking a concurrent publisher for an orphan.
pub(super) fn collect(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut generations = Vec::new();
    let mut retained = std::collections::HashSet::new();
    for entry in entries.flatten() {
        let Ok(ty) = entry.file_type() else { continue };
        if ty.is_dir() && is_generation(&entry.file_name()) {
            generations.push(entry.path());
        } else if ty.is_symlink()
            && let Some(target) = selected(root, &entry.path())
        {
            retained.insert(target);
        }
    }
    for generation in generations {
        if !retained.contains(&generation) {
            collect_generation(&generation);
        }
    }
}

pub(super) struct PinnedPackage {
    root: PathBuf,
    generation: PathBuf,
    pub(super) dir: PathBuf,
    lease: Option<File>,
}

impl PinnedPackage {
    pub(super) fn open(root: &Path, extension: &Installed) -> Result<Self> {
        let root = root.canonicalize()?;
        let _lock = lock_root(&root)?;
        let current = root.join(extension.id());
        // Use the same logical path as discovery when calculating the revision.
        ensure!(
            manifest::load(&current)? == extension.manifest
                && manifest::revision(&extension.dir) == extension.revision,
            "Установка расширения изменилась во время запуска"
        );
        collect(&root);
        let installed = selected(&root, &current);
        let generation = match &installed {
            Some(generation) => generation.clone(),
            None => new_generation(&root)?,
        };
        let dir = generation.join(extension.id());
        let result = (|| {
            if installed.is_none() {
                // Old installations have no physical version to lease. Keep a
                // private copy for this process until the package is reinstalled.
                let source = current.canonicalize()?;
                copy_legacy(&source, &dir, &source, &dir)?;
            }
            let lease = lease(&generation)?;
            lease.lock_shared()?;
            Ok(lease)
        })();
        match result {
            Ok(lease) => Ok(Self {
                root,
                generation,
                dir,
                lease: Some(lease),
            }),
            Err(error) => {
                if installed.is_none() {
                    let _ = fs::remove_dir_all(generation);
                }
                Err(error)
            }
        }
    }

    pub(super) fn lease_fd(&self) -> RawFd {
        self.lease.as_ref().unwrap().as_raw_fd()
    }
}

impl Drop for PinnedPackage {
    fn drop(&mut self) {
        drop(self.lease.take());
        if let Ok(_lock) = lock_root(&self.root) {
            let current = self.root.join(self.dir.file_name().unwrap());
            if selected(&self.root, &current).as_ref() != Some(&self.generation) {
                collect_generation(&self.generation);
            }
        }
    }
}

fn copy_legacy(source: &Path, target: &Path, original: &Path, version: &Path) -> Result<()> {
    fs::create_dir(target)?;
    for entry in source.read_dir()? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let path = entry.path();
        let out = target.join(entry.file_name());
        if ty.is_dir() {
            copy_legacy(&path, &out, original, version)?;
        } else if ty.is_file() {
            fs::copy(&path, &out)?;
        } else if ty.is_symlink() {
            let link = path.read_link()?;
            // Preserve packaged links and external references after the move.
            let absolute = source.join(link);
            let resolved = absolute.canonicalize().unwrap_or(absolute);
            let target = resolved
                .strip_prefix(original)
                .map(|relative| version.join(relative))
                .unwrap_or(resolved);
            symlink(target, &out)?;
        } else {
            anyhow::bail!("Ожидался обычный файл расширения: {}", path.display());
        }
    }
    Ok(())
}
