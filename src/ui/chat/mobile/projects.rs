//! Local, one-level project picker. Only a directory advertised by this service
//! can be opened. Unlike chat projects, explored folders expire from a small
//! cache and never become independent roots just because a phone inspected them.
use super::{Chats, folder};
use proteus_remote::{Error, Folder, Folders};
use rustix::{
    fd::OwnedFd,
    fs::{self, CWD, Dir, FileType, Mode, OFlags, ResolveFlags},
};
use std::{
    collections::{HashSet, VecDeque},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

const MAX_FOLDERS: usize = 256;
const MAX_SCANNED: usize = 8192;
const MAX_CACHED: usize = 2048;
const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::RDONLY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Default)]
pub(super) struct Browser {
    recent: VecDeque<Visited>,
}

struct Visited {
    folder: Selected,
    identity: (u64, u64),
}

#[derive(Clone)]
struct Selected {
    id: Uuid,
    path: PathBuf,
    source: Arc<Path>,
}

// Reject links in every component, including ancestors replaced after a listing.
// Enumeration then uses this handle, never a second lookup of the parent path.
fn directory(path: &Path) -> Result<OwnedFd, Error> {
    if !path.is_absolute() {
        return Err(Error::NotFound);
    }
    fs::openat2(
        CWD,
        path,
        DIRECTORY,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| Error::NotFound)
}

fn visible(path: &Path, home: &Path) -> bool {
    path.is_absolute()
        && !home.starts_with(path)
        && path.components().all(|part| match part {
            Component::RootDir => true,
            Component::Normal(name) => name.to_str().is_some_and(visible_name),
            _ => false,
        })
}

fn visible_name(name: &str) -> bool {
    !name.starts_with('.') && !name.chars().any(char::is_control)
}

impl Browser {
    fn remember(
        &mut self,
        chats: &Chats,
        path: PathBuf,
        source: Arc<Path>,
        stat: &fs::Stat,
    ) -> Folder {
        let name = folder(&path);
        if let Some(&id) = chats.catalog.lock().unwrap().projects.get(&path) {
            return Folder { id, name };
        }
        let identity = (stat.st_dev, stat.st_ino);
        let id = self
            .recent
            .iter()
            .position(|item| item.folder.path == path)
            .and_then(|index| self.recent.remove(index))
            .filter(|item| item.identity == identity)
            .map_or_else(Uuid::new_v4, |item| item.folder.id);
        if self.recent.len() == MAX_CACHED {
            self.recent.pop_front();
        }
        self.recent.push_back(Visited {
            folder: Selected { id, path, source },
            identity,
        });
        Folder { id, name }
    }

    fn roots(&mut self, chats: &Chats, home: &Path) -> Folders {
        let mut result = Folders {
            current: None,
            folders: vec![],
            truncated: false,
        };
        // Copy only a bounded set. No filesystem work holds up chat resolution.
        let mut sources = vec![chats.project.clone()];
        {
            let catalog = chats.catalog.lock().unwrap();
            sources.extend(
                catalog
                    .projects
                    .keys()
                    .filter(|p| **p != chats.project)
                    .take(MAX_FOLDERS / 2)
                    .cloned(),
            );
        }
        let mut seen = HashSet::<PathBuf>::new();
        for (index, project) in sources.into_iter().enumerate() {
            if index == MAX_FOLDERS / 2 {
                result.truncated = true;
                break;
            }
            let source: Arc<Path> = project.into();
            for path in source.ancestors().take(2) {
                if !visible(path, home) {
                    break;
                }
                if seen.contains(path) {
                    continue;
                }
                let Ok(fd) = directory(path) else { break };
                let Ok(stat) = fs::fstat(fd) else { break };
                // Only infer a private container, never /tmp or a drive root.
                if path != source.as_ref()
                    && (path.components().count() < 3
                        || stat.st_uid != rustix::process::geteuid().as_raw()
                        || stat.st_mode & 0o022 != 0)
                {
                    continue;
                }
                seen.insert(path.to_owned());
                result
                    .folders
                    .push(self.remember(chats, path.to_owned(), source.clone(), &stat));
            }
        }
        result
    }

