//! A cropped presentation of the scene's opaque scroll viewport.

use std::{hash::Hasher, ops::Range};

use gpui_util::collections::FxHasher;

use crate::{
    Bounds, DevicePixels, DynamicTextureId, PolychromeSprite, Primitive, PrimitiveBatch,
    ScaledPixels, Scene, SpriteAnimationId,
    fast::{
        layers::{
            paint::{list_tile_backdrop, replay_layers},
            scene::{
                LAYER_TILE_TEXTURE_BASE, decode_layer_tile, drawn_bounds, translate_primitive,
            },
            tiles::hash_primitive,
        },
        rounded_clip,
        rounded_clip_scene::{CLIP_TEXTURE_BASE, GEOMETRY_KEY},
    },
    point,
    scene::PaintOperation,
};

/// An opaque scroll viewport and the visual key of the window around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollSurface {
    /// The viewport in the window scene's integer device pixels.
    pub bounds: Bounds<DevicePixels>,
    /// Changes when the scene outside `bounds` changes. The platform must
    /// separately validate window geometry and the availability of its buffer.
    pub exterior_key: u64,
}

pub(crate) struct ScrollViewport {
    bounds: Bounds<ScaledPixels>,
    operations: Range<usize>,
}

impl Scene {
    pub(crate) fn mark_scroll_viewport(&mut self, start: usize, bounds: Bounds<ScaledPixels>) {
        let end = self.len();
        if start < end && !bounds.is_empty() {
            self.scroll_viewports.push(ScrollViewport {
                bounds,
                operations: start..end,
            });
        }
    }

    pub(crate) fn replay_scroll_viewports(&mut self, range: &Range<usize>, previous: &Scene) {
        let origin = self.len();
        self.scroll_viewports.extend(
            previous
                .scroll_viewports
                .iter()
                .filter(|viewport| {
                    viewport.operations.start >= range.start && viewport.operations.end <= range.end
                })
                .map(|viewport| ScrollViewport {
                    bounds: viewport.bounds,
                    operations: (origin + (viewport.operations.start - range.start))
                        ..(origin + (viewport.operations.end - range.start)),
                }),
        );
    }

    /// Identifies a single opted-in list that can be presented on its
    /// own surface without drawing the rest of the window again.
    pub fn scroll_surface(&self) -> Option<ScrollSurface> {
        let [marked] = self.scroll_viewports.as_slice() else {
            return None;
        };
        let mut viewport = marked.bounds;
        // Recheck the backdrop in this frame; a retained list can have a
        // different parent background when it reuses its paint.
        let backdrop = list_tile_backdrop(self, viewport, marked.operations.start)?;

        // The scrollbar can extend below the rows onto the composer. Include
        // that strip when the same opaque pane continues underneath it.
        let pane_bottom = backdrop
            .bounds
            .intersect(&backdrop.content_mask.bounds)
            .bottom();
        let through_scrollbar =
            Bounds::from_corners(viewport.origin, point(viewport.right(), pane_bottom));
        if pane_bottom > viewport.bottom()
            && list_tile_backdrop(self, through_scrollbar, marked.operations.start)
                .is_some_and(|extended_backdrop| std::ptr::eq(backdrop, extended_backdrop))
        {
            viewport = through_scrollbar;
        }

        if self
            .paint_operations
            .iter()
            .any(|operation| match operation {
                PaintOperation::Primitive(Primitive::Surface(_) | Primitive::NativeView(_)) => true,
                // The presented sprite can advance without updating its recorded paint operation.
                PaintOperation::Primitive(Primitive::MonochromeSprite(sprite)) => {
                    sprite.animation != SpriteAnimationId::NONE
                }
                PaintOperation::Primitive(Primitive::PolychromeSprite(sprite)) => {
                    DynamicTextureId::from_atlas_texture_id(sprite.tile.texture_id).is_some()
                }
                _ => false,
            })
        {
            return None;
        }

        let bounds = Bounds::from_corners(
            point(
                integer_pixel(viewport.left())?,
                integer_pixel(viewport.top())?,
            ),
            point(
                integer_pixel(viewport.right())?,
                integer_pixel(viewport.bottom())?,
            ),
        );
        if bounds.is_empty() {
            return None;
        }

        let mut hasher = FxHasher::default();
        hash_exterior(self, &viewport, None, &mut hasher)?;
        Some(ScrollSurface {
            bounds,
            exterior_key: hasher.finish(),
        })
    }

