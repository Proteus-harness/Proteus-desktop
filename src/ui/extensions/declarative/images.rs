//! Accepted SVG trees retain parsed metadata; bounded rasters are prepared only
//! while visible content paints. Retained closures own no bitmaps; GPUI's
//! painted-scene state leases the rasters until repaint or unmount.

mod budget;
mod cache;
mod raster;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::{Arc, Weak};

use gpui_kit::*;

use crate::declarative::widget::{Node, NodeAccess, SvgSource, WeakSvgSource};
use crate::ui::render_image::Bitmap;

// SvgSource also implements Borrow<str>, so its public Hash cannot be
// memoized. Renderer keys never borrow raw str: hash long immutable source
// bytes once, and keep exact content equality on a digest collision.
#[derive(Clone, PartialEq, Eq)]
struct SourceKey(SvgSource);

impl Hash for SourceKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if self.0.len() >= 32 * 1024 {
            state.write_u64(self.0.raster_cache_hash());
        } else {
            self.0.hash(state);
        }
    }
}

impl SourceKey {
    fn len(&self) -> usize {
        self.0.len()
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    source: SourceKey,
    size: budget::RasterSize,
}

struct Asset {
    svg: Arc<ParsedSvg>,
    aspect: Option<f64>,
}

impl Asset {
    fn parse(source: &SourceKey, renderer: &SvgRenderer) -> Result<Self, String> {
        let svg = renderer
            .parse_svg(source.0.as_bytes())
            .map_err(|error| format!("SVG: {error}"))?;
        Ok(Self {
            svg: Arc::new(svg),
            aspect: source.0.intrinsic_aspect(),
        })
    }
}

struct ParsedEntry {
    // Neither the parse tree nor a duplicate source String is kept by the
    // shared memo after its last ordinary owner disappears.
    source: WeakSvgSource,
    svg: Weak<ParsedSvg>,
    aspect: Option<f64>,
}

// Concurrent views can show identical accepted SVGs. Keep just weak metadata
// for live parsed owners, scoped to this App's renderer and asset source.
#[derive(Default)]
struct ParsedMemo {
    assets: Option<Weak<dyn AssetSource>>,
    entries: HashMap<u64, ParsedEntry>,
}

impl ParsedMemo {
    fn parse(
        &mut self,
        source: &SourceKey,
        renderer: &SvgRenderer,
        assets: &Arc<dyn AssetSource>,
    ) -> Result<Asset, String> {
        const CAP: usize = 128;
        let assets = Arc::downgrade(assets);
        if !self.assets.as_ref().is_some_and(|old| old.ptr_eq(&assets)) {
            self.entries.clear();
            self.assets = Some(assets);
        }

        let hash = source.0.raster_cache_hash();
        if let Some(entry) = self.entries.get_mut(&hash)
            && entry.source.upgrade().is_some_and(|old| old == source.0)
            && let Some(svg) = entry.svg.upgrade()
        {
            // Witness the current view, which may have independently decoded
            // the same bytes. Expired witnesses safely miss rather than pinning
            // an old view's entire source for a later comparison.
            entry.source = source.0.downgrade();
            return Ok(Asset {
                svg,
                aspect: entry.aspect,
            });
        }

        // A digest is only an index: never conflate different SVG source bytes.
        // Parse failures are view-local and never installed here.
        let asset = Asset::parse(source, renderer)?;
        if self.entries.len() >= CAP {
            self.entries.retain(|_, entry| {
                entry.svg.strong_count() != 0 && entry.source.upgrade().is_some()
            });
        }
        if self.entries.len() < CAP || self.entries.contains_key(&hash) {
            self.entries.insert(
                hash,
                ParsedEntry {
                    source: source.0.downgrade(),
                    svg: Arc::downgrade(&asset.svg),
                    aspect: asset.aspect,
                },
            );
        }
        Ok(asset)
    }
}

#[derive(Default)]
struct SharedParsed(RefCell<ParsedMemo>);

impl Global for SharedParsed {}

thread_local! {
    static RASTERS: RefCell<cache::Cache<Key, Arc<Bitmap>>> = RefCell::default();
}

type Failures = RefCell<HashMap<Key, String>>;

pub(super) type Root<'a> = NodeAccess<'a>;

fn visit_sources(root: Root<'_>, mut visit: impl FnMut(&SvgSource) -> Option<SvgSource>) {
    root.visit(&mut |node| match node {
        Root::Shared(Node::Svg { source, .. }) => {
            let _ = visit(source);
        }
        Root::Unique(Node::Svg { source, .. }) => {
            if let Some(canonical) = visit(source) {
                *source = canonical;
            }
        }
        _ => {}
    });
}

#[derive(Default)]
pub(super) struct Images {
    parsed: HashMap<SourceKey, Asset>,
    // A key's owner expires on source/DPI replacement, even if an old Canvas
    // survives until the next frame. Such a Canvas cannot revive stale work.
    owners: RefCell<HashMap<Key, Arc<()>>>,
    failures: Rc<Failures>,
    scale: f32,
    error: Option<String>,
}

impl Images {
    pub(super) fn prepare(&mut self, root: Root<'_>, cx: &mut App) {
        let renderer = cx.svg_renderer();
        self.prepare_using(root, |source| {
            // Small icons already parse cheaply. This is for large documents.
            if source.len() < 32 * 1024 {
                return Asset::parse(source, &renderer);
            }
            if cx.try_global::<SharedParsed>().is_none() {
                cx.set_global(SharedParsed::default());
            }
            cx.global::<SharedParsed>()
                .0
                .borrow_mut()
                .parse(source, &renderer, cx.asset_source())
        });
    }

