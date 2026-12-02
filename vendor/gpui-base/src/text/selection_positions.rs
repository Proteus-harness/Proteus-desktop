use std::sync::Arc;

use gpui::{Pixels, Point, WrappedLineLayout, point};
use smallvec::SmallVec;

use super::glyph_positions::GlyphPositions;

/// Walks native caret positions in source order without restarting at the
/// first hard line, soft row and glyph for every character of a selection.
/// It keeps the native lookup's inclusive wrap endpoints and floating-point
/// operation order. GlyphPositions also preserves first-match glyph order
/// when a shaper returns descending or repeated source indices.
pub(super) struct SelectionPositionCursor {
    lines: SmallVec<[Arc<WrappedLineLayout>; 1]>,
    origin: Point<Pixels>,
    line_height: Pixels,
    line_ix: usize,
    line_start: usize,
    line_origin: Point<Pixels>,
    row_ix: usize,
    row_start: usize,
    positions: Option<GlyphPositions>,
    glyph_run: usize,
    glyph_ix: usize,
    first_x: Option<Pixels>,
    previous_index: usize,
    #[cfg(test)]
    advances: (usize, usize),
}

impl SelectionPositionCursor {
    pub(super) fn new(
        lines: SmallVec<[Arc<WrappedLineLayout>; 1]>,
        origin: Point<Pixels>,
        line_height: Pixels,
    ) -> Self {
        Self {
            lines,
            origin,
            line_height,
            line_ix: 0,
            line_start: 0,
            line_origin: origin,
            row_ix: 0,
            row_start: 0,
            positions: None,
            glyph_run: 0,
            glyph_ix: 0,
            first_x: None,
            previous_index: 0,
            #[cfg(test)]
            advances: (0, 0),
        }
    }

    /// Decreasing queries are uncommon in the character walk, but must not
    /// return a position from a later row if another caller seeks backwards.
    fn rewind(&mut self) {
        self.line_ix = 0;
        self.line_start = 0;
        self.line_origin = self.origin;
        self.row_ix = 0;
        self.row_start = 0;
        self.positions = None;
        self.glyph_run = 0;
        self.glyph_ix = 0;
        self.first_x = None;
    }

    pub(super) fn position_for_index(&mut self, index: usize) -> Option<Point<Pixels>> {
        if index < self.previous_index {
            self.rewind();
        }
        self.previous_index = index;

        while let Some(line) = self.lines.get(self.line_ix) {
            let end = self.line_start + line.len();
            if index < self.line_start {
                return None;
            }
            if index > end {
                // Match TextLayout/PaintedSelectionLayout's addition per hard
                // line; replacing it with a row-count multiplication can move
                // a caret at a fractional or very large document origin.
                self.line_origin.y += line.size(self.line_height).height;
                self.line_start = end + 1;
                self.line_ix += 1;
                self.row_ix = 0;
                self.row_start = 0;
                self.positions = None;
                self.glyph_run = 0;
                self.glyph_ix = 0;
                self.first_x = None;
                #[cfg(test)]
                {
                    self.advances.0 += 1;
                }
                continue;
            }

            let local = index - self.line_start;
            if line.wrap_boundaries.is_empty() {
                // InlineFlow's short, already wrapped fragments have no soft
                // boundaries. Walk their glyphs directly, without allocating
                // an index for every fragment at a selection endpoint.
                let layout = &line.unwrapped_layout;
                let start_x = *self.first_x.get_or_insert_with(|| {
                    layout
                        .runs
                        .iter()
                        .find_map(|run| run.glyphs.first())
                        .map_or(layout.width, |glyph| glyph.position.x)
                });
                let mut x = layout.width;
                'runs: while let Some(run) = layout.runs.get(self.glyph_run) {
                    while let Some(glyph) = run.glyphs.get(self.glyph_ix) {
                        if glyph.index >= local {
                            x = glyph.position.x;
                            break 'runs;
                        }
                        self.glyph_ix += 1;
                    }
                    self.glyph_run += 1;
                    self.glyph_ix = 0;
                }
                return Some(self.line_origin + point(x - start_x, 0.0 * self.line_height));
            }
            while self.row_ix <= line.wrap_boundaries.len() {
                let row_end = line
                    .wrap_boundaries
                    .get(self.row_ix)
                    .map(|boundary| {
                        line.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index
                    })
                    .unwrap_or_else(|| line.len());
                if local < self.row_start {
                    return None;
                }
                if local > row_end {
                    self.row_start = row_end;
                    self.row_ix += 1;
                    #[cfg(test)]
                    {
                        self.advances.1 += 1;
                    }
                    continue;
                }
                let positions = self
                    .positions
                    .get_or_insert_with(|| GlyphPositions::new(&line.unwrapped_layout));
                let x = positions.x_for_index(local) - positions.x_for_index(self.row_start);
                let y = self.row_ix as f32 * self.line_height;
                return Some(self.line_origin + point(x, y));
            }
            return None;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontId, GlyphId, LineLayout, ShapedGlyph, ShapedRun, WrapBoundary, px};