    /// Replays the final scene in a viewport's local device coordinates.
    ///
    /// Draw into a target of `bounds.size`. Its edges clip the result while
    /// the translated scene keeps the original ordering, analytic clips, and
    /// every overlay over the history. Raster tiles stay in content space.
    pub fn cropped_scroll_surface(&self, bounds: Bounds<DevicePixels>) -> Scene {
        let delta = point(
            ScaledPixels(-(bounds.origin.x.0 as f32)),
            ScaledPixels(-(bounds.origin.y.0 as f32)),
        );
        let mut scene = Scene::default();
        replay_layers(&mut scene, 0..self.len(), self);
        let mut quads = crate::fast::scene::QuadRun::default();
        for operation in &self.paint_operations {
            if !matches!(operation, PaintOperation::Primitive(Primitive::Quad(_))) {
                quads.flush(&mut scene);
            }
            match operation {
                PaintOperation::Primitive(primitive) => {
                    match translate_primitive(primitive, delta) {
                        Primitive::Quad(quad) => quads.push(&mut scene, quad),
                        primitive => scene.insert_primitive(primitive),
                    }
                }
                PaintOperation::StartLayer(bounds) => scene.push_layer(*bounds + delta),
                PaintOperation::EndLayer => scene.pop_layer(),
                PaintOperation::FastRoundedClip(clip) => {
                    rounded_clip::record(&mut scene, clip.translated(delta));
                }
            }
        }
        quads.flush(&mut scene);
        scene.finish();
        scene
    }
}

fn integer_pixel(value: ScaledPixels) -> Option<DevicePixels> {
    // Keep every part exactly representable after converting and translating.
    if !(0. ..=4_194_304.).contains(&value.0) {
        return None;
    }
    let integer = value.0 as i32;
    (integer as f32 == value.0).then_some(DevicePixels(integer))
}

fn outside_viewport(
    drawn: Bounds<ScaledPixels>,
    clip: Option<Bounds<ScaledPixels>>,
    viewport: &Bounds<ScaledPixels>,
) -> bool {
    let visible = clip.map_or(drawn, |clip| drawn.intersect(&clip));
    !visible.is_empty() && visible.intersect(viewport) != visible
}

fn hash_exterior(
    scene: &Scene,
    viewport: &Bounds<ScaledPixels>,
    clip: Option<Bounds<ScaledPixels>>,
    hasher: &mut FxHasher,
) -> Option<()> {
    // Follow the actual draw order of exterior pixels. Numeric draw orders
    // also depend on interior paint and do not identify exterior pixels.
    macro_rules! hash_batch {
        ($items:expr, $kind:ident) => {
            for item in $items {
                let primitive = Primitive::$kind(item.clone());
                let drawn = drawn_bounds(&primitive);
                let visible = drawn.intersect(&primitive.content_mask().bounds);
                if outside_viewport(visible, clip, viewport) {
                    hash_primitive(&primitive, &drawn, hasher);
                }
            }
        };
    }
    for batch in scene.batches() {
        match batch {
            PrimitiveBatch::Shadows(range) => hash_batch!(&scene.shadows[range], Shadow),
            PrimitiveBatch::Quads(range) => hash_batch!(&scene.quads[range], Quad),
            PrimitiveBatch::Paths(range) => hash_batch!(&scene.paths[range], Path),
            PrimitiveBatch::Underlines(range) => hash_batch!(&scene.underlines[range], Underline),
            PrimitiveBatch::MonochromeSprites { range, .. } => {
                hash_batch!(&scene.monochrome_sprites[range], MonochromeSprite)
            }
            PrimitiveBatch::SubpixelSprites { range, .. } => {
                hash_batch!(&scene.subpixel_sprites[range], SubpixelSprite)
            }
            PrimitiveBatch::PolychromeSprites { range, .. } => {
                for sprite in &scene.polychrome_sprites[range] {
                    hash_exterior_sprite(scene, sprite, viewport, clip, hasher)?;
                }
            }
            PrimitiveBatch::Surfaces(_) | PrimitiveBatch::NativeViews(_) => return None,
        }
    }
    Some(())
}

