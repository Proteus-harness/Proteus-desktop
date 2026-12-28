// Modified by Longbridge for gpui-fast.
use anyhow::{Context as _, Ok, Result};
use cosmic_text::{
    Attrs, AttrsList, Ellipsize, Family, Font as CosmicTextFont,
    FontFeatures as CosmicFontFeatures, FontSystem, ShapeBuffer, ShapeLine, Stretch, Style, Weight,
    skrifa::raw::{FontRef, TableProvider as _, tables::cmap::PlatformId},
};
use gpui::{
    Bounds, ColorBitmapSupport, ColorGlyphSupport, ColrSupport, DevicePixels, FallbackFontClass,
    Font, FontFaceInfo, FontFallbacks, FontFeatures, FontId, FontMetrics, FontRun, GlyphId,
    IsZero as _, LineLayout, MissingGlyph, MissingGlyphSink, Pixels, PlatformTextSystem,
    RenderGlyphParams, SUBPIXEL_VARIANTS_X, SUBPIXEL_VARIANTS_Y, ShapedGlyph, ShapedRun,
    SharedString, Size, TextRenderingMode, point, size,
};

use gpui_util::collections::FxHashMap;
use itertools::Itertools;
use parking_lot::RwLock;
use smallvec::SmallVec;
use std::{borrow::Cow, ops::Range, sync::Arc};
use swash::{
    TableProvider as _,
    scale::{Render, ScaleContext, Source, StrikeWith},
    zeno::{Format, Vector},
};
use unicode_segmentation::UnicodeSegmentation;

mod emoji;
mod word_widths;

pub struct CosmicTextSystem(pub(crate) RwLock<CosmicTextSystemState>); // crate::fast::synthetic_italic's tests read the state

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FontKey {
    family: SharedString,
    features: FontFeatures,
    fallbacks: Option<FontFallbacks>,
}

impl FontKey {
    fn new(family: SharedString, features: FontFeatures, fallbacks: Option<FontFallbacks>) -> Self {
        Self {
            family,
            features,
            fallbacks,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LoadedFontKey {
    database_id: cosmic_text::fontdb::ID,
    font: FontKey,
    /// The weight a variable face is drawn at; a face's own weight otherwise.
    weight: u16,
    /// The weight the font was requested at, which its fallback faces follow.
    requested_weight: u16,
}

pub(crate) struct CosmicTextSystemState {
    pub(crate) font_system: FontSystem,
    /// Invalidates active width probes even for direct platform font loads.
    font_generation: u64,
    scratch: ShapeBuffer,
    swash_scale_context: ScaleContext,
    pending_glyph_images: FxHashMap<RenderGlyphParams, swash::scale::image::Image>,
    /// Contains all already loaded fonts, including all faces. Indexed by `FontId`.
    pub(crate) loaded_fonts: Vec<LoadedFont>,
    /// Caches `loaded_fonts` by face, family and weights, so neither
    /// `load_family` nor `instance_for_weight` loads a font twice. Loaded
    /// fonts outlive `add_fonts`, so this does too.
    loaded_font_ids_by_key: FxHashMap<LoadedFontKey, FontId>,
    /// Caches `font_id_for_cosmic_id` by face and shaped weight.
    font_ids_by_cosmic_id: FxHashMap<(cosmic_text::fontdb::ID, u16), FontId>,
    pub(crate) synthetic_italic: crate::fast::synthetic_italic::Twins,
    /// Caches the `FontId`s associated with a specific family to avoid iterating the font database
    /// for every font face in a family.
    font_ids_by_family_cache: FxHashMap<FontKey, SmallVec<[FontId; 4]>>,
    /// Outer None means the supported emoji face has not been resolved yet.
    preferred_emoji_font: Option<Option<(FontId, SharedString)>>,
    system_font_fallback: String,
    missing_glyph_sink: Option<Arc<dyn MissingGlyphSink>>,
}

#[derive(Clone)] // crate::fast::synthetic_italic clones a face for its italic twin
pub(crate) struct LoadedFont {
    pub(crate) font: Arc<CosmicTextFont>,
    features: CosmicFontFeatures,
    face_info: FontFaceInfo,
    /// Maps characters to the face's glyphs. `None` for a face without a Unicode `cmap`
    /// subtable.
    charmap: Option<Charmap>,
    /// Every face of each fallback family, in the order the families were
    /// requested, so a character any face covers falls back to its family.
    /// Each family's faces are ordered by how closely they match this face,
    /// so a character several faces cover takes the closest one.
    /// Resolved at load time; `Arc` keeps clone cheap on the per-run hot path.
    user_fallback_chain: Arc<[(FontId, SharedString)]>,
    /// The weight this font is drawn at: a weight on a variable face's weight
    /// axis, or the face's own weight.
    weight: cosmic_text::Weight,
    /// The weight the caller asked for. Fallback faces are picked and
    /// variable fallback faces are drawn at this weight, so a primary face
    /// that lacks the weight doesn't hold its fallbacks back.
    requested_weight: cosmic_text::Weight,
    /// The face's weight axis, if it has one, so `weight` is applied to it.
    weight_axis: Option<WeightAxis>,
    /// The variation coordinates `weight` is drawn with; none for a face
    /// without a weight axis.
    coords: Vec<swash::NormalizedCoord>,
}

/// The normalized variation coordinates that draw `font` at `weight`.
fn coords_of(
    font: &CosmicTextFont,
    weight: cosmic_text::Weight,
    weight_axis: Option<WeightAxis>,
) -> Vec<swash::NormalizedCoord> {
    if weight_axis.is_none() {
        return Vec::new();
    }
    font.as_swash()
        .variations()
        .normalized_coords([(WGHT, weight.0 as f32)])
        .collect()
}

/// The weight axis of a variable font.
const WGHT: swash::Tag = swash::Tag::from_be_bytes(*b"wght");

/// The range of a variable face's weight axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WeightAxis {
    min: u16,
    max: u16,
}

impl WeightAxis {
    /// Reads `font`'s weight axis. A font whose axis is out of order is
    /// treated as having none, since font files are untrusted.
    fn of(font: swash::FontRef<'_>) -> Option<Self> {
        let axis = font.variations().find(|axis| axis.tag() == WGHT)?;
        let min = axis.min_value().round();
        let max = axis.max_value().round();
        if min > max {
            return None;
        }
        Some(Self {
            min: min as u16,
            max: max as u16,
        })
    }

    /// The weight on this axis closest to `weight`.
    fn clamp(self, weight: cosmic_text::Weight) -> cosmic_text::Weight {
        let Self { min, max } = self;
        cosmic_text::Weight(weight.0.clamp(min, max))
    }
}

/// The weight the caller asked for, as cosmic-text stores weights, within the
/// 1 to 1000 OpenType allows, so a weight from outside that range can't load
/// a font of its own.
fn cosmic_weight(weight: gpui::FontWeight) -> cosmic_text::Weight {
    cosmic_text::Weight(weight.0.round().clamp(1., 1000.) as u16)
}

struct FontMatchProperties {
    primary_family_name: SharedString,
    stretch: Stretch,
    style: Style,
    weight: Weight,
    fallback_weight: Weight,
    features: CosmicFontFeatures,
    fallback_chain: Arc<[(FontId, SharedString)]>,
}

impl FontMatchProperties {
    fn attributes<'a>(&'a self, font_id: FontId, family_name: &'a str) -> Attrs<'a> {
        Attrs::new()
            .metadata(font_id.0)
            .family(Family::Name(family_name))
            .stretch(self.stretch)
            .style(self.style)
            .weight(self.weight)
            .font_features(self.features.clone())
    }
}

impl CosmicTextSystem {
    /// Returns the selected face's weight and style, which may differ from the request.
    pub fn font_weight_and_style(
        &self,
        font_id: FontId,
    ) -> Result<(gpui::FontWeight, gpui::FontStyle)> {
        let state = self.0.read();
        let font = state
            .loaded_fonts
            .get(font_id.0)
            .context("invalid font ID")?;
        let face = state
            .font_system
            .db()
            .face(font.font.id())
            .context("font face not found")?;
        let style = match crate::fast::synthetic_italic::style(
            &state.synthetic_italic,
            font_id,
            face.style,
        ) {
            cosmic_text::Style::Normal => gpui::FontStyle::Normal,
            cosmic_text::Style::Italic => gpui::FontStyle::Italic,
            cosmic_text::Style::Oblique => gpui::FontStyle::Oblique,
        };
        Ok((gpui::FontWeight(font.weight.0 as f32), style))
    }

    /// Builds reports for unresolved source indices after an outer text system
    /// has applied its own fallback.
    pub fn missing_glyphs(
        &self,
        text: &str,
        font_runs: &[FontRun],
        missing_text_indices: impl IntoIterator<Item = usize>,
    ) -> Vec<MissingGlyph> {
        self.0
            .read()
            .missing_glyphs(text, font_runs, missing_text_indices)
    }

    pub fn new(system_font_fallback: &str) -> Self {
        let font_system = FontSystem::new();

        Self(RwLock::new(CosmicTextSystemState {
            font_system,
            scratch: ShapeBuffer::default(),
            swash_scale_context: ScaleContext::new(),
            pending_glyph_images: FxHashMap::default(),
            loaded_fonts: Vec::new(),
            loaded_font_ids_by_key: FxHashMap::default(),
            font_ids_by_cosmic_id: FxHashMap::default(),
            synthetic_italic: crate::fast::synthetic_italic::Twins::default(),
            font_ids_by_family_cache: FxHashMap::default(),
            preferred_emoji_font: None,
            system_font_fallback: system_font_fallback.to_string(),
            missing_glyph_sink: None,
            font_generation: 0,
        }))
    }

    pub fn new_without_system_fonts(system_font_fallback: &str) -> Self {
        let font_system = FontSystem::new_with_locale_and_db(
            "en-US".to_string(),
            cosmic_text::fontdb::Database::new(),
        );

        Self(RwLock::new(CosmicTextSystemState {
            font_system,
            scratch: ShapeBuffer::default(),
            swash_scale_context: ScaleContext::new(),
            pending_glyph_images: FxHashMap::default(),
            loaded_fonts: Vec::new(),
            loaded_font_ids_by_key: FxHashMap::default(),
            font_ids_by_cosmic_id: FxHashMap::default(),
            synthetic_italic: crate::fast::synthetic_italic::Twins::default(),
            font_ids_by_family_cache: FxHashMap::default(),
            preferred_emoji_font: None,
            system_font_fallback: system_font_fallback.to_string(),
            missing_glyph_sink: None,
            font_generation: 0,
        }))
    }
}

impl PlatformTextSystem for CosmicTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.0.write().add_fonts(fonts)
    }

    fn set_missing_glyph_sink(&self, sink: Option<Arc<dyn MissingGlyphSink>>) {
        self.0.write().missing_glyph_sink = sink;
    }

