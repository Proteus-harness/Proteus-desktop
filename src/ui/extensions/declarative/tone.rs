//! Native color projections shared by extension widgets.

use crate::declarative::widget::Tone;
use gpui_kit::component::{ActiveTheme as _, IconTone};
use gpui_kit::{App, Hsla, rgb};

pub(super) fn icon_tone(tone: Tone) -> IconTone {
    match tone {
        Tone::Default => IconTone::Normal,
        Tone::Muted => IconTone::Muted,
        Tone::Accent => IconTone::Accent,
        Tone::Success => IconTone::Success,
        Tone::Warning => IconTone::Warning,
        Tone::Danger => IconTone::Danger,
        Tone::Color(value) => IconTone::Custom(rgb(value).into()),
    }
}

pub(super) fn tone_color(tone: Tone, cx: &App) -> Hsla {
    crate::ui::theme::glyph_color(icon_tone(tone), cx.theme())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::Theme;

    #[::core::prelude::v1::test]
    fn semantic_tones_follow_active_theme_and_custom_rgb_stays_literal() {
        let app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            cx.set_global(Theme::default());
            let cases: [(Tone, IconTone); 6] = [
                (Tone::Default, IconTone::Normal),
                (Tone::Muted, IconTone::Muted),
                (Tone::Accent, IconTone::Accent),
                (Tone::Success, IconTone::Success),
                (Tone::Warning, IconTone::Warning),
                (Tone::Danger, IconTone::Danger),
            ];
            for (tone, icon) in cases {
                assert_eq!(icon_tone(tone), icon);
                assert_eq!(
                    tone_color(tone, cx),
                    crate::ui::theme::glyph_color(icon, cx.theme())
                );
            }

            let custom: Tone = serde_json::from_value(serde_json::json!("#335577")).unwrap();
            let literal: Hsla = rgb(0x335577).into();
            assert_eq!(custom, Tone::Color(0x335577));
            assert_eq!(icon_tone(custom), IconTone::Custom(literal));
            assert_eq!(tone_color(custom, cx), literal);

            let theme = Theme::global_mut(cx);
            let white = gpui_kit::white();
            theme.background = white;
            theme.group_box = white;
            theme.accordion = white;
            theme.sidebar = white;
            theme.popover = white;
            theme.primary = rgb(0xff00ff).into();
            let link: Hsla = rgb(0x235083).into();
            theme.link = link;
            assert_eq!(tone_color(Tone::Accent, cx), link);
            assert_eq!(tone_color(custom, cx), literal);
        });
    }
}