    #[cfg(test)]
    fn prepare_with(&mut self, root: &Node, renderer: &SvgRenderer) {
        self.prepare_using(Root::Shared(root), |source| Asset::parse(source, renderer));
    }

    fn prepare_using(
        &mut self,
        root: Root<'_>,
        mut parse: impl FnMut(&SourceKey) -> Result<Asset, String>,
    ) {
        self.error = None;
        let mut used = HashSet::new();
        visit_sources(root, |source| {
            let key = SourceKey(source.clone());
            if let Some((canonical, _)) = self.parsed.get_key_value(&key) {
                used.insert(canonical.clone());
                // A newly decoded accepted root may carry the same large
                // text in a separate allocation. Reuse the exact existing
                // source key; the parsed asset and raster owners already do.
                return (source.as_str().as_ptr() != canonical.0.as_str().as_ptr())
                    .then(|| canonical.0.clone());
            }
            used.insert(key.clone());
            match parse(&key) {
                Ok(asset) => {
                    self.parsed.insert(key, asset);
                }
                Err(error) => self.error = Some(error),
            }
            None
        });
        self.parsed.retain(|source, _| used.contains(source));
        self.owners
            .get_mut()
            .retain(|key, _| used.contains(&key.source));
        self.failures
            .borrow_mut()
            .retain(|key, _| used.contains(&key.source));
        RASTERS.with(|cache| cache.borrow_mut().prune());
    }

    /// Prunes old scale/dimension owners before any paint-time allocation.
    /// Other views still using the old DPI keep their own ownership.
    pub(super) fn sync_raster_owners(&mut self, root: &Node, scale: f32) -> bool {
        let old_error = self.error();
        self.scale = scale;
        // Before the first canvas, only the scale is needed to form its key.
        // Painting failures can outlive their owners and must also be pruned.
        if !self.owners.get_mut().is_empty() || !self.failures.borrow().is_empty() {
            let mut used = HashSet::new();
            root.visit(&mut |node| {
                if let Node::Svg {
                    source,
                    width,
                    height,
                    ..
                } = node
                {
                    if let Some((key, _)) = self.key(source, *width, *height) {
                        used.insert(key);
                    }
                }
            });
            self.owners.get_mut().retain(|key, _| used.contains(key));
            self.failures
                .borrow_mut()
                .retain(|key, _| used.contains(key));
        }
        RASTERS.with(|cache| cache.borrow_mut().prune());
        old_error != self.error()
    }

    /// Returns metadata only. Offscreen/layout-only elements allocate no raster.
    pub(super) fn get(
        &self,
        source: &SvgSource,
        width: f32,
        height: f32,
    ) -> Option<raster::Raster> {
        let (key, asset) = self.key(source, width, height)?;
        if self.failures.borrow().contains_key(&key) {
            return None;
        }
        let owner = self
            .owners
            .borrow_mut()
            .entry(key.clone())
            .or_default()
            .clone();
        Some(raster::Raster::new(
            key,
            asset.svg.clone(),
            Arc::downgrade(&owner),
            Rc::downgrade(&self.failures),
        ))
    }

