//! Reuse complete word measurements within a single editor wrapping pass.
//! No source text, shaped runs or font decisions live past that pass.
use super::{CosmicTextSystem, FontId, FontRun, Pixels, PlatformTextSystem};
use smallvec::SmallVec;
use std::collections::HashMap;
use unicode_bidi::{BidiClass, bidi_class};
use unicode_linebreak::linebreaks;
use unicode_segmentation::GraphemeCursor;

pub(super) fn probe(
    system: &CosmicTextSystem,
    font: FontId,
    size: Pixels,
) -> Option<gpui::LineWidthProbe<'_>> {
    // A named fallback can depend on the preceding grapheme. When a glyph
    // sink is installed, keep reporting complete original lines, not words.
    let state = system.0.read();
    if state.missing_glyph_sink.is_some() || !state.loaded_font(font).user_fallback_chain.is_empty()
    {
        return None;
    }
    let mut cache = HashMap::<Box<str>, Pixels>::new();
    Some(Box::new(move |text| {
        measure(text, |word| {
            if let Some(width) = cache.get(word) {
                return *width;
            }
            let runs = [FontRun {
                len: word.len(),
                font_id: font,
            }];
            let width = system.layout_line(word, size, &runs).width;
            if word.len() <= 96 {
                if cache.len() >= 1024 {
                    cache.clear();
                }
                cache.insert(word.into(), width);
            }
            width
        })
    }))
}

