// Modified by Longbridge for gpui-fast.
//! Wrapping right-to-left and mixed-direction text in reading order
//! (gpui-kit#3442).
//!
//! The platform shapes a whole paragraph as one line, its glyphs in display
//! order: a paragraph that opens with Arabic is laid out right to left, its
//! opening at the right end. `LineLayout::compute_wrap_boundaries` cuts that
//! line into rows from left to right, so the opening lands on the last row
//! and the closing punctuation opens the first one.
//!
//! Lines are broken in reading order instead (UAX #9 section 3.4): each row
//! takes the next stretch of text that fits, at the line break opportunities
//! of UAX #14, measured by the advances of its glyphs, and keeps those
//! glyphs in the order the whole paragraph displays them. Taking the glyphs
//! of a stretch of text in the paragraph's display order is the same as
//! reordering the stretch on its own with the paragraph's embedding levels
//! (rule L2), so every row reads as it should without shaping it again.
//!
//! The rows are laid end to end in one line, each row's glyphs contiguous, so
//! the wrapped layout keeps upstream's shape: a row is the glyphs between two
//! wrap boundaries. Text without right-to-left characters is left as
//! upstream wraps it.

use crate::text_system::LineWrapper;
use crate::{LineLayout, Pixels, ShapedGlyph, ShapedRun, WrapBoundary, px};
use smallvec::SmallVec;
use std::sync::Arc;

/// Rewraps `layout`, which upstream wrapped at `boundaries`, in reading
/// order when `text` holds right-to-left characters.
pub(crate) fn wrap_in_reading_order(
    layout: Arc<LineLayout>,
    boundaries: SmallVec<[WrapBoundary; 1]>,
    text: &str,
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
) -> (Arc<LineLayout>, SmallVec<[WrapBoundary; 1]>) {
    match wrap_width {
        Some(wrap_width) if !boundaries.is_empty() && has_rtl(text) => {
            let (layout, boundaries) = rewrap(&layout, text, wrap_width, max_lines);
            (Arc::new(layout), boundaries)
        }
        _ => (layout, boundaries),
    }
}

/// For a long line beginning with a known RTL character, the original
/// wrap's positions are only a non-empty trigger for the reading-order
/// reflow. Avoid enumerating line-break opportunities twice.
pub(crate) fn try_rewrap_from_geometry(
    layout: &Arc<LineLayout>,
    text: &str,
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
) -> Option<(Arc<LineLayout>, SmallVec<[WrapBoundary; 1]>)> {
    let wrap_width = wrap_width?;
    if text.len() < 1024
        || max_lines.is_some_and(|max_lines| max_lines <= 1)
        || !text.chars().next().is_some_and(is_rtl_character)
    {
        return None;
    }
    if layout.has_wrap_boundary(text, wrap_width) {
        let (layout, boundaries) = rewrap(layout, text, wrap_width, max_lines);
        Some((Arc::new(layout), boundaries))
    } else {
        Some((layout.clone(), SmallVec::new()))
    }
}

/// Whether `text` holds characters written right to left: Hebrew, Arabic,
/// Syriac, Thaana, N'Ko and the other scripts of their blocks, their
/// presentation forms, or an explicit right-to-left mark or embedding.
fn has_rtl(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(is_rtl_character)
}

fn is_rtl_character(c: char) -> bool {
    matches!(
        c,
        '\u{0590}'..='\u{08FF}'
            | '\u{200F}'
            | '\u{202B}'
            | '\u{202E}'
            | '\u{2067}'
            | '\u{FB1D}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFF}'
            | '\u{10800}'..='\u{10FFF}'
            | '\u{1E800}'..='\u{1EFFF}'
    )
}

/// A glyph of the shaped line, in display order.
struct Placed<'a> {
    run_ix: usize,
    glyph: &'a ShapedGlyph,
    /// How far the next glyph in display order starts after this one.
    advance: Pixels,
}

