//! Compact transport-independent snapshot for the standalone phone build.
//! Resolve named colors, sparse GPUI defaults and contrast **here**. The phone
//! must not carry a second copy of the theme resolver or load user configs.
use super::super::{icons, label};
use super::contrast_tests::effective_themes;
use gpui_kit::{Hsla, Rgba, component::Theme};
use serde_json::{Value, json};

fn rgb(color: Hsla) -> String {
    let c: Rgba = color.into();
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

fn export(t: Theme) -> Value {
    let base = t.background;
    let surface = |color| rgb(base.blend(color));
    let field = base.blend(t.secondary);
    let menu = base.blend(t.popover);
    let disabled = field.blend(t.button_primary.opacity(0.15));
    let mut syntax = serde_json::Map::new();
    // Tree-sitter Bash query roles used by phone tool details.
    for name in [
        "comment", "constant", "function", "keyword", "number", "property", "string",
    ] {
        if let Some(color) = t.highlight_theme.style(name).and_then(|style| style.color) {
            syntax.insert(name.to_owned(), rgb(t.muted.blend(color)).into());
        }
    }
    json!({
        "name": t.theme_name().as_ref(), "label": label(t.theme_name()).as_ref(), "dark": t.is_dark(),
        "colors": {
            "bg": rgb(base), "field": surface(t.secondary), "surface": surface(t.muted),
            "rail": surface(t.sidebar), "selected": rgb(t.sidebar.blend(t.sidebar_accent)),
            "tab_active": rgb(t.sidebar.blend(t.tab_active)), "tab_ink": rgb(t.sidebar.blend(t.tab_foreground)),
            "menu_selected": rgb(menu.blend(t.sidebar_accent)), "menu_hover": rgb(menu.blend(t.list_hover)),
            "marked": rgb(t.list_active_border), "group": surface(t.group_box),
            "track": surface(t.switch), "thumb": surface(t.slider_thumb), "slider": surface(t.slider_bar),
            "input": surface(t.input_background()), "popover": surface(t.popover),
            "hover": surface(t.secondary_hover), "link": surface(t.link), "ink": surface(t.foreground),
            "dim": surface(t.chat_secondary_foreground), "quiet": surface(t.muted_foreground),
            "edge": surface(t.border), "primary": surface(t.primary), "on_primary": rgb(t.primary_foreground),
            "send": rgb(field.blend(t.button_primary)), "send_ink": rgb(t.button_primary_foreground),
            "send_pressed": rgb(field.blend(t.button_primary_active)),
            "send_disabled": rgb(disabled), "send_disabled_ink": rgb(disabled.blend(t.muted_foreground.opacity(0.5))),
            "stop": rgb(field.blend(t.button_danger)), "stop_ink": rgb(t.button_danger_foreground),
            "stop_pressed": rgb(field.blend(t.button_danger_active)), "attach_pressed": rgb(field.blend(t.sidebar_accent)),
            "success": rgb(icons::success_text(&t)), "danger": rgb(icons::danger_text(&t)),
            "warning": rgb(icons::warning_text(&t)), "selection": surface(t.selection),
        }, "syntax": syntax
    })
}

#[::core::prelude::v1::test]
fn phone_palettes_match_resolved_desktop() {
    // Stable order independent of source-file order. One line per theme keeps
    // changes to a single palette local in the mobile snapshot.
    let mut themes = effective_themes().map(export).collect::<Vec<_>>();
    // Ship the picker order, not an approximation based on brand prefixes.
    // Only bundled themes: never inspect the local configuration directory.
    let mut registry = gpui_kit::component::ThemeRegistry::default();
    for source in super::tests::sources() {
        registry.load_themes_from_str(source).unwrap();
    }
    let order: Vec<_> = [true, false]
        .into_iter()
        .flat_map(|dark| super::super::names_in(&registry, dark))
        .collect();
    themes.sort_by_key(|t| {
        order
            .iter()
            .position(|name| name.as_ref() == t["name"].as_str().unwrap())
            .expect("missing theme in desktop settings")
    });
    let rows = themes
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join(",\n");
    let json = format!("[\n{rows}\n]\n");
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui/theme/palettes/phone.json");
    if std::env::var_os("PROTEUS_UPDATE_PHONE_PALETTES").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        std::fs::write(&path, &json).unwrap();
    }
    assert!(
        std::fs::read_to_string(path).is_ok_and(|saved| saved == json),
        "Desktop palettes changed; run this test with PROTEUS_UPDATE_PHONE_PALETTES=1"
    );
}
