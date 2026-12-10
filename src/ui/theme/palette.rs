use std::{rc::Rc, sync::Arc};

use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::{
    Colorize as _, Theme, ThemeColor, ThemeConfig, ThemeToken, contrast_ratio, readable_on,
};
use gpui_kit::{Hsla, black, white};

use crate::ui::kit::{composer_background, composer_dock_background};

const TEXT_CONTRAST: f32 = 4.5;

pub(super) struct Palette {
    dark_highlight: Arc<HighlightTheme>,
    light_highlight: Arc<HighlightTheme>,
}

pub(super) struct ContrastIssue {
    pub role: &'static str,
    pub ratio: f32,
    pub repaired: bool,
}

impl Palette {
    pub(super) fn new(dark: &Rc<ThemeConfig>, light: &Rc<ThemeConfig>) -> Self {
        let mut theme = Theme::default();
        theme.apply_config(dark);
        let dark_highlight = theme.highlight_theme.clone();
        theme.apply_config(light);
        Self {
            dark_highlight,
            light_highlight: theme.highlight_theme,
        }
    }

    pub(super) fn apply(&self, theme: &mut Theme) {
        self.resolve(theme, None);
    }

    pub(super) fn issues(&self, config: &Rc<ThemeConfig>) -> Vec<ContrastIssue> {
        let mut theme = Theme::default();
        theme.apply_config(config);
        let mut issues = Vec::new();
        self.resolve(&mut theme, Some(&mut issues));
        issues
    }

    fn resolve(&self, theme: &mut Theme, mut issues: Option<&mut Vec<ContrastIssue>>) {
        let (config, highlight, default) = if theme.is_dark() {
            (&theme.dark_theme, &self.dark_highlight, ThemeColor::dark())
        } else {
            (
                &theme.light_theme,
                &self.light_highlight,
                ThemeColor::light(),
            )
        };
        // Applying a sparse custom theme must not keep the highlighting of the
        // previous theme, especially across a light/dark switch.
        if config.highlight.is_none() {
            theme.highlight_theme.clone_from(highlight);
        }

        let backdrop = default.background.blend(theme.background);
        let [sidebar, card, popup, composer, dock] = [
            theme.sidebar,
            theme.group_box,
            theme.popover,
            composer_background(theme),
            composer_dock_background(theme),
        ]
        .map(|fill| backdrop.blend(fill));
        let disclosure = card.blend(theme.accordion);
        let [card_input, nested_input] =
            [card, disclosure].map(|surface| surface.blend(theme.input_background()));
        let sidebar_selection = sidebar.blend(theme.sidebar_accent);
        let tab_bar = backdrop.blend(theme.tab_bar);
        let tab_surfaces = [
            sidebar,
            tab_bar,
            sidebar.blend(theme.tab_active),
            tab_bar.blend(theme.tab_active),
            sidebar.blend(theme.list_hover),
            tab_bar.blend(theme.list_hover),
        ];
        let surfaces = [backdrop, sidebar, card, disclosure, popup, composer, dock];
        let [settings_hover, settings_active] = [theme.panel_header_hover, theme.list_active]
            .map(|state| theme.input_background().blend(state));
        let text_surfaces = [
            backdrop,
            sidebar,
            sidebar_selection,
            card,
            disclosure,
            popup,
            backdrop.blend(theme.input_background()),
            card_input,
            nested_input,
            composer,
            dock,
            card.blend(theme.list_active),
            card.blend(theme.list_hover),
            card.blend(settings_hover),
            disclosure.blend(settings_hover),
            card.blend(settings_active),
            disclosure.blend(settings_active),
        ];

        let preferred = default.foreground;
        macro_rules! text {
            ($name:ident, $role:literal, $surfaces:expr, $preferred:expr) => {{
                let surfaces = $surfaces;
                let authored = theme.$name;
                let ink = readable_on(authored, surfaces, $preferred, TEXT_CONTRAST);
                if let Some(issues) = issues.as_deref_mut() {
                    let ratio = lowest_ratio(authored, surfaces);
                    if ratio < TEXT_CONTRAST {
                        issues.push(ContrastIssue {
                            role: $role,
                            ratio,
                            repaired: lowest_ratio(ink, surfaces) >= TEXT_CONTRAST,
                        });
                    }
                }
                theme.colors.$name = ink;
                theme.tokens.$name = ink.into();
            }};
        }
        text!(foreground, "foreground", &text_surfaces, preferred);
        let foreground = theme.foreground;
        // Selector labels use foreground. The editor's muted placeholder is
        // painted on the field even with the pointer above the input.
        let muted_surfaces = &text_surfaces[..text_surfaces.len() - 4];
        text!(
            muted_foreground,
            "muted.foreground",
            muted_surfaces,
            foreground
        );
        text!(
            chat_secondary_foreground,
            "chat.secondary.foreground",
            &[backdrop],
            foreground
        );
        text!(
            sidebar_foreground,
            "sidebar.foreground",
            &[sidebar, sidebar_selection],
            foreground
        );
        text!(
            sidebar_accent_foreground,
            "sidebar.accent.foreground",
            &[sidebar_selection, sidebar],
            foreground
        );
        text!(
            group_box_foreground,
            "group_box.foreground",
            &[card],
            foreground
        );
        text!(
            group_box_title_foreground,
            "group_box.title.foreground",
            &[card],
            foreground
        );
        text!(
            popover_foreground,
            "popover.foreground",
            &[popup],
            foreground
        );
        // Tabs keep the same ink in every state.
        text!(tab_foreground, "tab.foreground", &tab_surfaces, foreground);
        text!(
            tab_active_foreground,
            "tab.active.foreground",
            &[
                sidebar.blend(theme.tab_active),
                tab_bar.blend(theme.tab_active)
            ],
            foreground
        );
        text!(link, "link", &surfaces, foreground);
        text!(link_hover, "link.hover", &surfaces, foreground);
        text!(link_active, "link.active", &surfaces, foreground);

        // Apply the same rules to the legacy Hsla values and their GPUI
        // renderable tokens, retaining authored fills that already work.
        macro_rules! button {
            ($role:literal, $ink:ident; $normal:ident, $hover:ident, $pressed:ident) => {{
                let source_ink = theme.$ink;
                let source_fills = [
                    theme.tokens.$normal,
                    theme.tokens.$hover,
                    theme.tokens.$pressed,
                ];
                let (ink, [normal, hover, pressed]) =
                    button_colors(source_ink, source_fills, &surfaces, foreground);
                if let Some(issues) = issues.as_deref_mut() {
                    let ratio = lowest_button_ratio(source_ink, source_fills, &surfaces);
                    if ratio < TEXT_CONTRAST {
                        issues.push(ContrastIssue {
                            role: $role,
                            ratio,
                            repaired: lowest_button_ratio(ink, [normal, hover, pressed], &surfaces)
                                >= TEXT_CONTRAST,
                        });
                    }
                }
                theme.colors.$ink = ink;
                theme.tokens.$ink = ink.into();
                theme.colors.$normal = normal.color;
                theme.tokens.$normal = normal;
                theme.colors.$hover = hover.color;
                theme.tokens.$hover = hover;
                theme.colors.$pressed = pressed.color;
                theme.tokens.$pressed = pressed;
            }};
        }
        button!("button", button_foreground; button, button_hover, button_active);
        button!("button.secondary", button_secondary_foreground; button_secondary, button_secondary_hover, button_secondary_active);
        button!("button.primary", button_primary_foreground; button_primary, button_primary_hover, button_primary_active);
        button!("button.danger", button_danger_foreground; button_danger, button_danger_hover, button_danger_active);
        button!("button.success", button_success_foreground; button_success, button_success_hover, button_success_active);
        button!("button.warning", button_warning_foreground; button_warning, button_warning_hover, button_warning_active);
        button!("button.info", button_info_foreground; button_info, button_info_hover, button_info_active);
    }
}