    fn all_font_names(&self) -> Vec<String> {
        let state = self.0.read();
        // A family can have many faces. Sort and deduplicate references before
        // taking ownership of the unique names returned to the UI.
        let mut families = state
            .font_system
            .db()
            .faces()
            .filter_map(|face| face.families.first().map(|family| &family.0))
            .collect_vec();
        families.sort_unstable();
        families.dedup();
        families.into_iter().cloned().collect()
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let mut state = self.0.write();
        let key = FontKey::new(
            font.family.clone(),
            font.features.clone(),
            font.fallbacks.clone(),
        );
        let candidates = if let Some(font_ids) = state.font_ids_by_family_cache.get(&key) {
            font_ids.as_slice()
        } else {
            let font_ids =
                state.load_family(&font.family, &font.features, font.fallbacks.as_ref())?;
            state.font_ids_by_family_cache.insert(key.clone(), font_ids);
            state.font_ids_by_family_cache[&key].as_ref()
        };

        let candidates: SmallVec<[FontId; 4]> = candidates
            .iter()
            .copied()
            .filter(|&font_id| state.can_be_primary(font_id))
            .collect();
        let ix = find_best_match(font, &candidates, &state)?;
        let font_id = candidates[ix];

        let font_id = state.instance_for_weight(font_id, key, font.weight)?;
        Ok(crate::fast::synthetic_italic::for_request(
            &mut state, font_id, font.style,
        ))
    }

    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        self.0.write().prewarm_fonts(font_ids);
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        let lock = self.0.read();
        let loaded = lock.loaded_font(font_id);
        let metrics = loaded.font.as_swash().metrics(&loaded.coords);

        FontMetrics {
            units_per_em: metrics.units_per_em as u32,
            ascent: metrics.ascent,
            descent: -metrics.descent,
            line_gap: metrics.leading,
            underline_position: metrics.underline_offset,
            underline_thickness: metrics.stroke_size,
            cap_height: metrics.cap_height,
            x_height: metrics.x_height,
            bounding_box: Bounds {
                origin: point(0.0, 0.0),
                size: size(metrics.max_width, metrics.ascent + metrics.descent),
            },
        }
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        let lock = self.0.read();
        let loaded = lock.loaded_font(font_id);
        let glyph_metrics = loaded.font.as_swash().glyph_metrics(&loaded.coords);
        let glyph_id = glyph_id.0 as u16;
        Ok(Bounds {
            origin: point(0.0, 0.0),
            size: size(
                glyph_metrics.advance_width(glyph_id),
                glyph_metrics.advance_height(glyph_id),
            ),
        })
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.0.read().advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.0.read().glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.0.write().raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.0.write().rasterize_glyph(params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        self.0.write().layout_line(text, font_size, runs)
    }

    fn line_width_probe(&self, font: FontId, size: Pixels) -> Option<gpui::LineWidthProbe<'_>> {
        word_widths::probe(self, font, size)
    }

    fn recommended_rendering_mode(
        &self,
        _font_id: FontId,
        _font_size: Pixels,
    ) -> TextRenderingMode {
        TextRenderingMode::Subpixel
    }
}

impl CosmicTextSystemState {
    /// Whether a face can be a primary font. The editor measures layout with the width of 'm'
    /// and would panic without it. Faces without one, such as Arabic, Devanagari and emoji
    /// fonts, still serve as fallback fonts. Retain explicit family lookup
    /// for Noto Color Emoji even when the face has no Latin glyphs.
    fn can_be_primary(&self, font_id: FontId) -> bool {
        // HACK: To let the storybook run and render Windows caption icons. We should actually do better font fallback.
        let allowed_bad_font_names = [
            "SegoeFluentIcons", // NOTE: Segoe fluent icons postscript name is inconsistent
            "Segoe Fluent Icons",
        ];
        let LoadedFont { font, charmap, .. } = self.loaded_font(font_id);
        charmap.and_then(|charmap| charmap.map(font, 'm')).is_some()
            || self.font_system.db().face(font.id()).is_some_and(|face| {
                allowed_bad_font_names.contains(&face.post_script_name.as_str())
                    || check_is_known_emoji_font(&face.post_script_name)
            })
    }

    fn loaded_font(&self, font_id: FontId) -> &LoadedFont {
        &self.loaded_fonts[font_id.0]
    }

    fn font_match_properties(&self, font_id: FontId) -> Option<FontMatchProperties> {
        let loaded_font = self.loaded_font(font_id);
        let Some(face) = self.font_system.db().face(loaded_font.font.id()) else {
            log::warn!("font face not found in database for font_id {:?}", font_id);
            return None;
        };
        let Some(first_family) = face.families.first() else {
            log::warn!("font face has no family names for font_id {:?}", font_id);
            return None;
        };

        Some(FontMatchProperties {
            primary_family_name: first_family.0.clone().into(),
            stretch: face.stretch,
            style: crate::fast::synthetic_italic::style(
                &self.synthetic_italic,
                font_id,
                face.style,
            ),
            weight: loaded_font.weight,
            fallback_weight: loaded_font.requested_weight,
            features: loaded_font.features.clone(),
            fallback_chain: Arc::clone(&loaded_font.user_fallback_chain),
        })
    }

    fn prewarm_fonts(&mut self, font_ids: &[FontId]) {
        for &font_id in font_ids {
            let Some(properties) = self.font_match_properties(font_id) else {
                continue;
            };
            let primary_attributes =
                properties.attributes(font_id, &properties.primary_family_name);
            self.font_system.get_font_matches(&primary_attributes);

            for (fallback_id, fallback_name) in &*properties.fallback_chain {
                let fallback_attributes =
                    self.fallback_attributes(&properties, *fallback_id, fallback_name);
                self.font_system.get_font_matches(&fallback_attributes);
            }
        }
    }