    fn line(indices: &[usize], len: usize, wraps: &[usize]) -> Arc<WrappedLineLayout> {
        // Multiple runs, repeated cluster indices and descending source order
        // are intentional: the oracle is the native first-match API, not a
        // sorted logical-text model of bidirectional shaping.
        let split = indices.len() / 2;
        let runs = [0..split, split..indices.len()]
            .into_iter()
            .map(|range| ShapedRun {
                font_id: FontId(0),
                glyphs: range
                    .map(|ix| ShapedGlyph {
                        id: GlyphId(ix as u32),
                        position: point(px(ix as f32 * 7.3 - 0.25), px(0.)),
                        index: indices[ix],
                        is_emoji: false,
                    })
                    .collect(),
            })
            .collect();
        Arc::new(WrappedLineLayout {
            unwrapped_layout: Arc::new(LineLayout {
                font_size: px(16.),
                width: px(indices.len() as f32 * 7.3 + 0.2),
                ascent: px(12.),
                descent: px(4.),
                runs,
                len,
            }),
            wrap_boundaries: wraps
                .iter()
                .map(|ix| {
                    if *ix < split {
                        WrapBoundary {
                            run_ix: 0,
                            glyph_ix: *ix,
                        }
                    } else {
                        WrapBoundary {
                            run_ix: 1,
                            glyph_ix: *ix - split,
                        }
                    }
                })
                .collect(),
            wrap_width: Some(px(80.)),
        })
    }

    fn native_position(
        lines: &[Arc<WrappedLineLayout>],
        mut origin: Point<Pixels>,
        line_height: Pixels,
        index: usize,
    ) -> Option<Point<Pixels>> {
        let mut start = 0;
        for line in lines {
            let end = start + line.len();
            if index < start {
                break;
            }
            if index <= end {
                return Some(origin + line.position_for_index(index - start, line_height)?);
            }
            origin.y += line.size(line_height).height;
            start = end + 1;
        }
        None
    }

    fn bits(point: Option<Point<Pixels>>) -> Option<(u32, u32)> {
        point.map(|point| (point.x.as_f32().to_bits(), point.y.as_f32().to_bits()))
    }

    #[test]
    fn selection_position_cursor_matches_native_reordered_clusters_and_wrap_edges() {
        let fixtures: &[(&[usize], usize, &[usize])] = &[
            (&[], 0, &[]),
            (&[0, 1, 2, 3, 4, 5], 6, &[2, 4]),
            (&[0, 0, 1, 1, 1, 4, 7, 7], 9, &[3, 6]),
            (&[9, 7, 6, 4, 3, 1, 0], 10, &[2, 4, 6]),
            (&[0, 6, 4, 4, 2, 8, 7, 11], 12, &[1, 3, 5, 7]),
            (&[0, 3, 3, 6, 10, 14], 18, &[2, 4]),
            (&[2, 2, 2], 0, &[1, 2]),
        ];
        for (indices, len, wraps) in fixtures {
            let lines: SmallVec<[_; 1]> = [
                line(&[], 0, &[]),
                line(indices, *len, wraps),
                line(&[0, 2, 5, 8], 10, &[2]),
                line(&[], 0, &[]),
            ]
            .into_iter()
            .collect();
            let end = lines.iter().map(|line| line.len() + 1).sum::<usize>() + 2;
            for origin in [point(px(0.), px(0.)), point(px(7.25), px(1_048_576.3))] {
                for line_height in [px(17.3), px(0.5), px(0.)] {
                    let mut cursor =
                        SelectionPositionCursor::new(lines.clone(), origin, line_height);
                    // The production walk asks for an endpoint twice, once as
                    // next character and then as the current character.
                    let forward = (0..=end).flat_map(|ix| [ix, ix]);
                    let backward = (0..=end).rev();
                    for index in forward.chain(backward).chain([end, 0, end / 2, 1, end]) {
                        assert_eq!(
                            bits(cursor.position_for_index(index)),
                            bits(native_position(&lines, origin, line_height, index)),
                            "indices {indices:?}, wraps {wraps:?}, index {index}, origin {origin:?}, height {line_height:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn selection_position_cursor_matches_native_for_generated_native_layouts() {
        let mut seed = 0x5ef3_a81d_u64;
        for case in 0..128 {
            let mut lines = SmallVec::<[Arc<WrappedLineLayout>; 1]>::new();
            for line_ix in 0..3 {
                let count = (case + line_ix * 7) % 32;
                let len = count * 3 + 1;
                let indices = (0..count)
                    .map(|_| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                        (seed >> 32) as usize % len
                    })
                    .collect::<Vec<_>>();
                let wraps = (2..count).step_by(3).collect::<Vec<_>>();
                lines.push(line(&indices, len, &wraps));
            }
            let origin = point(px(-3.5), px(case as f32 * 0.3));
            let line_height = px(17.3);
            let mut cursor = SelectionPositionCursor::new(lines.clone(), origin, line_height);
            let end = lines.iter().map(|line| line.len() + 1).sum::<usize>();
            for index in 0..=end + 1 {
                assert_eq!(
                    bits(cursor.position_for_index(index)),
                    bits(native_position(&lines, origin, line_height, index)),
                    "case {case}, index {index}"
                );
            }
        }
    }

    #[test]
    fn selection_position_cursor_crosses_each_row_once_for_a_forward_selection() {
        let indices = (0..4096).collect::<Vec<_>>();
        let wraps = (2..4096).step_by(2).collect::<Vec<_>>();
        let lines: SmallVec<[_; 1]> = [line(&indices, 4096, &wraps); 1].into_iter().collect();
        let mut cursor = SelectionPositionCursor::new(lines, point(px(0.), px(0.)), px(17.3));
        for index in 0..=4096 {
            assert!(cursor.position_for_index(index).is_some());
            assert!(cursor.position_for_index(index).is_some());
        }
        assert_eq!(cursor.advances, (0, wraps.len()));
        assert!(cursor.position_for_index(4097).is_none());
        assert_eq!(cursor.advances, (1, wraps.len()));
    }
}
