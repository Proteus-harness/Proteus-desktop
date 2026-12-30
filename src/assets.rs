//! Shared icons take precedence; extensions retain the full GPUI Kit catalog.
use crate::primitives::icons;
use gpui_kit::{AssetSource, Result, SharedString, assets::AllAssets};
use std::borrow::Cow;

pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match icons::load(path) {
            Some(bytes) => Ok(Some(Cow::Borrowed(bytes))),
            None => AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = AllAssets.list(path)?;
        for &name in icons::PATHS {
            if name.starts_with(path) && !paths.iter().any(|p| p.as_ref() == name) {
                paths.push(SharedString::new_static(name));
            }
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_glyphs_are_borrowed_and_extension_icons_remain_available() {
        let paths = Assets.list("icons/").unwrap();
        for &name in icons::PATHS {
            assert_eq!(paths.iter().filter(|p| p.as_ref() == name).count(), 1);
            let Some(Cow::Borrowed(bytes)) = Assets.load(name).unwrap() else {
                panic!("{name}")
            };
            assert!(std::ptr::eq(bytes, icons::load(name).unwrap()));
        }
        let extra = "icons/git-branch.svg";
        assert_eq!(Assets.load(extra).unwrap(), AllAssets.load(extra).unwrap());
        assert!(Assets.list("not-an-icon/").unwrap().is_empty());
    }
}
