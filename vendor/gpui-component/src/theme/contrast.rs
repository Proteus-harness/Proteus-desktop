use gpui::{Hsla, Rgba, black, white};
use smallvec::SmallVec;

/// Contrast after compositing ink over its final opaque background.
pub fn contrast_ratio(ink: Hsla, background: Hsla) -> f32 {
    let background = Rgba::from(background);
    ratio(
        luminance(background.blend(ink.into())),
        luminance(background),
    )
}

/// Keep the ink if it meets the contrast target on every supplied background.
/// Otherwise give it enough of the preferred foreground to become readable.
/// Backgrounds with different brightness may have no shared readable ink.
pub fn readable_on(ink: Hsla, backgrounds: &[Hsla], preferred_ink: Hsla, minimum: f32) -> Hsla {
    let backgrounds: SmallVec<[(Rgba, f32); 8]> = backgrounds
        .iter()
        .map(|&background| {
            let background = Rgba::from(background);
            (background, luminance(background))
        })
        .collect();
    let score = |ink: Hsla| {
        let color = Rgba::from(ink);
        let solid = ink.is_opaque().then(|| luminance(color));
        backgrounds
            .iter()
            .map(|&(surface, brightness)| {
                let text = solid.unwrap_or_else(|| luminance(surface.blend(color)));
                ratio(text, brightness)
            })
            .fold(f32::INFINITY, f32::min)
    };
    if score(ink) >= minimum {
        return ink;
    }

    let ink = Hsla { a: 1., ..ink };
    if score(ink) >= minimum {
        return ink;
    }
    let preferred = Hsla {
        a: 1.,
        ..preferred_ink
    };
    let toward = if score(preferred) >= minimum {
        preferred
    } else {
        let mut best = (preferred, score(preferred));
        for color in [black(), white()] {
            let contrast = score(color);
            if contrast > best.1 {
                best = (color, contrast);
            }
        }
        best.0
    };
    if score(toward) < minimum {
        return toward;
    }

    let mut low = 0.;
    let mut high = 1.;
    let mut readable = toward;
    for _ in 0..8 {
        let midpoint = (low + high) / 2.;
        let candidate = ink.blend(Hsla {
            a: midpoint,
            ..toward
        });
        if score(candidate) >= minimum {
            high = midpoint;
            readable = candidate;
        } else {
            low = midpoint;
        }
    }
    readable
}

fn ratio(foreground: f32, background: f32) -> f32 {
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

fn luminance(Rgba { r, g, b, .. }: Rgba) -> f32 {
    let linear = |value: f32| {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::rgb;

    #[test]
    fn contrast_uses_composited_ink() {
        let background: Hsla = white();
        let translucent = Hsla { a: 0.5, ..black() };
        assert!(contrast_ratio(black(), background) > 20.99);
        assert!(contrast_ratio(translucent, background) < 4.0);
        assert!(
            contrast_ratio(
                readable_on(translucent, &[background], black(), 4.5),
                background
            ) >= 4.5
        );
    }

    #[test]
    fn readable_color_preserves_matching_ink_and_recovers_from_unreadable_preference() {
        let ink: Hsla = rgb(0xff8700).into();
        assert_eq!(readable_on(ink, &[black()], white(), 4.5), ink);
        let corrected = readable_on(ink, &[white()], white(), 4.5);
        assert!(contrast_ratio(corrected, white()) >= 4.5);
        assert!(corrected.s > 0.);
    }
}
