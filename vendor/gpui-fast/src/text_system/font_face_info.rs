use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use ttf_parser::{Face, RasterImageFormat, RawFaceTables, Tag};

use crate::{FallbackFontClass, GlyphId};

/// The `COLR` glyphs a text system's rasterizer draws in color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColrSupport {
    /// Glyphs with a version 0 base glyph record, drawn as layers of solid colors.
    Layers,
    /// Glyphs with version 0 layers or a version 1 paint graph.
    LayersAndPaintGraphs,
}

/// Whether a text system's rasterizer draws the color images of `CBDT` and `sbix` glyphs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorBitmapSupport {
    /// Color images are drawn, so glyphs with one are color glyphs.
    Drawn,
    /// Color images are not drawn, so glyphs with one are drawn from their outlines, as text.
    NotDrawn,
}

/// The color glyph formats a text system's rasterizer draws in color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ColorGlyphSupport {
    /// The `COLR` glyphs drawn in color.
    pub colr: ColrSupport,
    /// Whether `CBDT` and `sbix` color images are drawn.
    pub bitmaps: ColorBitmapSupport,
}

type FontBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

// One byte per glyph, shared across clones of this face. A bitmap lookup
// reads the image header, often on a different file page for every glyph.
struct BitmapGlyphs {
    data: FontBytes,
    face_index: u32,
    colors: Box<[AtomicU8]>,
}

impl std::fmt::Debug for BitmapGlyphs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BitmapGlyphs")
            .field("face_index", &self.face_index)
            .field("glyph_count", &self.colors.len())
            .finish_non_exhaustive()
    }
}

impl BitmapGlyphs {
    fn is_color(&self, glyph: u16) -> bool {
        const TEXT: u8 = 1;
        const COLOR: u8 = 2;
        let Some(slot) = self.colors.get(usize::from(glyph)) else {
            return false;
        };
        // The byte is the entire result. Concurrent first lookups can
        // independently compute the same answer from the same font.
        match slot.load(Ordering::Relaxed) {
            TEXT => false,
            COLOR => true,
            _ => {
                let color = Face::parse((*self.data).as_ref(), self.face_index)
                    .is_ok_and(|face| has_color_image(&face, ttf_parser::GlyphId(glyph)));
                slot.store(if color { COLOR } else { TEXT }, Ordering::Relaxed);
                color
            }
        }
    }
}

/// What a text system needs to know about a font face to shape with it, read from the face's
/// OpenType tables: which of its glyphs to draw in color, and which class of fallback font
/// stands in for it when it lacks a glyph.
///
/// A face whose tables can't be read has no color glyphs and is proportional.
#[derive(Clone, Debug, Default)]
pub struct FontFaceInfo {
    color_glyphs: Box<[u16]>,
    bitmaps: Option<Arc<BitmapGlyphs>>,
    fallback_class: FallbackFontClass,
}

impl FontFaceInfo {
    /// Reads the face at `face_index` of a font file or collection.
    pub fn from_font_data(data: &[u8], face_index: u32, support: ColorGlyphSupport) -> Self {
        let Ok(face) = Face::parse(data, face_index) else {
            return Self::default();
        };
        let colr = face.raw_face().table(Tag::from_bytes(b"COLR"));
        Self::from_face(&face, colr, support)
    }

    /// Like [`Self::from_font_data`], but can look up bitmap colors on demand.
    /// Retains a reference to the shared font only for faces with bitmap tables.
    pub fn from_shared_font_data(
        data: &FontBytes,
        face_index: u32,
        support: ColorGlyphSupport,
    ) -> Self {
        let Ok(face) = Face::parse((**data).as_ref(), face_index) else {
            return Self::default();
        };
        let colr = face.raw_face().table(Tag::from_bytes(b"COLR"));
        let mut info = Self::from_face(
            &face,
            colr,
            ColorGlyphSupport {
                bitmaps: ColorBitmapSupport::NotDrawn,
                ..support
            },
        );
        if uses_bitmaps(&face, support.bitmaps) {
            info.bitmaps = Some(Arc::new(BitmapGlyphs {
                data: Arc::clone(data),
                face_index,
                colors: (0..face.number_of_glyphs())
                    .map(|_| AtomicU8::new(0))
                    .collect(),
            }));
        }
        info
    }

    /// Reads a face from its individual tables, for text systems that expose tables rather
    /// than font files. `table` returns the table with the given tag, if the face has it.
    pub fn from_tables<T: Deref<Target = [u8]>>(
        mut table: impl FnMut([u8; 4]) -> Option<T>,
        support: ColorGlyphSupport,
    ) -> Self {
        let ColorGlyphSupport { colr: _, bitmaps } = support;
        let (Some(head), Some(hhea), Some(maxp)) =
            (table(*b"head"), table(*b"hhea"), table(*b"maxp"))
        else {
            return Self::default();
        };
        let post = table(*b"post");
        let colr = table(*b"COLR");
        let cpal = colr.as_ref().and_then(|_| table(*b"CPAL"));
        let (cbdt, cblc, sbix) = match bitmaps {
            ColorBitmapSupport::Drawn => {
                let cbdt = table(*b"CBDT");
                let cblc = cbdt.as_ref().and_then(|_| table(*b"CBLC"));
                (cbdt, cblc, table(*b"sbix"))
            }
            ColorBitmapSupport::NotDrawn => (None, None, None),
        };
        let Ok(face) = Face::from_raw_tables(RawFaceTables {
            head: &head,
            hhea: &hhea,
            maxp: &maxp,
            post: bytes(&post),
            colr: bytes(&colr),
            cpal: bytes(&cpal),
            cbdt: bytes(&cbdt),
            cblc: bytes(&cblc),
            sbix: bytes(&sbix),
            ..Default::default()
        }) else {
            return Self::default();
        };
        Self::from_face(&face, bytes(&colr), support)
    }

