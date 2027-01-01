//! Client preferences in the running app: a global plus the effects of each
//! setting (theme, motion level).

mod appearance;
mod persistence;
mod visual;
#[cfg(test)]
mod visual_tests;
pub(in crate::ui) use visual::{
    WindowVisualPreferences, current as visual, inherit as inherit_visual_window,
    initialize as initialize_visual_window, intent as visual_intent,
    package_update as update_package_visual, report as visual_error,
    reset_auto as reset_visual_auto, reset_default as reset_visual_default,
    revision as visual_revision, select as select_visual,
    select_if_current as select_visual_if_current, set_agent as set_visual_agent,
    snapshot as visual_snapshot, update as update_visual,
};

pub(super) use appearance::observe as observe_appearance;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use crate::preferences::{self, MotionPreference, Preferences, ThemePreference};

const BASE_FONT: f32 = preferences::DEFAULT_INTERFACE_TEXT as f32;
const BASE_MONO_FONT: f32 = 13.;
/// Scale of rem-based interface geometry, including the base font size.
pub fn scale(cx: &App) -> f32 {
    let view = visual(cx).view;
    view.scale_factor() * f32::from(view.interface_text) / BASE_FONT
}

/// A length in px at default appearance; follows the base font size and zoom.
pub fn scaled(value: f32) -> Rems {
    rems(value / BASE_FONT)
}

/// An explicit size in px at 100% zoom, independent of the interface font.
pub fn zoomed(value: u16, cx: &App) -> Pixels {
    px(f32::from(value) * visual(cx).view.scale_factor())
}

/// A laid out length in the units of [`scaled`].
pub fn unscaled(length: Pixels, window: &Window) -> f32 {
    f32::from(length) / f32::from(window.rem_size()) * BASE_FONT
}

/// Text size of chat messages and the composer.
pub fn chat_text(cx: &App) -> Pixels {
    zoomed(visual(cx).view.chat_text, cx)
}

/// Agent prose and tool labels; code retains the theme's mono.
pub fn chat_font(cx: &App) -> SharedString {
    visual::chat_font(cx).unwrap_or_else(|| Theme::global(cx).font_family.clone())
}

/// Sent messages and composer inherit the agent font unless overridden.
pub fn user_chat_font(cx: &App) -> SharedString {
    visual::user_chat_font(cx).unwrap_or_else(|| chat_font(cx))
}

/// Widest conversation column.
pub fn chat_width(cx: &App) -> Pixels {
    zoomed(visual(cx).view.chat_width, cx)
}

pub struct ClientPreferences {
    pub value: Arc<Preferences>,
    writer: Option<persistence::Writer<Preferences>>,
    revision: u64,
    /// Why the stored file was not used; shown on the client settings pages.
    pub problem: Option<String>,
    persistent: bool,
}

impl Global for ClientPreferences {}

/// Headless entity regressions need defaults, not a disk writer or changes to
/// the user's process-global config environment.
#[cfg(test)]
pub(in crate::ui) fn init_in_memory(cx: &mut App) {
    cx.set_global(ClientPreferences {
        value: Arc::new(Preferences::default()),
        writer: None,
        revision: 0,
        problem: None,
        persistent: false,
    });
    visual::init(cx);
}

