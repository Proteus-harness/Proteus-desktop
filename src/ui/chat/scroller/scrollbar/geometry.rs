//! Native pixel geometry over a sparse, history-wide map of scalar heights.
//! Paging drops widgets, not measurements; only explicit seeks pin the track.
use super::{HistoryRange, UNKNOWN_ROW_HEIGHT};
use gpui_kit::{ListOffset, ListState, Pixels, px};

#[derive(Clone, Copy, Default, Debug)]
struct Knot {
    pixel: f64,
    track: f64,
}

#[derive(Clone, Copy, Default, Debug)]
struct Mapping {
    left: Knot,
    pivot: Knot,
    right: Knot,
}

impl Mapping {
    fn new(left: Knot, right: Knot, pivot: Option<Knot>) -> Self {
        let pivot = pivot
            .filter(|p| {
                p.pixel > left.pixel
                    && p.pixel < right.pixel
                    && p.track >= left.track
                    && p.track <= right.track
            })
            .unwrap_or(left);
        Self { left, pivot, right }
    }

    fn convert(&self, value: f64, inverse: bool) -> f64 {
        let coordinate = |k: Knot| if inverse { k.track } else { k.pixel };
        let output = |k: Knot| if inverse { k.pixel } else { k.track };
        let (a, b) = if value < coordinate(self.pivot) {
            (self.left, self.pivot)
        } else {
            (self.pivot, self.right)
        };
        let span = coordinate(b) - coordinate(a);
        if span <= 0. {
            return output(a);
        }
        output(a) + (value - coordinate(a)) / span * (output(b) - output(a))
    }
}

#[derive(Clone, Copy)]
struct Anchor {
    row: usize,
    offset: Pixels,
    track: Pixels,
}

/// A document-only edit changes scrollbar estimates, not the mounted rows.
#[derive(PartialEq, Eq)]
pub(super) enum HistoryDamage {
    Unchanged,
    Document,
    Resident,
}

#[derive(Default)]
pub(super) struct Geometry {
    range: Option<HistoryRange>,
    /// Current resident pixels, including temporary semantic page edges.
    /// Only non-stale entries authorize a fractional seek; the separate global
    /// map retains completed dimensions for estimates and persistence.
    heights: Vec<Option<Pixels>>,
    stale: Vec<bool>,
    cache: super::height_cache::HeightCache,
    cache_revision: u64,
    facts_revision: u64,
    prefix: Vec<f64>,
    prefix_dirty: bool,
    resident_delta: f64,
    document_pixels: f64,
    before: f64,
    after: f64,
    viewport: Pixels,
    tail: Pixels,
    padding: Pixels,
    max: Pixels,
    mapping: Mapping,
    anchor: Option<Anchor>,
    invalidated: bool,
}

impl Geometry {
    pub fn exclude_disk(&self, rows: std::ops::Range<usize>) {
        if let Some(range) = self.range {
            let start = range.start + rows.start.min(range.rows);
            let end = range.start + rows.end.min(range.rows);
            self.exclude_document_disk(start..end, range.total);
        }
    }

    pub fn exclude_document_disk(&self, rows: std::ops::Range<usize>, total: usize) {
        // Repeated toggles or rebinding can name rows already excluded.
        // Do not reserve spans (and compact other views) for a no-op.
        if self
            .cache
            .read(|map| map.total_rows() == total && !map.has_disk_eligible_rows(&rows))
        {
            return;
        }
        self.cache.mutate(rows.clone(), 4, |map, _| {
            map.resize(total);
            map.exclude_disk(rows);
        });
    }

    pub fn unbind_height_cache(&self) {
        self.cache.unbind();
    }

    pub fn bind_height_cache(
        &self,
        key: super::HeightCacheKey,
    ) -> Option<async_channel::Receiver<Option<super::height_store::Snapshot>>> {
        self.cache.bind(key)
    }

    pub fn import_height_cache(
        &mut self,
        snapshot: super::height_store::Snapshot,
        total: usize,
    ) -> bool {
        let protected = self.range.map_or(0..0, HistoryRange::resident);
        if !self.cache.import(snapshot, total, protected) {
            return false;
        }
        self.prefix_dirty = true;
        self.invalidated = true;
        true
    }