// Keep the LTR/no-wrap check independent of the bidi reflow work.
#[inline(never)]
fn rewrap(
    layout: &LineLayout,
    text: &str,
    wrap_width: Pixels,
    max_lines: Option<usize>,
) -> (LineLayout, SmallVec<[WrapBoundary; 1]>) {
    // The glyphs in display order, left to right.
    let mut placed: Vec<Placed<'_>> = layout
        .runs
        .iter()
        .enumerate()
        .flat_map(|(run_ix, run)| {
            run.glyphs.iter().map(move |glyph| Placed {
                run_ix,
                glyph,
                advance: px(0.),
            })
        })
        .collect();
    placed.sort_by(|a, b| a.glyph.position.x.0.total_cmp(&b.glyph.position.x.0));

    // Walk right to left so the next visual position is available without a
    // second list of all the glyphs. In particular, keep the stable order of
    // equal-position glyphs (e.g. combining marks and base glyphs).
    let mut next_x = layout.width;
    for placed in placed.iter_mut().rev() {
        let x = placed.glyph.position.x;
        placed.advance = (next_x - x).max(px(0.));
        next_x = x;
    }

    // The clusters in reading order: the text index each starts at and the
    // width of its glyphs.
    let mut clusters: Vec<(usize, Pixels)> = placed
        .iter()
        .map(|glyph| (glyph.glyph.index, glyph.advance))
        .collect();
    clusters.sort_by_key(|(index, _)| *index);
    clusters.dedup_by(|cluster, previous| {
        let same = cluster.0 == previous.0;
        if same {
            previous.1 += cluster.1;
        }
        same
    });

    // Where each row starts, as a position in `clusters`.
    let mut breaks = LineWrapper::break_indices(text).peekable();
    let mut row_starts = vec![0];
    let mut row_start = 0;
    let mut row_width = px(0.);
    let mut last_break = None;
    for (ix, &(index, width)) in clusters.iter().enumerate() {
        while breaks.next_if(|at| *at < index).is_some() {}
        if ix > row_start && breaks.peek() == Some(&index) {
            last_break = Some(ix);
        }
        row_width += width;
        // Trailing white space hangs past the end of its row.
        if text[index..].starts_with(char::is_whitespace) {
            continue;
        }
        if row_width > wrap_width && ix > row_start {
            if max_lines.is_some_and(|max_lines| row_starts.len() >= max_lines) {
                break;
            }
            row_start = last_break.take().unwrap_or(ix);
            row_starts.push(row_start);
            row_width = clusters[row_start..=ix]
                .iter()
                .map(|(_, width)| *width)
                .sum();
        }
    }
    let row_text_starts: Vec<usize> = row_starts.iter().map(|ix| clusters[*ix].0).collect();

    // Each row's glyphs, in display order, rows laid end to end.
    let mut rows: Vec<Vec<&Placed<'_>>> = vec![Vec::new(); row_starts.len()];
    if row_text_starts.len() < 16 {
        for glyph in &placed {
            let row = row_text_starts.partition_point(|start| *start <= glyph.glyph.index) - 1;
            rows[row].push(glyph);
        }
    } else {
        // The glyphs can jump backwards in source order. Reuse the previous
        // lookup only if its exact row boundaries still enclose this index.
        let mut row = 0;
        let mut start = row_text_starts[0];
        let mut end = row_text_starts[1];
        for glyph in &placed {
            let index = glyph.glyph.index;
            if index < start || index >= end {
                row = row_text_starts.partition_point(|start| *start <= index) - 1;
                start = row_text_starts[row];
                end = row_text_starts.get(row + 1).copied().unwrap_or(usize::MAX);
            }
            rows[row].push(glyph);
        }
    }
    let mut runs: Vec<ShapedRun> = Vec::new();
    let mut boundaries = SmallVec::new();
    let mut x = px(0.);
    for (row_ix, row) in rows.iter().enumerate() {
        let mut previous_run = None;
        for glyph in row {
            if previous_run != Some(glyph.run_ix) {
                if previous_run.is_none() && row_ix > 0 {
                    boundaries.push(WrapBoundary {
                        run_ix: runs.len(),
                        glyph_ix: 0,
                    });
                }
                previous_run = Some(glyph.run_ix);
                runs.push(ShapedRun {
                    font_id: layout.runs[glyph.run_ix].font_id,
                    glyphs: Default::default(),
                });
            }
            let mut shaped = glyph.glyph.clone();
            shaped.position.x = x;
            x += glyph.advance;
            runs.last_mut().unwrap().glyphs.push(shaped);
        }
    }

    let layout = LineLayout {
        font_size: layout.font_size,
        width: x,
        ascent: layout.ascent,
        descent: layout.descent,
        runs,
        len: layout.len,
    };
    (layout, boundaries)
}

