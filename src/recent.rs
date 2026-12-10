//! Recently opened workspaces, newest first; offered when the client starts
//! without a workspace.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const LIMIT: usize = 12;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RecentWorkspaces(Vec<PathBuf>);

impl RecentWorkspaces {
    pub fn iter(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(PathBuf::as_path)
    }

    /// Whether touching this path would change the saved list. A list loaded
    /// from disk can still need truncation or removal of a duplicate.
    pub(crate) fn touch_changes(&self, path: &Path) -> bool {
        if self.0.len() > LIMIT {
            return true;
        }
        let Some((first, rest)) = self.0.split_first() else {
            return true;
        };
        first.as_path() != path || rest.iter().any(|known| known.as_path() == path)
    }

    /// Moves `path` to the front, dropping the oldest beyond the limit.
    pub fn touch(&mut self, path: &Path) {
        self.0.retain(|known| known != path);
        self.0.insert(0, path.to_path_buf());
        self.0.truncate(LIMIT);
    }

    pub fn forget(&mut self, path: &Path) {
        self.0.retain(|known| known != path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_preflight_matches_the_persisted_change() {
        let a = Path::new("/ws/alpha");
        let b = Path::new("/ws/beta");
        let c = Path::new("/ws/gamma");
        for before in [
            vec![],
            vec![a],
            vec![b, a],
            vec![a, b],
            vec![a, b, a],
            vec![a, b, b],
            std::iter::once(a)
                .chain(std::iter::repeat_n(b, LIMIT - 1))
                .collect(),
            std::iter::once(a)
                .chain(std::iter::repeat_n(b, LIMIT))
                .collect(),
        ] {
            let recent = RecentWorkspaces(before.into_iter().map(Path::to_path_buf).collect());
            for candidate in [a, b, c] {
                let mut touched = recent.clone();
                touched.touch(candidate);
                assert_eq!(recent.touch_changes(candidate), recent != touched);
            }
        }
    }

    #[test]
    fn touch_moves_to_front_and_caps() {
        let mut recent = RecentWorkspaces::default();
        for index in 0..20 {
            recent.touch(Path::new(&format!("/w/{index}")));
        }
        recent.touch(Path::new("/w/15"));
        let list: Vec<_> = recent.iter().collect();
        assert_eq!(list.len(), LIMIT);
        assert_eq!(list[0], Path::new("/w/15"));
        assert_eq!(list[1], Path::new("/w/19"));
        assert_eq!(
            list.iter()
                .filter(|path| **path == Path::new("/w/15"))
                .count(),
            1
        );
        recent.forget(Path::new("/w/15"));
        assert_eq!(recent.iter().next(), Some(Path::new("/w/19")));
    }
}