    #[cfg(debug_assertions)]
    pub fn diagnostic_mapping(&self) -> [[f64; 2]; 3] {
        [self.mapping.left, self.mapping.pivot, self.mapping.right].map(|k| [k.pixel, k.track])
    }

    #[cfg(any(debug_assertions, test))]
    pub fn facts_revision(&self) -> u64 {
        self.facts_revision
    }

    #[cfg(debug_assertions)]
    pub fn diagnostic_cache(&self) -> (usize, usize, u64) {
        self.cache
            .read(|map| (map.measured_rows(), map.span_count(), map.revision()))
    }

    pub fn represents(&self, range: HistoryRange) -> bool {
        self.range == Some(range)
    }

    pub fn footer_height(&self) -> Pixels {
        self.tail
    }

    pub fn set_footer_height(&mut self, height: Pixels) {
        if self.tail != height {
            self.tail = height;
            self.invalidated = true;
        }
    }

    pub fn document_height(&self, range: HistoryRange, padding: Pixels) -> Pixels {
        let pixels = self.cache.read(|map| {
            map.prefix(range.total)
                + range.total.saturating_sub(map.total_rows()) as f64
                    * f64::from(f32::from(UNKNOWN_ROW_HEIGHT))
        });
        let local = if self.range == Some(range) {
            self.resident_delta
        } else {
            0.
        };
        px((pixels + local) as f32) + self.tail + padding
    }

    #[cfg(test)]
    pub fn refresh(
        &mut self,
        list: &ListState,
        range: HistoryRange,
        max: Pixels,
        padding: Pixels,
        measurements: impl Iterator<Item = (usize, Pixels)>,
    ) -> bool {
        self.refresh_observed(
            list,
            range,
            padding,
            |_, _| max,
            measurements.map(|(index, height)| (index, height, true)),
        )
    }

