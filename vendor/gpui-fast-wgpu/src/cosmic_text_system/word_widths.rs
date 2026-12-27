//! Reuse complete word measurements within a single editor wrapping pass.
//! No source text, shaped runs or font decisions live past that pass.
use super::{CosmicTextSystem, CosmicTextSystemState, FontId, FontRun, Pixels};
use cosmic_text::{AttrsList, ShapeSpan, Shaping};
use smallvec::{SmallVec, smallvec};
use std::collections::HashMap;
use unicode_bidi::{BidiClass, Level, bidi_class};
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
    let generation = state.font_generation;
    let props = state.font_match_properties(font)?;
    let attrs = AttrsList::new(&props.attributes(font, &props.primary_family_name));
    let mut cache = HashMap::<Box<str>, Advances>::new();
    Some(Box::new(move |text| {
        // Validate all boundaries first. A late unsupported break must not
        // cause the prefix to be shaped once here and again by layout_line.
        let words = groups(text)?;
        // Backend clients may also change fonts or enable diagnostics directly.
        // Keep the font set stable for the query, including cache hits.
        let mut state = system.0.write();
        if state.font_generation != generation || state.missing_glyph_sink.is_some() {
            return None;
        }
        let mut total = gpui::px(0.);
        let mut add = |word: &str| {
            if let Some(widths) = cache.get(word) {
                for &width in widths {
                    total += width;
                }
                return;
            }
            let widths = advances(&mut state, font, size, &attrs, word);
            for &width in &widths {
                total += width;
            }
            if word.len() <= 96 && !widths.spilled() {
                if cache.len() >= 1024 {
                    cache.clear();
                }
                cache.insert(word.into(), widths);
            }
        };
        for (word, spaces) in words {
            if !word.is_empty() {
                add(word);
            }
            for _ in 0..spaces {
                add(" ");
            }
        }
        Some(total)
    }))
}

/// Usually one native word, or two when the font leaves an operator split.
/// Never pre-sum a group: the f32 addition order affects wrapping at thresholds.
type Advances = SmallVec<[Pixels; 2]>;

fn advances(
    state: &mut CosmicTextSystemState,
    font: FontId,
    size: Pixels,
    attrs: &AttrsList,
    word: &str,
) -> Advances {
    if !word.is_ascii() {
        // Preserve emoji presentation and any fallback chosen for this word.
        let runs = [FontRun {
            len: word.len(),
            font_id: font,
        }];
        return smallvec![state.layout_line(word, size, &runs).width];
    }
    // Printable ASCII has one LTR span with the primary attributes. Let
    // cosmic-text shape it as usual, but skip bidi resolution, placement and
    // conversion to GPUI glyphs: only ShapeWord::width contributes here.
    let span = ShapeSpan::new(
        &mut state.font_system,
        word,
        attrs,
        0..word.len(),
        false,
        Level::ltr(),
        Shaping::Advanced,
    );
    span.words
        .iter()
        .map(|w| gpui::px(w.width(size.into())))
        .collect()
}

