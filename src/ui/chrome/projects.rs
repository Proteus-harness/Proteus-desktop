//! Project items of the top bar menus: recent folders and the folder
//! dialog, routed to whoever owns the window content.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use crate::ui::prefs;

/// Recent folders listed in a menu; the picker screen shows all of them.
const RECENT_SHOWN: usize = 8;

/// The workspace asks the window to show another folder in its place.
pub(in crate::ui) enum WorkspaceRequest {
    Open(PathBuf),
    ChooseFolder,
    OpenConfig(Option<PathBuf>),
}

type OpenFolder = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;
type ChooseFolder = Rc<dyn Fn(&mut Window, &mut App)>;

pub(in crate::ui) struct Projects {
    open: OpenFolder,
    choose: ChooseFolder,
}

impl Projects {
    pub(in crate::ui) fn new(
        open: impl Fn(PathBuf, &mut Window, &mut App) + 'static,
        choose: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            open: Rc::new(open),
            choose: Rc::new(choose),
        }
    }

    /// The folder picker has no open workspace: show recents, then the folder dialog.
    pub(in crate::ui) fn items(&self, mut menu: PopupMenu, cx: &App) -> PopupMenu {
        let recent: Vec<&Path> = prefs::current(cx)
            .recent
            .iter()
            .take(RECENT_SHOWN)
            .collect();
        if !recent.is_empty() {
            menu = menu.label("Недавние проекты");
        }
        let labels = recent_labels(&recent);
        for (path, label) in recent.into_iter().zip(labels) {
            let path = path.to_path_buf();
            let open = self.open.clone();
            menu = menu.item(
                PopupMenuItem::new(label)
                    .icon(Icon::new(Lucide::Folder))
                    .disabled(!path.is_dir())
                    .on_click(move |_, window, cx| open(path.clone(), window, cx)),
            );
        }
        let choose = self.choose.clone();
        menu.item(
            PopupMenuItem::new("Открыть папку…")
                .icon(Icon::new(Lucide::FolderOpen))
                .on_click(move |_, window, cx| choose(window, cx)),
        )
    }
}

pub(in crate::ui) fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Use the shortest parent suffix that separates each namesake from its peers.
/// Only compare the displayed paths; callers retain their original paths.
pub(in crate::ui) fn recent_labels(paths: &[&Path]) -> Vec<String> {
    let mut labels: Vec<_> = paths.iter().map(|path| folder_name(path)).collect();
    // Peers always use the original captions. Only stage the rows which
    // need a suffix; a menu of distinct folders can return its labels as-is.
    let mut suffixes = Vec::new();
    for (i, &path) in paths.iter().enumerate() {
        let mut peers = paths
            .iter()
            .enumerate()
            .filter_map(|(j, &other)| (other != path && labels[i] == labels[j]).then_some(other))
            .peekable();
        if peers.peek().is_none() {
            continue;
        }
        let suffix = path
            .ancestors()
            .skip(2)
            .filter_map(|base| path.strip_prefix(base).ok())
            .find(|suffix| !peers.clone().any(|other| other.ends_with(suffix)))
            .unwrap_or(path);
        if suffixes.is_empty() {
            suffixes.reserve_exact(paths.len());
        }
        suffixes.push((i, suffix));
    }
    suffixes.retain(|&(i, suffix)| {
        let label = suffix
            .to_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{suffix:?}"));
        if label == labels[i] {
            false
        } else {
            labels[i] = label;
            true
        }
    });
    // A quoted non-UTF-8 spelling can also be someone else's literal filename.
    // Keep the literal name; distinguish only a changed caption when necessary.
    for (i, _) in suffixes {
        if labels
            .iter()
            .enumerate()
            .any(|(j, label)| paths[i] != paths[j] && label == &labels[i])
        {
            let mut label = format!("{}. {}", i + 1, labels[i]);
            while labels.contains(&label) {
                label.insert(0, '#');
            }
            // Disambiguate the path rather than the row. A repeated entry
            // from loaded preferences must keep the same caption.
            for (path, caption) in paths.iter().zip(&mut labels) {
                if *path == paths[i] {
                    caption.clone_from(&label);
                }
            }
        }
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn recent_names_keep_only_the_distinguishing_directories() {
        let paths = [
            Path::new("/work/team/a/shared/app"),
            Path::new("/work/team/b/shared/app"),
            Path::new("/other/app"),
            Path::new("/work/notes"),
        ];
        assert_eq!(
            recent_labels(&paths),
            ["a/shared/app", "b/shared/app", "other/app", "notes"]
        );
    }

    #[::core::prelude::v1::test]
    fn exact_duplicates_and_roots_keep_their_original_order_and_caption() {
        let paths = [
            Path::new("/"),
            Path::new("/work/notes"),
            Path::new("/work/notes"),
            Path::new("/work/app"),
            Path::new("/other/app"),
            Path::new("/tmp/logs"),
        ];
        assert_eq!(
            recent_labels(&paths),
            ["/", "notes", "notes", "work/app", "other/app", "logs"]
        );
    }

    #[cfg(unix)]
    #[::core::prelude::v1::test]
    fn repeated_native_path_keeps_one_caption_after_collision() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let first = Path::new(OsStr::from_bytes(b"app\xFF"));
        let paths = [
            first,
            Path::new(OsStr::from_bytes(b"app\xFE")),
            first,
            Path::new(r#""app\xFF""#),
        ];
        let labels = recent_labels(&paths);
        assert_eq!(labels[0], labels[2], "same path, same caption");
        assert_ne!(labels[0], labels[1]);
        assert_ne!(labels[0], labels[3]);
        assert_eq!(labels[3], r#""app\xFF""#);
    }

    #[cfg(unix)]
    #[::core::prelude::v1::test]
    fn literal_name_stays_distinct_from_escaped_native_name() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let paths = [
            Path::new(OsStr::from_bytes(b"app\xFF")),
            Path::new(OsStr::from_bytes(b"app\xFE")),
            Path::new(r#""app\xFF""#),
        ];
        let labels = recent_labels(&paths);
        assert_ne!(labels[0], labels[1]);
        assert_ne!(labels[0], labels[2]);
        assert_eq!(labels[2], r#""app\xFF""#);
    }
}