    #[profiling::function]
    fn add_fonts(&mut self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.font_generation = self.font_generation.wrapping_add(1);
        self.font_ids_by_family_cache.clear();
        self.preferred_emoji_font = None;
        let db = self.font_system.db_mut();
        for bytes in fonts {
            let installed =
                db.load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(bytes)));
            prefer_supported_color_faces(db, &installed);
        }
        Ok(())
    }

    #[profiling::function]
    fn load_family(
        &mut self,
        name: &str,
        features: &FontFeatures,
        fallbacks: Option<&FontFallbacks>,
    ) -> Result<SmallVec<[FontId; 4]>> {
        let loaded_font_key = FontKey::new(
            SharedString::from(name.to_owned()),
            features.clone(),
            fallbacks.cloned(),
        );

        // recurse with `fallbacks = None` so a fallback family cannot pull in
        // another chain. missing fallback families are dropped so a typo in
        // settings still lets the primary family load.
        let fallback_families: Vec<SmallVec<[(FontId, SharedString); 4]>> = match fallbacks {
            Some(fallbacks) if !fallbacks.fallback_list().is_empty() => {
                let mut fallback_families = Vec::new();
                for fallback_name in fallbacks.fallback_list() {
                    let fb_key = FontKey::new(
                        SharedString::from(fallback_name.clone()),
                        features.clone(),
                        None,
                    );
                    let fb_ids = if let Some(cached) = self.font_ids_by_family_cache.get(&fb_key) {
                        cached.clone()
                    } else {
                        let loaded = self.load_family(fallback_name, features, None)?;
                        self.font_ids_by_family_cache.insert(fb_key, loaded.clone());
                        loaded
                    };
                    let mut faces = SmallVec::new();
                    for fb_id in fb_ids {
                        let db_id = self.loaded_fonts[fb_id.0].font.id();
                        if let Some(face) = self.font_system.db().face(db_id)
                            && let Some(family) = face.families.first()
                        {
                            faces.push((fb_id, SharedString::from(family.0.clone())));
                        }
                    }
                    fallback_families.push(faces);
                }
                fallback_families
            }
            _ => Vec::new(),
        };

        let name = gpui::font_name_with_fallbacks(name, &self.system_font_fallback);

        let families = self
            .font_system
            .db()
            .faces()
            .filter(|face| face.families.iter().any(|family| *name == family.0))
            .map(|face| face.id)
            .collect::<SmallVec<[_; 4]>>();

        // Load a variable face once per named instance weight, so that
        // asking for bold picks the Bold instance instead of drawing the
        // default instance for every weight.
        let families = families
            .into_iter()
            .flat_map(|id| self.weights_of(id).into_iter().map(move |w| (id, w)))
            .collect::<SmallVec<[_; 4]>>();

        let cosmic_features = cosmic_font_features(features);

        let mut loaded_font_ids = SmallVec::new();
        for (database_id, (weight, weight_axis)) in families {
            let key = LoadedFontKey {
                database_id,
                font: loaded_font_key.clone(),
                weight: weight.0,
                requested_weight: weight.0,
            };
            let user_fallback_chain = self.fallback_chain_for_face(
                fallback_families.iter().map(|faces| faces.as_slice()),
                database_id,
                weight,
            );
            if let Some(&font_id) = self.loaded_font_ids_by_key.get(&key) {
                self.loaded_fonts[font_id.0].user_fallback_chain = user_fallback_chain;
                loaded_font_ids.push(font_id);
                continue;
            }

            let font = self
                .font_system
                .get_font(
                    database_id,
                    if weight_axis.is_some() {
                        weight
                    } else {
                        cosmic_text::Weight::NORMAL
                    },
                )
                .context("Could not load font")?;

            let font_id = FontId(self.loaded_fonts.len());
            loaded_font_ids.push(font_id);
            let coords = coords_of(&font, weight, weight_axis);
            self.loaded_fonts.push(LoadedFont {
                font,
                features: cosmic_features.clone(),
                face_info: font_face_info(self.font_system.db(), database_id),
                charmap: charmap_of(self.font_system.db(), database_id),
                user_fallback_chain,
                weight,
                requested_weight: weight,
                weight_axis,
                coords,
            });
            self.loaded_font_ids_by_key.insert(key, font_id);
        }

        Ok(loaded_font_ids)
    }

    /// Returns `font_id` drawn at `requested_weight` where its weight axis
    /// allows, with its fallback faces picked for `requested_weight`.
    ///
    /// `find_best_match` only chooses among the loaded faces and named
    /// instances, so a weight between two instances, or any weight of a
    /// variable face without named instances, needs a font of its own. So
    /// does a weight the primary family lacks when it has fallbacks, whose
    /// faces may have it.
    fn instance_for_weight(
        &mut self,
        font_id: FontId,
        font_key: FontKey,
        requested_weight: gpui::FontWeight,
    ) -> Result<FontId> {
        let requested_weight = cosmic_weight(requested_weight);
        let LoadedFont {
            font,
            features,
            face_info,
            charmap,
            user_fallback_chain,
            weight: loaded_weight,
            requested_weight: loaded_requested_weight,
            weight_axis,
            coords,
        } = self.loaded_font(font_id);
        let weight = weight_axis.map_or(*loaded_weight, |axis| axis.clamp(requested_weight));
        let requested_weight = if user_fallback_chain.is_empty() {
            weight
        } else {
            requested_weight
        };
        if weight == *loaded_weight && requested_weight == *loaded_requested_weight {
            return Ok(font_id);
        }

        let database_id = font.id();
        let user_fallback_chain = self.fallback_chain_for_face(
            user_fallback_chain.chunk_by(|(_, family), (_, next_family)| family == next_family),
            database_id,
            requested_weight,
        );
        let key = LoadedFontKey {
            database_id,
            font: font_key,
            weight: weight.0,
            requested_weight: requested_weight.0,
        };
        if let Some(&instance_id) = self.loaded_font_ids_by_key.get(&key) {
            self.loaded_fonts[instance_id.0].user_fallback_chain = user_fallback_chain;
            return Ok(instance_id);
        }

        let weight_axis = *weight_axis;
        let features = features.clone();
        let face_info = face_info.clone();
        let charmap = *charmap;
        let (font, coords) = if weight == *loaded_weight {
            (Arc::clone(font), coords.clone())
        } else {
            let font = self
                .font_system
                .get_font(database_id, weight)
                .context("could not load font at the requested weight")?;
            let coords = coords_of(&font, weight, weight_axis);
            (font, coords)
        };
        let instance_id = FontId(self.loaded_fonts.len());
        self.loaded_fonts.push(LoadedFont {
            font,
            features,
            face_info,
            charmap,
            user_fallback_chain,
            weight,
            requested_weight,
            weight_axis,
            coords,
        });
        self.loaded_font_ids_by_key.insert(key, instance_id);
        Ok(instance_id)
    }

    /// The fallback chain of a primary face: each family's faces in turn,
    /// those matching the face's style first, then those closest to `weight`.
    fn fallback_chain_for_face<'a>(
        &self,
        fallback_families: impl IntoIterator<Item = &'a [(FontId, SharedString)]>,
        database_id: cosmic_text::fontdb::ID,
        weight: cosmic_text::Weight,
    ) -> Arc<[(FontId, SharedString)]> {
        let db = self.font_system.db();
        let style = db.face(database_id).map(|face| face.style);
        fallback_families
            .into_iter()
            .flat_map(|faces| {
                let mut faces = faces.to_vec();
                faces.sort_by_key(|(font_id, _)| {
                    let loaded = &self.loaded_fonts[font_id.0];
                    let face_style = db.face(loaded.font.id()).map(|face| face.style);
                    (face_style != style, loaded.weight.0.abs_diff(weight.0))
                });
                faces
            })
            .collect()
    }

    /// Attributes that select the fallback face `font_id` itself, rather than
    /// the face of its family closest to the primary font. A variable
    /// fallback face is drawn at the requested weight where its axis allows.
    fn fallback_attributes<'a>(
        &self,
        properties: &'a FontMatchProperties,
        font_id: FontId,
        family_name: &'a str,
    ) -> Attrs<'a> {
        let loaded = self.loaded_font(font_id);
        let style = self
            .font_system
            .db()
            .face(loaded.font.id())
            .map_or(properties.style, |face| face.style);
        properties
            .attributes(font_id, family_name)
            .weight(
                loaded
                    .weight_axis
                    .map_or(loaded.weight, |axis| axis.clamp(properties.fallback_weight)),
            )
            .style(style)
    }

    /// Returns the weights to load a face at, and its weight axis if it has
    /// one: the weights of a variable face's named instances, or the face's
    /// own weight.
    fn weights_of(
        &mut self,
        id: cosmic_text::fontdb::ID,
    ) -> SmallVec<[(cosmic_text::Weight, Option<WeightAxis>); 4]> {
        let own = self
            .font_system
            .db()
            .face(id)
            .map_or(cosmic_text::Weight::NORMAL, |face| face.weight);
        let mut weights: SmallVec<[(cosmic_text::Weight, Option<WeightAxis>); 4]> = SmallVec::new();
        if let Some(font) = self.font_system.get_font(id, cosmic_text::Weight::NORMAL) {
            let font = font.as_swash();
            if let Some(weight_axis) = WeightAxis::of(font)
                && let Some(axis) = font.variations().position(|axis| axis.tag() == WGHT)
            {
                for instance in font.instances() {
                    if let Some(value) = instance.values().nth(axis) {
                        let weight = cosmic_text::Weight(value.round() as u16);
                        weights.push((weight_axis.clamp(weight), Some(weight_axis)));
                    }
                }
                if weights.is_empty() {
                    weights.push((weight_axis.clamp(own), Some(weight_axis)));
                }
                weights.sort_by_key(|(weight, _)| weight.0);
                weights.dedup();
                return weights;
            }
        }
        weights.push((own, None));
        weights
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        let loaded = self.loaded_font(font_id);
        let glyph_metrics = loaded.font.as_swash().glyph_metrics(&loaded.coords);
        Ok(Size {
            width: glyph_metrics.advance_width(glyph_id.0 as u16),
            height: glyph_metrics.advance_height(glyph_id.0 as u16),
        })
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let LoadedFont { font, charmap, .. } = self.loaded_font(font_id);
        charmap.and_then(|charmap| charmap.map(font, ch))
    }

    fn raster_bounds(&mut self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        let Some(image) = self.render_glyph_image(params)? else {
            return Ok(Bounds::default());
        };
        let bounds = Bounds {
            origin: point(image.placement.left.into(), (-image.placement.top).into()),
            size: size(image.placement.width.into(), image.placement.height.into()),
        };
        if !bounds.is_zero() {
            self.pending_glyph_images.insert(params.clone(), image);
        }
        Ok(bounds)
    }

    #[profiling::function]
    fn rasterize_glyph(
        &mut self,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if glyph_bounds.size.width.0 == 0 || glyph_bounds.size.height.0 == 0 {
            anyhow::bail!("glyph bounds are empty");
        }

        let mut image = match self.pending_glyph_images.remove(params) {
            Some(image) => image,
            None => self
                .render_glyph_image(params)?
                .context("no glyph image for nonempty raster bounds")?,
        };
        let bitmap_size = glyph_bounds.size;
        match image.content {
            swash::scale::image::Content::Color | swash::scale::image::Content::SubpixelMask => {
                // Convert from RGBA to BGRA.
                for pixel in image.data.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                Ok((bitmap_size, image.data))
            }
            swash::scale::image::Content::Mask => {
                if params.is_emoji {
                    // Only reached when swash fell back to the plain outline for a glyph sent
                    // to the BGRA polychrome atlas; emoji drawn in color are `Content::Color`.
                    // Draw it black, as DirectWrite does.
                    let expanded = image.data.iter().flat_map(|&a| [0, 0, 0, a]).collect();
                    Ok((bitmap_size, expanded))
                } else if params.subpixel_rendering {
                    // We must always return RGBA data when subpixel rendering is requested.
                    let expanded = image.data.iter().flat_map(|&a| [a, a, a, a]).collect();
                    Ok((bitmap_size, expanded))
                } else {
                    Ok((bitmap_size, image.data))
                }
            }
        }
    }

    fn render_glyph_image(
        &mut self,
        params: &RenderGlyphParams,
    ) -> Result<Option<swash::scale::image::Image>> {
        let loaded_font = &self.loaded_fonts[params.font_id.0];
        let font_ref = loaded_font.font.as_swash();
        let pixel_size = f32::from(params.font_size);

        let subpixel_offset = Vector::new(
            params.subpixel_variant.x as f32 / SUBPIXEL_VARIANTS_X as f32 / params.scale_factor,
            params.subpixel_variant.y as f32 / SUBPIXEL_VARIANTS_Y as f32 / params.scale_factor,
        );

        if params.is_emoji // crate::fast::colr_v1 draws the COLRv1 emoji swash leaves blank
            && let Some(image) =
                crate::fast::colr_v1::for_params(&loaded_font.font, self.font_system.db(), params)
        {
            return Ok(Some(image));
        }

        let mut scaler = self
            .swash_scale_context
            .builder(font_ref)
            .size(pixel_size * params.scale_factor)
            .hint(true)
            .normalized_coords(&loaded_font.coords)
            .build();

        let sources: &[Source] = if params.is_emoji {
            &[
                Source::ColorOutline(0),
                Source::ColorBitmap(StrikeWith::BestFit),
                Source::Outline,
            ]
        } else {
            &[Source::Bitmap(StrikeWith::ExactSize), Source::Outline]
        };

        let sources =
            crate::fast::synthetic_italic::sources(&self.synthetic_italic, params, sources);
        let mut renderer = Render::new(sources);
        if params.subpixel_rendering {
            // There seems to be a bug in Swash where the B and R values are swapped.
            renderer
                .format(Format::subpixel_bgra())
                .offset(subpixel_offset);
        } else {
            renderer.format(Format::Alpha).offset(subpixel_offset);
        }
        crate::fast::synthetic_italic::slant(&self.synthetic_italic, params, &mut renderer);

        let glyph_id: u16 = params.glyph_id.0.try_into()?;
        Ok(renderer.render(&mut scaler, glyph_id))
    }

    /// This is used when cosmic_text has chosen a fallback font instead of using the requested
    /// font, typically to handle some unicode characters. When this happens, `loaded_fonts` may not
    /// yet have an entry for this fallback font, and so one is added.
    ///
    /// Note that callers shouldn't use this `FontId` somewhere that will retrieve the corresponding
    /// `LoadedFont.features`, as it will have an arbitrarily chosen or empty value. The only
    /// use of this field is for the *input* of `layout_line`. Layout output and the explicit
    /// emoji attributes (which supply their own features) do not read this field.
    fn font_id_for_cosmic_id(
        &mut self,
        id: cosmic_text::fontdb::ID,
        weight: cosmic_text::Weight,
    ) -> Result<FontId> {
        // For a variable face, the font must match the weight the glyph was
        // shaped at. Results are cached, since fallback glyphs land here on
        // every layout.
        if let Some(&font_id) = self.font_ids_by_cosmic_id.get(&(id, weight.0)) {
            return Ok(font_id);
        }
        // An implicit fallback may have a narrower axis than the requested
        // family. Share the clamped instance (and atlas key) at each endpoint.
        if let Some(ix) = self.loaded_fonts.iter().position(|loaded_font| {
            loaded_font.font.id() == id
                && loaded_font
                    .weight_axis
                    .is_none_or(|axis| loaded_font.weight == axis.clamp(weight))
        }) {
            self.font_ids_by_cosmic_id
                .insert((id, weight.0), FontId(ix));
            Ok(FontId(ix))
        } else {
            let asked = weight;
            let weight_axis = self
                .weights_of(id)
                .iter()
                .find_map(|(_, weight_axis)| *weight_axis);
            let weight = weight_axis.map_or(Weight::NORMAL, |axis| axis.clamp(weight));
            let font = self
                .font_system
                .get_font(id, weight)
                .context("failed to get fallback font from cosmic-text font system")?;
            let face_weight = self
                .font_system
                .db()
                .face(id)
                .context("fallback font face not found in cosmic-text database")?
                .weight;

            let font_id = FontId(self.loaded_fonts.len());
            let weight = if weight_axis.is_some() {
                weight
            } else {
                face_weight
            };
            let coords = coords_of(&font, weight, weight_axis);
            self.loaded_fonts.push(LoadedFont {
                font,
                features: CosmicFontFeatures::new(),
                face_info: font_face_info(self.font_system.db(), id),
                charmap: charmap_of(self.font_system.db(), id),
                user_fallback_chain: Arc::from(Vec::new()),
                weight,
                requested_weight: weight,
                weight_axis,
                coords,
            });
            self.font_ids_by_cosmic_id.insert((id, asked.0), font_id);

            Ok(font_id)
        }
    }

    #[profiling::function]
    fn layout_line(&mut self, text: &str, font_size: Pixels, font_runs: &[FontRun]) -> LineLayout {
        if contains_paragraph_separator(text) {
            self.layout_line_with_separators(text, font_size, font_runs)
        } else {
            self.layout_line_no_separators(text, font_size, font_runs)
        }
    }

    fn layout_line_with_separators(
        &mut self,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
    ) -> LineLayout {
        let mut layout = LineLayout {
            font_size,
            len: text.len(),
            ..Default::default()
        };
        let mut paragraph_start = 0;

        for (separator_start, separator) in text
            .char_indices()
            .filter(|(_, character)| is_paragraph_separator(*character))
        {
            let separator_end = separator_start + separator.len_utf8();
            self.shape_segment(
                text,
                paragraph_start..separator_start,
                font_size,
                font_runs,
                &mut layout,
            );
            self.shape_segment(
                text,
                separator_start..separator_end,
                font_size,
                font_runs,
                &mut layout,
            );
            paragraph_start = separator_end;
        }

        self.shape_segment(
            text,
            paragraph_start..text.len(),
            font_size,
            font_runs,
            &mut layout,
        );

        layout
    }

    fn shape_segment(
        &mut self,
        text: &str,
        range: Range<usize>,
        font_size: Pixels,
        font_runs: &[FontRun],
        layout: &mut LineLayout,
    ) {
        if range.is_empty() {
            return;
        }

        let segment_font_runs = clip_font_runs(font_runs, range.clone());
        let segment =
            self.layout_line_no_separators(&text[range.clone()], font_size, &segment_font_runs);

        for mut run in segment.runs {
            run.glyphs.translate(range.start, layout.width);
            if let Some(same_run) = layout
                .runs
                .last_mut()
                .filter(|last| last.font_id == run.font_id)
            {
                same_run.glyphs.append(&mut run.glyphs);
            } else {
                layout.runs.push(run);
            }
        }

        layout.width += segment.width;
        layout.ascent = layout.ascent.max(segment.ascent);
        layout.descent = layout.descent.max(segment.descent);
    }

    fn layout_line_no_separators(
        &mut self,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
    ) -> LineLayout {
        let mut attrs_list = AttrsList::new(&Attrs::new());
        let emoji_font = self.preferred_emoji_font();
        let mut offs = 0;
        let mut max_ascent = 0.0f32;
        let mut max_descent = 0.0f32;
        let mut prev_font_id = None;
        for run in font_runs {
            let run_end = offs + run.len;

            if prev_font_id != Some(run.font_id) {
                prev_font_id = Some(run.font_id);
                let metrics = self.loaded_font(run.font_id).font.metrics();
                if metrics.units_per_em > 0 {
                    let upem = f32::from(metrics.units_per_em);
                    max_ascent = max_ascent.max(f32::from(font_size) * (metrics.ascent / upem));
                    max_descent = max_descent.max(f32::from(font_size) * (-metrics.descent / upem));
                }
            }

            let Some(properties) = self.font_match_properties(run.font_id) else {
                offs = run_end;
                continue;
            };

            let primary_attrs = properties.attributes(run.font_id, &properties.primary_family_name);
            let fallback_attrs: SmallVec<[Attrs<'_>; 4]> = properties
                .fallback_chain
                .iter()
                .map(|(font_id, family_name)| {
                    self.fallback_attributes(&properties, *font_id, family_name)
                })
                .collect();

            let spans = if properties.fallback_chain.is_empty() {
                let mut spans = SmallVec::<[RunSpan; 4]>::new();
                spans.push(RunSpan {
                    start: offs,
                    end: run_end,
                    slot: None,
                    font_id: run.font_id,
                });
                spans
            } else {
                let loaded_fonts = &self.loaded_fonts;
                let covers = |id: FontId, ch: char| charmap_covers(loaded_fonts, id, ch);
                compute_run_spans(
                    text,
                    offs,
                    run.len,
                    run.font_id,
                    &properties.fallback_chain,
                    &covers,
                )
            };

            let emoji_attrs = emoji_font.as_ref().map(|(id, family)| {
                Attrs::new()
                    .metadata(id.0)
                    .family(Family::Name(family))
                    .font_features(properties.features.clone())
            });
            for span in spans {
                let attrs = match span.slot {
                    None => &primary_attrs,
                    Some(ix) => &fallback_attrs[ix],
                };
                if let (Some((emoji_id, _)), Some(emoji_attrs)) = (&emoji_font, &emoji_attrs) {
                    // Presentation applies to complete graphemes, so selectors, skin tones,
                    // flags and joined emoji stay in the same shaping run.
                    emoji::presentation_spans(
                        text,
                        span.start..span.end,
                        |ch| charmap_covers(&self.loaded_fonts, *emoji_id, ch),
                        |range, use_emoji| {
                            attrs_list.add_span(range, if use_emoji { emoji_attrs } else { attrs });
                        },
                    );
                } else {
                    attrs_list.add_span(span.start..span.end, attrs);
                }
            }
            offs = run_end;
        }

        let line = ShapeLine::new(
            &mut self.font_system,
            text,
            &attrs_list,
            cosmic_text::Shaping::Advanced,
            4,
        );
        let mut layout_lines = Vec::with_capacity(1);
        line.layout_to_buffer(
            &mut self.scratch,
            f32::from(font_size),
            None, // We do our own wrapping
            cosmic_text::Wrap::None,
            Ellipsize::None,
            None,
            &mut layout_lines,
            None,
            cosmic_text::Hinting::Disabled,
        );

        let Some(layout) = layout_lines.first() else {
            return LineLayout {
                font_size,
                width: Pixels::ZERO,
                ascent: max_ascent.into(),
                descent: max_descent.into(),
                runs: Vec::new(),
                len: text.len(),
            };
        };

        let missing_glyphs = self.missing_glyph_sink.as_ref().map(|_| {
            self.missing_glyphs(
                text,
                font_runs,
                layout
                    .glyphs
                    .iter()
                    .filter(|glyph| glyph.glyph_id == 0)
                    .map(|glyph| glyph.start),
            )
        });

        let mut runs: Vec<ShapedRun> = Vec::new();
        for glyph in &layout.glyphs {
            let mut font_id = FontId(glyph.metadata);
            let mut loaded_font = self.loaded_font(font_id);
            if loaded_font.font.id() != glyph.font_id
                || (loaded_font.weight_axis.is_some() && loaded_font.weight != glyph.font_weight)
            {
                match self.font_id_for_cosmic_id(glyph.font_id, glyph.font_weight) {
                    std::result::Result::Ok(resolved_id) => {
                        font_id =
                            crate::fast::synthetic_italic::for_fallback(self, font_id, resolved_id);
                        loaded_font = self.loaded_font(font_id);
                    }
                    Err(error) => {
                        log::warn!(
                            "failed to resolve cosmic font id {:?}: {error:#}",
                            glyph.font_id
                        );
                        continue;
                    }
                }
            }
            let shaped_glyph = ShapedGlyph {
                id: GlyphId(glyph.glyph_id as u32),
                position: point(
                    (glyph.x + glyph.x_offset * f32::from(font_size)).into(),
                    (glyph.y - glyph.y_offset * f32::from(font_size)).into(),
                ),
                index: glyph.start,
                is_emoji: loaded_font
                    .face_info
                    .is_color_glyph(GlyphId(glyph.glyph_id.into())),
            };

            if let Some(last_run) = runs
                .last_mut()
                .filter(|last_run| last_run.font_id == font_id)
            {
                last_run.glyphs.push(shaped_glyph);
            } else {
                runs.push(ShapedRun {
                    font_id,
                    glyphs: gpui::ShapedGlyphs::from_vec(vec![shaped_glyph]),
                });
            }
        }

        if let Some((sink, missing_glyphs)) = self.missing_glyph_sink.as_ref().zip(missing_glyphs) {
            sink.report(missing_glyphs);
        }

        let (ascent, descent) = if max_ascent > 0.0 || max_descent > 0.0 {
            (max_ascent, max_descent)
        } else {
            (layout.max_ascent, layout.max_descent)
        };

        LineLayout {
            font_size,
            width: layout.w.into(),
            ascent: ascent.into(),
            descent: descent.into(),
            runs,
            len: text.len(),
        }
    }

    fn missing_glyphs(
        &self,
        text: &str,
        font_runs: &[FontRun],
        missing_text_indices: impl IntoIterator<Item = usize>,
    ) -> Vec<MissingGlyph> {
        MissingGlyph::for_text_indices(text, font_runs, missing_text_indices, |font_id| {
            self.fallback_font_class(font_id)
        })
    }

    fn fallback_font_class(&self, font_id: FontId) -> FallbackFontClass {
        self.loaded_font(font_id).face_info.fallback_class()
    }
}

