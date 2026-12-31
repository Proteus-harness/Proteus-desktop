// Адаптировано из Zed: crates/settings_ui/src/components/font_picker.rs
//! A single installed-family inventory, shared by settings and preference
//! resolution. No font discovery is performed while rendering chat rows.

use std::{cell::OnceCell, rc::Rc};

use gpui_kit::component::{ActiveTheme as _, ThemeConfig};
use gpui_kit::*;

struct Families {
    installed: OnceCell<Vec<SharedString>>,
    default_interface: SharedString,
}

impl Global for Families {}

pub(super) fn init(cx: &mut App) {
    let default_interface = cx.theme().font_family.clone();
    cx.set_global(Families {
        installed: OnceCell::new(),
        default_interface,
    });
}

pub(in crate::ui) fn installed(cx: &App) -> &[SharedString] {
    // GPUI already returns sorted, unique names. With inherited fonts the
    // inventory is only needed when the user opens a family picker.
    cx.global::<Families>().installed.get_or_init(|| {
        cx.text_system()
            .all_font_names()
            .into_iter()
            .filter(|family| !family.trim().is_empty())
            .map(Into::into)
            .collect()
    })
}

/// A saved family absent on this machine inherits instead of repeatedly
/// sending a missing font through the native shaping fallback chain.
pub(in crate::ui) fn resolve(requested: Option<&str>, cx: &App) -> Option<SharedString> {
    let requested = requested?;
    let families = installed(cx);
    let index = families
        .binary_search_by(|family| family.as_str().cmp(requested))
        .ok()?;
    Some(families[index].clone())
}

pub(super) fn configure(
    config: Rc<ThemeConfig>,
    requested: Option<&str>,
    cx: &App,
) -> Rc<ThemeConfig> {
    let mut config = config.as_ref().clone();
    config.font_family = Some(
        resolve(requested, cx)
            .or(config.font_family)
            .unwrap_or_else(|| cx.global::<Families>().default_interface.clone()),
    );
    Rc::new(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn inherited_fonts_skip_inventory_and_custom_fonts_share_it_with_the_picker() {
        let mut cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            init(cx);
            assert_eq!(resolve(None, cx), None);
            let cache = &cx.global::<Families>().installed;
            assert!(cache.get().is_none());
            assert_eq!(resolve(Some("missing fixture family"), cx), None);
            let names = cache.get().unwrap();
            assert!(std::ptr::eq(names.as_slice(), installed(cx)));
            assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
            for name in names {
                assert_eq!(resolve(Some(name.as_str()), cx).as_ref(), Some(name));
            }
        });
    }
}
