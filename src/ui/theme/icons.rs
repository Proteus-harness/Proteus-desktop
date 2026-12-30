use std::cell::RefCell;

use gpui_kit::component::{IconTone, Theme, readable_on};
use gpui_kit::{Hsla, black, white};

/// The semantic glyph policy depends on these seven palette colors and mode,
/// not a theme's identity. Themes can change in place (including test and
/// exported phone palettes), so use the exact float bits rather than IDs.
#[derive(Clone, Copy)]
struct GlyphKey {
    colors: [[u32; 4]; 7],
    dark: bool,
}

impl GlyphKey {
    fn bits(color: Hsla) -> [u32; 4] {
        [color.h, color.s, color.l, color.a].map(f32::to_bits)
    }

    fn matches(&self, ink: Hsla, theme: &Theme) -> bool {
        // Theme changes usually invalidate mode or a primary background
        // early. Do not construct or copy the full key on a cache probe.
        self.dark == theme.is_dark()
            && self.colors[1] == Self::bits(theme.foreground)
            && self.colors[2] == Self::bits(theme.background)
            && self.colors[0] == Self::bits(ink)
            && self.colors[3] == Self::bits(theme.group_box)
            && self.colors[4] == Self::bits(theme.accordion)
            && self.colors[5] == Self::bits(theme.sidebar)
            && self.colors[6] == Self::bits(theme.popover)
    }

    fn new(ink: Hsla, theme: &Theme) -> Self {
        Self {
            colors: [
                ink,
                theme.foreground,
                theme.background,
                theme.group_box,
                theme.accordion,
                theme.sidebar,
                theme.popover,
            ]
            .map(Self::bits),
            dark: theme.is_dark(),
        }
    }
}

type GlyphSlot = Option<(GlyphKey, Hsla)>;

#[derive(Clone, Copy)]
struct GlyphCache {
    slots: [GlyphSlot; 2],
    next: usize,
}

impl GlyphCache {
    const EMPTY: Self = Self {
        slots: [None; 2],
        next: 0,
    };
}

thread_local! {
    // At most two palettes per semantic role, including alternating windows.
    // No retained theme, heap allocation, or dependence on invalidation events.
    static GLYPHS: RefCell<[GlyphCache; 4]> = const { RefCell::new([GlyphCache::EMPTY; 4]) };
}

pub(in crate::ui) fn color(tone: IconTone, theme: &Theme) -> Hsla {
    let slot = match tone {
        IconTone::Accent => 0,
        IconTone::Success => 1,
        IconTone::Warning => 2,
        IconTone::Danger => 3,
        _ => return seed(tone, theme),
    };
    cached_color(slot, seed(tone, theme), theme)
}

#[inline(never)]
fn cached_color(slot: usize, ink: Hsla, theme: &Theme) -> Hsla {
    let resolve = || readable_on(ink, &surfaces(theme), theme.foreground, 4.5);
    GLYPHS
        .try_with(|cache| {
            let Ok(mut cache) = cache.try_borrow_mut() else {
                return resolve();
            };
            let cache = &mut cache[slot];
            for (saved, result) in cache.slots.iter().flatten() {
                if saved.matches(ink, theme) {
                    return *result;
                }
            }
            let result = resolve();
            cache.slots[cache.next] = Some((GlyphKey::new(ink, theme), result));
            cache.next ^= 1;
            result
        })
        .unwrap_or_else(|_| resolve())
}

pub(in crate::ui) fn danger_text(theme: &Theme) -> Hsla {
    color(IconTone::Danger, theme)
}

pub(in crate::ui) fn success_text(theme: &Theme) -> Hsla {
    color(IconTone::Success, theme)
}

pub(in crate::ui) fn warning_text(theme: &Theme) -> Hsla {
    color(IconTone::Warning, theme)
}

pub(in crate::ui) fn color_on(tone: IconTone, background: Hsla, theme: &Theme) -> Hsla {
    match tone {
        IconTone::Custom(color) => color,
        _ => readable_on(
            seed(tone, theme),
            &[window_background(theme).blend(background)],
            theme.foreground,
            4.5,
        ),
    }
}

pub(in crate::ui) struct ToneSurface {
    pub ink: Hsla,
    pub fill: Hsla,
}