#[inline(always)]
fn is_paragraph_separator(character: char) -> bool {
    unicode_bidi::bidi_class(character) == unicode_bidi::BidiClass::B
}

fn contains_paragraph_separator(text: &str) -> bool {
    if text
        .bytes()
        .any(|byte| matches!(byte, b'\n' | b'\r' | 0x1c | 0x1d | 0x1e))
    {
        return true;
    }

    !text.is_ascii() && text.chars().any(is_paragraph_separator)
}

fn clip_font_runs(font_runs: &[FontRun], range: Range<usize>) -> SmallVec<[FontRun; 4]> {
    let mut clipped = SmallVec::new();
    let mut offs = 0;
    for run in font_runs {
        let run_start = offs;
        offs += run.len;
        if offs <= range.start {
            continue;
        }
        if run_start >= range.end {
            break;
        }
        let start = run_start.max(range.start);
        let end = offs.min(range.end);
        if start < end {
            clipped.push(FontRun {
                len: end - start,
                font_id: run.font_id,
            });
        }
    }
    clipped
}

#[cfg(feature = "font-kit")]
fn find_best_match(
    font: &Font,
    candidates: &[FontId],
    state: &CosmicTextSystemState,
) -> Result<usize> {
    let candidate_properties = candidates
        .iter()
        .map(|font_id| {
            let loaded = state.loaded_font(*font_id);
            let face_info = state
                .font_system
                .db()
                .face(loaded.font.id())
                .context("font face not found in database")?;
            let mut properties = face_info_into_properties(face_info);
            properties.weight = font_kit::properties::Weight(loaded.weight.0.into());
            Ok(properties)
        })
        .collect::<Result<SmallVec<[_; 4]>>>()?;

    let ix =
        font_kit::matching::find_best_match(&candidate_properties, &font_into_properties(font))
            .context("requested font family contains no font matching the other parameters")?;

    Ok(ix)
}