pub fn init(cx: &mut App, loaded: anyhow::Result<Preferences>) {
    let (value, mut problem) = match loaded {
        Ok(value) => (value, None),
        Err(error) => (Preferences::default(), Some(format!("{error:#}"))),
    };
    let mut last_saved = value.clone();
    let (writer, receiver) = match persistence::Writer::new(move |value: &Preferences| {
        preferences::save_changes(&last_saved, value).map_err(|error| format!("{error:#}"))?;
        last_saved.clone_from(value);
        Ok(())
    }) {
        Ok((writer, receiver)) => (Some(writer), Some(receiver)),
        Err(error) => {
            problem = Some(format!("Не удалось запустить сохранение настроек: {error}"));
            (None, None)
        }
    };
    cx.set_global(ClientPreferences {
        value: Arc::new(value),
        problem,
        persistent: true,
        writer,
        revision: 0,
    });
    let value = cx.global::<ClientPreferences>().value.clone();
    apply(&value, Effects::initial(), cx);
    visual::init(cx);
    if let Some(receiver) = receiver {
        cx.spawn(async move |cx| {
            while receiver.recv().await.is_ok() {
                let _ = cx.update(|cx| {
                    let global = cx.global::<ClientPreferences>();
                    let problem = global
                        .writer
                        .as_ref()
                        .and_then(|writer| writer.completion())
                        .and_then(|completion| completion.problem_for(global.revision));
                    if let Some(problem) = problem {
                        if global.problem != problem {
                            cx.global_mut::<ClientPreferences>().problem = problem;
                            cx.refresh_windows();
                        }
                    }
                });
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            let shutdown = cx
                .global::<ClientPreferences>()
                .writer
                .as_ref()
                .map(|writer| writer.shutdown());
            // GPUI allows only 200 ms for async quit futures. Wait here, with
            // an explicit upper bound, so delayed disk I/O does not lose the
            // last selection. Normal edits never wait for the filesystem.
            if let Some(shutdown) = shutdown {
                if !shutdown.wait(Duration::from_secs(3)) {
                    eprintln!("preferences: timed out waiting for the last save");
                }
            }
            async {}
        })
        .detach();
    }
}

pub fn current(cx: &App) -> &Preferences {
    &cx.global::<ClientPreferences>().value
}

/// A small settings projection: visual fields are window-owned; input policy
/// remains device-wide. Session histories/catalog metadata are never cloned.
pub(in crate::ui) fn settings(cx: &App) -> Preferences {
    let mut value = Preferences::default();
    visual(cx).apply_to_preferences(&mut value);
    let device = current(cx);
    value.send = device.send;
    value.notifications = device.notifications;
    value.show_frame_meter = device.show_frame_meter;
    value.show_memory_meter = device.show_memory_meter;
    value.shortcuts = device.shortcuts.clone();
    value
}

pub(in crate::ui) fn update_settings(cx: &mut App, change: impl FnOnce(&mut Preferences)) {
    let mut value = settings(cx);
    change(&mut value);
    let mut visual_value = crate::visual_config::VisualConfig::from_preferences(&value);
    visual_value.package_visual_settings = visual(cx).package_visual_settings.clone();
    update_visual(cx, |current| *current = visual_value);
    update(cx, |device| {
        device.send = value.send;
        device.notifications = value.notifications;
        device.show_frame_meter = value.show_frame_meter;
        device.show_memory_meter = value.show_memory_meter;
        device.shortcuts = value.shortcuts;
    });
}

/// Opening a new chat often revisits the first folder. Check the small
/// recent list before copying the entire preferences snapshot.
pub(super) fn touch_recent(path: &std::path::Path, cx: &mut App) {
    if current(cx).recent.touch_changes(path) {
        update(cx, |prefs| prefs.recent.touch(path));
    }
}

/// Both the sidebar and explicit project navigation change the same fold.
pub(super) fn set_project_open(path: &std::path::Path, open: bool, cx: &mut App) {
    let was_open = !current(cx).collapsed_projects.contains(path);
    if was_open == open {
        return;
    }
    update(cx, |prefs| {
        if open {
            prefs.collapsed_projects.remove(path);
        } else {
            prefs.collapsed_projects.insert(path.to_path_buf());
        }
    });
    cx.refresh_windows();
}

/// Applies the change right away and stores it on this device.
pub fn update(cx: &mut App, change: impl FnOnce(&mut Preferences)) {
    let previous = &cx.global::<ClientPreferences>().value;
    let mut value = (**previous).clone();
    change(&mut value);
    if value == **previous {
        return;
    }
    let effects = Effects::between(previous, &value);
    if effects.visual_defaults && cx.current_execution_window_id().is_none() {
        visual::update_application_default(&value, cx);
    }

    let value = Arc::new(value);
    let submitted = cx
        .global::<ClientPreferences>()
        .writer
        .as_ref()
        .map(|writer| writer.submit(value.clone()));
    let global = cx.global_mut::<ClientPreferences>();
    global.value = value.clone();
    match submitted {
        Some(Ok(revision)) => global.revision = revision,
        Some(Err(error)) => {
            global.revision = global.revision.saturating_add(1);
            global.problem = Some(format!("Не сохранено: {error}"));
        }
        None => {}
    }
    apply(&value, effects, cx);
}

/// Compute from borrowed values before mutating App; session metadata never
/// rebinds keys, reapplies a theme or invalidates every window.
#[derive(Clone, Copy, Debug, Default)]
struct Effects {
    theme: bool,
    sizes: bool,
    shortcuts: bool,
    motion: bool,
    /// Device edits that also update the application defaults outside a window.
    visual_defaults: bool,
    renderers: bool,
    refresh: bool,
}

impl Effects {
    fn initial() -> Self {
        Self {
            theme: true,
            sizes: true,
            shortcuts: true,
            motion: true,
            visual_defaults: true,
            renderers: true,
            refresh: true,
        }
    }

    fn between(previous: &Preferences, value: &Preferences) -> Self {
        let palette = previous.theme != value.theme || previous.themes != value.themes;
        let motion = previous.motion != value.motion;
        let shortcuts = previous.shortcuts != value.shortcuts;
        let visual_defaults = palette
            || previous.fonts != value.fonts
            || motion
            || previous.hints != value.hints
            || previous.label_truncation != value.label_truncation
            || previous.view != value.view
            || previous.extensions != value.extensions
            || previous.sidebar != value.sidebar;
        Self {
            theme: palette || previous.fonts.interface != value.fonts.interface,
            sizes: previous.view.scale != value.view.scale
                || previous.view.interface_text != value.view.interface_text
                || previous.view.surface_radius != value.view.surface_radius,
            shortcuts,
            motion,
            visual_defaults,
            renderers: previous.extensions.disabled != value.extensions.disabled
                || previous.extensions.order != value.extensions.order,
            refresh: visual_defaults
                || shortcuts
                || previous.catalogs != value.catalogs
                || previous.visual_configs != value.visual_configs
                || previous.send != value.send
                || previous.show_frame_meter != value.show_frame_meter
                || previous.show_memory_meter != value.show_memory_meter
                || previous.notifications != value.notifications,
        }
    }
}

fn apply(value: &Preferences, effects: Effects, cx: &mut App) {
    if effects.renderers {
        super::extensions::bump_render_generation(cx);
    }
    if effects.theme {
        apply_theme(
            value.theme,
            &value.themes,
            value.fonts.interface.as_deref(),
            value.view,
            cx,
        );
    } else if effects.sizes {
        apply_sizes(value.view, cx);
    }
    if effects.shortcuts {
        super::keys::bind(&value.shortcuts, cx);
    }
    if effects.motion {
        apply_motion(value.motion, cx);
    }
    if effects.refresh {
        cx.refresh_windows();
    }
}

/// Reapply window metrics after loading the palette, regardless of what
/// changed in the input. Theme::change can replace the existing theme.
fn apply_theme(
    mode: ThemePreference,
    palettes: &preferences::ThemeNames,
    interface_font: Option<&str>,
    view: preferences::ViewPreferences,
    cx: &mut App,
) {
    super::theme::select(palettes, interface_font, cx);
    match mode {
        ThemePreference::System => Theme::change(appearance::current(cx), None, cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, None, cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, None, cx),
    }
    super::theme::project_interactions(cx);
    apply_sizes(view, cx);
}

// Keep rem-based controls proportional to their labels. Explicit
// appearance sizes such as the corner radius follow zoom alone.
fn apply_sizes(view: preferences::ViewPreferences, cx: &mut App) {
    let scale = view.scale_factor();
    let theme = Theme::global(cx);
    let font_size = px(f32::from(view.interface_text) * scale);
    let mono_font_size = px(BASE_MONO_FONT * scale);
    let surface_radius = px(f32::from(view.surface_radius) * scale);
    let control_radius =
        px(super::control_metrics::CornersFor(f32::from(surface_radius)).control());
    if theme.font_size != font_size
        || theme.mono_font_size != mono_font_size
        || theme.radius != control_radius
        || theme.radius_lg != surface_radius
    {
        Theme::update(cx, |theme| {
            theme.font_size = font_size;
            theme.mono_font_size = mono_font_size;
            theme.radius = control_radius;
            theme.radius_lg = surface_radius;
        });
    }
}

fn apply_motion(motion: MotionPreference, cx: &mut App) {
    cx.set_reduce_motion(motion == MotionPreference::Off);
    super::motion::settle_disclosures(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn session_layout_and_model_metadata_do_not_invalidate_all_windows() {
        let before = Preferences::default();
        let mut after = before.clone();
        after.preferred_agent = crate::conversations::AgentKind::Codex;
        after.tabs.select("codex:thread-fixture");
        after.tabs_workspace = Some(crate::preferences::TabWorkspace {
            workspace: "/fixture".into(),
            profile: None,
        });
        after.sessions.rename(
            &crate::tabs::ChatKey::Codex("thread-fixture".into()),
            "Renamed",
        );
        after.recent.touch(std::path::Path::new("/fixture"));
        let effects = Effects::between(&before, &after);
        assert!(!effects.refresh);
        assert!(!effects.theme);
        assert!(!effects.sizes);
        assert!(!effects.shortcuts);
        assert!(!effects.motion);
        assert!(!effects.visual_defaults);
        assert!(!effects.renderers);
    }

    #[::core::prelude::v1::test]
    fn visual_registry_refreshes_controls_without_reapplying_window_appearance() {
        let before = Preferences::default();
        let mut after = before.clone();
        after.visual_configs.default_config = Some("/fixture/desktop.json".into());
        let effects = Effects::between(&before, &after);
        assert!(effects.refresh);
        assert!(!effects.theme && !effects.sizes && !effects.motion && !effects.visual_defaults);
        assert!(!effects.shortcuts && !effects.renderers);
        after
            .visual_configs
            .bindings
            .insert("/fixture/agent.toml".into(), "/fixture/desktop.json".into());
        assert!(Effects::between(&before, &after).refresh);
    }

    #[::core::prelude::v1::test]
    fn memory_meter_refreshes_windows_but_stays_device_local() {
        let cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            init_in_memory(cx);
            let before = settings(cx);
            update(cx, |prefs| prefs.show_memory_meter = true);
            let after = settings(cx);
            assert!(after.show_memory_meter);
            let effects = Effects::between(&before, &after);
            assert!(effects.refresh);
            assert!(!effects.visual_defaults);
            update_settings(cx, |prefs| prefs.show_frame_meter = true);
            assert!(current(cx).show_memory_meter);
            update_settings(cx, |prefs| {
                preferences::Preference::MemoryMeter.reset(prefs)
            });
            assert!(!current(cx).show_memory_meter);
            assert!(current(cx).show_frame_meter);
        });
    }

    #[::core::prelude::v1::test]
    fn appearance_changes_retain_refresh_and_the_required_effects() {
        let before = Preferences::default();
        let changes: Vec<Box<dyn Fn(&mut Preferences)>> = vec![
            Box::new(|p| p.theme = ThemePreference::Light),
            Box::new(|p| p.fonts.interface = Some("Fixture UI".into())),
            Box::new(|p| p.fonts.chat = Some("Fixture Chat".into())),
            Box::new(|p| p.fonts.user_chat = Some("Fixture User".into())),
            Box::new(|p| p.view.scale = 125),
            Box::new(|p| p.view.interface_text = 18),
            Box::new(|p| p.view.surface_radius = 4),
            Box::new(|p| p.view.chat_text = 20),
            Box::new(|p| p.motion = MotionPreference::Off),
            Box::new(|p| p.hints.description = false),
            Box::new(|p| p.extensions.disabled.push("fixture".into())),
            Box::new(|p| p.label_truncation = preferences::LabelTruncation::Ellipsis),
        ];
        for change in changes {
            let mut after = before.clone();
            change(&mut after);
            let effects = Effects::between(&before, &after);
            assert!(effects.visual_defaults && effects.refresh);
        }
        let mut after = before.clone();
        after.fonts.chat = Some("Fixture Chat".into());
        let effects = Effects::between(&before, &after);
        assert!(effects.visual_defaults);
        assert!(!effects.theme);
        after.fonts.interface = Some("Fixture UI".into());
        assert!(Effects::between(&before, &after).theme);
        after.view.scale = 125;
        assert!(Effects::between(&before, &after).sizes);
        after.view.scale = before.view.scale;
        after.view.interface_text = 18;
        assert!(Effects::between(&before, &after).sizes);
        after.motion = MotionPreference::Off;
        assert!(Effects::between(&before, &after).motion);
    }

    #[::core::prelude::v1::test]
    fn content_renderer_selection_changes_its_epoch_but_badge_placement_does_not() {
        let cx = ::gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            init_in_memory(cx);
            let initial = super::super::extensions::render_generation(cx);
            update(cx, |preferences| {
                preferences
                    .extensions
                    .set_enabled("fixture-renderer", false)
            });
            let disabled = super::super::extensions::render_generation(cx);
            assert_ne!(disabled, initial);
            update(cx, |preferences| {
                preferences.extensions.order.push("fixture-renderer".into())
            });
            let reordered = super::super::extensions::render_generation(cx);
            assert_ne!(reordered, disabled);
            update(cx, |preferences| {
                preferences
                    .extensions
                    .set_badge_place("fixture-renderer", crate::preferences::BadgePlace::Hidden)
            });
            assert_eq!(super::super::extensions::render_generation(cx), reordered);
        });
    }
}
