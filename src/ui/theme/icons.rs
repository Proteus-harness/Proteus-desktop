use gpui_kit::component::{IconTone, Theme, readable_on};
use gpui_kit::{Hsla, black, white};

pub(in crate::ui) fn color(tone: IconTone, theme: &Theme) -> Hsla {
    match tone {
        IconTone::Accent | IconTone::Success | IconTone::Warning | IconTone::Danger => {
            readable_on(seed(tone, theme), &surfaces(theme), theme.foreground, 4.5)
        }
        _ => seed(tone, theme),
    }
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