#[cfg(not(feature = "font-kit"))]
fn find_best_match(
    font: &Font,
    candidates: &[FontId],
    state: &CosmicTextSystemState,
) -> Result<usize> {
    if candidates.is_empty() {
        anyhow::bail!("requested font family contains no font matching the other parameters");
    }
    if candidates.len() == 1 {
        return Ok(0);
    }

    let target_weight = font.weight.0;
    let target_italic = matches!(
        font.style,
        gpui::FontStyle::Italic | gpui::FontStyle::Oblique
    );

    let mut best_index = 0;
    let mut best_score = u32::MAX;

    for (index, font_id) in candidates.iter().enumerate() {
        let database_id = state.loaded_font(*font_id).font.id();
        let face_info = state
            .font_system
            .db()
            .face(database_id)
            .context("font face not found in database")?;

        let is_italic = matches!(
            face_info.style,
            cosmic_text::Style::Italic | cosmic_text::Style::Oblique
        );
        let style_penalty: u32 = if is_italic == target_italic { 0 } else { 1000 };
        let weight = state.loaded_font(*font_id).weight;
        let weight_diff = (weight.0 as i32 - target_weight as i32).unsigned_abs();
        let score = style_penalty + weight_diff;

        if score < best_score {
            best_score = score;
            best_index = index;
        }
    }

    Ok(best_index)
}

/// one contiguous slice of a `FontRun` that maps to a single slot. `slot` is
/// `None` for the primary font and `Some(ix)` for `fallback_chain[ix]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RunSpan {
    start: usize,
    end: usize,
    slot: Option<usize>,
    font_id: FontId,
}

/// walks `text[run_offset..run_offset + run_len]` and groups codepoints into
/// spans. inheriting codepoints stay in the current span so shaping clusters
/// like emoji zwj sequences and combining marks are not torn apart.
fn compute_run_spans(
    text: &str,
    run_offset: usize,
    run_len: usize,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
    covers: &impl Fn(FontId, char) -> bool,
) -> SmallVec<[RunSpan; 4]> {
    let mut spans = SmallVec::new();
    let run_end = run_offset + run_len;
    if run_end <= run_offset {
        return spans;
    }
    if fallback_chain.is_empty() {
        spans.push(RunSpan {
            start: run_offset,
            end: run_end,
            slot: None,
            font_id: primary,
        });
        return spans;
    }
    let run_text = &text[run_offset..run_end];
    let mut span_start = run_offset;
    let mut span_slot: Option<usize> = None;
    let mut span_font_id = primary;
    for (grapheme_idx, grapheme) in run_text.grapheme_indices(true) {
        let abs = run_offset + grapheme_idx;
        let ch = grapheme.chars().next().unwrap_or('\0');
        let next_slot = pick_covering_slot(ch, span_slot, primary, fallback_chain, covers);
        if next_slot == span_slot {
            continue;
        }
        if abs > span_start {
            spans.push(RunSpan {
                start: span_start,
                end: abs,
                slot: span_slot,
                font_id: span_font_id,
            });
        }
        span_start = abs;
        span_slot = next_slot;
        span_font_id = slot_font_id(next_slot, primary, fallback_chain);
    }
    if span_start < run_end {
        spans.push(RunSpan {
            start: span_start,
            end: run_end,
            slot: span_slot,
            font_id: span_font_id,
        });
    }
    spans
}

fn slot_font_id(
    slot: Option<usize>,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
) -> FontId {
    match slot {
        None => primary,
        Some(ix) => fallback_chain[ix].0,
    }
}

fn pick_covering_slot(
    ch: char,
    current: Option<usize>,
    primary: FontId,
    fallback_chain: &[(FontId, SharedString)],
    covers: &impl Fn(FontId, char) -> bool,
) -> Option<usize> {
    if covers(primary, ch) {
        return None;
    }
    let current_id = slot_font_id(current, primary, fallback_chain);
    if covers(current_id, ch) {
        return current;
    }

    fallback_chain
        .iter()
        .position(|(fb_id, _)| covers(*fb_id, ch))
}

fn charmap_covers(loaded_fonts: &[LoadedFont], id: FontId, ch: char) -> bool {
    loaded_fonts
        .get(id.0)
        .is_some_and(|LoadedFont { font, charmap, .. }| {
            charmap.is_some_and(|charmap| charmap.map(font, ch).is_some())
        })
}

fn cosmic_font_features(features: &FontFeatures) -> CosmicFontFeatures {
    let mut result = CosmicFontFeatures::new();
    for &(tag, value) in features.tag_value_list() {
        result.set(cosmic_text::FeatureTag::new(&tag.to_bytes()), value);
    }
    result
}

#[cfg(feature = "font-kit")]
fn font_into_properties(font: &gpui::Font) -> font_kit::properties::Properties {
    font_kit::properties::Properties {
        style: match font.style {
            gpui::FontStyle::Normal => font_kit::properties::Style::Normal,
            gpui::FontStyle::Italic => font_kit::properties::Style::Italic,
            gpui::FontStyle::Oblique => font_kit::properties::Style::Oblique,
        },
        weight: font_kit::properties::Weight(font.weight.0),
        stretch: Default::default(),
    }
}

#[cfg(feature = "font-kit")]
fn face_info_into_properties(
    face_info: &cosmic_text::fontdb::FaceInfo,
) -> font_kit::properties::Properties {
    font_kit::properties::Properties {
        style: match face_info.style {
            cosmic_text::Style::Normal => font_kit::properties::Style::Normal,
            cosmic_text::Style::Italic => font_kit::properties::Style::Italic,
            cosmic_text::Style::Oblique => font_kit::properties::Style::Oblique,
        },
        weight: font_kit::properties::Weight(face_info.weight.0.into()),
        stretch: match face_info.stretch {
            cosmic_text::Stretch::Condensed => font_kit::properties::Stretch::CONDENSED,
            cosmic_text::Stretch::Expanded => font_kit::properties::Stretch::EXPANDED,
            cosmic_text::Stretch::ExtraCondensed => font_kit::properties::Stretch::EXTRA_CONDENSED,
            cosmic_text::Stretch::ExtraExpanded => font_kit::properties::Stretch::EXTRA_EXPANDED,
            cosmic_text::Stretch::Normal => font_kit::properties::Stretch::NORMAL,
            cosmic_text::Stretch::SemiCondensed => font_kit::properties::Stretch::SEMI_CONDENSED,
            cosmic_text::Stretch::SemiExpanded => font_kit::properties::Stretch::SEMI_EXPANDED,
            cosmic_text::Stretch::UltraCondensed => font_kit::properties::Stretch::ULTRA_CONDENSED,
            cosmic_text::Stretch::UltraExpanded => font_kit::properties::Stretch::ULTRA_EXPANDED,
        },
    }
}

/// Color glyph formats supported by swash and our COLRv1 renderer together.
const COLOR_GLYPH_SUPPORT: ColorGlyphSupport = ColorGlyphSupport {
    // crate::fast::colr_v1 draws COLRv1 paint graphs, which swash leaves blank.
    colr: ColrSupport::LayersAndPaintGraphs,
    bitmaps: ColorBitmapSupport::Drawn,
};

/// The `cmap` subtable a face maps characters to glyphs with: the one HarfRust shapes with.
///
/// Swash's charmap reads only formats 4 and 12, so it maps nothing in a face whose only
/// Unicode subtable is format 13, as in last-resort fonts that draw every character as one
/// glyph. See <https://github.com/dfrg/swash/issues/162>.
///
/// Skrifa's `Charmap` reads format 13 from version 0.50, but cosmic-text 0.19, and its main
/// branch, allow Skrifa 0.40 to 0.44. Once cosmic-text allows 0.50, replace this type with
/// Skrifa's `Charmap`.
#[derive(Clone, Copy, Debug)]
struct Charmap {
    face_index: u32,
    subtable_index: u16,
    encoding: CmapEncoding,
}

/// How a `cmap` subtable encodes characters.
#[derive(Clone, Copy, Debug)]
enum CmapEncoding {
    Unicode,
    /// A symbol font's subtable, which maps U+0000..=U+00FF at U+F000..=U+F0FF.
    Symbol,
}

impl Charmap {
    /// The subtable HarfRust picks for the face at `face_index` of `data`. Faces whose only
    /// subtable is a Mac Roman one map no characters.
    fn of(data: &[u8], face_index: u32) -> Option<Self> {
        let font = FontRef::from_index(data, face_index).ok()?;
        let (subtable_index, record, _) = font.cmap().ok()?.best_subtable()?;
        let encoding = match record.platform_id() {
            PlatformId::Macintosh => return None,
            _ if record.is_symbol() => CmapEncoding::Symbol,
            _ => CmapEncoding::Unicode,
        };
        Some(Self {
            face_index,
            subtable_index,
            encoding,
        })
    }

    /// The glyph `font` draws `character` with, if the subtable maps it.
    fn map(self, font: &CosmicTextFont, character: char) -> Option<GlyphId> {
        let Self {
            face_index,
            subtable_index,
            encoding,
        } = self;
        let font = FontRef::from_index(font.data(), face_index).ok()?;
        let cmap = font.cmap().ok()?;
        let subtable = cmap
            .encoding_records()
            .get(usize::from(subtable_index))?
            .subtable(cmap.offset_data())
            .ok()?;
        let code_point = u32::from(character);
        let glyph_id = subtable
            .map_codepoint(code_point)
            .or_else(|| match encoding {
                CmapEncoding::Symbol if code_point <= 0xFF => {
                    subtable.map_codepoint(0xF000 + code_point)
                }
                CmapEncoding::Symbol | CmapEncoding::Unicode => None,
            })?
            .to_u32();
        (glyph_id != 0).then_some(GlyphId(glyph_id))
    }
}

fn charmap_of(db: &cosmic_text::fontdb::Database, id: cosmic_text::fontdb::ID) -> Option<Charmap> {
    db.with_face_data(id, Charmap::of).flatten()
}

fn font_face_info(db: &cosmic_text::fontdb::Database, id: cosmic_text::fontdb::ID) -> FontFaceInfo {
    if let Some(face) = db.face(id)
        && let cosmic_text::fontdb::Source::Binary(data) = &face.source
    {
        return FontFaceInfo::from_shared_font_data(data, face.index, COLOR_GLYPH_SUPPORT);
    }
    db.with_face_data(id, |data, face_index| {
        FontFaceInfo::from_font_data(data, face_index, COLOR_GLYPH_SUPPORT)
    })
    .unwrap_or_default()
}

pub(crate) fn check_is_known_emoji_font(postscript_name: &str) -> bool {
    // TODO: Include other common emoji fonts
    postscript_name == "NotoColorEmoji"
}