#[cfg(test)]
mod tests {
    use super::{LineLayout, ShapedRun, WrapBoundary, px, wrap_in_reading_order};
    use crate::{FontId, GlyphId, ShapedGlyph, point};
    use std::sync::Arc;

    /// A line shaped like CoreText shapes `text` as a right-to-left
    /// paragraph whose every character is one glyph `advance` wide: the
    /// characters of `display` (the text in display order, left to right,
    /// each paired with its index in `text`).
    fn shaped(text: &str, display: &[usize], advance: f32) -> LineLayout {
        let glyphs: Vec<_> = display
            .iter()
            .enumerate()
            .map(|(column, &index)| ShapedGlyph {
                id: GlyphId(0),
                position: point(px(advance * column as f32), px(0.)),
                index,
                is_emoji: false,
            })
            .collect();
        LineLayout {
            font_size: px(16.),
            width: px(advance * glyphs.len() as f32),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: crate::ShapedGlyphs::from_vec(glyphs),
            }],
            len: text.len(),
        }
    }

    /// Each row's characters, in display order.
    fn rows(text: &str, layout: &LineLayout, boundaries: &[WrapBoundary]) -> Vec<String> {
        let mut rows = vec![String::new()];
        let mut boundaries = boundaries.iter().peekable();
        for (run_ix, run) in layout.runs.iter().enumerate() {
            for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                if boundaries
                    .next_if_eq(&&WrapBoundary { run_ix, glyph_ix })
                    .is_some()
                {
                    rows.push(String::new());
                }
                rows.last_mut()
                    .unwrap()
                    .push(text[glyph.index..].chars().next().unwrap());
            }
        }
        rows
    }

    /// "אבג def ghi." as a right-to-left paragraph displays, left to right:
    /// ".def ghi גבא", the space after the Hebrew between "ghi" and it.
    fn rtl_paragraph() -> (&'static str, LineLayout) {
        let text = "אבג def ghi.";
        let index = |c: char| text.find(c).unwrap();
        let display: Vec<usize> = [
            index('.'),
            index('d'),
            index('e'),
            index('f'),
            index('f') + 1,
            index('g'),
            index('h'),
            index('i'),
            index('ג') + 2,
            index('ג'),
            index('ב'),
            index('א'),
        ]
        .into();
        (text, shaped(text, &display, 10.))
    }

    #[test]
    fn a_right_to_left_paragraph_opens_on_its_first_row() {
        let (text, layout) = rtl_paragraph();
        let upstream = layout.compute_wrap_boundaries(
            text,
            px(45.),
            None,
            &mut crate::text_system::WrapScratch::default(),
        );
        // Upstream cuts the display order, opening the paragraph last.
        assert!(
            rows(text, &layout, &upstream).last().unwrap().contains('א'),
            "upstream no longer wraps in display order; is this module still needed?"
        );

        let (layout, boundaries) =
            wrap_in_reading_order(Arc::new(layout), upstream, text, Some(px(45.)), None);
        assert_eq!(rows(text, &layout, &boundaries), [" גבא", "def ", ".ghi"]);
    }

    #[test]
    fn rows_are_laid_end_to_end() {
        let (text, layout) = rtl_paragraph();
        let upstream = smallvec::smallvec![WrapBoundary {
            run_ix: 0,
            glyph_ix: 4
        }];
        let (layout, boundaries) =
            wrap_in_reading_order(Arc::new(layout), upstream, text, Some(px(45.)), None);
        let xs: Vec<f32> = layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .map(|g| g.position.x.0)
            .collect();
        assert_eq!(
            xs,
            (0..12)
                .map(|column| column as f32 * 10.)
                .collect::<Vec<_>>()
        );
        assert_eq!(layout.width, px(120.));
        assert_eq!(boundaries.len(), 2);
    }

    #[test]
    fn max_lines_keeps_the_rest_on_the_last_row() {
        let (text, layout) = rtl_paragraph();
        let upstream = smallvec::smallvec![WrapBoundary {
            run_ix: 0,
            glyph_ix: 4
        }];
        let (layout, boundaries) =
            wrap_in_reading_order(Arc::new(layout), upstream, text, Some(px(45.)), Some(2));
        assert_eq!(rows(text, &layout, &boundaries), [" גבא", ".def ghi"]);
    }

    #[test]
    fn equal_visual_positions_keep_stable_glyph_order_across_font_runs() {
        let text = "אבג";
        let mut layout = shaped(text, &[4, 2, 0], 10.);
        layout.width = px(35.);
        let mut equal_x = layout.runs[0].glyphs[1].clone();
        equal_x.id = GlyphId(1);
        equal_x.position.y = px(-3.);
        layout.runs.push(ShapedRun {
            font_id: FontId(1),
            glyphs: crate::ShapedGlyphs::from_vec(vec![equal_x]),
        });
        let (layout, boundaries) = wrap_in_reading_order(
            Arc::new(layout),
            smallvec::smallvec![WrapBoundary {
                run_ix: 0,
                glyph_ix: 1,
            }],
            text,
            Some(px(20.)),
            None,
        );
        assert_eq!(rows(text, &layout, &boundaries), ["א", "גבב"]);
        assert_eq!(layout.runs.last().unwrap().font_id, FontId(1));
        assert_eq!(layout.runs.last().unwrap().glyphs[0].id, GlyphId(1));
        assert_eq!(layout.runs.last().unwrap().glyphs[0].position.y, px(-3.));
    }

    #[test]
    fn geometry_probe_preserves_long_rtl_reflow_and_no_wrap() {
        let text = "אבג def ghi. ".repeat(128);
        let mut display = text.char_indices().map(|(index, _)| index).collect::<Vec<_>>();
        display.reverse();
        for mixed in [false, true] {
            if mixed {
                for segment in display.chunks_mut(13) {
                    segment.reverse();
                }
            }
            let layout = Arc::new(shaped(&text, &display, 10.));
            for (width, max_lines) in [
                (px(45.), None),
                (px(45.), Some(2)),
                (px(45.), Some(7)),
                (layout.width + px(1.), None),
            ] {
                let upstream = layout.compute_wrap_boundaries(
                    &text,
                    width,
                    max_lines,
                    &mut crate::text_system::WrapScratch::default(),
                );
                let expected = wrap_in_reading_order(
                    layout.clone(), upstream, &text, Some(width), max_lines,
                );
                let actual = super::try_rewrap_from_geometry(
                    &layout, &text, Some(width), max_lines,
                )
                .unwrap();
                assert_eq!(actual.1, expected.1);
                assert_eq!(actual.0.width, expected.0.width);
                assert_eq!(actual.0.runs.len(), expected.0.runs.len());
                for (actual, expected) in actual.0.runs.iter().zip(&expected.0.runs) {
                    assert_eq!(actual.font_id, expected.font_id);
                    assert_eq!(actual.glyphs.len(), expected.glyphs.len());
                    for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
                        assert_eq!(actual.index, expected.index);
                        assert_eq!(actual.id, expected.id);
                        assert_eq!(actual.position, expected.position);
                        assert_eq!(actual.is_emoji, expected.is_emoji);
                    }
                }
                assert_eq!(
                    Arc::ptr_eq(&actual.0, &layout),
                    Arc::ptr_eq(&expected.0, &layout),
                );
            }
            for max_lines in [Some(0), Some(1)] {
                assert!(super::try_rewrap_from_geometry(
                    &layout, &text, Some(px(45.)), max_lines,
                ).is_none());
            }
        }
    }

    #[test]
    fn left_to_right_text_is_left_as_upstream_wraps_it() {
        let text = "abc def ghi.";
        let layout = Arc::new(shaped(text, &(0..text.len()).collect::<Vec<_>>(), 10.));
        let upstream = layout.compute_wrap_boundaries(
            text,
            px(45.),
            None,
            &mut crate::text_system::WrapScratch::default(),
        );
        let (rewrapped, boundaries) =
            wrap_in_reading_order(layout.clone(), upstream.clone(), text, Some(px(45.)), None);
        assert!(Arc::ptr_eq(&rewrapped, &layout));
        assert_eq!(boundaries, upstream);
    }
}