fn lowest_ratio(ink: Hsla, surfaces: &[Hsla]) -> f32 {
    surfaces
        .iter()
        .map(|&surface| contrast_ratio(ink, surface))
        .fold(f32::INFINITY, f32::min)
}

fn lowest_button_ratio<const N: usize>(
    ink: Hsla,
    fills: [ThemeToken; 3],
    surfaces: &[Hsla; N],
) -> f32 {
    fills
        .iter()
        .filter_map(|token| token.background.as_solid())
        .map(|fill| lowest_ratio(ink, &surfaces.map(|surface| surface.blend(fill))))
        .fold(f32::INFINITY, f32::min)
}

fn button_colors<const N: usize>(
    ink: Hsla,
    fills: [ThemeToken; 3],
    surfaces: &[Hsla; N],
    preferred: Hsla,
) -> (Hsla, [ThemeToken; 3]) {
    let normal = surfaces.map(|surface| surface.blend(fills[0].color));
    let ink = readable_on(ink, &normal, preferred, TEXT_CONTRAST);
    let fills = fills.map(|token| {
        // GPUI exposes a representative color for a gradient, not the
        // interpolation it paints. Keep the authored gradient in that case.
        let Some(fill) = token.background.as_solid() else {
            return token;
        };
        let readable = |fill| {
            surfaces
                .iter()
                .all(|surface| contrast_ratio(ink, surface.blend(fill)) >= TEXT_CONTRAST)
        };
        if readable(fill) {
            return token;
        }

        // Repair only the state whose fill fails. A bad pressed color must
        // not discard the normal and hover colors from the selected theme.
        let goal = if contrast_ratio(ink, white()) > contrast_ratio(ink, black()) {
            white()
        } else {
            black()
        };
        let (mut low, mut high) = (0., 1.);
        for _ in 0..12 {
            let mid = (low + high) / 2.;
            if readable(fill.mix_oklab(goal, mid)) {
                high = mid;
            } else {
                low = mid;
            }
        }
        fill.mix_oklab(goal, high).into()
    });
    (ink, fills)
}