/// Keep font registration additive. The sole exception is a Noto
/// color face shadowing a successfully installed bitmap face of the same family.
/// Keep the installed bitmap active for consistent display across Linux systems.
/// This changes only this process's font database.
fn prefer_supported_color_faces(
    db: &mut cosmic_text::fontdb::Database,
    installed: &[cosmic_text::fontdb::ID],
) {
    let replacement_families: Vec<_> = installed
        .iter()
        .filter_map(|&id| {
            let face = db.face(id)?;
            if !check_is_known_emoji_font(&face.post_script_name)
                || db.with_face_data(id, has_supported_color_bitmap) != Some(true)
            {
                return None;
            }
            Some(face.families.iter().map(|name| name.0.clone()))
        })
        .flatten()
        .collect();
    if replacement_families.is_empty() {
        return;
    }
    let obsolete: Vec<_> = db
        .faces()
        .filter(|face| {
            !installed.contains(&face.id)
                && check_is_known_emoji_font(&face.post_script_name)
                && face
                    .families
                    .iter()
                    .any(|family| replacement_families.iter().any(|name| name == &family.0))
                && db.with_face_data(face.id, is_colrv1_only) == Some(true)
        })
        .map(|face| face.id)
        .collect();
    for id in obsolete {
        db.remove_face(id);
    }
}

fn has_supported_color_bitmap(data: &[u8], index: u32) -> bool {
    let Some(font) = swash::FontRef::from_index(data, index as usize) else {
        return false;
    };
    font.table_by_tag(u32::from_be_bytes(*b"CBDT")).is_some()
        && font.table_by_tag(u32::from_be_bytes(*b"CBLC")).is_some()
}

