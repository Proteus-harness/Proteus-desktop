//! Local, one-level project picker. Only a directory advertised by this service
//! can be opened. Unlike chat projects, explored folders expire from a small
//! cache and never become independent roots just because a phone inspected them.
use super::{Chats, folder};
use proteus_remote::{Error, Folder, Folders, valid_folder_name};
use rustix::{
    fd::OwnedFd,
    fs::{self, CWD, Dir, FileType, Mode, OFlags, ResolveFlags},
};
use std::{
    collections::{HashMap, VecDeque},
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
    // A project from the chat catalog has a stable UUID even when its directory
    // is replaced. Record exactly what was open in the picker before a write.
    opened: VecDeque<(Uuid, Identity)>,
}

type Identity = (u64, u64);

struct Visited {
    folder: Selected,
    identity: Identity,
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

fn identity(fd: &OwnedFd) -> Result<Identity, Error> {
    let stat = fs::fstat(fd).map_err(|_| Error::NotFound)?;
    Ok((stat.st_dev, stat.st_ino))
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
        let label = |id| Folder {
            id,
            name,
            subtitle: None,
        };
        if let Some(&id) = chats.catalog.lock().unwrap().projects.get(&path) {
            return label(id);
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
        label(id)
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
        let mut seen = HashMap::<PathBuf, usize>::new();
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
                if seen.contains_key(path) {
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
                seen.insert(path.to_owned(), result.folders.len());
                result
                    .folders
                    .push(self.remember(chats, path.to_owned(), source.clone(), &stat));
            }
        }
        // Disambiguate identical roots only with a name already in this list.
        let mut names = HashMap::new();
        for item in &result.folders {
            *names.entry(item.name.clone()).or_insert(0) += 1;
        }
        for (path, &index) in &seen {
            let item = &mut result.folders[index];
            if names[&item.name] > 1
                && let Some(parent) = path.parent()
                && seen.contains_key(parent)
            {
                item.subtitle = Some(folder(parent));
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
            subtitle: None,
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
        let handle = (parent.id, identity(&fd)?);
        self.opened.retain(|(id, _)| *id != parent.id);
        if self.opened.len() == MAX_CACHED {
            self.opened.pop_front();
        }
        self.opened.push_back(handle);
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
        let (item, expected) = {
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
        if identity(&fd)? != expected {
            return Err(Error::NotFound);
        }
        Ok((item, fd))
    }

    pub(super) fn create_folder(
        &self,
        parent: Uuid,
        name: &str,
        authorize: impl FnOnce() -> Result<(), Error>,
    ) -> Result<PathBuf, Error> {
        if !self.local_files {
            return Err(Error::Unsupported);
        }
        if !valid_folder_name(name) {
            return Err(Error::InvalidFolderName);
        }
        let (item, fd) = self.open_folder(parent)?;
        let handle = (parent, identity(&fd)?);
        if !self.browser.lock().unwrap().opened.contains(&handle) {
            return Err(Error::NotFound);
        }
        authorize()?;
        fs::mkdirat(&fd, name, Mode::RWXU).map_err(|err| match err {
            rustix::io::Errno::EXIST => Error::FolderExists,
            _ => Error::FolderCreationFailed,
        })?;

        // Core accepts a path. Recheck it against the newly opened child of the
        // pinned parent, without following links. Never remove anything on error.
        let path = item.path.join(name);
        let child =
            fs::openat(&fd, name, DIRECTORY, Mode::empty()).map_err(|_| Error::FolderCreated)?;
        let created = identity(&child).map_err(|_| Error::FolderCreated)?;
        if directory(&path).and_then(|fd| identity(&fd)) != Ok(created) {
            return Err(Error::FolderCreated);
        }
        Ok(path)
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
        let known = desktop.catalog.lock().unwrap().identify(&project, None);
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
        let existing = remote.catalog.lock().unwrap().identify(&project, None);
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
    fn create_requires_a_local_opened_parent_and_a_live_permit() {
        let root = container();
        let desktop = chats(root.path(), true);
        let remote = chats(root.path(), false);
        assert!(desktop.supports_create_project());
        assert!(!remote.supports_create_project());
        let parent = desktop.catalog.lock().unwrap().identify(root.path(), None);
        let create = |name| desktop.create_folder(parent, name, || Ok(()));
        assert_eq!(
            remote.create_folder(parent, "project", || Ok(())),
            Err(Error::Unsupported)
        );
        assert_eq!(create("project"), Err(Error::NotFound));
        desktop.folders(Some(parent)).unwrap();
        assert_eq!(create("../project"), Err(Error::InvalidFolderName));
        assert_eq!(create(".hidden"), Err(Error::InvalidFolderName));
        assert_eq!(
            desktop.create_folder(parent, "project", || Err(Error::Unauthorized)),
            Err(Error::Unauthorized)
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        let path = create("Новый проект").unwrap();
        assert_eq!(path, root.path().join("Новый проект"));
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let child = id(&desktop.folders(Some(parent)).unwrap(), "Новый проект");
        assert_eq!(desktop.select_project(child).unwrap(), path);

        fs::write(path.join("keep"), "unchanged").unwrap();
        fs::write(root.path().join("file"), "text").unwrap();
        symlink(&path, root.path().join("alias")).unwrap();
        for existing in ["Новый проект", "file", "alias"] {
            assert_eq!(create(existing), Err(Error::FolderExists));
        }
        assert_eq!(fs::read_to_string(path.join("keep")).unwrap(), "unchanged");
        assert_eq!(
            fs::read_to_string(root.path().join("file")).unwrap(),
            "text"
        );
        assert_eq!(fs::read_link(root.path().join("alias")).unwrap(), path);
    }

    #[test]
    fn replaced_parent_is_rejected_even_for_a_catalog_project() {
        let root = container();
        let project = root.path().join("project");
        let old = root.path().join("old");
        fs::create_dir(&project).unwrap();
        let desktop = chats(&project, true);
        let parent = desktop.catalog.lock().unwrap().identify(&project, None);
        desktop.folders(Some(parent)).unwrap();
        fs::rename(&project, &old).unwrap();
        symlink(&old, &project).unwrap();
        let create = || desktop.create_folder(parent, "child", || Ok(()));
        assert_eq!(create(), Err(Error::NotFound));
        fs::remove_file(&project).unwrap();
        fs::create_dir(&project).unwrap();
        assert_eq!(create(), Err(Error::NotFound));
        assert!(!old.join("child").exists());
        assert!(!project.join("child").exists());
    }

    #[test]
    fn renamed_during_creation_uses_the_pinned_parent_and_keeps_the_child() {
        let root = container();
        let project = root.path().join("project");
        let old = root.path().join("old");
        fs::create_dir(&project).unwrap();
        let desktop = chats(&project, true);
        let parent = id(&desktop.folders(None).unwrap(), "project");
        desktop.folders(Some(parent)).unwrap();
        let result = desktop.create_folder(parent, "child", || {
            fs::rename(&project, &old).unwrap();
            fs::create_dir(&project).unwrap();
            Ok(())
        });
        assert_eq!(result, Err(Error::FolderCreated));
        assert!(old.join("child").is_dir());
        assert!(!project.join("child").exists());
    }

    #[test]
    fn identical_roots_only_show_parent_names_already_disclosed() {
        let root = container();
        let left = root.path().join("one/demo");
        let right = root.path().join("two/demo");
        for path in [&left, &right] {
            fs::create_dir_all(path).unwrap();
            fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let desktop = chats(&left, true);
        desktop.catalog.lock().unwrap().identify(&right, None);
        let subtitles = || {
            let mut names = desktop
                .folders(None)
                .unwrap()
                .folders
                .into_iter()
                .filter(|item| item.name == "demo")
                .map(|item| item.subtitle)
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        assert_eq!(subtitles(), [Some("one".into()), Some("two".into())]);
        fs::set_permissions(right.parent().unwrap(), fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(subtitles(), [None, Some("one".into())]);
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
        let known = desktop.catalog.lock().unwrap().identify(&hidden, None);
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
        let known = desktop.catalog.lock().unwrap().identify(&source, None);
        let child = id(&desktop.folders(Some(known)).unwrap(), "child");
        desktop.catalog.lock().unwrap().projects.clear();
        assert_eq!(desktop.select_project(child), Err(Error::NotFound));
        assert_eq!(desktop.select_project(known), Err(Error::NotFound));
    }

    #[test]
    fn large_folders_report_truncation_and_repeated_scans_reuse_handles() {
        let root = container();
        let desktop = chats(root.path(), true);
        let parent = desktop.catalog.lock().unwrap().identify(root.path(), None);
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
