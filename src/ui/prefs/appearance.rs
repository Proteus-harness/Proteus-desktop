// Адаптировано из Zed: crates/workspace/src/workspace.rs
//! System appearance arrives asynchronously on Linux. Track the window's
//! actual appearance and apply it only while the preference follows the system.

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use super::{ThemePreference, WindowVisualPreferences};

#[derive(Clone)]
struct SystemAppearance(WindowAppearance);
impl Global for SystemAppearance {}

pub(super) fn current(cx: &App) -> WindowAppearance {
    cx.try_global::<SystemAppearance>()
        .map_or_else(|| cx.window_appearance(), |appearance| appearance.0)
}

/// Keep one subscription for each native window, including detached tabs.
/// No preference write is produced by a platform notification.
pub(in crate::ui) fn register(cx: &mut App) {
    cx.set_global(SystemAppearance(cx.window_appearance()));
    cx.register_window_global::<SystemAppearance>();
}

pub(in crate::ui) fn observe(window: &mut Window, cx: &mut App) -> Subscription {
    synchronize(window.appearance(), cx);
    window.observe_window_appearance(|window, cx| synchronize(window.appearance(), cx))
}

fn synchronize(appearance: WindowAppearance, cx: &mut App) {
    cx.set_global(SystemAppearance(appearance));
    let value = cx.global::<WindowVisualPreferences>().value.clone();
    if value.theme != ThemePreference::System
        || Theme::global(cx).mode == ThemeMode::from(appearance)
    {
        return;
    }

    // Theme::change reloads the selected palette, so reapply the same scale,
    // font and radius policy as an explicit theme selection. Other effects
    // (renderer epochs, bindings and persistence) remain untouched.
    super::apply_theme(
        value.theme,
        &value.themes,
        value.fonts.interface.as_deref(),
        value.view,
        cx,
    );
    cx.refresh_windows();
}

#[cfg(test)]
#[path = "appearance_tests.rs"]
mod tests;