    pub(super) fn error(&self) -> Option<String> {
        self.error
            .clone()
            .or_else(|| self.failures.borrow().values().next().cloned())
    }

    fn key(&self, source: &SvgSource, width: f32, height: f32) -> Option<(Key, &Asset)> {
        let (source, asset) = self.parsed.get_key_value(&SourceKey(source.clone()))?;
        Some((
            Key {
                source: source.clone(),
                size: budget::raster_size(width, height, self.scale, asset.aspect)?,
            },
            asset,
        ))
    }

    #[cfg(test)]
    fn get_with(
        &self,
        source: &str,
        width: f32,
        height: f32,
        renderer: &SvgRenderer,
        cx: Option<&App>,
    ) -> Option<Arc<Bitmap>> {
        self.get(&SvgSource::from(source), width, height)?
            .resolve(renderer, cx)
    }
}

impl Drop for Images {
    fn drop(&mut self) {
        self.owners.get_mut().clear();
        // try_with also permits normal UI-thread TLS teardown.
        let _ = RASTERS.try_with(|cache| {
            if let Ok(mut cache) = cache.try_borrow_mut() {
                cache.prune();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn retained_source_key_reuses_digest_without_changing_text_identity() {
        for length in [16, 32 * 1024 - 1, 32 * 1024, 1024 * 1024] {
            let text = "a".repeat(length);
            let first = SvgSource::from(text.clone());
            let independent = SvgSource::from(text.clone());
            let mut different = text.clone();
            different.replace_range(length - 1.., "b");
            let key = SourceKey(first.clone());
            let mut retained = HashMap::new();
            retained.insert(key, 7);
            assert_eq!(retained.get(&SourceKey(first.clone())), Some(&7));
            assert_eq!(retained.get(&SourceKey(independent)), Some(&7));
            assert_eq!(retained.get(&SourceKey(SvgSource::from(different))), None);
            // Non-renderer maps still support borrowing the raw source text.
            let mut ordinary = HashMap::new();
            ordinary.insert(first, 3);
            assert_eq!(ordinary.get(text.as_str()), Some(&3));
        }
    }

    #[::core::prelude::v1::test]
    fn unique_accepted_root_adopts_exact_existing_svg_source_but_shared_root_does_not() {
        fn node(text: &str) -> Node {
            Node::Svg {
                source: SvgSource::from(text),
                width: 20.,
                height: 20.,
                baseline: None,
                em_size: None,
            }
        }
        fn source(node: &Node) -> &SvgSource {
            match node {
                Node::Svg { source, .. } => source,
                _ => unreachable!(),
            }
        }
        let padding = " ".repeat(64 * 1024);
        let red = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">{padding}<rect width="10" height="10" fill="red"/></svg>"#
        );
        let blue = red.replace("red", "tan");
        let mut app = ::gpui::TestAppContext::single();
        let mut images = Images::default();
        let mut old = node(&red);
        old.validate().unwrap();
        app.update(|cx| images.prepare(Root::Unique(&mut old), cx));
        let canonical = source(&old).clone();
        let parsed = Arc::downgrade(&images.parsed[&SourceKey(canonical.clone())].svg);
        let renderer = app.update(|cx| cx.svg_renderer());
        images.sync_raster_owners(&old, 1.);
        let original_raster = images.get(&canonical, 20., 20.).unwrap();
        let original_bitmap = original_raster.resolve(&renderer, None).unwrap();
        let mut fresh = node(&red);
        fresh.validate().unwrap();
        let duplicate = source(&fresh).downgrade();
        assert_ne!(
            source(&fresh).as_str().as_ptr(),
            canonical.as_str().as_ptr()
        );
        app.update(|cx| images.prepare(Root::Unique(&mut fresh), cx));
        drop(old);
        assert_eq!(
            source(&fresh).as_str().as_ptr(),
            canonical.as_str().as_ptr()
        );
        assert!(duplicate.upgrade().is_none());
        images.sync_raster_owners(&fresh, 1.);
        let new_bitmap = images
            .get(source(&fresh), 20., 20.)
            .unwrap()
            .resolve(&renderer, None)
            .unwrap();
        assert!(Arc::ptr_eq(&original_bitmap, &new_bitmap));
        assert_eq!(
            original_bitmap.image().as_bytes(0),
            new_bitmap.image().as_bytes(0)
        );
        drop(original_raster);
        assert!(Arc::ptr_eq(
            &parsed.upgrade().unwrap(),
            &images.parsed[&SourceKey(canonical.clone())].svg
        ));

        let shared = Rc::new(node(&red));
        let sibling = shared.clone();
        let independent = source(&shared).as_str().as_ptr();
        shared.validate().unwrap();
        app.update(|cx| images.prepare(Root::Shared(&shared), cx));
        assert_eq!(source(&sibling).as_str().as_ptr(), independent);
        assert_ne!(independent, canonical.as_str().as_ptr());

        use crate::declarative::widget::SortableItem;
        let shared_children: Arc<[Node]> = vec![node(&red)].into();
        let original_child = source(&shared_children[0]).as_str().as_ptr();
        let sibling = shared_children.clone();
        let mut sortable = Node::Sortable {
            id: "sorted".into(),
            action: "reorder".into(),
            items: vec![
                SortableItem {
                    id: "unique".into(),
                    label: "Unique".into(),
                    children: vec![node(&red)].into(),
                },
                SortableItem {
                    id: "shared".into(),
                    label: "Shared".into(),
                    children: shared_children,
                },
            ],
        };
        sortable.validate().unwrap();
        app.update(|cx| images.prepare(Root::Unique(&mut sortable), cx));
        let Node::Sortable { items, .. } = &sortable else {
            unreachable!()
        };
        assert_eq!(
            source(&items[0].children[0]).as_str().as_ptr(),
            canonical.as_str().as_ptr()
        );
        assert!(Arc::ptr_eq(&items[1].children, &sibling));
        assert_eq!(source(&sibling[0]).as_str().as_ptr(), original_child);

        let mut replacement = node(&blue);
        replacement.validate().unwrap();
        let distinct = source(&replacement).as_str().as_ptr();
        app.update(|cx| images.prepare(Root::Unique(&mut replacement), cx));
        assert_eq!(source(&replacement).as_str().as_ptr(), distinct);
        assert_ne!(source(&replacement), &canonical);
        assert!(parsed.upgrade().is_none());
        assert_eq!(images.parsed.len(), 1);
    }

    #[::core::prelude::v1::test]
    fn shared_parsed_svg_keeps_independent_dpi_and_source_owners() {
        let padding = " ".repeat(32 * 1024);
        let red = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">{padding}<rect width="10" height="10" fill="red"/></svg>"#
        );
        let blue = red.replace("red", "blue");
        let node = |source: &str| Node::Svg {
            source: source.into(),
            width: 20.,
            height: 20.,
            baseline: None,
            em_size: None,
        };
        let red_key = SourceKey(SvgSource::from(red.as_str()));
        let blue_key = SourceKey(SvgSource::from(blue.as_str()));
        let mut app = ::gpui::TestAppContext::single();
        let (mut first, mut second) = (Images::default(), Images::default());
        app.update(|cx| {
            first.prepare(Root::Shared(&node(&red)), cx);
            second.prepare(Root::Shared(&node(&red)), cx);
        });
        assert!(Arc::ptr_eq(
            &first.parsed[&red_key].svg,
            &second.parsed[&red_key].svg
        ));
        let parsed = Arc::downgrade(&first.parsed[&red_key].svg);
        let renderer = app.update(|cx| cx.svg_renderer());
        first.sync_raster_owners(&node(&red), 1.);
        second.sync_raster_owners(&node(&red), 1.);
        let stale = first.get(&red_key.0, 20., 20.).unwrap();
        let other = second.get(&red_key.0, 20., 20.).unwrap();
        let bitmap = stale.resolve(&renderer, None).unwrap();
        assert!(Arc::ptr_eq(
            &bitmap,
            &other.resolve(&renderer, None).unwrap()
        ));

        first.sync_raster_owners(&node(&red), 2.);
        assert!(stale.resolve(&renderer, None).is_none());
        assert!(Arc::ptr_eq(
            &bitmap,
            &other.resolve(&renderer, None).unwrap()
        ));
        let high = first.get(&red_key.0, 20., 20.).unwrap();
        assert_eq!(
            high.resolve(&renderer, None).unwrap().image().size(0),
            size(DevicePixels(40), DevicePixels(40))
        );

        app.update(|cx| first.prepare(Root::Shared(&node(&blue)), cx));
        assert!(high.resolve(&renderer, None).is_none());
        assert!(!Arc::ptr_eq(
            &first.parsed[&blue_key].svg,
            &second.parsed[&red_key].svg
        ));
        assert!(Arc::ptr_eq(
            &bitmap,
            &other.resolve(&renderer, None).unwrap()
        ));
        let blue = first
            .get(&blue_key.0, 20., 20.)
            .unwrap()
            .resolve(&renderer, None)
            .unwrap();
        assert_eq!(&blue.image().as_bytes(0).unwrap()[..4], &[255, 0, 0, 255]);

        drop((stale, high, other, second));
        assert!(parsed.upgrade().is_none(), "the application memo is weak");
    }

    #[::core::prelude::v1::test]
    fn shared_parsed_memo_checks_source_scope_and_capacity() {
        let assets: Arc<dyn AssetSource> = Arc::new(());
        let renderer = SvgRenderer::new(assets.clone());
        let source = |id: usize| {
            SourceKey(SvgSource::from(format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><title>{id}</title><rect width="10" height="10"/></svg>"#
            )))
        };
        let mut memo = ParsedMemo::default();
        let first = source(0);
        let first_witness = first.0.downgrade();
        let red = memo.parse(&first, &renderer, &assets).unwrap();
        let second = source(0);
        let repeated = memo.parse(&second, &renderer, &assets).unwrap();
        assert!(Arc::ptr_eq(&red.svg, &repeated.svg));
        drop(first);
        assert!(
            first_witness.upgrade().is_none(),
            "another view must not pin duplicate wire text"
        );

        let collision = source(1);
        memo.entries.insert(
            collision.0.raster_cache_hash(),
            ParsedEntry {
                source: second.0.downgrade(),
                svg: Arc::downgrade(&repeated.svg),
                aspect: repeated.aspect,
            },
        );
        let different = memo.parse(&collision, &renderer, &assets).unwrap();
        assert!(!Arc::ptr_eq(&repeated.svg, &different.svg));

        let replacement_assets: Arc<dyn AssetSource> = Arc::new(());
        let replacement_renderer = SvgRenderer::new(replacement_assets.clone());
        let replacement = source(0);
        let new = memo
            .parse(&replacement, &replacement_renderer, &replacement_assets)
            .unwrap();
        assert!(!Arc::ptr_eq(&red.svg, &new.svg));
        assert_eq!(memo.entries.len(), 1);
        let dead_witness = source(149);
        let live_parse = memo
            .parse(&dead_witness, &replacement_renderer, &replacement_assets)
            .unwrap();
        drop(dead_witness);
        let reloaded = memo
            .parse(&source(149), &replacement_renderer, &replacement_assets)
            .unwrap();
        assert!(!Arc::ptr_eq(&live_parse.svg, &reloaded.svg));
        let malformed = SourceKey(SvgSource::from("<svg>"));
        assert!(
            memo.parse(&malformed, &replacement_renderer, &replacement_assets)
                .is_err()
        );
        assert_eq!(memo.entries.len(), 2);
        let owners: Vec<_> = (1..140)
            .map(|id| {
                let source = source(id);
                let asset = memo
                    .parse(&source, &replacement_renderer, &replacement_assets)
                    .unwrap();
                (source, asset)
            })
            .collect();
        assert_eq!(memo.entries.len(), 128);
        drop((owners, replacement, new, live_parse, reloaded));
        let _ = memo
            .parse(&source(150), &replacement_renderer, &replacement_assets)
            .unwrap();
        assert_eq!(memo.entries.len(), 1);
    }

    #[::core::prelude::v1::test]
    fn svg_raster_preserves_color_instead_of_using_an_icon_mask() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg = renderer.parse_svg(br##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="1"><rect width="1" height="1" fill="#ff0000"/><rect x="1" width="1" height="1" fill="#0000ff"/></svg>"##).unwrap();
        let image = renderer
            .render_parsed(
                &svg,
                SvgSize::ExactSize(size(DevicePixels(2), DevicePixels(1))),
            )
            .unwrap();
        assert_eq!(
            image.as_bytes(0).unwrap(),
            &[0, 0, 255, 255, 255, 0, 0, 255]
        );
        assert_ne!(
            budget::raster_size(20., 10., 1., None),
            budget::raster_size(20., 10., 2., None)
        );
    }

    #[::core::prelude::v1::test]
    fn well_formed_but_unrenderable_svg_reaches_the_content_error() {
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0"/>"#;
        // XML/schema acceptance does not imply that the native SVG parser
        // can render it. The shell must still fall back to original source.
        let node = Node::Svg {
            source: source.into(),
            width: 640.,
            height: 360.,
            baseline: None,
            em_size: None,
        };
        node.validate().unwrap();
        let mut images = Images::default();
        images.prepare_with(&node, &SvgRenderer::new(Arc::new(())));
        assert!(images.error().is_some());
        assert!(
            images
                .get_with(source, 640., 360., &SvgRenderer::new(Arc::new(())), None)
                .is_none()
        );
    }

    #[::core::prelude::v1::test]
    fn a_square_svg_keeps_its_aspect_inside_a_wide_viewport() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let node = Node::Svg {
            source: source.into(),
            width: 640.,
            height: 360.,
            baseline: None,
            em_size: None,
        };
        let mut images = Images::default();
        images.scale = 1.;
        images.prepare_with(&node, &renderer);
        let image = images
            .get_with(source, 640., 360., &renderer, None)
            .unwrap();
        assert_eq!(
            image.image().size(0),
            size(DevicePixels(360), DevicePixels(360))
        );
        assert!(Arc::ptr_eq(
            &image,
            &images
                .get_with(source, 640., 360., &renderer, None)
                .unwrap()
        ));
    }