/// Resolve a badge's ink after mixing its translucent tint with the panel.
pub(in crate::ui) fn tone_surface(tone: IconTone, tint: f32, theme: &Theme) -> ToneSurface {
    let color = seed(tone, theme);
    let fill = color.opacity(tint);
    let ink = match tone {
        IconTone::Custom(_) => color,
        _ => readable_on(
            color,
            &surfaces(theme).map(|surface| surface.blend(fill)),
            theme.foreground,
            4.5,
        ),
    };
    ToneSurface { ink, fill }
}

/// The quiet edge used by notices, paired with the same hue as their text.
pub(in crate::ui) fn tone_border(tone: IconTone, theme: &Theme) -> Hsla {
    seed(tone, theme).opacity(0.4)
}

fn seed(tone: IconTone, theme: &Theme) -> Hsla {
    match tone {
        IconTone::Normal => theme.foreground,
        IconTone::Muted => theme.muted_foreground,
        IconTone::Selected => theme.sidebar_accent_foreground,
        IconTone::Accent => theme.link,
        IconTone::Success => theme.success,
        IconTone::Warning => theme.warning,
        IconTone::Danger => theme.danger,
        IconTone::Custom(color) => color,
    }
}

fn window_background(theme: &Theme) -> Hsla {
    let window = if theme.is_dark() { black() } else { white() };
    window.blend(theme.background)
}

fn surfaces(theme: &Theme) -> [Hsla; 5] {
    let background = window_background(theme);
    [
        background,
        background.blend(theme.group_box),
        background.blend(theme.accordion),
        background.blend(theme.sidebar),
        background.blend(theme.popover),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{component::contrast_ratio, rgb};

    #[::core::prelude::v1::test]
    fn semantic_glyph_cache_matches_all_palette_inputs_and_mutations() {
        let mut theme = Theme::default();
        let tones = [
            IconTone::Accent,
            IconTone::Success,
            IconTone::Warning,
            IconTone::Danger,
            IconTone::Normal,
            IconTone::Muted,
            IconTone::Selected,
            IconTone::Custom(black()),
        ];
        let check = |theme: &Theme| {
            for tone in tones {
                let ink = seed(tone, theme);
                let expected = match tone {
                    IconTone::Accent | IconTone::Success | IconTone::Warning | IconTone::Danger => {
                        readable_on(ink, &surfaces(theme), theme.foreground, 4.5)
                    }
                    _ => ink,
                };
                assert_eq!(color(tone, theme), expected);
            }
        };
        check(&theme);
        let mut other = theme.clone();
        other.background = white();
        other.foreground = black();
        other.mode = if theme.is_dark() {
            gpui_kit::component::ThemeMode::Light
        } else {
            gpui_kit::component::ThemeMode::Dark
        };
        for _ in 0..8 {
            check(&theme);
            check(&other);
        }
        // Every relevant field can change independently of the Theme identity.
        for tint in [
            rgb(0x777777).into(),
            black(),
            white(),
            Hsla { a: 0.4, ..white() },
        ] {
            theme.background = tint;
            check(&theme);
            theme.group_box = tint;
            check(&theme);
            theme.accordion = tint;
            check(&theme);
            theme.sidebar = tint;
            check(&theme);
            theme.popover = tint;
            check(&theme);
            theme.foreground = tint;
            check(&theme);
            theme.link = tint;
            check(&theme);
            theme.success = tint;
            check(&theme);
            theme.warning = tint;
            check(&theme);
            theme.danger = tint;
            check(&theme);
        }
        // Cache unavailable during reentrant resolution: exact fallback.
        GLYPHS.with(|cache| {
            let _held = cache.borrow_mut();
            check(&theme);
        });
    }

    #[::core::prelude::v1::test]
    fn status_ink_contrasts_with_the_light_surfaces_and_the_badge_overlay() {
        let mut theme = Theme::default();
        theme.background = white();
        theme.foreground = rgb(0x191919).into();
        theme.group_box = rgb(0xf4f4f4).into();
        theme.accordion = rgb(0xebebeb).into();
        theme.sidebar = rgb(0xfafafa).into();
        theme.popover = white();
        theme.danger = rgb(0xef4444).into();
        theme.warning = rgb(0xeab308).into();
        theme.success = rgb(0x22c55e).into();
        for tone in [IconTone::Danger, IconTone::Warning, IconTone::Success] {
            let badge = tone_surface(tone, 0.1, &theme);
            for surface in surfaces(&theme) {
                assert!(contrast_ratio(color(tone, &theme), surface) >= 4.5);
                assert!(contrast_ratio(badge.ink, surface.blend(badge.fill)) >= 4.5);
            }
        }
    }
}