    pub fn refresh_observed(
        &mut self,
        list: &ListState,
        range: HistoryRange,
        padding: Pixels,
        track_max: impl FnOnce(&Self, Pixels) -> Pixels,
        measurements: impl Iterator<Item = (usize, Pixels, bool)>,
    ) -> bool {
        let viewport = list.viewport_bounds().size.height;
        let mut changed = std::mem::take(&mut self.invalidated)
            || self.range != Some(range)
            || self.viewport != viewport
            || self.padding != padding;
        if self.range != Some(range) {
            let old = self.range;
            let overlap = old.and_then(|old| {
                let first = old.start.max(range.start);
                let end = (old.start + self.heights.len()).min(range.resident().end);
                (first < end).then(|| (first - old.start..end - old.start, first - range.start))
            });
            if self.heights.len() < range.rows {
                self.heights.resize(range.rows, None);
            }
            let retained = if let Some((source, destination)) = overlap {
                let end = destination + source.len();
                self.heights.copy_within(source, destination);
                destination..end
            } else {
                0..0
            };
            self.heights.truncate(range.rows);
            self.heights[..retained.start].fill(None);
            self.heights[retained.end..].fill(None);
            if old.is_none_or(|old| old.start != range.start)
                && self.heights.len() < self.heights.capacity() / 4
            {
                self.heights.shrink_to_fit();
            }
            // Local scalars win over cold facts. Seek once for the holes
            // only, rather than walking cached spans for retained rows at
            // either edge of a shifted page.
            if let Some(first) = self.heights.iter().position(Option::is_none) {
                let last = self.heights.iter().rposition(Option::is_none).unwrap();
                self.cache.read(|map| {
                    let facts = map.cached_facts_from(range.start + first);
                    for (height, fact) in self.heights[first..=last].iter_mut().zip(facts) {
                        if height.is_none() {
                            *height = fact.map(|value| px(value as f32));
                        }
                    }
                });
            }
            // A remounted cached row still waits for native layout before a
            // fractional seek can use it. Scalars do not keep widgets alive.
            self.stale.clear();
            self.stale.resize(range.rows, true);
            self.range = Some(range);
            self.prefix_dirty = true;
        }
        self.viewport = viewport;
        self.padding = padding;
        let mut updates = Vec::new();
        let cache = self.cache.clone();
        cache.read(|map| {
            let mut fresh_matches = map.fresh_matches();
            for (ix, height, ready) in measurements {
                if ix == range.rows {
                    changed |= self.tail != height;
                    self.tail = height;
                } else if let Some(cached) = self.heights.get_mut(ix) {
                    if *cached != Some(height) {
                        #[cfg(debug_assertions)]
                        super::scroll_trace::record(|| {
                            serde_json::json!({
                            "phase":"height", "row":range.start+ix,
                            "before":cached.map(f32::from), "after":f32::from(height)})
                        });
                        *cached = Some(height);
                        self.prefix_dirty = true;
                        changed = true;
                    }
                    changed |= std::mem::replace(&mut self.stale[ix], !ready) != !ready;
                    let value = f64::from(f32::from(height));
                    // Provisional native pixels belong only to this resident
                    // layout. They are neither persisted facts nor fractional
                    // seek authority, even when their size happens to match.
                    if ready && !fresh_matches(range.start + ix, value) {
                        updates.push((range.start + ix, value));
                    }
                }
            }
        });
        let resize = cache.read(|map| map.total_rows() != range.total);
        if resize || !updates.is_empty() {
            let protected = range.resident();
            cache.mutate(protected.clone(), updates.len() * 2 + 2, |map, allowed| {
                map.resize(range.total);
                let mut pending = updates.as_slice();
                while let Some((&(row, height), rest)) = pending.split_first() {
                    let mut count = 1;
                    let mut descending = false;
                    if height.to_bits() == 0 {
                        // GPUI also observes leading overdraw in reverse.
                        // Do not reorder observations across gaps, repeats
                        // or nonzero measurements.
                        descending = rest
                            .first()
                            .is_some_and(|&(next, _)| row.checked_sub(next) == Some(1));
                        count += rest
                            .iter()
                            .enumerate()
                            .take_while(|&(i, &(next, height))| {
                                height.to_bits() == 0
                                    && (if descending {
                                        row.checked_sub(next)
                                    } else {
                                        next.checked_sub(row)
                                    }) == Some(i + 1)
                            })
                            .count();
                    }
                    if count >= 4 {
                        let end = if descending { row + 1 } else { row + count };
                        if map.set_zero_run(end - count..end, allowed) {
                            pending = &pending[count..];
                            continue;
                        }
                    }
                    for &(row, height) in &pending[..count] {
                        map.set_limited(row, height, allowed, protected.clone());
                    }
                    pending = &pending[count..];
                }
            });
        }
        if self.cache_revision != cache.revision() {
            changed = true;
            self.prefix_dirty = true;
            self.facts_revision = self.facts_revision.wrapping_add(1);
        }
        if changed {
            self.rebuild_prefix(range);
        }
        // New measurements may change the document extent. Resolve the
        // track's maximum after the prefix reflects those same facts.
        let max = track_max(self, viewport);
        changed |= std::mem::replace(&mut self.max, max) != max;
        if changed {
            self.rebuild_mapping(range);
        }
        changed
    }

    fn pixel(&self, row: usize, offset: Pixels) -> Option<f64> {
        let range = self.range?;
        let ix = row
            .checked_sub(range.start)
            .filter(|ix| *ix <= range.rows)?;
        self.prefix
            .get(ix)
            .map(|prefix| prefix + f64::from(f32::from(offset)))
    }

    fn rebuild(&mut self) {
        let Some(range) = self.range else {
            return;
        };
        self.rebuild_prefix(range);
        self.rebuild_mapping(range);
    }

    fn rebuild_prefix(&mut self, range: HistoryRange) {
        if self.prefix_dirty
            || self.cache_revision != self.cache.revision()
            || self.prefix.len() != self.heights.len() + 1
        {
            let cache = self.cache.clone();
            cache.read(|map| {
                // Traverse one estimate per span, but keep the original
                // per-row accumulation order for exact scroll positions.
                let mut values = self.heights.as_slice();
                self.prefix.resize(values.len() + 1, 0.);
                self.prefix[0] = 0.;
                let mut prefixes = &mut self.prefix[1..];
                let mut height = 0.;
                self.resident_delta = 0.;
                let fallback = (f64::from(f32::from(UNKNOWN_ROW_HEIGHT)), usize::MAX);
                for (estimate, rows) in map
                    .estimate_runs_from(range.start)
                    .chain(std::iter::once(fallback))
                {
                    let count = rows.min(values.len());
                    let (run, rest) = values.split_at(count);
                    let (run_prefixes, rest_prefixes) = prefixes.split_at_mut(count);
                    for (value, prefix) in run.iter().zip(run_prefixes) {
                        let value = value
                            .map(|height| f64::from(f32::from(height)))
                            .unwrap_or(estimate);
                        height += value;
                        self.resident_delta += value - estimate;
                        *prefix = height;
                    }
                    if rest.is_empty() {
                        break;
                    }
                    values = rest;
                    prefixes = rest_prefixes;
                }
                self.before = map.prefix(range.start);
                self.document_pixels = map.total_height() + self.resident_delta;
                self.cache_revision = map.revision();
            });
            self.prefix_dirty = false;
        }
    }