    #[::core::prelude::v1::test]
    fn eviction_and_last_owner_invalidate_loaders_even_while_raw_frames_survive() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let node = Node::Svg {
            source: source.into(),
            width: 20.,
            height: 20.,
            baseline: None,
            em_size: None,
        };
        let mut images = Images::default();
        images.scale = 1.;
        images.prepare_with(&node, &renderer);
        let image = images.get_with(source, 20., 20., &renderer, None).unwrap();
        let old = Arc::downgrade(&image);
        let old_frame = image.image();
        drop(image);
        let other = images.key(&SvgSource::from(source), 10., 10.).unwrap().0;
        RASTERS.with(|cache| {
            assert!(
                cache
                    .borrow_mut()
                    .get_or_reserve(&other, cache::MAX_CACHE_PIXELS, 0, &Arc::new(()))
                    .is_none()
            );
        });
        assert!(
            old.upgrade().is_none(),
            "a view-local map must not pin an evicted bitmap"
        );
        assert!(crate::ui::render_image::load(&old).is_none());
        let reloaded = images.get_with(source, 20., 20., &renderer, None).unwrap();
        assert_eq!(
            reloaded.image().size(0),
            size(DevicePixels(20), DevicePixels(20))
        );
        assert!(
            !Arc::ptr_eq(&old_frame, &reloaded.image()),
            "a retained raw frame cannot rehydrate the evicted image"
        );
        let live = Arc::downgrade(&reloaded);
        let last_frame = reloaded.image();
        drop(reloaded);
        drop(images);
        assert!(
            live.upgrade().is_none(),
            "closing the last owner releases the cache Arc"
        );
        assert!(crate::ui::render_image::load(&live).is_none());
        assert_eq!(last_frame.size(0), old_frame.size(0));
    }