    fn children(
        &mut self,
        chats: &Chats,
        parent: Selected,
        fd: OwnedFd,
        home: &Path,
    ) -> Result<Folders, Error> {
        let current = Folder {
            id: parent.id,
            name: folder(&parent.path),
        };
        let mut result = Folders {
            current: Some(current),
            folders: vec![],
            truncated: false,
        };
        let entries = Dir::read_from(&fd).map_err(|_| Error::NotFound)?;
        for (index, entry) in entries.enumerate() {
            if index == MAX_SCANNED {
                result.truncated = true;
                break;
            }
            let entry = entry.map_err(|_| Error::NotFound)?;
            if !matches!(entry.file_type(), FileType::Directory | FileType::Unknown) {
                continue;
            }
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if !visible_name(name) {
                continue;
            }
            let path = parent.path.join(name);
            if home.starts_with(&path) {
                continue;
            }
            let Ok(child) = fs::openat(&fd, name, DIRECTORY, Mode::empty()) else {
                continue;
            };
            let Ok(stat) = fs::fstat(child) else { continue };
            if result.folders.len() == MAX_FOLDERS {
                result.truncated = true;
                break;
            }
            result
                .folders
                .push(self.remember(chats, path, parent.source.clone(), &stat));
        }
        Ok(result)
    }
}

impl Chats {
    fn open_folder(&self, id: Uuid) -> Result<(Selected, OwnedFd), Error> {
        let known = self.catalog.lock().unwrap().workspace(id);
        if let Ok(path) = known {
            let fd = directory(&path)?;
            return Ok((
                Selected {
                    id,
                    source: Arc::from(path.as_path()),
                    path,
                },
                fd,
            ));
        }
        let (item, identity) = {
            let mut browser = self.browser.lock().unwrap();
            let index = browser
                .recent
                .iter()
                .position(|item| item.folder.id == id)
                .ok_or(Error::NotFound)?;
            let entry = browser.recent.remove(index).unwrap();
            let result = (entry.folder.clone(), entry.identity);
            browser.recent.push_back(entry);
            result
        };
        if item.source.as_ref() != self.project
            && !self
                .catalog
                .lock()
                .unwrap()
                .projects
                .contains_key(item.source.as_ref())
        {
            return Err(Error::NotFound);
        }
        let fd = directory(&item.path)?;
        let stat = fs::fstat(&fd).map_err(|_| Error::NotFound)?;
        if (stat.st_dev, stat.st_ino) != identity {
            return Err(Error::NotFound);
        }
        Ok((item, fd))
    }

    pub(super) fn browse(&self, parent: Option<Uuid>) -> Result<Folders, Error> {
        if !self.local_files {
            return Err(Error::Unsupported);
        }
        let home = std::env::home_dir().ok_or(Error::Unsupported)?;
        let mut page = if let Some(id) = parent {
            let (item, fd) = self.open_folder(id)?;
            if !visible(&item.path, &home) {
                return Err(Error::NotFound);
            }
            self.browser
                .lock()
                .unwrap()
                .children(self, item, fd, &home)?
        } else {
            self.browser.lock().unwrap().roots(self, &home)
        };
        page.folders.sort_by_cached_key(|f| f.name.to_lowercase());
        Ok(page)
    }