    /// `colr` is the face's `COLR` table, which a face read with `Face::from_raw_tables` doesn't
    /// give access to.
    fn from_face(face: &Face, colr: Option<&[u8]>, support: ColorGlyphSupport) -> Self {
        let fallback_class = if face.is_monospaced() {
            FallbackFontClass::Monospace
        } else {
            FallbackFontClass::Proportional
        };
        Self {
            color_glyphs: color_glyphs(face, colr, support),
            bitmaps: None,
            fallback_class,
        }
    }

    /// Returns whether the rasterizer draws `glyph_id` in color.
    pub fn is_color_glyph(&self, glyph_id: GlyphId) -> bool {
        u16::try_from(glyph_id.0).is_ok_and(|glyph| {
            self.color_glyphs.binary_search(&glyph).is_ok()
                || self
                    .bitmaps
                    .as_ref()
                    .is_some_and(|images| images.is_color(glyph))
        })
    }

    /// Returns the class of fallback font that stands in for this face, from the `isFixedPitch`
    /// field of its `post` table.
    pub fn fallback_class(&self) -> FallbackFontClass {
        self.fallback_class
    }
}

/// The glyphs of `face` the rasterizer draws in color, in ascending order.
fn color_glyphs(face: &Face, colr_table: Option<&[u8]>, support: ColorGlyphSupport) -> Box<[u16]> {
    let ColorGlyphSupport { colr, bitmaps } = support;
    let tables = face.tables();
    let has_color_images = uses_bitmaps(face, bitmaps);
    if tables.colr.is_none() && !has_color_images {
        return Box::default();
    }
    let colr_layer_glyphs = match colr {
        // ttf-parser parses `COLR` only alongside the `CPAL` table that its layers need too.
        ColrSupport::Layers => colr_table
            .filter(|_| tables.colr.is_some())
            .and_then(colr_v0_base_glyphs)
            .unwrap_or_default(),
        ColrSupport::LayersAndPaintGraphs => Vec::new(),
    };
    let is_colr_glyph = |glyph_id: ttf_parser::GlyphId| match colr {
        ColrSupport::Layers => colr_layer_glyphs.binary_search(&glyph_id.0).is_ok(),
        ColrSupport::LayersAndPaintGraphs => face.is_color_glyph(glyph_id),
    };
    (0..face.number_of_glyphs())
        .map(ttf_parser::GlyphId)
        .filter(|&glyph_id| {
            is_colr_glyph(glyph_id) || (has_color_images && has_color_image(face, glyph_id))
        })
        .map(|ttf_parser::GlyphId(glyph_id)| glyph_id)
        .collect()
}

/// The glyphs of a `COLR` table's version 0 base glyph records, in ascending order.
///
/// ttf-parser's `Face::is_color_glyph` also counts version 1 paint graphs, which some
/// rasterizers can't draw.
fn colr_v0_base_glyphs(colr: &[u8]) -> Option<Vec<u16>> {
    const BASE_GLYPH_RECORD_SIZE: usize = 6;

    let record_count = u16::from_be_bytes(colr.get(2..4)?.try_into().ok()?);
    let records_offset = u32::from_be_bytes(colr.get(4..8)?.try_into().ok()?);
    let mut glyphs = colr
        .get(records_offset as usize..)?
        .chunks_exact(BASE_GLYPH_RECORD_SIZE)
        .take(record_count.into())
        .map(|record| u16::from_be_bytes([record[0], record[1]]))
        .collect::<Vec<_>>();
    glyphs.sort_unstable();
    Some(glyphs)
}

fn uses_bitmaps(face: &Face, support: ColorBitmapSupport) -> bool {
    let tables = face.tables();
    support == ColorBitmapSupport::Drawn && (tables.cbdt.is_some() || tables.sbix.is_some())
}

fn has_color_image(face: &Face, glyph: ttf_parser::GlyphId) -> bool {
    face.glyph_raster_image(glyph, u16::MAX)
        .is_some_and(|image| is_color_image(image.format))
}

fn is_color_image(format: RasterImageFormat) -> bool {
    match format {
        RasterImageFormat::PNG | RasterImageFormat::BitmapPremulBgra32 => true,
        RasterImageFormat::BitmapMono
        | RasterImageFormat::BitmapMonoPacked
        | RasterImageFormat::BitmapGray2
        | RasterImageFormat::BitmapGray2Packed
        | RasterImageFormat::BitmapGray4
        | RasterImageFormat::BitmapGray4Packed
        | RasterImageFormat::BitmapGray8 => false,
    }
}

