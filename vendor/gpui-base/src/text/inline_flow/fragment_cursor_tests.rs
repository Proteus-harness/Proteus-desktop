use super::*;

// Test the native 1.1.0 cursor's remaining slice before the wrapper narrows
// it to a safe cut. Its allocation and element boundaries must be stable.
fn advance_to<'a, 'b>(
    cursor: &'b mut WrapFragments<'a>,
    skip: usize,
) -> &'b [WrapLineFragment<'a>] {
    cursor.start_line(skip);
    &cursor.fragments[cursor.ix..]
}

fn next_wrap(
    wrapper: &mut gpui::LineWrapperHandle,
    fragments: &[WrapLineFragment],
    wrap_width: Pixels,
    start: usize,
    end: usize,
) -> usize {
    wrapper
        .wrap_line(fragments, wrap_width, gpui::IndentAdjustment::SameIndent)
        .next()
        .map_or(end, |boundary| (start + boundary.ix).min(end))
}

// Exact previous helper, retained solely as a differential oracle. Source:
// Proteus-desktop e523cee vendor/gpui-base/src/text/inline_flow.rs:1531-1558.
fn original_fragments_from<'a>(
    fragments: &[WrapLineFragment<'a>],
    skip: usize,
) -> Vec<WrapLineFragment<'a>> {
    let mut offset = 0;
    let mut out = Vec::with_capacity(fragments.len());
    for fragment in fragments {
        let len = match fragment {
            WrapLineFragment::Text { text } => text.len(),
            WrapLineFragment::Element { len_utf8, .. } => *len_utf8,
        };
        if offset + len <= skip {
            offset += len;
            continue;
        }
        out.push(match fragment {
            WrapLineFragment::Text { text } => {
                WrapLineFragment::text(&text[skip.saturating_sub(offset)..])
            }
            WrapLineFragment::Element { width, len_utf8 } => {
                WrapLineFragment::element(*width, *len_utf8)
            }
        });
        offset += len;
    }
    out
}

#[derive(Clone, Copy)]
enum Spec {
    Text(&'static str),
    Element { width: f32, bytes: usize },
}

fn fragments(specs: &[Spec]) -> Vec<WrapLineFragment<'static>> {
    specs
        .iter()
        .map(|spec| match spec {
            Spec::Text(text) => WrapLineFragment::text(text),
            Spec::Element { width, bytes } => WrapLineFragment::element(px(*width), *bytes),
        })
        .collect()
}

