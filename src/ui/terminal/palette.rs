use crate::terminal::Base;
use gpui_kit::component::{Theme, contrast_ratio, readable_on};
use gpui_kit::{Hsla, black, white};

#[derive(Default)]
pub(in crate::ui) struct Palette(Option<(Source, Base)>);

#[derive(PartialEq)]
struct Source {
    foreground: Hsla,
    background: Hsla,
    muted: Hsla,
    hues: [Hsla; 6],
}

impl Palette {
    pub(in crate::ui) fn resolve(&mut self, theme: &Theme) -> Base {
        let source = Source {
            foreground: theme.foreground,
            background: theme.background,
            muted: theme.muted_foreground,
            hues: [
                theme.red,
                theme.green,
                theme.yellow,
                theme.blue,
                theme.magenta,
                theme.cyan,
            ],
        };
        if let Some((previous, palette)) = &self.0
            && *previous == source
        {
            return *palette;
        }
        let palette = source.resolve();
        self.0 = Some((source, palette));
        palette
    }
}

impl Source {
    fn resolve(&self) -> Base {
        let mut ansi = [[0; 3]; 16];
        let background = self.background.alpha(1.);
        let contrast_ink =
            if contrast_ratio(white(), background) > contrast_ratio(black(), background) {
                white()
            } else {
                black()
            };
        // The extra margin keeps the quantized 8-bit color at or above 4.5:1.
        let ink = |color: Hsla| readable_on(color, &[background], contrast_ink, 4.55);

        // Keep black available as a true ANSI background. Bright black and
        // both white entries also serve as text on the terminal's own surface.
        ansi[7] = rgb_bytes(ink(self.foreground));
        ansi[8] = rgb_bytes(ink(self.muted));
        ansi[15] = rgb_bytes(ink(white()));
        for (index, hue) in self.hues.into_iter().enumerate() {
            let normal = ink(hue);
            ansi[1 + index] = rgb_bytes(normal);
            ansi[9 + index] = rgb_bytes(ink(normal.blend(contrast_ink.opacity(0.20))));
        }
        Base {
            foreground: rgb_bytes(self.foreground),
            background: rgb_bytes(background),
            ansi,
        }
    }
}

fn rgb_bytes(color: Hsla) -> [u8; 3] {
    let color = color.to_rgb();
    [color.r, color.g, color.b].map(|value| (value * 255.).round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_text_remains_readable_on_light_and_dark_terminal_surfaces() {
        let color = |rgb| Hsla::from(gpui_kit::rgb(rgb));
        let hues = [0xff6565, 0x81e28e, 0xf9e37a, 0x8cc9ff, 0xf193dd, 0x73d1df].map(color);
        for (foreground, background) in [
            (color(0x242424), white()),
            (color(0xece4da), color(0x272521)),
        ] {
            let palette = Source {
                foreground,
                background,
                muted: color(0x868686),
                hues,
            }
            .resolve();
            for [r, g, b] in &palette.ansi[1..] {
                let ink = color(u32::from_be_bytes([0, *r, *g, *b]));
                assert!(contrast_ratio(ink, background) >= 4.5, "{ink:?}");
            }
        }
    }
}
