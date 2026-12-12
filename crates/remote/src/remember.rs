//! Durable trust is local to one profile and project. Keep it out of exported
//! preferences and never save a pairing ticket, Core URL, token, or transcript.
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use iroh::{EndpointId, SecretKey};
use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use super::access::{DEVICE_LIMIT, valid_name};

const MAX_BYTES: u64 = 16 * 1024;
const FORMAT: u8 = 1;
const FLAGS: i32 = (OFlags::NOFOLLOW.bits() | OFlags::NONBLOCK.bits()) as i32;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    binding: String,
    host: SecretKey,
    phones: BTreeMap<EndpointId, String>,
}

/// A single writer owns the private state until the window group shuts down.
/// No registry or key is written just by checking for a saved connection.
pub struct TrustedDevices {
    _lease: File,
    path: PathBuf,
    record: Record,
}

fn check(metadata: &fs::Metadata, directory: bool) -> io::Result<()> {
    let kind = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file() && metadata.nlink() == 1
    };
    if !kind
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

impl TrustedDevices {
    /// Called on a background worker. Absence during startup is intentionally
    /// silent. Reopening never creates an identity for an empty scope.
    pub fn open(directory: &Path, scope: &[u8], restore_only: bool) -> io::Result<Option<Self>> {
        if !directory.is_absolute() || scope.is_empty() {
            return Err(invalid());
        }
        let binding = format!("{:x}", Sha256::digest(scope));
        let path = directory.join(format!("{binding}.json"));
        if restore_only {
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
                Ok(metadata) => check(&metadata, false)?,
            }
        }
        if !restore_only {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(directory)?;
        }
        check(&fs::symlink_metadata(directory)?, true)?;
        let lease = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(FLAGS)
            .open(directory.join(format!("{binding}.lock")))?;
        check(&lease.metadata()?, false)?;
        lease.try_lock()?;
        let saved = OpenOptions::new()
            .read(true)
            .custom_flags(FLAGS)
            .open(&path);
        let record = match saved {
            Ok(file) => {
                check(&file.metadata()?, false)?;
                let mut data = Zeroizing::new(Vec::new());
                file.take(MAX_BYTES + 1).read_to_end(&mut data)?;
                if data.len() > MAX_BYTES as usize {
                    return Err(invalid());
                }
                let loaded: Record = serde_json::from_slice(&data).map_err(|_| invalid())?;
                if loaded.version != FORMAT
                    || loaded.binding != binding
                    || !(1..=DEVICE_LIMIT).contains(&loaded.phones.len())
                    || loaded
                        .phones
                        .iter()
                        .any(|(id, name)| *id == loaded.host.public() || !valid_name(name))
                {
                    return Err(invalid());
                }
                loaded
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if restore_only {
                    return Ok(None);
                }
                let mut key = Zeroizing::new([0u8; 32]);
                getrandom::fill(key.as_mut())
                    .map_err(|_| io::Error::other("randomness unavailable"))?;
                Record {
                    version: FORMAT,
                    binding,
                    host: SecretKey::from_bytes(&key),
                    phones: BTreeMap::new(),
                }
            }
            Err(error) => return Err(error),
        };
        Ok(Some(Self {
            _lease: lease,
            path,
            record,
        }))
    }

    pub(super) fn identity(&self) -> SecretKey {
        self.record.host.clone()
    }
    pub(super) fn phones(&self) -> &BTreeMap<EndpointId, String> {
        &self.record.phones
    }

    /// Recheck the one-use invitation immediately before publication. The
    /// callback never runs during a file write, a sync or a rename.
    pub(super) fn enroll(
        &mut self,
        peer: EndpointId,
        name: String,
        admit: impl FnOnce() -> bool,
    ) -> io::Result<bool> {
        if !valid_name(&name) || peer == self.record.host.public() {
            return Err(invalid());
        }
        let mut next = self.record.phones.clone();
        next.insert(peer, name);
        self.replace(next, admit)
    }

    pub(super) fn revoke(&mut self, peer: EndpointId) -> io::Result<()> {
        let mut next = self.record.phones.clone();
        next.remove(&peer);
        self.replace(next, || true).map(drop)
    }

    pub(super) fn clear(&mut self) -> io::Result<()> {
        self.replace(BTreeMap::new(), || true).map(drop)
    }

    fn replace(
        &mut self,
        phones: BTreeMap<EndpointId, String>,
        admit: impl FnOnce() -> bool,
    ) -> io::Result<bool> {
        if phones.len() > DEVICE_LIMIT {
            return Err(invalid());
        }
        let directory = self.path.parent().ok_or_else(invalid)?;
        check(&fs::symlink_metadata(directory)?, true)?;
        let dir = File::open(directory)?;
        let next = Record {
            version: FORMAT,
            binding: self.record.binding.clone(),
            host: self.identity(),
            phones,
        };
        if !self.publish(&next, directory, admit)? {
            return Ok(false);
        }
        if let Err(error) = dir.sync_all() {
            // The replacement was already visible. Attempt to restore the
            // previous grant set, and never confirm an ambiguous write.
            self.publish(&self.record, directory, || true)?;
            dir.sync_all()?;
            return Err(error);
        }
        self.record = next;
        Ok(true)
    }

    fn publish(
        &self,
        record: &Record,
        directory: &Path,
        admit: impl FnOnce() -> bool,
    ) -> io::Result<bool> {
        if record.phones.is_empty() {
            if !admit() {
                return Ok(false);
            }
            match fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        } else {
            let mut tmp = NamedTempFile::new_in(directory)?;
            check(&tmp.as_file().metadata()?, false)?;
            serde_json::to_writer(&mut tmp, record).map_err(|_| invalid())?;
            tmp.as_file().sync_all()?;
            if !admit() {
                return Ok(false);
            }
            tmp.persist(&self.path).map_err(|error| error.error)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn peer(n: u8) -> EndpointId {
        SecretKey::from_bytes(&[n; 32]).public()
    }

    #[test]
    fn enrolled_peers_survive_and_removing_the_last_one_forgets_the_host() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("trust");
        let open = |restore| TrustedDevices::open(&dir, b"one", restore);
        assert!(open(true).unwrap().is_none());
        assert!(!dir.exists());
        let mut vault = open(false).unwrap().unwrap();
        let path = vault.path.clone();
        let original = vault.identity().public();
        assert!(!path.exists());
        assert!(vault.enroll(peer(1), "Phone".into(), || true).unwrap());
        assert!(open(false).is_err());
        assert!(TrustedDevices::open(&dir, b"two", true).unwrap().is_none());
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        assert!(vault.enroll(peer(2), "Tablet".into(), || true).unwrap());
        vault.revoke(peer(1)).unwrap();
        drop(vault);
        let mut vault = open(true).unwrap().unwrap();
        assert_eq!(vault.identity().public(), original);
        assert_eq!(vault.phones().len(), 1);
        assert_eq!(vault.phones()[&peer(2)], "Tablet");
        vault.clear().unwrap();
        assert!(!path.exists());
        drop(vault);
        assert!(open(true).unwrap().is_none());
        assert_ne!(open(false).unwrap().unwrap().identity().public(), original);
    }

    #[test]
    fn v1_record_keeps_its_host_and_old_phone_when_an_enrollment_is_cancelled_or_committed() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("trust");
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let host = SecretKey::from_bytes(&[23; 32]);
        let binding = format!("{:x}", Sha256::digest(b"existing"));
        let path = dir.join(format!("{binding}.json"));
        // Write the previous release's layout without using the new publisher.
        let saved = serde_json::to_vec(&serde_json::json!({
            "version": 1, "binding": binding, "host": host,
            "phones": { (peer(1).to_string()): "First" }
        }))
        .unwrap();
        fs::write(&path, &saved).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let load = || {
            TrustedDevices::open(&dir, b"existing", true)
                .unwrap()
                .unwrap()
        };
        let mut vault = load();
        let count = fs::read_dir(&dir).unwrap().count();
        assert!(!vault.enroll(peer(2), "New".into(), || false).unwrap());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), count);
        assert_eq!(fs::read(&path).unwrap(), saved);
        assert_eq!(vault.phones().len(), 1);
        assert!(vault.enroll(peer(2), "New".into(), || true).unwrap());
        drop(vault);
        let reopened = load();
        assert_eq!(reopened.identity().public(), host.public());
        assert_eq!(reopened.phones()[&peer(1)], "First");
        assert_eq!(reopened.phones()[&peer(2)], "New");
    }

    #[test]
    fn refuse_foreign_scope_broad_modes_links_and_malformed_data_without_replacement() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("trust");
        let mut vault = TrustedDevices::open(&dir, b"one", false).unwrap().unwrap();
        assert!(vault.enroll(peer(3), "test".into(), || true).unwrap());
        let path = vault.path.clone();
        let wrong = TrustedDevices::open(&dir, b"two", false)
            .unwrap()
            .unwrap()
            .path;
        drop(vault);
        fs::copy(&path, &wrong).unwrap();
        assert!(TrustedDevices::open(&dir, b"two", true).is_err());
        let open = || TrustedDevices::open(&dir, b"one", true);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(open().is_err());
        fs::remove_file(&path).unwrap();
        symlink(&wrong, &path).unwrap();
        assert!(open().is_err());
        fs::remove_file(&wrong).unwrap();
        assert!(open().is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"invalid").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(open().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
    }
}