fn hash_exterior_sprite(
    scene: &Scene,
    sprite: &PolychromeSprite,
    viewport: &Bounds<ScaledPixels>,
    clip: Option<Bounds<ScaledPixels>>,
    hasher: &mut FxHasher,
) -> Option<()> {
    let visible = sprite.bounds.intersect(&sprite.content_mask.bounds);
    if !outside_viewport(visible, clip, viewport) {
        return Some(());
    }

    let texture = sprite.tile.texture_id;
    if texture.index >= CLIP_TEXTURE_BASE {
        let group = scene.layers.frames.iter().find(|frame| {
            frame.tile_size == 0 && frame.key.0 == texture.index - LAYER_TILE_TEXTURE_BASE
        })?;
        let child = group.content.scene()?;
        let geometry = child
            .layers
            .frames
            .iter()
            .find(|frame| frame.key == GEOMETRY_KEY)?
            .background;
        // A clip group's synthetic texture id can move when an unrelated
        // scope inside the viewport changes. Hash its geometry and children.
        let clip = clip.map_or(visible, |clip| visible.intersect(&clip));
        hasher.write_u8(8);
        for value in [
            sprite.bounds.left().0,
            sprite.bounds.top().0,
            sprite.bounds.right().0,
            sprite.bounds.bottom().0,
            clip.left().0,
            clip.top().0,
            clip.right().0,
            clip.bottom().0,
            sprite.corner_radii.top_left.0,
            sprite.corner_radii.top_right.0,
            sprite.corner_radii.bottom_right.0,
            sprite.corner_radii.bottom_left.0,
            geometry.r,
            geometry.g,
            geometry.b,
            geometry.a,
        ] {
            hasher.write_u32(value.to_bits());
        }
        hash_exterior(child, viewport, Some(clip), hasher)?;
        hasher.write_u8(9);
        return Some(());
    }

    hash_primitive(
        &Primitive::PolychromeSprite(*sprite),
        &sprite.bounds,
        hasher,
    );
    if let Some((key, _)) = decode_layer_tile(texture, sprite.tile.tile_id) {
        let frame = scene.layers.frames.iter().find(|frame| frame.key == key)?;
        hasher.write_u64(frame.generation);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AtlasTile, ContentMask, Corners, LayerFrame, LayerKey, Point, Quad, Rgba, Size, TileCoord,
        fast::layers::scene::{layer_tile_id, layer_tile_texture_id},
        rgb,
    };

    fn rectangle(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            Size {
                width: ScaledPixels(width),
                height: ScaledPixels(height),
            },
        )
    }

    fn quad(bounds: Bounds<ScaledPixels>, color: Rgba) -> Quad {
        Quad {
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            ..Quad::default()
        }
    }

    fn tiled_scene(viewport: Bounds<ScaledPixels>) -> Scene {
        let mut scene = Scene::default();
        let key = LayerKey(5);
        scene.insert_primitive(quad(rectangle(0., 0., 80., 100.), rgb(0x242424)));
        let start = scene.len();
        scene.layers.frames.push(LayerFrame {
            key,
            generation: 1,
            background: rgb(0x242424),
            tile_size: 512,
            content: Scene::default().into(),
            dirty_tiles: Vec::new(),
        });
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            grayscale: false.into(),
            opacity: 1.,
            bounds: rectangle(viewport.origin.x.0, viewport.origin.y.0, 512., 512.),
            content_mask: ContentMask { bounds: viewport },
            corner_radii: Corners::default(),
            tile: AtlasTile {
                texture_id: layer_tile_texture_id(key),
                tile_id: layer_tile_id(TileCoord { x: 0, y: 0 }),
                padding: 0,
                bounds: Bounds::new(
                    Point::default(),
                    Size {
                        width: DevicePixels(512),
                        height: DevicePixels(512),
                    },
                ),
            },
        });
        scene.mark_scroll_viewport(start, viewport);
        scene
    }

    #[test]
    fn exterior_key_ignores_scroll_motion_and_follows_crossing_and_outside_paint() {
        let viewport = rectangle(9., 6., 50., 61.);
        let inside = rectangle(20., 13., 14., 15.);
        let crossing = rectangle(55., 33., 12., 25.);
        let outside = rectangle(1., 3., 3., 60.);
        let frame = |inside_color, crossing_color, outside_color, generation| {
            let mut scene = tiled_scene(viewport);
            scene.layers.frames[0].generation = generation;
            scene.insert_primitive(quad(inside, rgb(inside_color)));
            scene.insert_primitive(quad(crossing, rgb(crossing_color)));
            scene.insert_primitive(quad(outside, rgb(outside_color)));
            scene.finish();
            scene.scroll_surface().unwrap()
        };
        let before = frame(1, 2, 3, 10);
        assert_eq!(before, frame(9, 2, 3, 11));
        assert_ne!(before, frame(1, 9, 3, 10));
        assert_ne!(before, frame(1, 2, 9, 10));
    }

    #[test]
    fn crop_keeps_overlays_and_uses_the_child_origin_without_moving_tile_content() {
        let viewport = rectangle(9., 6., 50., 61.);
        let mut scene = tiled_scene(viewport);
        let overlay = rectangle(12., 10., 11., 8.);
        scene.insert_primitive(quad(overlay, rgb(0x555555)));
        scene.finish();

        let cropped = scene.cropped_scroll_surface(scene.scroll_surface().unwrap().bounds);
        assert_eq!(cropped.quads[1].bounds, rectangle(3., 4., 11., 8.));
        assert_eq!(
            cropped.polychrome_sprites[0].content_mask.bounds,
            rectangle(0., 0., 50., 61.)
        );
        let crop_tile = &cropped.polychrome_sprites[0];
        assert_eq!(crop_tile.tile, scene.polychrome_sprites[0].tile);
        assert!(
            cropped.layers.frames[0]
                .content
                .ptr_eq(&scene.layers.frames[0].content)
        );
        assert!(cropped.quads[1].order > crop_tile.order);
    }

    #[test]
    fn scroll_surface_rejects_fractional_and_ambiguous_viewports() {
        assert!(
            tiled_scene(rectangle(9.5, 6., 50., 61.))
                .scroll_surface()
                .is_none()
        );
        let viewport = rectangle(9., 6., 50., 61.);
        let mut scene = tiled_scene(viewport);
        let start = scene.len();
        scene.insert_primitive(quad(viewport, rgb(0x555555)));
        scene.mark_scroll_viewport(start, viewport);
        assert!(scene.scroll_surface().is_none());
    }

    #[test]
    fn scroll_viewport_survives_direct_paint_and_replay_with_a_new_backdrop() {
        let viewport = rectangle(9., 6., 50., 61.);
        let mut direct = Scene::default();
        let background = quad(rectangle(0., 0., 80., 100.), rgb(0x242424));
        direct.insert_primitive(background);
        let start = direct.len();
        direct.mark_scroll_viewport(start, viewport);
        assert!(direct.scroll_viewports.is_empty());
        direct.insert_primitive(quad(rectangle(22., 18., 8., 12.), rgb(0x555555)));
        direct.mark_scroll_viewport(start, viewport);
        direct.finish();
        assert!(direct.layers.frames.is_empty());
        let expected = direct.scroll_surface().unwrap();

        let mut reused = Scene::default();
        reused.replay(start..direct.len(), &direct);
        reused.finish();
        assert!(reused.scroll_surface().is_none());
        reused.clear();
        reused.insert_primitive(background);
        reused.replay(start..direct.len(), &direct);
        reused.finish();
        assert_eq!(reused.scroll_surface(), Some(expected));
    }

    #[test]
    fn scroll_surface_includes_a_thumb_below_the_rows_on_the_same_backdrop() {
        let viewport = rectangle(9., 6., 50., 61.);
        let frame = |thumb_top| {
            let mut scene = tiled_scene(viewport);
            scene.insert_primitive(quad(rectangle(55., thumb_top, 3., 12.), rgb(0x555555)));
            scene.finish();
            scene.scroll_surface().unwrap()
        };

        let before = frame(72.);
        assert_eq!(before.bounds.bottom(), DevicePixels(100));
        assert_eq!(before, frame(85.));
    }
}