/// cosmic-text 0.19 ShapeSpan::build shapes each line-break unit and
/// each trailing space independently. For an unwrapped, single LTR span,
/// ShapeLine::layout_spans adds ShapeWord widths in that order (f32).
/// Only decompose when the native and standalone word boundaries agree.
fn groups(text: &str) -> Option<SmallVec<[(&str, usize); 16]>> {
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
    let mut words = SmallVec::new();
    let mut start = 0;
    // Candidate boundaries within e.g. `a->b` that the font may join.
    let mut pending = SmallVec::<[usize; 4]>::new();
    for (end, _) in linebreaks(text) {
        let part = &text[start..end];
        let word = part.trim_end_matches(' ');
        if end < text.len() && word.len() == part.len() {
            let [left, right] = [text.as_bytes()[end - 1], text.as_bytes()[end]];
            if !left.is_ascii() || !right.is_ascii() {
                return None;
            }
            // Cosmic may suppress a break between punctuation characters
            // (e.g. -> or |>). Keep that group intact for ShapeSpan.
            if left.is_ascii_punctuation() && right.is_ascii_punctuation() {
                pending.push(end - start);
                continue;
            }
        }
        // Mixed groups may need several independently rounded widths *and*
        // emoji fallback. Only the ASCII path exposes all the word advances.
        if !pending.is_empty() && !word.is_ascii() {
            return None;
        }
        // Removing surrounding text must not change the break opportunities.
        // Keep internal spaces (e.g. in `{ value`) as part of the shaped word.
        if !word.is_empty() {
            let mut breaks = linebreaks(word).map(|(at, _)| at);
            for &at in &pending {
                if breaks.next() != Some(at) {
                    return None;
                }
            }
            if breaks.next() != Some(word.len()) {
                return None;
            }
        }
        pending.clear();
        words.push((word, part.len() - word.len()));
        start = end;
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{IBM_PLEX, LILEX, NOTO_EMOJI};
    use super::*;
    use gpui::{FontFallbacks, PlatformTextSystem, font, px};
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
                    "    if let Some(inner) = store::probe_at(4245).map(|x| x.align_left(ctx)) { trace!(\"valid: {inner:?}\", 4245); }",
                    "open /home/test/projects/src/ui/chat.rs:101:22 for agent-123456; result=Ok(541)",
                    "{ value: 12, file: src/path/to/file.rs, enabled: true }",
                    "values source.txt /foo/bar css-on-off update-change",
                    "  <div> /tmp/Привет🙂 test-слово a.exe /a/文/b/line 12.5",
                    "«пример» { num: 4 } éire /source/path/hello.world",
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
                    "example words|> test-letters",
                    "    if let Some(inner) = store::probe_at(4245).map(|x| x.align_left(ctx)) { trace!(\"valid: {inner:?}\", 4245); }",
                    "value -> file/short.txt",
                    "open /home/test/projects/src/ui/chat.rs",
                    "if let a = get(42).map(|x| x.clone()) { test }",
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
    fn operators_and_paths_keep_exact_widths_across_cache_eviction() -> anyhow::Result<()> {
        let system = CosmicTextSystem::new_without_system_fonts("Lilex");
        system.add_fonts(vec![Cow::Borrowed(LILEX), Cow::Borrowed(IBM_PLEX)])?;
        for family in ["Lilex", "IBM Plex Sans"] {
            let font_id = system.font_id(&font(family))?;
            let size = px(15.375);
            let mut probe = system.line_width_probe(font_id, size).unwrap();
            let mut check = |source: &str| {
                let runs = [FontRun {
                    len: source.len(),
                    font_id,
                }];
                let expected = system.layout_line(source, size, &runs);
                assert_eq!(probe(source), Some(expected.width), "{family} {source:?}");
            };
            // Joins, contextual alternates, no join, several adjacent candidates,
            // and a token too long to retain. Repeat after overflowing the cache.
            let operators = [
                "let map = |x| x |> x.map(f);",
                "a->b => c::d != e && a/b ...",
                "let test = || foo!(x);  // next",
                "x |>|>|>|>|>|>|> result",
                "   { value: 17, file: src/test/one-two.rs }",
            ];
            for text in operators {
                check(text);
            }
            check(&format!("a->{} foo", "n".repeat(128)));
            for i in 0..1030 {
                check(&format!("path src/part{i}/file.rs:47"));
            }
            for text in operators {
                check(text);
            }
        }
        Ok(())
    }

    #[test]
    fn late_unsupported_breaks_reject_the_entire_query() {
        for text in [
            "one two three 中文",
            "example пример|> test-letters",
            "example file \u{093e}",
            "prefix \u{200d} text",
        ] {
            assert!(groups(text).is_none(), "accepted {text:?}");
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
        let id = backend.font_id(&face)?;
        let mut direct = backend.line_width_probe(id, px(16.)).unwrap();
        assert!(direct("example 😄").is_some());
        backend.add_fonts(vec![Cow::Borrowed(NOTO_EMOJI)])?;
        assert!(direct("example 😄").is_none());
        let mut reporting = backend.line_width_probe(id, px(16.)).unwrap();
        assert!(reporting("example 界").is_some());
        backend.set_missing_glyph_sink(Some(Arc::new(Sink)));
        assert!(reporting("example 界").is_none());
        assert!(window.line_width_probe(&face, px(16.))(text).is_none());
        Ok(())
    }
}
