//! Icons named by extensions: every bundled Lucide icon by its file name,
//! such as `file-code` or `git-branch`.

use anyhow::{Result, bail};
use gpui_kit::assets::IconName as Lucide;
use std::collections::HashMap;
use std::sync::LazyLock;

static ICONS: LazyLock<HashMap<String, Lucide>> = LazyLock::new(|| {
    Lucide::ALL
        .iter()
        .map(|icon| {
            let path = icon.path();
            let name = path
                .trim_start_matches("icons/")
                .trim_end_matches(".svg")
                .to_string();
            (name, *icon)
        })
        .collect()
});

pub fn lucide(name: &str) -> Option<Lucide> {
    ICONS.get(name).copied()
}

pub(super) fn known_icon(name: Option<&str>) -> Result<()> {
    match name {
        Some(name) if lucide(name).is_none() => {
            bail!("unknown icon {name:?}; use a Lucide icon file name such as \"git-branch\"")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_icons_by_file_name() {
        assert!(super::lucide("git-branch").is_some());
        assert!(super::lucide("file-code").is_some());
        assert!(super::lucide("no-such-icon").is_none());
    }
}