    fn rebuild_mapping(&mut self, range: HistoryRange) {
        let model_max = (self.document_pixels
            + f64::from(f32::from(self.tail + self.padding - self.viewport)))
        .max(0.);
        let max = f64::from(f32::from(self.max));
        let scale = if model_max > 0. { max / model_max } else { 0. };
        let mut left = Knot {
            pixel: 0.,
            track: (self.before * scale).clamp(0., max),
        };
        let mut right = Knot {
            pixel: self.prefix.last().copied().unwrap_or(0.),
            track: 0.,
        };
        if range.at_tail() {
            right.pixel = (right.pixel
                + f64::from(f32::from(self.tail + self.padding - self.viewport)))
            .max(0.);
        }
        // The track ends at the last possible viewport top. Counting the
        // whole suffix here overshoots remote targets by up to one viewport
        // and changes the drag slope whenever a new page becomes resident.
        self.after = (model_max - self.before - right.pixel).max(0.);
        right.track = ((self.before + right.pixel) * scale).clamp(left.track, max);
        let pivot = self.anchor.and_then(|anchor| {
            self.pixel(anchor.row, anchor.offset).map(|pixel| Knot {
                pixel,
                track: f64::from(f32::from(anchor.track)),
            })
        });
        if let Some(pivot) = pivot.filter(|p| p.pixel >= 0. && p.pixel <= right.pixel) {
            left.track = if self.before + pivot.pixel > 0. {
                pivot.track * self.before / (self.before + pivot.pixel)
            } else {
                0.
            };
            let remaining = (right.pixel - pivot.pixel).max(0.);
            right.track = if self.after + remaining > 0. {
                max - (max - pivot.track) * self.after / (self.after + remaining)
            } else {
                max
            };
        }
        self.mapping = Mapping::new(left, right, pivot);
    }

    pub fn position(&self, top: ListOffset) -> Pixels {
        let range = self.range.unwrap();
        let pixel = self
            .pixel(range.start + top.item_ix, top.offset_in_item)
            .unwrap_or(self.mapping.right.pixel);
        px(self.mapping.convert(pixel, false) as f32).clamp(px(0.), self.max)
    }

    /// Queries between paging and layout use the same global cache, without
    /// committing the native wheel observer's transient position.
    pub fn estimated_position(&self, row: usize, offset: Pixels) -> Pixels {
        px(self.cache.read(|map| {
            map.prefix(row)
                + row.saturating_sub(map.total_rows()) as f64
                    * f64::from(f32::from(UNKNOWN_ROW_HEIGHT))
        }) as f32)
            + offset
    }

    pub fn pin(&mut self, top: ListOffset, track: Pixels) {
        let Some(range) = self.range else {
            return;
        };
        self.anchor = Some(Anchor {
            row: range.start + top.item_ix,
            offset: top.offset_in_item,
            track,
        });
        self.rebuild();
    }

    pub fn release_pin(&mut self) {
        if self.anchor.take().is_some() {
            self.rebuild();
        }
    }

    pub fn measured_height(&self, row: usize) -> Option<Pixels> {
        let ix = row.checked_sub(self.range?.start)?;
        if self.stale.get(ix).copied().unwrap_or(true) {
            None
        } else {
            self.heights.get(ix).copied().flatten()
        }
    }

    /// Compatible scalar for a remount placeholder, never native seek authority.
    pub fn estimated_height(&self, row: usize) -> Option<Pixels> {
        self.cache
            .read(|map| map.lookup(row).map(|(height, _)| px(height as f32)))
    }