    pub(super) fn select_project(&self, id: Uuid) -> Result<PathBuf, Error> {
        // Explicit projects retain their existing scope even if they are not
        // suitable for browsing, e.g. a hidden workspace or an attached Core.
        if !self.local_files {
            return self.catalog.lock().unwrap().workspace(id);
        }
        self.open_folder(id).map(|(item, _)| item.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Api;
    use proteus_remote::Backend;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    fn chats(project: &Path, local: bool) -> Chats {
        Chats::new(
            Api::new("http://127.0.0.1:1", "synthetic"),
            project.to_owned(),
            async_channel::bounded(1).0,
            local,
            [1; 32],
        )
    }

    fn container() -> tempfile::TempDir {
        let root = tempfile::Builder::new()
            .prefix("proteus-projects-")
            .tempdir()
            .unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        root
    }

    fn id(page: &Folders, name: &str) -> Uuid {
        page.folders
            .iter()
            .find(|folder| folder.name == name)
            .unwrap()
            .id
    }

    #[test]
    fn only_local_advertised_folders_are_selectable_one_level_at_a_time() {
        let root = container();
        let project = root.path().join("start");
        let sibling = root.path().join("сосед");
        fs::create_dir(&project).unwrap();
        fs::create_dir_all(sibling.join("nested")).unwrap();
        fs::create_dir(root.path().join(".private")).unwrap();
        fs::write(root.path().join("file"), "text").unwrap();
        symlink(&project, root.path().join("link")).unwrap();

        let desktop = chats(&project, true);
        let known = desktop.catalog.lock().unwrap().identify(&project);
        let page = desktop.folders(None).unwrap();
        assert!(page.current.is_none() && !page.truncated);
        assert_eq!(page.folders.len(), 2);
        assert_eq!(id(&page, "start"), known);
        let parent = id(&page, &folder(root.path()));
        let peers = desktop.folders(Some(parent)).unwrap();
        assert_eq!(peers.current.as_ref().unwrap().id, parent);
        assert_eq!(peers.folders.len(), 2);
        let other = id(&peers, "сосед");
        assert_eq!(desktop.select_project(other).unwrap(), sibling);
        let nested = desktop.folders(Some(other)).unwrap();
        let child = id(&nested, "nested");
        assert_eq!(
            desktop.select_project(child).unwrap(),
            sibling.join("nested")
        );
        assert_eq!(desktop.select_project(known).unwrap(), project);
        assert_eq!(
            chats(&project, true).select_project(child),
            Err(Error::NotFound)
        );

        let remote = chats(&project, false);
        assert!(!remote.supports_folders());
        assert!(matches!(remote.folders(None), Err(Error::Unsupported)));
        assert_eq!(remote.select_project(child), Err(Error::NotFound));
        let existing = remote.catalog.lock().unwrap().identify(&project);
        assert_eq!(remote.select_project(existing).unwrap(), project);

        // A path that is no longer the advertised directory is not reopened.
        let original = root.path().join("away");
        fs::rename(&sibling, &original).unwrap();
        symlink(&original, &sibling).unwrap();
        assert_eq!(desktop.select_project(child), Err(Error::NotFound));
        assert!(matches!(desktop.folders(Some(other)), Err(Error::NotFound)));
        fs::remove_file(&sibling).unwrap();
        fs::create_dir(&sibling).unwrap();
        assert_eq!(desktop.select_project(other), Err(Error::NotFound));
    }

    #[test]
    fn broad_roots_and_hidden_projects_are_never_browsable() {
        let home = Path::new("/home/person");
        for denied in [
            "/",
            "/home",
            "/home/person",
            "/home/person/.private/code",
            "/home/person/projects/../something",
        ] {
            assert!(!visible(Path::new(denied), home));
        }
        let root = container();
        let hidden = root.path().join(".hidden");
        fs::create_dir(&hidden).unwrap();
        let desktop = chats(&hidden, true);
        let known = desktop.catalog.lock().unwrap().identify(&hidden);
        assert!(desktop.folders(None).unwrap().folders.is_empty());
        assert!(matches!(desktop.folders(Some(known)), Err(Error::NotFound)));
        assert_eq!(desktop.select_project(known).unwrap(), hidden);
    }

    #[test]
    fn disappearing_chat_projects_remove_their_discovered_descendants() {
        let root = container();
        let source = root.path().join("other");
        fs::create_dir_all(source.join("child")).unwrap();
        let desktop = chats(&root.path().join("start"), true);
        let known = desktop.catalog.lock().unwrap().identify(&source);
        let child = id(&desktop.folders(Some(known)).unwrap(), "child");
        desktop.catalog.lock().unwrap().projects.clear();
        assert_eq!(desktop.select_project(child), Err(Error::NotFound));
        assert_eq!(desktop.select_project(known), Err(Error::NotFound));
    }

    #[test]
    fn large_folders_report_truncation_and_repeated_scans_reuse_handles() {
        let root = container();
        let desktop = chats(root.path(), true);
        let parent = desktop.catalog.lock().unwrap().identify(root.path());
        for index in 0..=MAX_FOLDERS {
            fs::create_dir(root.path().join(format!("folder-{index}"))).unwrap();
        }
        let page = desktop.folders(Some(parent)).unwrap();
        assert!(page.truncated);
        assert_eq!(page.folders.len(), MAX_FOLDERS);
        let refreshed = desktop.folders(Some(parent)).unwrap();
        assert_eq!(refreshed.folders[0].id, page.folders[0].id);
        assert_eq!(desktop.browser.lock().unwrap().recent.len(), MAX_FOLDERS);
    }
}