/// cosmic-text 0.19 ShapeSpan::build shapes each line-break unit and
/// each trailing space independently. For an unwrapped, single LTR span,
/// ShapeLine::layout_spans adds ShapeWord widths in that order (f32).
/// Only decompose when the native and standalone word boundaries agree.
fn measure(text: &str, mut width: impl FnMut(&str) -> Pixels) -> Option<Pixels> {
    if !(8..=1024).contains(&text.len()) || !text.contains(' ') {
        return None;
    }
    // ASCII spaces only need a grapheme check next to non-ASCII characters
    // (e.g. a spacing mark may attach to the preceding space). We never
    // split inside a word, including ligatures or emoji presentation spans.
    let boundary = |at| {
        GraphemeCursor::new(at, text.len(), true)
            .is_boundary(text, 0)
            .unwrap_or(false)
    };
    for (at, ch) in text.char_indices() {
        if ch.is_ascii() {
            if ch.is_ascii_control() {
                return None;
            }
            continue;
        }
        let end = at + ch.len_utf8();
        if ch.is_whitespace()
            || !matches!(bidi_class(ch), BidiClass::L | BidiClass::EN | BidiClass::ON)
            || (text[..at].ends_with(' ') && !boundary(at))
            || (text[end..].starts_with(' ') && !boundary(end))
        {
            return None;
        }
    }
    let mut words = SmallVec::<[(&str, usize); 16]>::new();
    let mut start = 0;
    for (end, _) in linebreaks(text) {
        let part = &text[start..end];
        let word = part.trim_end_matches(' ');
        // A break not at a space can span programming ligatures. A space
        // inside a word isn't necessarily a break (e.g. before punctuation).
        if (end < text.len() && word.len() == part.len()) || word.contains(' ') {
            return None;
        }
        if !word.is_empty() && linebreaks(word).next()?.0 != word.len() {
            return None;
        }
        words.push((word, part.len() - word.len()));
        start = end;
    }
    // Only start shaping after validating the entire input. A late CJK
    // break, for example, should not cause the prefix to be shaped twice.
    let mut total = gpui::px(0.);
    for (word, spaces) in words {
        if !word.is_empty() {
            total += width(word);
        }
        for _ in 0..spaces {
            total += width(" ");
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{IBM_PLEX, LILEX, NOTO_EMOJI};
    use super::*;
    use gpui::{FontFallbacks, font, px};
    use std::borrow::Cow;

    #[test]
    fn measured_words_are_bit_exact_for_every_accepted_prefix() -> anyhow::Result<()> {
        let system = CosmicTextSystem::new_without_system_fonts("IBM Plex Sans");
        system.add_fonts(vec![
            Cow::Borrowed(IBM_PLEX),
            Cow::Borrowed(LILEX),
            Cow::Borrowed(NOTO_EMOJI),
        ])?;
        for family in ["IBM Plex Sans", "Lilex"] {
            let font_id = system.font_id(&font(family))?;
            for size in [px(12.375), px(17.), px(23.25)] {
                let mut probe = system.line_width_probe(font_id, size).unwrap();
                for source in [
                    "short  file café title",
                    "Example №00042 — Привет GPU! 12345678901234567890123456789. Test 🐦",
                    "0123456   -800 19.99 12,345.00",
                    "A soft wrap before      emoji 🏆",
                    "office  ffi   fluff ꝏ ẞ щука ℤ",
                    "        ",
                    "  Проверка формата 0042  номер один    ",
                    "office ffi AVATAR aVa To -> => 123.45",
                    "   test  👋 Привет GPU! 12345678901234567890123456789. Test 🐦",
                    "One_two  . / ( ) + !!! 3.14 /path",
                    "Сообщение 12345  short 中文 long",
                    "A \u{0600}   \u{0301}  \u{200d}",
                ] {
                    for end in source.char_indices().map(|(i, _)| i).chain([source.len()]) {
                        let text = &source[..end];
                        let Some(actual) = probe(text) else { continue };
                        let expected =
                            system.layout_line(text, size, &[FontRun { len: end, font_id }]);
                        assert_eq!(actual, expected.width, "{family} {text:?} at {size:?}");
                    }
                }
                for text in [
                    "plain  message  ",
                    "Проверка связи",
                    "Example №123 — Привет 🐦",
                ] {
                    assert!(probe(text).is_some(), "probe did not handle {text:?}");
                }
                for unsupported in [
                    "Hello\tworld ",
                    "x  אבג def",
                    "test \u{202a}Abc",
                    "two  \u{301}  text",
                    "new line\n",
                    "text \u{00a0} foo",
                ] {
                    assert_eq!(probe(unsupported), None, "{unsupported:?}");
                }
            }
        }
        let mut custom = font("IBM Plex Sans");
        custom.fallbacks = Some(FontFallbacks::from_fonts(vec!["Lilex".into()]));
        let id = system.font_id(&custom)?;
        assert!(system.line_width_probe(id, px(17.)).is_none());
        Ok(())
    }

    #[test]
    fn late_unsupported_breaks_do_not_speculatively_shape_words() {
        for text in [
            "one two three 中文",
            "example words|> test-letters",
            "example file \u{093e}",
            "prefix \u{200d} text",
        ] {
            assert_eq!(
                measure(text, |_| panic!("unexpected shaping for {text:?}")),
                None
            );
        }
    }

    #[test]
    fn font_reload_and_missing_glyph_reporting_use_normal_layout() -> anyhow::Result<()> {
        use std::sync::Arc;
        struct Sink;
        impl gpui::MissingGlyphSink for Sink {
            fn report(&self, _: Vec<gpui::MissingGlyph>) {}
        }
        let backend = Arc::new(CosmicTextSystem::new_without_system_fonts("IBM Plex Sans"));
        let system = Arc::new(gpui::TextSystem::new(backend.clone()));
        system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
        let window = gpui::WindowTextSystem::new(system.clone());
        let face = font("IBM Plex Sans");
        let mut probe = window.line_width_probe(&face, px(16.));
        let text = "Probe with fallback";
        assert!(probe(text).is_some());
        system.add_fonts(vec![Cow::Borrowed(LILEX)])?;
        assert!(probe(text).is_none());
        assert!(window.line_width_probe(&face, px(16.))(text).is_some());
        backend.set_missing_glyph_sink(Some(Arc::new(Sink)));
        assert!(window.line_width_probe(&face, px(16.))(text).is_none());
        Ok(())
    }
}