fn bytes<T: Deref<Target = [u8]>>(table: &Option<T>) -> Option<&[u8]> {
    table.as_deref()
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLOR_FONT: &[u8] =
        include_bytes!("../../../gpui-fast-wgpu/test-assets/gpui/GpuiTestColor.ttf");
    const COLOR_V1_FONT: &[u8] = include_bytes!("../../test_fonts/GpuiTestColorV1.ttf");
    const LILEX: &[u8] = include_bytes!("../../../../assets/fonts/lilex/Lilex-Regular.ttf");

    const LAYERS: ColorGlyphSupport = ColorGlyphSupport {
        colr: ColrSupport::Layers,
        bitmaps: ColorBitmapSupport::Drawn,
    };
    const PAINT_GRAPHS: ColorGlyphSupport = ColorGlyphSupport {
        colr: ColrSupport::LayersAndPaintGraphs,
        bitmaps: ColorBitmapSupport::Drawn,
    };

    fn glyph(data: &[u8], character: char) -> GlyphId {
        let face = Face::parse(data, 0).unwrap();
        GlyphId(face.glyph_index(character).unwrap().0.into())
    }

    fn from_tables(data: &[u8], support: ColorGlyphSupport) -> FontFaceInfo {
        let face = Face::parse(data, 0).unwrap();
        FontFaceInfo::from_tables(
            |tag| {
                face.raw_face()
                    .table(Tag::from_bytes(&tag))
                    .map(<[u8]>::to_vec)
            },
            support,
        )
    }

    #[test]
    fn colr_layer_glyphs_are_color_glyphs() {
        for info in [
            FontFaceInfo::from_font_data(COLOR_FONT, 0, LAYERS),
            from_tables(COLOR_FONT, LAYERS),
        ] {
            assert!(info.is_color_glyph(glyph(COLOR_FONT, 'A')));
            assert!(!info.is_color_glyph(glyph(COLOR_FONT, 'm')));
        }
    }

    #[test]
    fn colr_paint_graphs_are_color_glyphs_only_where_drawn() {
        let paint_graph = glyph(COLOR_V1_FONT, 'A');
        for (support, is_color_glyph) in [(LAYERS, false), (PAINT_GRAPHS, true)] {
            for info in [
                FontFaceInfo::from_font_data(COLOR_V1_FONT, 0, support),
                from_tables(COLOR_V1_FONT, support),
            ] {
                assert_eq!(
                    info.is_color_glyph(paint_graph),
                    is_color_glyph,
                    "{support:?}"
                );
            }
        }
    }

    #[test]
    fn shared_bitmaps_check_only_requested_glyphs_and_match_eager_coverage() {
        const NOTO: &[u8] =
            include_bytes!("../../../../assets/fonts/noto-color-emoji/NotoColorEmoji.ttf");
        let bytes: FontBytes = Arc::new(NOTO);
        let lazy = FontFaceInfo::from_shared_font_data(&bytes, 0, PAINT_GRAPHS);
        let eager = FontFaceInfo::from_font_data(NOTO, 0, PAINT_GRAPHS);
        let slots = &lazy.bitmaps.as_ref().unwrap().colors;
        let seen = || {
            slots
                .iter()
                .filter(|s| s.load(Ordering::Relaxed) != 0)
                .count()
        };
        assert_eq!(seen(), 0);
        let emoji = glyph(NOTO, '😀');
        assert!(lazy.clone().is_color_glyph(emoji));
        assert!(lazy.is_color_glyph(emoji));
        assert!(!lazy.is_color_glyph(GlyphId(u32::MAX)));
        assert!(!lazy.is_color_glyph(GlyphId(slots.len() as u32)));
        assert_eq!(seen(), 1);
        assert_eq!(lazy.fallback_class(), eager.fallback_class());
        for index in 0..slots.len() {
            let id = GlyphId(index as u32);
            assert_eq!(
                lazy.is_color_glyph(id),
                eager.is_color_glyph(id),
                "glyph {index}"
            );
        }
        let outlines = FontFaceInfo::from_shared_font_data(
            &bytes,
            0,
            ColorGlyphSupport {
                bitmaps: ColorBitmapSupport::NotDrawn,
                ..PAINT_GRAPHS
            },
        );
        assert!(outlines.bitmaps.is_none());
        assert!(!outlines.is_color_glyph(emoji));
    }

    #[test]
    fn fallback_class_follows_fixed_pitch() {
        for (data, fallback_class) in [
            (LILEX, FallbackFontClass::Monospace),
            (COLOR_FONT, FallbackFontClass::Proportional),
        ] {
            assert_eq!(
                FontFaceInfo::from_font_data(data, 0, LAYERS).fallback_class(),
                fallback_class
            );
            assert_eq!(from_tables(data, LAYERS).fallback_class(), fallback_class);
        }
    }
}
