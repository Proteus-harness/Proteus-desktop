//! Color themes: the bundled Proteus set and the user's theme files in
//! `<config>/dev.proteus.native/themes/*.json` (the gpui-kit theme format),
//! read once at start. The selected theme is resolved once when applied.

mod fonts;
mod icons;
pub(in crate::ui) use icons::{
    color as glyph_color, color_on as glyph_color_on, danger_text, success_text, tone_border,
    tone_surface, warning_text,
};
mod interaction;
mod palette;
mod palettes;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::*;

use crate::preferences::{self, DEFAULT_DARK_THEME, DEFAULT_LIGHT_THEME, ThemeNames};

const BUNDLED: &str = include_str!("proteus.json");

/// Custom theme diagnostics shown on the appearance page.
#[derive(Default)]
pub struct ThemeProblems {
    pub unreadable: Vec<String>,
    contrast: HashMap<SharedString, SharedString>,
}

impl Global for ThemeProblems {}

impl ThemeProblems {
    pub fn contrast(&self, theme_name: &SharedString) -> Option<SharedString> {
        self.contrast.get(theme_name).cloned()
    }
}

pub(super) fn init(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    registry
        .load_themes_from_str(BUNDLED)
        .expect("bundled themes are valid");
    let themes = registry.themes();
    let palette = palette::Palette::new(&themes[DEFAULT_DARK_THEME], &themes[DEFAULT_LIGHT_THEME]);
    for source in palettes::BUNDLED {
        registry
            .load_themes_from_str(source)
            .expect("bundled palettes are valid");
    }
    let mut problems = ThemeProblems::default();
    let builtin: HashSet<_> = registry.themes().keys().cloned().collect();
    if let Some(dir) = preferences::config_dir().map(|dir| dir.join("themes"))
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        let mut files: Vec<_> = entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        files.sort();
        for file in files {
            let loaded = std::fs::read_to_string(&file)
                .map_err(anyhow::Error::from)
                .and_then(|text| registry.load_themes_from_str(&text));
            if let Err(error) = loaded {
                problems
                    .unreadable
                    .push(format!("{}: {error:#}", file.display()));
            }
        }
    }
    for (name, config) in registry.themes() {
        if !builtin.contains(name) {
            let mut issues = palette.issues(config);
            if let Some(message) = contrast_message(&mut issues) {
                problems.contrast.insert(name.clone(), message.into());
            }
        }
    }
    cx.set_global(gpui_kit::component::ThemeColorPolicy(Rc::new(
        move |theme| {
            palette.apply(theme);
        },
    )));
    cx.set_global(problems);
    cx.set_global(gpui_kit::component::IconColorPolicy(icons::color));
    fonts::init(cx);
    interaction::install(cx);
}

fn contrast_message(issues: &mut [palette::ContrastIssue]) -> Option<String> {
    if issues.is_empty() {
        return None;
    }
    issues.sort_unstable_by(|a, b| {
        a.repaired
            .cmp(&b.repaired)
            .then_with(|| a.ratio.total_cmp(&b.ratio))
    });
    let roles = issues
        .iter()
        .take(3)
        .map(|issue| format!("{} ({:.2}:1)", issue.role, issue.ratio))
        .collect::<Vec<_>>()
        .join(", ");
    let more = if issues.len() > 3 {
        format!(" и ещё {}", issues.len() - 3)
    } else {
        String::new()
    };
    let status = if issues[0].repaired {
        "Скорректирован контраст"
    } else {
        "Требует проверки контраста"
    };
    Some(format!("{status}: {roles}{more}"))
}

pub(super) fn project_interactions(cx: &mut App) {
    interaction::enforce(cx);
}

/// Names of the registered themes of one appearance, the default first.
pub(super) fn names(dark: bool, cx: &App) -> Vec<SharedString> {
    names_in(ThemeRegistry::global(cx), dark)
}

fn names_in(registry: &ThemeRegistry, dark: bool) -> Vec<SharedString> {
    let fallback = if dark {
        DEFAULT_DARK_THEME
    } else {
        DEFAULT_LIGHT_THEME
    };
    let mut themes: Vec<_> = registry
        .themes()
        .values()
        .filter(|theme| theme.mode.is_dark() == dark)
        .collect();
    // Within one mode the registry puts defaults first, then sorts by
    // folded name. Keep its original order for equal spellings.
    themes.sort_by_cached_key(|theme| (!theme.is_default, theme.name.to_lowercase()));
    let mut names: Vec<_> = themes.into_iter().map(|theme| theme.name.clone()).collect();
    if let Some(at) = names.iter().position(|name| name == fallback) {
        let name = names.remove(at);
        names.insert(0, name);
    }
    names
}

/// Installs the named themes for both appearances; a missing name falls
/// back to the bundled theme. The caller then applies the current mode.
pub(super) fn select(names: &ThemeNames, interface_font: Option<&str>, cx: &mut App) {
    let dark = pick(&names.dark, ThemeMode::Dark, DEFAULT_DARK_THEME, cx);
    let light = pick(&names.light, ThemeMode::Light, DEFAULT_LIGHT_THEME, cx);
    let dark = dark.map(|config| fonts::configure(config, interface_font, cx));
    let light = light.map(|config| fonts::configure(config, interface_font, cx));
    let theme = Theme::global_mut(cx);
    if let Some(dark) = dark {
        theme.dark_theme = dark;
    }
    if let Some(light) = light {
        theme.light_theme = light;
    }
}

pub(super) use fonts::{installed, resolve};

fn pick(name: &str, mode: ThemeMode, fallback: &str, cx: &App) -> Option<Rc<ThemeConfig>> {
    let themes = ThemeRegistry::global(cx).themes();
    themes
        .get(name)
        .filter(|theme| theme.mode == mode)
        .or_else(|| themes.get(fallback))
        .cloned()
}

/// Russian names of the themes that come with the client.
pub(super) fn label(name: &str) -> SharedString {
    match name {
        "Proteus Graphite" => "Графит".into(),
        "Proteus Slate" => "Сланец".into(),
        "Proteus Light" => "Светлая".into(),
        "Default Dark" => "Чёрная".into(),
        "Default Light" => "Белая".into(),
        other => SharedString::from(other.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn appearance_picker_keeps_registry_order_and_default_with_case_ties() {
        let mut registry = ThemeRegistry::default();
        registry.load_themes_from_str(BUNDLED).unwrap();
        registry
            .load_themes_from_str(
                r#"{"name":"Fixture","themes":[
                    {"name":"Ёлка","mode":"dark","is_default":true},
                    {"name":"ЁЛКА","mode":"dark","is_default":true},
                    {"name":"Ångström","mode":"light"},
                    {"name":"ångström","mode":"light"},
                    {"name":"A dark option","mode":"dark"}
                ]}"#,
            )
            .unwrap();
        for (dark, fallback) in [(true, DEFAULT_DARK_THEME), (false, DEFAULT_LIGHT_THEME)] {
            let expected: Vec<_> = registry
                .sorted_themes()
                .into_iter()
                .filter(|theme| theme.mode.is_dark() == dark)
                .filter(|theme| theme.name != fallback)
                .map(|theme| theme.name.clone())
                .collect();
            let names = names_in(&registry, dark);
            assert_eq!(names[0], fallback);
            assert_eq!(names[1..], expected);
        }
    }
}