    pub fn invalidate(&mut self, rows: std::ops::Range<usize>) {
        if let Some(range) = self.range {
            let end = rows.end.min(range.rows);
            let start = rows.start.min(end);
            self.invalidate_document_rows(range.start + start..range.start + end);
            // Local invalidation can also mean the footer or its blank tail.
            self.invalidated = true;
        }
    }

    pub fn invalidate_document_rows(&mut self, rows: std::ops::Range<usize>) -> HistoryDamage {
        let Some(range) = self.range else {
            self.invalidated = true;
            return HistoryDamage::Resident;
        };
        let protected = range.resident();
        let affected = rows.start.max(protected.start)..rows.end.min(protected.end);
        let previous_revision = if affected.is_empty() {
            Some(self.cache.revision())
        } else {
            self.stale.resize(self.heights.len(), false);
            self.stale[affected.start - range.start..affected.end - range.start].fill(true);
            None
        };
        self.cache.invalidate_document(protected, rows);
        let damage = match previous_revision {
            None => HistoryDamage::Resident,
            Some(revision) if revision != self.cache.revision() => HistoryDamage::Document,
            Some(_) => return HistoryDamage::Unchanged,
        };
        self.invalidated = true;
        damage
    }

    pub fn rebase(&mut self, keep_prefix: Option<usize>) {
        self.cache.rebase(keep_prefix.unwrap_or(0));
        self.range = None;
        // With no previous range the next nonempty layout rebuilds both
        // buffers. A parked chat need not own their obsolete allocations.
        self.heights = Vec::new();
        self.stale = Vec::new();
        self.resident_delta = 0.;
        self.prefix_dirty = true;
        self.anchor = None;
        self.invalidated = true;
    }

    pub fn reset_layout(&mut self) {
        let total = self.cache.read(|map| map.total_rows());
        self.cache.mutate(0..0, 0, |map, _| {
            map.reset(total, f64::from(f32::from(UNKNOWN_ROW_HEIGHT)))
        });
        // Even an equivalent explicit reset may have discarded all scalars;
        // allow the following bind to reload its compatible disk estimates.
        self.cache.unbind();
        self.heights.fill(None);
        self.stale.fill(true);
        self.resident_delta = 0.;
        self.prefix_dirty = true;
        self.anchor = None;
        self.invalidated = true;
    }