    #[::core::prelude::v1::test]
    fn source_and_dpi_changes_release_only_the_changing_views_ownership() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let red = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let blue = red.replace("red", "blue");
        let node = |source: &str| Node::Svg {
            source: source.into(),
            width: 20.,
            height: 20.,
            baseline: None,
            em_size: None,
        };
        let mut first = Images::default();
        let mut second = Images::default();
        for images in [&mut first, &mut second] {
            images.prepare_with(&node(red), &renderer);
            images.sync_raster_owners(&node(red), 1.);
        }
        let bitmap = first.get_with(red, 20., 20., &renderer, None).unwrap();
        let old_canvas = first.get(&SvgSource::from(red), 20., 20.).unwrap();
        let old = Arc::downgrade(&bitmap);
        let old_frame = bitmap.image();
        assert!(Arc::ptr_eq(
            &bitmap,
            &second.get_with(red, 20., 20., &renderer, None).unwrap()
        ));
        drop(bitmap);

        first.sync_raster_owners(&node(red), 2.);
        assert!(
            old_canvas.resolve(&renderer, None).is_none(),
            "an old-DPI Canvas cannot reuse another view's live cache entry"
        );
        assert!(crate::ui::render_image::load(&old).is_some());
        let high_dpi = first.get_with(red, 20., 20., &renderer, None).unwrap();
        let high_canvas = first.get(&SvgSource::from(red), 20., 20.).unwrap();
        let high_loader = Arc::downgrade(&high_dpi);
        let high_frame = high_dpi.image();
        assert_eq!(high_frame.size(0), size(DevicePixels(40), DevicePixels(40)));
        assert!(!Arc::ptr_eq(&old_frame, &high_frame));
        drop(high_dpi);