fn trace(fragments: &[WrapLineFragment<'_>]) -> Vec<(u8, String, u32, usize)> {
    fragments
        .iter()
        .map(|fragment| match fragment {
            WrapLineFragment::Text { text } => (0, (*text).to_owned(), 0, text.len()),
            WrapLineFragment::Element { width, len_utf8 } => {
                (1, String::new(), f32::from(*width).to_bits(), *len_utf8)
            }
        })
        .collect()
}

fn boundaries(specs: &[Spec]) -> Vec<usize> {
    let mut out = vec![0];
    let mut offset = 0;
    for spec in specs {
        match spec {
            Spec::Text(text) => {
                out.extend(text.char_indices().map(|(index, _)| offset + index));
                offset += text.len();
            }
            Spec::Element { bytes, .. } => offset += bytes,
        }
        out.push(offset);
    }
    out.push(offset + 3);
    out.sort_unstable();
    out.dedup();
    out
}

#[test]
fn forward_fragment_cursor_matches_owned_tails_at_legal_boundaries() {
    let alphabet = [
        Spec::Text(""),
        Spec::Text("ab"),
        Spec::Text("é🦀中"),
        Spec::Text(" \t"),
        Spec::Element {
            width: 7.25,
            bytes: 1,
        },
        Spec::Element {
            width: -0.0,
            bytes: 0,
        },
        Spec::Element {
            width: f32::from_bits(0x7fc01234),
            bytes: 3,
        },
    ];
    for len in 0..=3 {
        for mut code in 0..alphabet.len().pow(len) {
            let specs: Vec<_> = (0..len)
                .map(|_| {
                    let spec = alphabet[code % alphabet.len()];
                    code /= alphabet.len();
                    spec
                })
                .collect();
            let original = fragments(&specs);
            let mut cursor = WrapFragments::new(fragments(&specs));
            let allocation = cursor.fragments.as_ptr();
            let capacity = cursor.fragments.capacity();
            for skip in boundaries(&specs) {
                let expected = original_fragments_from(&original, skip);
                for _ in 0..2 {
                    assert_eq!(
                        trace(advance_to(&mut cursor, skip)),
                        trace(&expected),
                        "len={len}, skip={skip}"
                    );
                    assert_eq!(cursor.fragments.as_ptr(), allocation);
                    assert_eq!(cursor.fragments.capacity(), capacity);
                }
            }
        }
    }
}

#[test]
fn cursor_keeps_whole_elements_and_borrows_text_slices() {
    let specs = [
        Spec::Element {
            width: 9.5,
            bytes: 3,
        },
        Spec::Text("é🦀"),
    ];
    let original = fragments(&specs);
    let mut cursor = WrapFragments::new(fragments(&specs));
    // Production wrapping uses whole element boundaries. Preserve the old
    // helper's whole-element answer even for a monotonically advancing query
    // inside such an element; only Text is ever trimmed.
    for skip in [0, 1, 2, 3, 5, 9] {
        assert_eq!(
            trace(advance_to(&mut cursor, skip)),
            trace(&original_fragments_from(&original, skip))
        );
    }
    let text = "é🦀a中".repeat(128);
    let mut cursor = WrapFragments::new(vec![WrapLineFragment::text(&text)]);
    for (skip, _) in text.char_indices() {
        let [WrapLineFragment::Text { text: rest }] = advance_to(&mut cursor, skip) else {
            panic!("text tail")
        };
        assert_eq!(*rest, &text[skip..]);
        assert_eq!(rest.as_ptr(), text.as_ptr().wrapping_add(skip));
    }
    assert!(advance_to(&mut cursor, text.len()).is_empty());
}

#[gpui::test]
fn borrowed_fragment_tails_keep_real_wrapper_breaks(cx: &mut gpui::TestAppContext) {
    let cases = [
        vec![Spec::Text("  alpha é🦀 beta 中， tail")],
        vec![
            Spec::Text("prefix "),
            Spec::Element {
                width: 38.,
                bytes: 5,
            },
            Spec::Text(" suffix"),
            Spec::Element {
                width: 12.,
                bytes: 1,
            },
        ],
        vec![
            Spec::Text(""),
            Spec::Element {
                width: 7.,
                bytes: 0,
            },
            Spec::Text("a"),
            Spec::Text(""),
            Spec::Element {
                width: 0.,
                bytes: 2,
            },
            Spec::Text(" z"),
        ],
        (0..512)
            .map(|_| Spec::Element {
                width: 1.,
                bytes: 1,
            })
            .collect(),
    ];
    for specs in cases {
        for width in [0.5, 1., 8., 32., 120.] {
            let original = fragments(&specs);
            let end = specs
                .iter()
                .map(|spec| match spec {
                    Spec::Text(text) => text.len(),
                    Spec::Element { bytes, .. } => *bytes,
                })
                .sum();
            let mut cursor = WrapFragments::new(fragments(&specs));
            let mut old_wrapper = cx
                .text_system()
                .line_wrapper(gpui::TextStyle::default().font(), px(16.));
            let mut new_wrapper = cx
                .text_system()
                .line_wrapper(gpui::TextStyle::default().font(), px(16.));
            let mut start = 0;
            while start < end {
                let old_tail = original_fragments_from(&original, start);
                let new_tail = advance_to(&mut cursor, start);
                let old_end = next_wrap(&mut old_wrapper, &old_tail, px(width), start, end);
                let new_end = next_wrap(&mut new_wrapper, new_tail, px(width), start, end);
                assert_eq!(new_end, old_end, "width={width}, start={start}");
                assert!(new_end > start);
                // Overflow tightening uses the SAME tail repeatedly. Narrow
                // budgets must not mutate either tail or their byte origin.
                for budget in [width * 0.75, width * 0.5] {
                    assert_eq!(
                        next_wrap(&mut new_wrapper, new_tail, px(budget), start, end),
                        next_wrap(&mut old_wrapper, &old_tail, px(budget), start, end),
                    );
                }
                start = new_end;
            }
        }
    }
}