fn is_colrv1_only(data: &[u8], index: u32) -> bool {
    let Some(font) = swash::FontRef::from_index(data, index as usize) else {
        return false;
    };
    let Some(colr) = font.table_by_tag(u32::from_be_bytes(*b"COLR")) else {
        return false;
    };
    colr.len() >= 14
        && u16::from_be_bytes([colr[0], colr[1]]) == 1
        && u16::from_be_bytes([colr[2], colr[3]]) == 0
        && !has_supported_color_bitmap(data, index)
        && font.table_by_tag(u32::from_be_bytes(*b"sbix")).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "test-support")]
    use std::{cell::RefCell, rc::Rc};
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn all_font_names_tracks_available_families() -> Result<()> {
        let text_system = gpui::TextSystem::new(Arc::new(
            CosmicTextSystem::new_without_system_fonts("IBM Plex Sans"),
        ));
        assert!(text_system.all_font_names().is_empty());

        text_system.add_fonts(vec![Cow::Borrowed(include_bytes!(
            "../test-assets/lilex/Lilex-Regular.ttf"
        ))])?;
        assert_eq!(text_system.all_font_names(), ["Lilex"]);

        text_system.add_fonts(vec![
            Cow::Borrowed(IBM_PLEX),
            Cow::Borrowed(include_bytes!("../test-assets/lilex/Lilex-Bold.ttf")),
        ])?;
        assert_eq!(text_system.all_font_names(), ["IBM Plex Sans", "Lilex"]);
        Ok(())
    }

    #[test]
    fn color_glyph_support_is_detected_from_tables() -> Result<()> {
        let platform_text_system = Arc::new(CosmicTextSystem::new_without_system_fonts("Lilex"));
        let text_system = Arc::new(gpui::TextSystem::new(platform_text_system.clone()));
        text_system.add_fonts(vec![
            Cow::Borrowed(LILEX),
            Cow::Borrowed(include_bytes!("../test-assets/gpui/GpuiTestColor.ttf")),
        ])?;

        let monochrome_id = platform_text_system.font_id(&gpui::font("Lilex"))?;
        let color_id = platform_text_system.font_id(&gpui::font("GpuiTestColor"))?;
        {
            let state = platform_text_system.0.read();
            let monochrome = &state.loaded_font(monochrome_id).face_info;
            let color = &state.loaded_font(color_id).face_info;
            assert!(!monochrome.is_color_glyph(GlyphId(1)));
            assert!(color.is_color_glyph(GlyphId(1)));
            assert!(!color.is_color_glyph(GlyphId(3)));
        }

        let layout = platform_text_system.layout_line(
            "Am",
            gpui::px(16.0),
            &[gpui::FontRun {
                font_id: color_id,
                len: 2,
            }],
        );
        let glyphs = layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .collect::<Vec<_>>();
        // The fixture maps 'm' to glyph 3, not to a variation selector.
        assert_eq!(
            glyphs.iter().map(|glyph| glyph.id.0).collect::<Vec<_>>(),
            [1, 3]
        );
        // Color is now classified per glyph, not per face.
        assert!(glyphs[0].is_emoji);
        assert!(!glyphs[1].is_emoji);

        let bounds = |glyph_id, is_emoji| {
            platform_text_system.glyph_raster_bounds(&RenderGlyphParams {
                font_id: color_id,
                glyph_id: GlyphId(glyph_id),
                font_size: gpui::px(16.0),
                subpixel_variant: Default::default(),
                scale_factor: 1.0,
                is_emoji,
                subpixel_rendering: false,
                dilation: 0,
            })
        };
        assert!(!bounds(1, true)?.is_zero());
        assert!(bounds(3, false)?.is_zero());

        Ok(())
    }

    fn fid(i: usize) -> FontId {
        FontId(i)
    }

    fn chain(ids: &[usize]) -> SmallVec<[(FontId, SharedString); 4]> {
        ids.iter()
            .map(|&i| (fid(i), SharedString::from(format!("fb{i}"))))
            .collect()
    }

    fn span(start: usize, end: usize, slot: Option<usize>, font_id: FontId) -> RunSpan {
        RunSpan {
            start,
            end,
            slot,
            font_id,
        }
    }

    pub(super) const IBM_PLEX: &[u8] =
        include_bytes!("../test-assets/ibm-plex-sans/IBMPlexSans-Regular.ttf");
    pub(super) const LILEX: &[u8] = include_bytes!("../test-assets/lilex/Lilex-Regular.ttf");
    pub(super) const NOTO_EMOJI: &[u8] =
        include_bytes!("../../../assets/fonts/noto-color-emoji/NotoColorEmoji.ttf");

    /// A synthetic same-family COLRv1-only face, without a host-font dependency.
    /// fontdb only needs the unchanged name/metrics tables for registration.
    fn colrv1_only_noto() -> Vec<u8> {
        let mut bytes = NOTO_EMOJI.to_vec();
        let count = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
        let mut records: Vec<[u8; 16]> = bytes[12..12 + count * 16]
            .chunks_exact(16)
            .map(|record| record.try_into().unwrap())
            .collect();
        for record in &mut records {
            match &record[..4] {
                b"CBDT" => {
                    record[..4].copy_from_slice(b"COLR");
                    let offset = u32::from_be_bytes(record[8..12].try_into().unwrap()) as usize;
                    bytes[offset..offset + 34].fill(0);
                    bytes[offset..offset + 2].copy_from_slice(&1_u16.to_be_bytes());
                    record[12..16].copy_from_slice(&34_u32.to_be_bytes());
                }
                b"CBLC" => record[..4].copy_from_slice(b"BLOC"),
                _ => {}
            }
        }
        records.sort_unstable_by_key(|record| <[u8; 4]>::try_from(&record[..4]).unwrap());
        for (index, record) in records.iter().enumerate() {
            bytes[12 + index * 16..12 + (index + 1) * 16].copy_from_slice(record);
        }
        bytes
    }

    #[test]
    fn emoji_bitmap_registration_replaces_only_unsupported_same_family_faces() -> Result<()> {
        let text_system = text_system()?;
        let latin_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let latin_metrics = text_system.font_metrics(latin_id);
        let system_face = {
            let mut state = text_system.0.write();
            state
                .font_system
                .db_mut()
                .load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(
                    colrv1_only_noto(),
                )))[0]
        };
        assert!(
            text_system
                .0
                .read()
                .font_system
                .db()
                .face(system_face)
                .is_some()
        );

        // Invalid data and unrelated valid font additions must not remove it.
        text_system.add_fonts(vec![Cow::Borrowed(b"not a font"), Cow::Borrowed(LILEX)])?;
        assert!(
            text_system
                .0
                .read()
                .font_system
                .db()
                .face(system_face)
                .is_some()
        );
        text_system.add_fonts(vec![Cow::Borrowed(NOTO_EMOJI)])?;
        assert!(
            text_system
                .0
                .read()
                .font_system
                .db()
                .face(system_face)
                .is_none()
        );
        assert_eq!(
            text_system.all_font_names(),
            ["IBM Plex Sans", "Lilex", "Noto Color Emoji"]
        );
        assert_eq!(text_system.font_id(&gpui::font("IBM Plex Sans"))?, latin_id);
        assert_eq!(
            text_system.font_metrics(latin_id).ascent,
            latin_metrics.ascent
        );

        // Supported faces remain additive, including an existing same-family bitmap face.
        let count = text_system.0.read().font_system.db().faces().count();
        text_system.add_fonts(vec![Cow::Borrowed(NOTO_EMOJI)])?;
        assert_eq!(
            text_system.0.read().font_system.db().faces().count(),
            count + 1
        );
        Ok(())
    }

    #[test]
    fn emoji_color_support_does_not_misclassify_outlines_or_colrv0() {
        assert!(has_supported_color_bitmap(NOTO_EMOJI, 0));
        assert!(!is_colrv1_only(NOTO_EMOJI, 0));
        assert!(!is_colrv1_only(IBM_PLEX, 0));
        assert!(!is_colrv1_only(b"invalid", 0));
        let mut unsupported = colrv1_only_noto();
        assert!(is_colrv1_only(&unsupported, 0));
        let font = swash::FontRef::from_index(&unsupported, 0).unwrap();
        let colr = font.table_by_tag(u32::from_be_bytes(*b"COLR")).unwrap();
        let offset = colr.as_ptr() as usize - unsupported.as_ptr() as usize;
        // A v1 table can also contain Swash-compatible v0 base glyph records.
        unsupported[offset + 2..offset + 4].copy_from_slice(&1_u16.to_be_bytes());
        assert!(!is_colrv1_only(&unsupported, 0));
    }

    #[test]
    fn emoji_bitmap_fallback_produces_visible_color_glyphs_at_ui_sizes() -> Result<()> {
        let text_system = text_system()?;
        text_system.add_fonts(vec![Cow::Borrowed(NOTO_EMOJI)])?;
        let latin_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        // Exercise normal text shaping/fallback, not just an explicit emoji font lookup.
        let text = "A🟢🟡🔴☕💡🚀🌌Z";
        let layout = text_system.layout_line(
            text,
            gpui::px(16.),
            &[FontRun {
                len: text.len(),
                font_id: latin_id,
            }],
        );
        let glyphs: Vec<_> = layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(move |glyph| (run.font_id, glyph)))
            .collect();
        assert_eq!(glyphs.len(), 9);
        let mut emoji_count = 0;
        for (font_id, glyph) in glyphs {
            let ch = text[glyph.index..].chars().next().unwrap();
            if ch == 'A' || ch == 'Z' {
                assert_eq!(font_id, latin_id);
                assert!(!glyph.is_emoji);
                continue;
            }
            emoji_count += 1;
            assert!(glyph.is_emoji, "emoji classification for {ch}");
            for font_size in [12., 16., 24.] {
                for scale_factor in [1., 1.25, 2.] {
                    let params = RenderGlyphParams {
                        font_id,
                        glyph_id: glyph.id,
                        font_size: gpui::px(font_size),
                        subpixel_variant: point(0, 0),
                        scale_factor,
                        is_emoji: glyph.is_emoji,
                        subpixel_rendering: false,
                        dilation: 0,
                    };
                    let bounds = text_system.glyph_raster_bounds(&params)?;
                    assert!(!bounds.is_zero(), "empty glyph bounds for {ch}");
                    let (_, bitmap) = text_system.rasterize_glyph(&params, bounds)?;
                    assert!(
                        bitmap
                            .chunks_exact(4)
                            .any(|pixel| pixel[3] != 0
                                && (pixel[0] != pixel[1] || pixel[1] != pixel[2])),
                        "no visible color pixels for {ch} at {font_size} * {scale_factor}"
                    );
                }
            }
        }
        assert_eq!(emoji_count, 7);
        Ok(())
    }

    /// Every code point of `Bidi_Class=B`, each of which starts a new bidi
    /// paragraph and so can split one line into mixed-direction paragraphs.
    const SEPARATORS: &[char] = &[
        '\u{000a}', '\u{000d}', '\u{001c}', '\u{001d}', '\u{001e}', '\u{0085}', '\u{2029}',
    ];

    fn text_system() -> Result<CosmicTextSystem> {
        let text_system = CosmicTextSystem::new_without_system_fonts("IBM Plex Sans");
        text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
        Ok(text_system)
    }

    #[test]
    fn cached_font_resolution_does_not_wait_for_cold_lookups() -> Result<()> {
        for family in ["IBM Plex Sans", "Missing Font"] {
            let platform_text_system = Arc::new(text_system()?);
            let text_system = gpui::TextSystem::new(platform_text_system.clone());
            let cached = gpui::font(family);
            let expected = platform_text_system.font_id(&gpui::font("IBM Plex Sans"))?;
            assert_eq!(text_system.resolve_font(&cached), expected);
            let (sender, receiver) = mpsc::channel();

            thread::scope(|scope| {
                let backend = platform_text_system.0.read();
                let deadline = Instant::now() + Duration::from_secs(5);
                let cold = scope.spawn(|| text_system.resolve_font(&cached.clone().bold()));
                while !platform_text_system.0.is_locked_exclusive() && Instant::now() < deadline {
                    thread::yield_now();
                }
                let cold_waiting = platform_text_system.0.is_locked_exclusive();
                let warm = scope.spawn(|| sender.send(text_system.resolve_font(&cached)));
                let result =
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()));
                drop(backend);
                let cold_result = cold.join();
                let warm_result = warm.join();

                assert!(cold_waiting);
                assert_eq!(result.expect("cached lookup blocked"), expected);
                assert_eq!(cold_result.expect("cold lookup panicked"), expected);
                warm_result
                    .expect("warm lookup panicked")
                    .expect("receiver dropped");
            });
        }
        Ok(())
    }

    #[test]
    fn adding_fonts_retries_cached_font_failures() -> Result<()> {
        let platform_text_system = Arc::new(CosmicTextSystem::new_without_system_fonts("Lilex"));
        let text_system = gpui::TextSystem::new(platform_text_system.clone());
        text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
        let original_fallback = platform_text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let requests = [
            gpui::Font::default(),
            gpui::font("Lilex"),
            gpui::font("Missing Font"),
        ];
        for requested in &requests {
            assert_eq!(text_system.resolve_font(requested), original_fallback);
        }
        assert_eq!(
            text_system.get_font_for_id(original_fallback),
            Some(gpui::font("IBM Plex Sans"))
        );

        text_system.add_fonts(vec![Cow::Borrowed(LILEX)])?;
        for (requested, resolved) in requests.iter().zip([".SystemUIFont", "Lilex", "Lilex"]) {
            let installed = platform_text_system.font_id(&gpui::font(resolved))?;
            assert_ne!(installed, original_fallback);
            assert_eq!(text_system.resolve_font(requested), installed);
        }
        Ok(())
    }

    #[test]
    fn font_properties_describe_the_selected_face() -> Result<()> {
        let text_system = text_system()?;
        let regular = gpui::font("IBM Plex Sans");
        let regular_id = text_system.font_id(&regular)?;
        for (weight, style) in [
            (gpui::FontWeight::MEDIUM, gpui::FontStyle::Normal),
            (gpui::FontWeight::BOLD, gpui::FontStyle::Italic),
            (gpui::FontWeight::NORMAL, gpui::FontStyle::Oblique),
        ] {
            let requested = Font {
                weight,
                style,
                ..regular.clone()
            };
            let font_id = text_system.font_id(&requested)?;
            // The fixture provides one upright face. Slanted requests use its
            // synthetic italic twin, including an oblique request.
            let twins = &text_system.0.read().synthetic_italic;
            assert_eq!(twins.is_twin(font_id), style != gpui::FontStyle::Normal);
            assert_eq!(twins.base(font_id), regular_id);
            let selected_style = if style == gpui::FontStyle::Normal {
                gpui::FontStyle::Normal
            } else {
                gpui::FontStyle::Italic
            };
            assert_eq!(
                text_system.font_weight_and_style(font_id)?,
                (gpui::FontWeight::NORMAL, selected_style)
            );
        }
        Ok(())
    }

    fn layout_text(text_system: &CosmicTextSystem, text: &str) -> Result<LineLayout> {
        let font_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];
        Ok(text_system.layout_line(text, gpui::px(14.0), &runs))
    }

    #[test]
    fn combining_marks_are_positioned_over_their_base() -> Result<()> {
        let text_system = text_system()?;
        let layout = layout_text(&text_system, "v\u{0304}v")?;
        let glyphs = layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .collect::<Vec<_>>();
        assert_eq!(glyphs.len(), 3);
        let base = glyphs[0].position;
        let mark = glyphs[1].position;
        let next = glyphs[2].position;
        assert!(mark.x > base.x);
        assert!(
            mark.x < next.x,
            "combining mark positioned after its base: mark.x={:?}, next.x={:?}",
            mark.x,
            next.x
        );
        Ok(())
    }

    /// Mirrors the original crash: mixed-direction text reaching the shaper
    /// through `shape_text`, which only splits lines on `\n`.
    #[test]
    fn shape_text_with_mixed_direction_paragraphs() -> Result<()> {
        let platform_text_system = Arc::new(text_system()?);
        let text_system = Arc::new(gpui::TextSystem::new(platform_text_system));
        let window_text_system = gpui::WindowTextSystem::new(text_system);

        let text: SharedString = "first line\n\u{05d0}\u{001c}A".into();
        let runs = [gpui::TextRun {
            len: text.len(),
            font: gpui::font("IBM Plex Sans"),
            ..Default::default()
        }];

        let lines = window_text_system.shape_text(text, gpui::px(14.0), &runs, None, None)?;

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].len(), "\u{05d0}\u{001c}A".len());
        assert!(lines[1].width() > Pixels::ZERO);
        Ok(())
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn reports_graphemes_that_exhaust_font_fallback() -> Result<()> {
        let platform_text_system = Arc::new(text_system()?);
        let dispatcher = gpui::TestDispatcher::new(0);
        let cx =
            gpui::TestAppContext::build_with_text_system(dispatcher, None, platform_text_system);
        let observed = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let observed = observed.clone();
            cx.on_missing_glyphs(move |missing_glyphs, _| {
                observed.borrow_mut().extend_from_slice(missing_glyphs);
            })
        });
        let text: SharedString = "界".into();

        cx.update(|cx| {
            let text_system = gpui::WindowTextSystem::new(cx.text_system().clone());
            let runs = [gpui::TextRun {
                len: text.len(),
                font: gpui::font("IBM Plex Sans"),
                ..Default::default()
            }];
            text_system.shape_line(text, gpui::px(14.0), &runs, None);
        });
        cx.run_until_parked();

        let observed = observed.borrow();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].grapheme(), "界");
        assert_eq!(
            observed[0].font_class(),
            gpui::FallbackFontClass::Proportional
        );
        Ok(())
    }

    #[test]
    fn combines_missing_glyphs_from_one_grapheme() -> Result<()> {
        let text_system = text_system()?;
        let font_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let text = "x\u{0301}";
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];

        let missing_glyphs = text_system
            .0
            .read()
            .missing_glyphs(text, &runs, [0, "x".len()]);

        assert_eq!(missing_glyphs.len(), 1);
        assert_eq!(missing_glyphs[0].grapheme(), text);
        Ok(())
    }

    #[test]
    fn adding_fonts_invalidates_cached_line_layouts() -> Result<()> {
        let platform_text_system = Arc::new(text_system()?);
        let text_system = Arc::new(gpui::TextSystem::new(platform_text_system.clone()));
        let window_text_system = gpui::WindowTextSystem::new(text_system.clone());
        let text: SharedString = "cached text".into();
        let runs = [gpui::TextRun {
            len: text.len(),
            font: gpui::font("IBM Plex Sans"),
            ..Default::default()
        }];

        let first_layout = window_text_system.shape_line(text.clone(), gpui::px(14.0), &runs, None);
        let cached_layout =
            window_text_system.shape_line(text.clone(), gpui::px(14.0), &runs, None);
        assert!(std::ptr::eq::<LineLayout>(
            &**first_layout,
            &**cached_layout
        ));
        let loaded_font_count = platform_text_system.0.read().loaded_fonts.len();

        text_system.add_fonts(vec![Cow::Borrowed(LILEX)])?;

        let refreshed_layout = window_text_system.shape_line(text, gpui::px(14.0), &runs, None);
        assert!(!std::ptr::eq::<LineLayout>(
            &**first_layout,
            &**refreshed_layout
        ));
        assert_eq!(
            platform_text_system.0.read().loaded_fonts.len(),
            loaded_font_count
        );
        Ok(())
    }

    #[test]
    fn layout_line_with_mixed_direction_paragraphs() -> Result<()> {
        let text_system = text_system()?;

        for separator in SEPARATORS {
            for text in [
                format!("\u{05d0}{separator}A"),
                format!("A{separator}\u{05d0}"),
            ] {
                let layout = layout_text(&text_system, &text)?;

                assert_eq!(layout.len, text.len(), "{text:?}");
                assert!(layout.width > Pixels::ZERO, "{text:?}");
                assert!(
                    layout.runs.iter().any(|run| !run.glyphs.is_empty()),
                    "{text:?}"
                );
            }
        }

        Ok(())
    }

    #[test]
    fn layout_line_with_separators_at_line_edges() -> Result<()> {
        let text_system = text_system()?;

        for text in [
            "\u{001c}",
            "\u{001c}\u{001c}",
            "\u{001c}\u{05d0}",
            "\u{05d0}\u{001c}",
            "\u{05d0}\u{001c}\u{001c}A",
            "\u{001c}\u{05d0}\u{001c}A\u{001c}",
        ] {
            let layout = layout_text(&text_system, text)?;
            assert_eq!(layout.len, text.len(), "{text:?}");
        }

        Ok(())
    }

    /// Glyph indices must stay absolute and positions ordered across segment
    /// boundaries, otherwise cursor placement and hit testing desync. Uses
    /// single-direction text so visual order matches logical order.
    #[test]
    fn layout_line_keeps_indices_and_positions_ordered_across_paragraphs() -> Result<()> {
        let text_system = text_system()?;
        let text = "ab\u{001c}cd\u{2029}ef";
        let layout = layout_text(&text_system, text)?;

        let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
        assert!(!glyphs.is_empty());

        for glyph in &glyphs {
            assert!(glyph.index < text.len(), "{:?}", glyph.index);
            assert!(text.is_char_boundary(glyph.index), "{:?}", glyph.index);
        }
        for pair in glyphs.windows(2) {
            assert!(pair[0].index < pair[1].index);
            assert!(pair[0].position.x <= pair[1].position.x);
        }

        // Every segment contributes width, so the whole line is wider than its
        // leading paragraph alone.
        assert!(layout.width > layout_text(&text_system, "ab")?.width);
        Ok(())
    }

    /// A font run boundary that does not line up with a paragraph boundary must
    /// still be clipped to the right segments.
    #[test]
    fn layout_line_with_font_run_straddling_a_separator() -> Result<()> {
        let text_system = text_system()?;
        let font_id = text_system.font_id(&gpui::font("IBM Plex Sans"))?;
        let text = "ab\u{001c}\u{05d0}\u{05d1}";

        // The run boundary falls inside the trailing RTL paragraph.
        let runs = [
            FontRun {
                len: "ab\u{001c}\u{05d0}".len(),
                font_id,
            },
            FontRun {
                len: "\u{05d1}".len(),
                font_id,
            },
        ];
        let layout = text_system.layout_line(text, gpui::px(14.0), &runs);

        assert_eq!(layout.len, text.len());
        assert!(layout.width > Pixels::ZERO);
        Ok(())
    }

    /// Lines with no separator take the fast path and must be shaped exactly as
    /// they were before paragraph splitting existed.
    #[test]
    fn layout_line_without_separators_takes_fast_path() -> Result<()> {
        let text_system = text_system()?;

        for text in [
            "hello world",
            "\u{05d0}\u{05d1}\u{05d2}",
            "mixed \u{05d0}\u{05d1}",
        ] {
            assert!(!contains_paragraph_separator(text), "{text:?}");
            let layout = layout_text(&text_system, text)?;
            assert_eq!(layout.len, text.len(), "{text:?}");
            assert!(layout.width > Pixels::ZERO, "{text:?}");
        }

        Ok(())
    }

    /// cosmic-text sums word widths to get a line's width but accumulates glyph
    /// advances to position glyphs, so a trailing zero-advance glyph (here a
    /// zero-width space) can land a few ulps past the width. When that glyph is a
    /// wrap boundary, the row before it extends past the line's width, and hit
    /// testing in that sliver used to panic (ZED-BW8, ZED-75K, ZED-81Z).
    #[test]
    fn index_for_position_past_line_width() -> Result<()> {
        let text_system = Arc::new(gpui::TextSystem::new(Arc::new(text_system()?)));
        let window_text_system = gpui::WindowTextSystem::new(text_system);
        let text: SharedString = "Warning: this will delete files\u{200b}".into();
        let runs = [gpui::TextRun {
            len: text.len(),
            font: gpui::font("IBM Plex Sans"),
            ..Default::default()
        }];
        let lines =
            window_text_system.shape_text(text, gpui::px(14.), &runs, Some(gpui::px(4.)), None)?;
        let line = &lines[0];
        let width = line.unwrapped_layout.width;
        let boundary_glyph = |row: usize| {
            let boundary = line.wrap_boundaries()[row];
            &line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix]
        };
        let row = (1..line.wrap_boundaries().len())
            .find(|row| boundary_glyph(*row).position.x > width)
            .expect("trailing zero-width space should be a wrap boundary past the line width");
        let row_start_x = f32::from(boundary_glyph(row - 1).position.x);
        let row_end = boundary_glyph(row);

        let mut x = f32::from(width) - row_start_x;
        while x + row_start_x < f32::from(width) {
            x = x.next_up();
        }
        assert!(gpui::px(x + row_start_x) < row_end.position.x);

        let line_height = gpui::px(20.);
        let position = gpui::point(gpui::px(x), line_height * row as f32 + gpui::px(1.));
        assert_eq!(
            line.index_for_position(position, line_height),
            Err(row_end.index)
        );
        Ok(())
    }

    #[test]
    fn paragraph_separator_detection() {
        for separator in SEPARATORS {
            assert!(is_paragraph_separator(*separator), "{separator:?}");
            assert!(contains_paragraph_separator(&format!("a{separator}b")));
        }

        for text in [
            "",
            "plain ascii",
            "\u{05d0}",
            "tab\there",
            "emoji \u{1f600}",
        ] {
            assert!(!contains_paragraph_separator(text), "{text:?}");
        }
    }

    #[test]
    fn font_runs_are_clipped_to_segment() {
        let runs = [
            FontRun {
                len: 3,
                font_id: fid(1),
            },
            FontRun {
                len: 4,
                font_id: fid(2),
            },
        ];

        assert_eq!(clip_font_runs(&runs, 0..7).as_slice(), &runs);
        assert_eq!(
            clip_font_runs(&runs, 2..5).as_slice(),
            &[
                FontRun {
                    len: 1,
                    font_id: fid(1)
                },
                FontRun {
                    len: 2,
                    font_id: fid(2)
                },
            ]
        );
        assert_eq!(
            clip_font_runs(&runs, 3..7).as_slice(),
            &[FontRun {
                len: 4,
                font_id: fid(2)
            }]
        );
        assert!(clip_font_runs(&runs, 5..5).is_empty());
    }

    #[test]
    fn primary_wins_over_current_fallback_when_primary_covers() {
        let primary = fid(0);
        let fb = chain(&[1, 2]);
        let covers = |id: FontId, _: char| id == fid(0) || id == fid(1);
        assert_eq!(
            pick_covering_slot('a', Some(0), primary, &fb, &covers),
            None
        );
    }

    #[test]
    fn primary_preferred_over_fallback_when_both_cover() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |_: FontId, _: char| true;
        assert_eq!(pick_covering_slot('a', None, primary, &fb, &covers), None);
    }

    #[test]
    fn falls_through_chain_in_order() {
        let primary = fid(0);
        let fb = chain(&[1, 2, 3]);
        // only fallback 2 at index 1 covers.
        let covers = |id: FontId, _: char| id == fid(2);
        assert_eq!(
            pick_covering_slot('字', None, primary, &fb, &covers),
            Some(1)
        );
    }

    #[test]
    fn no_coverage_returns_primary() {
        let primary = fid(0);
        let fb = chain(&[1, 2]);
        let covers = |_: FontId, _: char| false;
        // nothing covers. return `None` so the `cosmic-text` built in script
        // fallback can take over during shaping.
        assert_eq!(
            pick_covering_slot('\u{1F600}', Some(1), primary, &fb, &covers),
            None
        );
    }

    #[test]
    fn empty_chain_always_returns_primary() {
        let primary = fid(0);
        let fb: SmallVec<[(FontId, SharedString); 4]> = SmallVec::new();
        let covers = |_: FontId, _: char| false;
        assert_eq!(pick_covering_slot('a', None, primary, &fb, &covers), None);
    }

    #[test]
    fn slot_font_id_resolution() {
        let primary = fid(7);
        let fb = chain(&[10, 20]);
        assert_eq!(slot_font_id(None, primary, &fb), fid(7));
        assert_eq!(slot_font_id(Some(0), primary, &fb), fid(10));
        assert_eq!(slot_font_id(Some(1), primary, &fb), fid(20));
    }

    #[test]
    fn run_spans_with_no_chain_emit_one_primary_span() {
        let primary = fid(0);
        let fb: SmallVec<[(FontId, SharedString); 4]> = SmallVec::new();
        let covers = |_: FontId, _: char| false;
        let text = "hello";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), None, primary)]);
    }

    #[test]
    fn run_spans_use_byte_offsets_for_multibyte_chars() {
        let primary = fid(0);
        let fb = chain(&[1]);
        // primary covers ascii. fallback covers cjk.
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                !ch.is_ascii()
            }
        };
        let text = "a字b";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        // '字' is 3 bytes so split is at 1 then 4.
        assert_eq!(
            spans.as_slice(),
            &[
                span(0, 1, None, primary),
                span(1, 4, Some(0), fid(1)),
                span(4, 5, None, primary),
            ]
        );
    }

    #[test]
    fn run_spans_respect_run_offset() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                !ch.is_ascii()
            }
        };
        // outer text has a prefix that is not part of this run.
        let text = "xx字y";
        let run_offset = 2;
        let run_len = text.len() - run_offset;
        let spans = compute_run_spans(text, run_offset, run_len, primary, &fb, &covers);
        assert_eq!(
            spans.as_slice(),
            &[span(2, 5, Some(0), fid(1)), span(5, 6, None, primary)]
        );
    }

    #[test]
    fn run_spans_keep_combining_marks_with_base_in_fallback() {
        let primary = fid(0);
        let fb = chain(&[1]);
        // primary covers ascii only. fallback covers the base char.
        // combining mark must stay in the fallback span even when fallback
        // does not advertise coverage of it.
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                ch == '\u{0905}'
            }
        };
        // \u{0905} devanagari short a + \u{0902} candrabindu mark.
        let text = "\u{0905}\u{0902}";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), Some(0), fid(1))]);
    }

    #[test]
    fn run_spans_keep_zwj_inside_emoji_cluster() {
        let primary = fid(0);
        let fb = chain(&[1]);
        // only fallback covers the emoji codepoints. zwj must not split.
        let covers = |id: FontId, ch: char| id == fid(1) && ch != '\u{200D}';
        // family zwj sequence woman zwj girl.
        let text = "\u{1F469}\u{200D}\u{1F467}";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), Some(0), fid(1))]);
    }

    #[test]
    fn run_spans_collapse_adjacent_same_slot() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |id: FontId, ch: char| {
            if id == primary {
                ch.is_ascii()
            } else {
                !ch.is_ascii()
            }
        };
        let text = "字字字";
        let spans = compute_run_spans(text, 0, text.len(), primary, &fb, &covers);
        assert_eq!(spans.as_slice(), &[span(0, text.len(), Some(0), fid(1))]);
    }

    #[test]
    fn run_spans_empty_run_returns_no_spans() {
        let primary = fid(0);
        let fb = chain(&[1]);
        let covers = |_: FontId, _: char| true;
        let spans = compute_run_spans("anything", 3, 0, primary, &fb, &covers);
        assert!(spans.is_empty());
    }
}
