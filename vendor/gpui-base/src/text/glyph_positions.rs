use gpui::Pixels;

/// The same answers as `LineLayout::x_for_index`, without rescanning a hard
/// line's glyphs for every soft line. Only a new maximum byte index can be the
/// first glyph whose index reaches a query: earlier glyphs already answer all
/// queries below that maximum. This also preserves the native lookup's order
/// for RTL runs, reordered clusters, and repeated indices; sorting glyphs by
/// their byte index would not.
pub(super) struct GlyphPositions {
    boundaries: Vec<(usize, Pixels)>,
    width: Pixels,
}

impl GlyphPositions {
    pub(super) fn new(line: &gpui::LineLayout) -> Self {
        let mut boundaries = Vec::new();
        for glyph in line.runs.iter().flat_map(|run| &run.glyphs) {
            if boundaries
                .last()
                .is_none_or(|(index, _)| glyph.index > *index)
            {
                boundaries.push((glyph.index, glyph.position.x));
            }
        }
        Self {
            boundaries,
            width: line.width,
        }
    }

    pub(super) fn x_for_index(&self, index: usize) -> Pixels {
        let boundary = self
            .boundaries
            .partition_point(|(glyph_index, _)| *glyph_index < index);
        self.boundaries
            .get(boundary)
            .map_or(self.width, |(_, position)| *position)
    }
}