    pub fn target(&self, track: Pixels) -> Option<super::ScrollTarget> {
        let value = f64::from(f32::from(track));
        let range = self.range?;
        let global = if value < self.mapping.left.track {
            Some(value / self.mapping.left.track * self.before)
        } else if value >= self.mapping.right.track && range.resident().end < range.total {
            let room = f64::from(f32::from(self.max)) - self.mapping.right.track;
            (room > 0.).then(|| {
                self.cache.read(|map| map.prefix(range.resident().end))
                    + (value - self.mapping.right.track) / room * self.after
            })
        } else {
            None
        };
        if let Some(global) = global {
            return self
                .cache
                .read(|map| map.target(global))
                .map(|(row, fraction)| super::ScrollTarget {
                    row,
                    fraction: fraction as f32,
                });
        }
        let pixel = self.mapping.convert(value, true).max(0.);
        if range.at_tail()
            && self
                .prefix
                .last()
                .is_some_and(|&end| self.mapping.right.pixel > end && pixel >= end)
        {
            // Status and retained blank space are native list pixels, but
            // aren't transcript rows. Match the bottom-thumb endpoint rather
            // than making the caller guess an older row from a pixel average.
            return Some(super::ScrollTarget {
                row: range.total,
                fraction: 0.,
            });
        }
        // Use the same geometry as forward mapping. Walking from the
        // resident head repeats work on every thumb movement and rounds
        // coarse estimates differently from the already-built prefix.
        // Right bias skips folded rows with identical cumulative heights.
        let end = self.prefix.partition_point(|&offset| offset <= pixel);
        let from = *self.prefix.get(end.checked_sub(1)?)?;
        let to = *self.prefix.get(end)?;
        Some(super::ScrollTarget {
            row: range.start + end - 1,
            fraction: ((pixel - from) / (to - from)) as f32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn thumb_in_a_tall_live_footer_does_not_guess_an_archived_row() {
        let total = 50_000;
        let mut geometry = Geometry {
            cache: super::super::height_cache::HeightCache::new(total, 10.),
            range: Some(HistoryRange {
                start: total - 100,
                rows: 100,
                total,
            }),
            heights: vec![None; 100],
            viewport: px(300.),
            tail: px(1500.),
            max: px(501_200.),
            ..Default::default()
        };
        geometry.rebuild();
        // Scroll the last message normally, including its fractional position.
        let row = geometry.target(px(499_995.)).unwrap();
        assert_eq!(row.row, total - 1);
        assert!((row.fraction - 0.5).abs() < 0.000_01);
        for offset in [500_000., 500_250., 501_199.] {
            let target = geometry.target(px(offset)).expect("live tail endpoint");
            assert_eq!((target.row, target.fraction), (total, 0.));
        }
        // The identical physical region is a real off-page target when
        // the resident window no longer reaches the live end.
        geometry.range = Some(HistoryRange {
            start: total - 200,
            rows: 100,
            total,
        });
        geometry.prefix_dirty = true;
        geometry.rebuild();
        let row = geometry.target(px(499_655.)).unwrap();
        assert!(row.row >= total - 100 && row.row < total);
    }

    #[::core::prelude::v1::test]
    fn shifted_resident_page_keeps_local_heights_and_restores_only_cached_facts() {
        let cache = super::super::height_cache::HeightCache::new(100, 54.);
        cache.mutate(10..20, 10, |map, allowed| {
            for (row, height) in [(11, 31.), (12, 0.), (15, 95.), (17, 80.)] {
                map.set_limited(row, height, allowed, 10..20);
            }
            map.invalidate(17..18);
        });
        let mut geometry = Geometry {
            cache,
            range: Some(HistoryRange {
                start: 13,
                rows: 3,
                total: 100,
            }),
            heights: vec![Some(px(19.)), None, Some(px(71.))],
            ..Default::default()
        };
        let list = ListState::new(9, gpui_kit::ListAlignment::Top, px(400.));
        geometry.refresh(
            &list,
            HistoryRange {
                start: 11,
                rows: 8,
                total: 100,
            },
            px(1000.),
            px(0.),
            std::iter::empty(),
        );
        assert_eq!(
            geometry.heights,
            vec![
                Some(px(31.)),
                Some(px(0.)),
                Some(px(19.)),
                None,
                Some(px(71.)),
                None,
                Some(px(80.)),
                None,
            ]
        );
        assert_eq!(geometry.stale, vec![true; 8]);

        // The document can grow before the height map sees the new rows.
        geometry.refresh(
            &list,
            HistoryRange {
                start: 99,
                rows: 4,
                total: 103,
            },
            px(1000.),
            px(0.),
            std::iter::empty(),
        );
        assert_eq!(geometry.heights, vec![None; 4]);
        assert_eq!(geometry.stale, vec![true; 4]);
    }

    #[::core::prelude::v1::test]
    fn thumb_target_reuses_the_resident_geometry_across_folded_boundaries() {
        use super::super::height_cache::HeightCache;

        let total = 50_000;
        let row = 30_000;
        // A coarse estimate can be more precise than a native Pixels value.
        let prior = 1.000_000_04;
        let mut geometry = Geometry {
            cache: HeightCache::new(total, prior),
            range: Some(HistoryRange {
                start: 0,
                rows: total,
                total,
            }),
            heights: vec![None; total],
            max: px((total - 2) as f32),
            ..Default::default()
        };
        geometry.heights[row..row + 2].fill(Some(px(0.)));
        geometry.rebuild();
        let at = |track| geometry.target(px(track)).unwrap();
        // The scroll track's inverse consumes the same prefix used to draw
        // it. The folded rows have no pixel interval and must be skipped.
        let before = at(row as f32 - 0.5);
        let boundary = at(row as f32);
        let after = at(row as f32 + 0.5);
        assert_eq!(before.row, row - 1);
        assert!((before.fraction - 0.5).abs() < 0.000_01);
        assert_eq!(boundary.row, row + 2);
        assert!(boundary.fraction.abs() < 0.000_01);
        assert_eq!(after.row, row + 2);
        assert!((after.fraction - 0.5).abs() < 0.000_01);
        assert!(geometry.target(geometry.max).is_none());
    }

    #[test]
    fn pixel_mapping_is_reversible_and_preserves_both_edges_and_anchor() {
        let map = Mapping::new(
            Knot {
                pixel: 0.,
                track: 9000.,
            },
            Knot {
                pixel: 1200.,
                track: 10000.,
            },
            Some(Knot {
                pixel: 300.,
                track: 9400.,
            }),
        );
        for (pixel, track) in [(0., 9000.), (300., 9400.), (1200., 10000.)] {
            assert_eq!(map.convert(pixel, false), track);
        }
        for pixel in (0..1200).step_by(8) {
            let track = map.convert(pixel as f64, false);
            assert!((map.convert(track, true) - pixel as f64).abs() < 1e-8);
        }
    }

    #[test]
    fn zero_length_endpoint_does_not_divide_by_zero() {
        let edge = Knot {
            pixel: 0.,
            track: 0.,
        };
        let map = Mapping::new(edge, edge, Some(edge));
        assert_eq!(map.convert(0., false), 0.);
        assert_eq!(map.convert(0., true), 0.);
    }

    #[test]
    fn heterogeneous_page_eviction_keeps_an_explicit_seek_anchor_and_remote_seeks() {
        let cache = super::super::height_cache::HeightCache::new(1000, 100.);
        cache.mutate(0..200, 400, |map, allowed| {
            for row in 0..200 {
                map.set_limited(row, if row < 100 { 10. } else { 1000. }, allowed, 0..200);
            }
        });
        let mut geometry = Geometry {
            cache,
            range: Some(HistoryRange {
                start: 0,
                rows: 200,
                total: 1000,
            }),
            heights: (0..200)
                .map(|ix| Some(px(if ix < 100 { 10. } else { 1000. })))
                .collect(),
            max: px(100000.),
            ..Default::default()
        };
        geometry.rebuild();
        let top = ListOffset {
            item_ix: 100,
            offset_in_item: px(5.),
        };
        let before = geometry.position(top);
        geometry.pin(top, before);
        // Affine physical progress, not row 100's ordinal position. The
        // fixture's held extent is 100000, while its current model is 181000.
        assert!((before - px(1005. * 100000. / 181000.)).abs() < px(0.001));
        let list = ListState::new(201, gpui_kit::ListAlignment::Top, px(400.));
        geometry.refresh(
            &list,
            HistoryRange {
                start: 50,
                rows: 200,
                total: 1000,
            },
            px(100000.),
            px(0.),
            std::iter::empty(),
        );
        let after = geometry.position(ListOffset {
            item_ix: 50,
            offset_in_item: px(5.),
        });
        assert!((after - before).abs() < px(0.001));
        let left = geometry.mapping.left.track;
        let right = geometry.mapping.right.track;
        assert!(left < f64::from(f32::from(after)) && right > f64::from(f32::from(after)));
        assert!(geometry.target(px((left / 2.) as f32)).unwrap().row < 50);
        assert!(
            geometry
                .target(px(((right + 100000.) / 2.) as f32))
                .unwrap()
                .row
                >= 250
        );
        assert_eq!(geometry.heights.len(), 200);
    }

    #[::core::prelude::v1::test]
    fn same_origin_growth_preserves_local_scalars_and_backfills_sparse_facts() {
        let start = 40_000;
        let rows = 4_096;
        let total = 50_000;
        let cache = super::super::height_cache::HeightCache::new(total, 54.);
        cache.mutate(start..start + rows, 20, |map, allowed| {
            for (row, height) in [(2, 51.), (7, 0.), (rows - 1, 67.)] {
                map.set_limited(start + row, height, allowed, start..start + rows);
            }
            map.invalidate(start + 7..start + 8);
        });
        let mut geometry = Geometry {
            cache,
            range: Some(HistoryRange {
                start,
                rows: 4,
                total,
            }),
            heights: vec![Some(px(30.)), None, Some(px(12.)), None],
            ..Default::default()
        };
        let list = ListState::new(rows + 1, gpui_kit::ListAlignment::Top, px(400.));
        geometry.refresh(
            &list,
            HistoryRange { start, rows, total },
            px(300_000.),
            px(0.),
            std::iter::empty(),
        );
        assert_eq!(geometry.heights[0], Some(px(30.)));
        assert_eq!(geometry.heights[1], None);
        assert_eq!(geometry.heights[2], Some(px(12.)));
        assert_eq!(geometry.heights[7], Some(px(0.)));
        assert_eq!(geometry.heights[rows / 2], None);
        assert_eq!(geometry.heights[rows - 1], Some(px(67.)));
        assert_eq!(geometry.measured_height(start + 7), None);
    }

    #[test]
    fn resizing_a_same_origin_window_keeps_allocations_but_requires_fresh_layout() {
        let mut geometry = Geometry {
            range: Some(HistoryRange {
                start: 40,
                rows: 2,
                total: 100,
            }),
            heights: vec![Some(px(38.)), Some(px(76.))],
            stale: vec![false; 2],
            ..Default::default()
        };
        geometry.heights.reserve(6);
        geometry.stale.reserve(6);
        let buffers = (geometry.heights.as_ptr(), geometry.stale.as_ptr());
        for rows in [3, 1, 4, 2] {
            let list = ListState::new(rows + 1, gpui_kit::ListAlignment::Top, px(400.));
            geometry.refresh(
                &list,
                HistoryRange {
                    start: 40,
                    rows,
                    total: 100,
                },
                px(10000.),
                px(0.),
                std::iter::empty(),
            );
            assert_eq!(
                (geometry.heights.as_ptr(), geometry.stale.as_ptr()),
                buffers
            );
            assert_eq!(geometry.heights.len(), rows);
            assert_eq!(geometry.heights[0], Some(px(38.)));
            assert_eq!(geometry.measured_height(40), None);
        }
    }

    #[test]
    fn rebase_releases_obsolete_row_buffers_while_parked() {
        let mut geometry = Geometry {
            heights: vec![Some(px(36.)); 50],
            stale: vec![false; 50],
            ..Default::default()
        };
        geometry.rebase(None);
        assert_eq!(geometry.heights.capacity(), 0);
        assert_eq!(geometry.stale.capacity(), 0);
    }

    #[test]
    fn measurement_pass_keeps_freshness_across_direction_and_provisional_rows() {
        let range = HistoryRange {
            start: 1000,
            rows: 200,
            total: 5000,
        };
        let list = ListState::new(201, gpui_kit::ListAlignment::Top, px(400.));
        let mut geometry = Geometry::default();
        let height = |index| {
            px(if index % 11 == 0 {
                0.
            } else {
                27.5 + (index % 7) as f32
            })
        };
        let max = |_: &Geometry, _| px(100_000.);
        let observations = (0..200).map(|index| (index, height(index), true));
        assert!(geometry.refresh_observed(&list, range, px(0.), max, observations.clone()));
        let before = geometry.cache.revision();
        let requested = (45..154).rev().chain(0..45).chain(154..200);
        assert!(!geometry.refresh_observed(
            &list,
            range,
            px(0.),
            max,
            requested.clone().map(|index| (index, height(index), true))
        ));
        assert_eq!(geometry.cache.revision(), before);

        geometry.invalidate(71..73);
        let stale = geometry.cache.revision();
        assert!(geometry.refresh_observed(
            &list,
            range,
            px(0.),
            max,
            requested.map(|index| {
                let ready = index != 72;
                (index, if ready { height(index) } else { px(999.) }, ready)
            })
        ));
        assert_eq!(geometry.measured_height(1071), Some(height(71)));
        assert_eq!(geometry.measured_height(1072), None);
        assert_eq!(geometry.cache.revision(), stale + 1);
        assert_eq!(
            geometry.cache.read(|map| map.lookup(1072)),
            Some((f64::from(f32::from(height(72))), false))
        );
        assert!(geometry.refresh_observed(&list, range, px(0.), max, observations));
        assert_eq!(geometry.measured_height(1072), Some(height(72)));
    }

    #[test]
    fn remeasurement_marks_only_invalidated_cached_heights_as_stale() {
        let mut geometry = Geometry {
            range: Some(HistoryRange {
                start: 50,
                rows: 3,
                total: 100,
            }),
            heights: vec![Some(px(36.)), Some(px(960.)), Some(px(180.))],
            ..Default::default()
        };
        geometry.invalidate(1..2);
        assert_eq!(geometry.measured_height(50), Some(px(36.)));
        assert_eq!(geometry.measured_height(51), None);
        assert_eq!(geometry.measured_height(52), Some(px(180.)));
    }
}