        first.prepare_with(&node(&blue), &renderer);
        assert!(high_canvas.resolve(&renderer, None).is_none());
        assert!(crate::ui::render_image::load(&high_loader).is_none());
        assert!(crate::ui::render_image::load(&old).is_some());
        let different_source = first.get_with(&blue, 20., 20., &renderer, None).unwrap();
        assert!(!Arc::ptr_eq(&high_frame, &different_source.image()));
        assert_eq!(
            &different_source.image().as_bytes(0).unwrap()[..4],
            &[255, 0, 0, 255]
        );
        drop(second);
        assert!(crate::ui::render_image::load(&old).is_none());
        assert_eq!(old_frame.size(0), size(DevicePixels(20), DevicePixels(20)));
    }

    #[::core::prelude::v1::test]
    fn a_tree_larger_than_the_raster_budget_resolves_every_visible_paint() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let children: Vec<_> = (0..20)
            .map(|index| Node::Svg {
                source: format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><title>large-root-{index}</title><rect width="10" height="10" fill="red"/></svg>"#).into(),
                width: 1024.,
                height: 1024.,
                baseline: None,
                em_size: None,
            })
            .collect();
        let root = Node::Stack {
            direction: Default::default(),
            gap: Default::default(),
            transition: None,
            popup_layout: None,
            children: children.clone(),
        };
        let mut images = Images::default();
        images.prepare_with(&root, &renderer);
        images.sync_raster_owners(&root, 1.);
        let requests: Vec<_> = children
            .iter()
            .map(|node| {
                let Node::Svg {
                    source,
                    width,
                    height,
                    ..
                } = node
                else {
                    unreachable!()
                };
                images.get(source, *width, *height).unwrap()
            })
            .collect();
        assert_eq!(
            RASTERS.with(|cache| cache.borrow().usage()),
            (0, 0, 0),
            "constructing all retained elements must not rasterize any image"
        );

        let first = requests[0].resolve(&renderer, None).unwrap();
        let first_frame = first.image();
        let first_loader = Arc::downgrade(&first);
        drop(first);
        for request in &requests[1..] {
            let bitmap = request.resolve(&renderer, None).unwrap();
            assert_eq!(
                bitmap.image().size(0),
                size(DevicePixels(1024), DevicePixels(1024))
            );
        }
        assert!(crate::ui::render_image::load(&first_loader).is_none());
        let again = requests[0].resolve(&renderer, None).unwrap();
        assert!(
            !Arc::ptr_eq(&first_frame, &again.image()),
            "an evicted first source must rerasterize at paint, never stay blank"
        );
        assert_eq!(again.image().size(0), first_frame.size(0));
        assert!(RASTERS.with(|cache| cache.borrow().usage().1) <= cache::MAX_CACHE_PIXELS);
        drop(images);
        assert!(
            requests[0].resolve(&renderer, None).is_none(),
            "a retained Canvas must not revive a closed view"
        );
    }

    #[::core::prelude::v1::test]
    fn exact_raster_stays_bounded_for_a_tall_source_in_a_wide_high_dpi_box() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1000"><rect width="1" height="1000" fill="red"/></svg>"#;
        let node = Node::Svg {
            source: source.into(),
            width: 4096.,
            height: 4096.,
            baseline: None,
            em_size: None,
        };
        let mut images = Images::default();
        images.scale = 4.;
        images.prepare_with(&node, &renderer);
        let image = images
            .get_with(source, 4096., 4096., &renderer, None)
            .unwrap();
        let dimensions = image.image().size(0);
        assert!(i32::from(dimensions.width) <= 5);
        assert!(i32::from(dimensions.height) <= 4096);
        assert!(
            u64::from(i32::from(dimensions.width) as u32)
                * u64::from(i32::from(dimensions.height) as u32)
                <= budget::MAX_IMAGE_PIXELS
        );
    }
}
