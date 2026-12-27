//! Sparse scalar layout facts outlive the resident message window.
//!
//! Unknown runs retain their original per-row estimate. Measuring one row
//! never changes other unknown priors. A compacted aggregate instead lends
//! its retained mass to newly measured rows before redistributing its remainder.
//! The summed tree is the same
//! primitive used by Zed's `crates/gpui/src/elements/list.rs`.
use std::{cmp::Ordering, ops::Range};

use sum_tree::{Bias, Dimension, Item, SeekTarget, SumTree, Summary};

/// Logical accounting for a span and its share of tree nodes. This is a cache
/// budget, not an allocator/RSS measurement. The owner combines chat budgets.
pub(super) const SPAN_BYTES: usize = 128;
pub(super) const DEFAULT_MAX_SPANS: usize = 16 * 1024;

/// Cache storage contains scalar runs only. Measured and stale facts have the
/// same representation: reopening never restores native layout authority.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ColdSpan {
    pub rows: usize,
    pub pixels: f64,
    pub kind: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Unknown,
    Measured,
    Stale,
    Approx,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    rows: usize,
    pixels: f64,
    kind: Kind,
    /// Disclosures are view-local and reset on reopen. Keep their native
    /// geometry, but never teach a new view their transient expanded height.
    persistent: bool,
}

impl Span {
    fn height(self) -> f64 {
        self.pixels / self.rows as f64
    }

    fn split_at(self, rows: usize) -> (Self, Self) {
        let pixels = self.height() * rows as f64;
        (
            Self {
                rows,
                pixels,
                ..self
            },
            Self {
                rows: self.rows - rows,
                pixels: self.pixels - pixels,
                ..self
            },
        )
    }

    fn accepts_cold(self) -> bool {
        self.persistent && !matches!(self.kind, Kind::Measured | Kind::Stale)
    }

    fn mark_stale(&mut self) {
        if self.kind == Kind::Measured {
            self.kind = Kind::Stale;
        }
    }

    fn joins(self, other: Self) -> bool {
        self.kind == other.kind
            && self.persistent == other.persistent
            && self.height() == other.height()
    }
}

#[derive(Clone, Copy, Default)]
struct Marks {
    fresh: bool,
    persistent: bool,
    excluded: bool,
    accepts_cold: bool,
    exports_cold: bool,
}

impl Marks {
    fn of(span: &Span) -> Self {
        Self {
            fresh: span.kind == Kind::Measured,
            persistent: span.persistent,
            excluded: !span.persistent,
            accepts_cold: span.accepts_cold(),
            exports_cold: span.persistent && span.kind != Kind::Unknown,
        }
    }

    fn merge(&mut self, other: Self) {
        self.fresh |= other.fresh;
        self.persistent |= other.persistent;
        self.excluded |= other.excluded;
        self.accepts_cold |= other.accepts_cold;
        self.exports_cold |= other.exports_cold;
    }
}

#[derive(Clone, Default)]
struct Size {
    rows: usize,
    pixels: f64,
    spans: usize,
    marks: Marks,
    #[cfg(any(test, debug_assertions))]
    measured: usize,
}

impl Summary for Size {
    type Context<'a> = ();
    fn zero(_: ()) -> Self {
        Self::default()
    }
    fn add_summary(&mut self, other: &Self, _: ()) {
        self.rows += other.rows;
        self.pixels += other.pixels;
        self.spans += other.spans;
        self.marks.merge(other.marks);
        #[cfg(any(test, debug_assertions))]
        {
            self.measured += other.measured;
        }
    }
}

impl Item for Span {
    type Summary = Size;
    fn summary(&self, _: ()) -> Size {
        Size {
            rows: self.rows,
            pixels: self.pixels,
            spans: 1,
            marks: Marks::of(self),
            #[cfg(any(test, debug_assertions))]
            measured: if matches!(self.kind, Kind::Measured | Kind::Stale) {
                self.rows
            } else {
                0
            },
        }
    }
}

#[derive(Clone, Default)]
struct Position {
    rows: usize,
    pixels: f64,
}

impl<'a> Dimension<'a, Size> for Position {
    fn zero(_: ()) -> Self {
        Self::default()
    }
    fn add_summary(&mut self, size: &'a Size, _: ()) {
        self.rows += size.rows;
        self.pixels += size.pixels;
    }
}

impl<'a> Dimension<'a, Size> for Marks {
    fn zero(_: ()) -> Self {
        Self::default()
    }
    fn add_summary(&mut self, size: &'a Size, _: ()) {
        self.merge(size.marks);
    }
}

struct Row(usize);
impl<'a> SeekTarget<'a, Size, Position> for Row {
    fn cmp(&self, position: &Position, _: ()) -> Ordering {
        Ord::cmp(&self.0, &position.rows)
    }
}
// Observation comparisons need row ordinals, not pixel sums.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Ordinal(usize);

impl<'a> Dimension<'a, Size> for Ordinal {
    fn zero(_: ()) -> Self {
        Self(0)
    }

    fn add_summary(&mut self, size: &'a Size, _: ()) {
        self.0 += size.rows;
    }
}

struct Pixel(f64);
impl<'a> SeekTarget<'a, Size, Position> for Pixel {
    fn cmp(&self, position: &Position, _: ()) -> Ordering {
        self.0.total_cmp(&position.pixels)
    }
}

pub(super) struct HeightMap {
    tree: SumTree<Span>,
    prior: f64,
    max_spans: usize,
    revision: u64,
}

impl HeightMap {
    /// Whether the frozen prefix would serialize anything beyond unknown priors.
    pub(super) fn has_cold_export(&self, end: usize) -> bool {
        self.has_mark(&(0..end), |marks| marks.exports_cold)
    }

    pub fn cold_spans(&self, end: usize) -> Vec<ColdSpan> {
        let mut remaining = end.min(self.total_rows());
        // Each exported span owns at least one row of the immutable prefix.
        // Do not charge a short write to the measured suffix of a long chat.
        let mut result: Vec<ColdSpan> = Vec::with_capacity(self.span_count().min(remaining));
        for span in self.tree.iter() {
            if remaining == 0 {
                break;
            }
            let rows = remaining.min(span.rows);
            remaining -= rows;
            let next = ColdSpan {
                rows,
                pixels: if span.persistent {
                    span.height()
                } else {
                    self.prior
                } * rows as f64,
                kind: if !span.persistent {
                    0
                } else {
                    match span.kind {
                        Kind::Unknown => 0,
                        Kind::Measured | Kind::Stale => 1,
                        Kind::Approx => 2,
                    }
                },
            };
            if let Some(previous) = result.last_mut().filter(|previous| {
                previous.kind == next.kind
                    && previous.pixels / previous.rows as f64 == next.pixels / next.rows as f64
            }) {
                previous.rows += next.rows;
                previous.pixels += next.pixels;
            } else {
                result.push(next);
            }
        }
        result
    }

    /// A merge cannot split more spans than the number of eligible rows.
    /// Native/excluded subtrees need no reservation, even when the disk
    /// snapshot contains many records spanning them.
    pub(super) fn cold_merge_reservation(&self, end: usize, records: usize) -> usize {
        if end == 0 || records == 0 || !self.tree.summary().marks.accepts_cold {
            return 0;
        }
        let mut eligible = 0;
        let mut cursor = self
            .tree
            .filter::<_, Position>((), |size| size.marks.accepts_cold);
        cursor.next();
        while let Some(span) = cursor.item() {
            let start = cursor.start().rows;
            if start >= end {
                break;
            }
            eligible += span.rows.min(end - start);
            if eligible >= records {
                return records;
            }
            cursor.next();
        }
        eligible
    }

    #[cfg(test)]
    pub(super) fn can_merge_cold_prefix(&self, rows: usize) -> bool {
        self.cold_merge_reservation(rows, 1) != 0
    }

    /// Merge an asynchronously read prefix without replacing any facts learned
    /// since the read started. Imported facts are estimates, including singletons.
    #[cfg(test)]
    pub fn merge_cold(&mut self, spans: &[ColdSpan], end: usize, allowed: usize) {
        self.merge_cold_protected(spans, end, allowed, 0..0);
    }

    pub fn merge_cold_protected(
        &mut self,
        spans: &[ColdSpan],
        end: usize,
        allowed: usize,
        protected: Range<usize>,
    ) {
        // The cache proves only a prefix. Preserve the remaining layout
        // tree by sharing its untouched nodes, including native measurements
        // that arrived while the disk read was pending.
        let (prefix, suffix) = if end < self.total_rows() {
            split(&self.tree, end)
        } else {
            (self.tree.clone(), SumTree::new(()))
        };
        let mut next = SumTree::new(());
        let mut cold = spans.iter();
        let mut candidate = cold.next().copied();
        for native in prefix.iter() {
            let mut remaining = native.rows;
            if !native.accepts_cold() {
                // The persisted layout cannot replace this native span.
                // Preserve its exact aggregate instead of splitting and
                // rebuilding it at every discarded cold boundary.
                push_joined(&mut next, *native);
                while let Some(span) = candidate.as_mut().filter(|_| remaining > 0) {
                    if remaining < span.rows {
                        span.pixels -= span.pixels / span.rows as f64 * remaining as f64;
                        span.rows -= remaining;
                        break;
                    }
                    remaining -= span.rows;
                    candidate = cold.next().copied();
                }
                continue;
            }
            while remaining > 0 {
                let rows = candidate.map_or(remaining, |span| remaining.min(span.rows));
                let restored =
                    candidate.filter(|span| native.kind == Kind::Unknown || span.kind != 0);
                let span = restored.map_or(
                    Span {
                        rows,
                        pixels: native.height() * rows as f64,
                        ..*native
                    },
                    |span| Span {
                        rows,
                        pixels: span.pixels / span.rows as f64 * rows as f64,
                        kind: match span.kind {
                            1 => Kind::Stale,
                            2 => Kind::Approx,
                            _ => Kind::Unknown,
                        },
                        persistent: true,
                    },
                );
                let rows = span.rows;
                push_joined(&mut next, span);
                remaining -= rows;
                if let Some(span) = candidate.as_mut() {
                    span.pixels -= span.pixels / span.rows as f64 * rows as f64;
                    span.rows -= rows;
                    if span.rows == 0 {
                        candidate = cold.next().copied();
                    }
                }
            }
        }
        self.assign(join(next, suffix));
        if self.span_count() > allowed {
            self.compact(protected, allowed);
            if self.span_count() > allowed {
                self.compact(0..0, 1);
            }
        }
    }

    #[cfg(test)]
    pub fn new(total: usize, prior: f64) -> Self {
        Self::with_limit(total, prior, DEFAULT_MAX_SPANS)
    }

    pub fn with_limit(total: usize, prior: f64, max_spans: usize) -> Self {
        assert!(prior.is_finite() && prior > 0.);
        assert!(max_spans > 0);
        let mut this = Self {
            tree: SumTree::new(()),
            prior,
            max_spans,
            revision: 0,
        };
        this.resize(total);
        this
    }

    pub fn total_rows(&self) -> usize {
        self.tree.summary().rows
    }
    pub fn total_height(&self) -> f64 {
        self.tree.summary().pixels
    }
    pub fn span_count(&self) -> usize {
        self.tree.summary().spans
    }
    #[cfg(any(test, debug_assertions))]
    pub fn measured_rows(&self) -> usize {
        self.tree.summary().measured
    }
    pub fn accounted_bytes(&self) -> usize {
        self.span_count().saturating_mul(SPAN_BYTES)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn prefix(&self, row: usize) -> f64 {
        let row = row.min(self.total_rows());
        let (start, _, span) = self.tree.find((), &Row(row), Bias::Right);
        start.pixels + span.map_or(0., |span| span.height() * (row - start.rows) as f64)
    }

    /// Last measured scalar and whether it is still exact for this layout.
    /// A stale fact remains an estimate but cannot settle a fractional seek.
    /// Coarse aggregates preserve length but do not claim an individual fact.
    pub fn lookup(&self, row: usize) -> Option<(f64, bool)> {
        let (_, _, span) = self.tree.find((), &Row(row), Bias::Right);
        let span = span.filter(|span| matches!(span.kind, Kind::Measured | Kind::Stale))?;
        Some((span.height(), span.kind == Kind::Measured))
    }

    /// Read one fact for each run of equivalent heights in this immutable
    /// observation pass. Folded members can share a zero-height run; jumps
    /// (including nonmonotonic paint order) keep the ordinary tree search.
    pub(super) fn fresh_matches(&self) -> impl FnMut(usize, f64) -> bool + '_ {
        let mut rows: Range<usize> = 0..0;
        let mut height = None;
        move |row, measured| {
            if !rows.contains(&row) {
                let (start, _, span) = self.tree.find::<Ordinal, _>((), &Ordinal(row), Bias::Right);
                let Some(span) = span else {
                    return false;
                };
                rows = start.0..start.0 + span.rows;
                height = (span.kind == Kind::Measured).then(|| span.height());
            }
            height == Some(measured)
        }
    }

    pub fn estimate(&self, row: usize) -> Option<f64> {
        self.tree
            .find((), &Row(row), Bias::Right)
            .2
            .map(|span| span.height())
    }

    /// Visit each estimate run once. The first span may start before the window.
    pub(super) fn estimate_runs_from(&self, row: usize) -> impl Iterator<Item = (f64, usize)> + '_ {
        // Prefix rebuilding needs ordinal positions, not accumulated pixels.
        // Project the borrowed span here so the estimate can inline.
        let mut cursor = self.tree.cursor::<Ordinal>(());
        cursor.seek(&Ordinal(row), Bias::Right);
        let mut skip = row - cursor.start().0;
        cursor.map(move |span| (span.height(), span.rows - std::mem::take(&mut skip)))
    }

    /// Previously measured heights for a remounted window. Approximation and
    /// unknown priors must not become resident measured scalars.
    pub fn cached_facts_from(&self, row: usize) -> impl Iterator<Item = Option<f64>> + '_ {
        self.runs_from(row, |span| {
            matches!(span.kind, Kind::Measured | Kind::Stale).then(|| span.height())
        })
        .flat_map(|(height, rows)| std::iter::repeat_n(height, rows))
    }

    fn runs_from<T: Copy + 'static>(
        &self,
        row: usize,
        project: fn(Span) -> T,
    ) -> impl Iterator<Item = (T, usize)> + '_ {
        let mut cursor = self.tree.cursor::<Position>(());
        cursor.seek(&Row(row), Bias::Right);
        let mut skip = row - cursor.start().rows;
        cursor.map(move |span| (project(*span), span.rows - std::mem::take(&mut skip)))
    }

    /// Locate a global row without materializing its message or widget.
    /// Zero-height runs have no pixel interval and are skipped to the right.
    pub fn target(&self, pixel: f64) -> Option<(usize, f64)> {
        if self.total_rows() == 0 || !pixel.is_finite() {
            return None;
        }
        let height = self.total_height();
        if pixel >= height {
            return Some((self.total_rows(), 0.));
        }
        let (start, _, span) = self.tree.find((), &Pixel(pixel.max(0.)), Bias::Right);
        let span = span?;
        let ordinal = ((pixel.max(0.) - start.pixels) / span.height()).clamp(0., span.rows as f64);
        let offset = (ordinal.floor() as usize).min(span.rows - 1);
        Some((start.rows + offset, (ordinal - offset as f64).clamp(0., 1.)))
    }

    /// Standalone updates protect their changed row. A resident list supplies
    /// its whole window to `set_limited` so compaction preserves its geometry.
    #[cfg(test)]
    pub fn set(&mut self, row: usize, height: f64) -> bool {
        self.set_limited(row, height, self.max_spans, row..row.saturating_add(1))
    }

    pub fn set_limited(
        &mut self,
        row: usize,
        height: f64,
        max_spans: usize,
        protected: Range<usize>,
    ) -> bool {
        if row >= self.total_rows() || !height.is_finite() || height < 0. {
            return false;
        }
        let locate = |map: &Self| {
            let (start, _, span) = map.tree.find((), &Row(row), Bias::Right);
            (start.rows, *span.unwrap())
        };
        let (mut start, mut span) = locate(self);
        let replacement = Span {
            rows: 1,
            pixels: height,
            kind: Kind::Measured,
            persistent: span.persistent,
        };
        if span.joins(replacement) {
            return false;
        }
        // At most two new boundaries. Look at neighbors only under pressure,
        // and relocate the row only if compaction actually changed the tree.
        if self.span_count().saturating_add(2) > max_spans
            && self.replacement_spans(row, replacement, start, span) > max_spans
        {
            if !self.compact(protected, max_spans.saturating_sub(2).max(1)) {
                return false;
            }
            (start, span) = locate(self);
            if self.replacement_spans(row, replacement, start, span) > max_spans {
                return false;
            }
        }
        if span.kind == Kind::Approx && span.rows > 1 {
            // Compaction discarded individual heights, not their summed mass.
            // Refining one row must not subtract the coarse average as though
            // it were an old measurement. Spend its fact from this aggregate
            // and distribute the remaining pixels across its other rows.
            // A singleton has no remaining approximation and uses the actual
            // value, so genuine content changes are not hidden as a debt.
            let before_rows = row - start;
            let after_rows = span.rows - before_rows - 1;
            let remaining = (span.pixels - height).max(0.);
            let before_pixels = remaining * before_rows as f64 / (span.rows - 1) as f64;
            let mut refined = SumTree::new(());
            if before_rows > 0 {
                refined.push(
                    Span {
                        rows: before_rows,
                        pixels: before_pixels,
                        kind: Kind::Approx,
                        persistent: span.persistent,
                    },
                    (),
                );
            }
            refined.push(replacement, ());
            if after_rows > 0 {
                refined.push(
                    Span {
                        rows: after_rows,
                        pixels: remaining - before_pixels,
                        kind: Kind::Approx,
                        persistent: span.persistent,
                    },
                    (),
                );
            }
            self.replace(start..start + span.rows, refined);
        } else {
            self.replace(row..row + 1, SumTree::from_item(replacement, ()));
        }
        true
    }

    /// Folded members are measured at zero. Commit a consecutive batch
    /// inside one untouched prior as a single native span. Other states
    /// still follow the ordinary per-row budget and refinement rules.
    pub(super) fn set_zero_run(&mut self, rows: Range<usize>, allowed: usize) -> bool {
        // Keep early updates within one leaf's capacity. The two spare
        // boundaries keep the equivalent per-row edits within that capacity
        // and out of compaction.
        let worst_spans = self.span_count().saturating_add(2);
        if rows.len() < 4
            || rows.end > self.total_rows()
            || worst_spans > (2 * sum_tree::TREE_BASE).min(allowed)
        {
            return false;
        }
        let (start, _, span) = self.tree.find((), &Row(rows.start), Bias::Right);
        let Some(span) = span.copied() else {
            return false;
        };
        if span.kind != Kind::Unknown || rows.end > start.rows + span.rows {
            return false;
        }
        // Replacing multiple rows at once can change how the sum tree adds
        // its spans. Only take the shortcut when all existing sums and the
        // split prior are exact on the same binary grid. Then neither that
        // regrouping nor repeated prior splits can change a scroll pixel.
        const GRID: f64 = 1_048_576.;
        const MAX_EXACT_TOTAL: f64 = 8_589_934_592.; // 2^53 / GRID
        let on_grid = |pixels: f64| !pixels.is_sign_negative() && (pixels * GRID).fract() == 0.;
        if self.total_height() >= MAX_EXACT_TOTAL
            || !on_grid(span.height())
            || span.height() * span.rows as f64 != span.pixels
            || self.tree.iter().any(|span| !on_grid(span.pixels))
        {
            return false;
        }
        let count = rows.len();
        self.replace(
            rows,
            SumTree::from_item(
                Span {
                    rows: count,
                    pixels: 0.,
                    kind: Kind::Measured,
                    persistent: span.persistent,
                },
                (),
            ),
        );
        // Preserve the revision that the same changed native rows would
        // have generated individually.
        self.revision = self.revision.wrapping_add((count - 1) as u64);
        true
    }

    fn replacement_spans(&self, row: usize, replacement: Span, start: usize, span: Span) -> usize {
        let mut count =
            self.span_count() + usize::from(row > start) + usize::from(row + 1 < start + span.rows);
        if row == start
            && row > 0
            && self
                .span_at(row - 1)
                .is_some_and(|span| span.joins(replacement))
        {
            count -= 1;
        }
        if row + 1 == start + span.rows
            && self
                .span_at(row + 1)
                .is_some_and(|span| span.joins(replacement))
        {
            count -= 1;
        }
        count
    }

    pub fn invalidate(&mut self, rows: Range<usize>) {
        let rows = rows.start.min(self.total_rows())..rows.end.min(self.total_rows());
        // Do not invalidate unrelated native facts merely because this
        // request names an unknown or already stale part of a full map.
        if !self.has_measured(&rows) {
            return;
        }
        if self.span_count().saturating_add(2) > self.max_spans
            && self
                .span_count()
                .saturating_add(self.invalidation_splits(&rows))
                > self.max_spans
        {
            // Making all facts stale preserves every estimate without
            // growing metadata when splitting the affected run will not fit.
            self.invalidate_all();
            return;
        }
        let (left, rest) = split(&self.tree, rows.start);
        let (middle, right) = split(&rest, rows.len());
        let stale = expire_fresh_spans(&middle);
        self.assign(join(join(left, stale), right));
    }

    /// Reserve only the boundaries where a fresh run actually splits.
    /// No reservation is needed for a region without any native measurements.
    pub(super) fn invalidation_growth(&self, rows: &Range<usize>) -> Option<usize> {
        self.has_measured(rows)
            .then(|| self.invalidation_splits(rows))
    }

    fn invalidation_splits(&self, rows: &Range<usize>) -> usize {
        [rows.start, rows.end]
            .into_iter()
            .filter(|&edge| {
                if edge == 0 || edge >= self.total_rows() {
                    return false;
                }
                let (start, _, span) = self.tree.find((), &Row(edge), Bias::Right);
                start.rows < edge && span.is_some_and(|span| span.kind == Kind::Measured)
            })
            .count()
    }

    fn has_measured(&self, rows: &Range<usize>) -> bool {
        self.has_mark(rows, |marks| marks.fresh)
    }

    pub fn has_disk_eligible_rows(&self, rows: &Range<usize>) -> bool {
        self.has_mark(rows, |marks| marks.persistent)
    }

    fn has_mark(&self, rows: &Range<usize>, includes: impl Fn(Marks) -> bool) -> bool {
        let end = rows.end.min(self.total_rows());
        if rows.start >= end || !includes(self.tree.summary().marks) {
            return false;
        }
        let mut cursor = self.tree.cursor::<Position>(());
        cursor.seek(&Row(rows.start), Bias::Right);
        let matches = |span: &Span| includes(Marks::of(span));
        if cursor.item().is_some_and(matches) {
            return true;
        }
        // Aggregate complete subtrees, then check a span straddling the
        // exclusive end without admitting the span starting at that end.
        let marks = cursor.summary::<_, Marks>(&Row(end), Bias::Right);
        includes(marks) || (cursor.start().rows < end && cursor.item().is_some_and(matches))
    }

    pub fn exclude_disk(&mut self, rows: Range<usize>) {
        let rows = rows.start.min(self.total_rows())..rows.end.min(self.total_rows());
        if rows.is_empty() {
            return;
        }
        let (left, rest) = split(&self.tree, rows.start);
        let (middle, right) = split(&rest, rows.len());
        if !middle.summary().marks.persistent {
            return;
        }
        let excluded = remap_spans(&middle, |span| span.persistent = false);
        self.assign(join(join(left, excluded), right));
    }

    pub fn invalidate_all(&mut self) {
        if !self.tree.summary().marks.fresh {
            return;
        }
        self.assign(expire_fresh_spans(&self.tree));
    }

    /// Collapse cold regions to coarse spans, preserving their aggregate
    /// pixel lengths. Protected rows retain individual facts. If the protected
    /// region alone exceeds the requested limit this is best-effort; the owner
    /// must inspect the remaining count before admitting more measurements.
    pub fn compact(&mut self, protected: Range<usize>, max_spans: usize) -> bool {
        if self.span_count() <= max_spans.max(1) {
            return false;
        }
        let total = self.total_rows();
        let start = protected.start.min(total);
        let end = protected.end.max(start).min(total);
        if start == end {
            self.assign(coarse(self.tree.clone()));
            return true;
        }
        let (before, rest) = split(&self.tree, start);
        let (middle, after) = split(&rest, end - start);
        let next = join(join(coarse(before), middle), coarse(after));
        let changed = next.summary().spans < self.span_count();
        if changed {
            self.assign(next);
        }
        changed
    }

    /// Replacing the suffix cannot grow the tree unless the revision
    /// boundary splits the very last span without removing any whole span.
    pub(super) fn rebase_growth(&self, keep_prefix: usize) -> usize {
        let total = self.total_rows();
        if keep_prefix == 0 || keep_prefix >= total {
            return 0;
        }
        let (start, _, span) = self.tree.find((), &Row(keep_prefix), Bias::Right);
        usize::from(
            start.rows < keep_prefix && span.is_some_and(|span| start.rows + span.rows == total),
        )
    }

    /// Retain only the immutable prefix across a canonical revision, replacing
    /// the changed suffix by its stable unknown-row prior.
    pub fn rebase(&mut self, keep_prefix: usize, total: usize) {
        let keep = keep_prefix.min(total).min(self.total_rows());
        if keep < self.total_rows() {
            self.assign(split(&self.tree, keep).0);
        }
        self.resize(total);
    }

    /// Appending/removing rows preserves surviving facts. One new unknown
    /// suffix and an invalidation boundary may use two structural reserve
    /// spans beyond the measurement limit; no measurement can grow it further.
    pub fn resize(&mut self, total: usize) {
        match Ord::cmp(&total, &self.total_rows()) {
            Ordering::Less => self.assign(split(&self.tree, total).0),
            Ordering::Greater => {
                let rows = total - self.total_rows();
                self.assign(join(
                    self.tree.clone(),
                    SumTree::from_item(
                        Span {
                            rows,
                            pixels: self.prior * rows as f64,
                            kind: Kind::Unknown,
                            persistent: true,
                        },
                        (),
                    ),
                ));
            }
            Ordering::Equal => {}
        }
    }

    pub fn reset(&mut self, total: usize, prior: f64) {
        assert!(prior.is_finite() && prior > 0.);
        let unknown = |rows, persistent| Span {
            rows,
            pixels: prior * rows as f64,
            kind: Kind::Unknown,
            persistent,
        };
        let marks = self.tree.summary().marks;
        if !marks.excluded {
            // Without view-local disclosures the tree summary proves there
            // are no persistence boundaries to copy into the new layout.
            if self.prior == prior && self.total_rows() == total && !marks.exports_cold {
                return;
            }
            let tree = if total == 0 {
                SumTree::new(())
            } else {
                SumTree::from_item(unknown(total, true), ())
            };
            self.prior = prior;
            self.assign(tree);
            return;
        }
        if self.prior == prior
            && self.total_rows() == total
            && self.tree.iter().all(|span| span.kind == Kind::Unknown)
        {
            return;
        }
        // A reset discards all individual heights. Only persistence
        // boundaries survive, so build one node per run rather than
        // inserting every old measured span and immediately merging it.
        let mut next = SumTree::new(());
        let mut pending: Option<(usize, bool)> = None;
        for span in self.tree.iter() {
            if let Some((rows, persistent)) = &mut pending
                && *persistent == span.persistent
            {
                *rows += span.rows;
            } else if let Some((rows, persistent)) = pending.replace((span.rows, span.persistent)) {
                next.push(unknown(rows, persistent), ());
            }
        }
        if let Some((rows, persistent)) = pending {
            next.push(unknown(rows, persistent), ());
        }
        self.assign(next);
        self.prior = prior;
        self.resize(total);
    }

    fn span_at(&self, row: usize) -> Option<Span> {
        self.tree.find((), &Row(row), Bias::Right).2.copied()
    }

    fn replace(&mut self, rows: Range<usize>, replacement: SumTree<Span>) {
        let (left, rest) = split(&self.tree, rows.start);
        let (_, right) = split(&rest, rows.len());
        self.assign(join(join(left, replacement), right));
    }

    fn assign(&mut self, tree: SumTree<Span>) {
        self.tree = tree;
        self.revision = self.revision.wrapping_add(1);
    }
}

fn expire_fresh_spans(tree: &SumTree<Span>) -> SumTree<Span> {
    // Scroll windows can retain many stale facts after a reset but warm
    // only a few rows before the next invalidation. Share unaffected
    // subtrees; use the linear rebuild when the work is actually dense.
    const SPARSE: usize = 8;
    if tree.summary().spans <= SPARSE * 8 {
        return remap_spans(tree, Span::mark_stale);
    }
    let mut cursor = tree.filter::<_, Position>((), |size| size.marks.fresh);
    let mut edits = [None; SPARSE];
    cursor.next();
    for edit in &mut edits {
        let Some(mut span) = cursor.item().copied() else {
            break;
        };
        span.mark_stale();
        *edit = Some((cursor.start().rows, span));
        cursor.next();
    }
    if cursor.item().is_some() {
        return remap_spans(tree, Span::mark_stale);
    }
    let mut next = tree.clone();
    for (row, span) in edits.into_iter().flatten() {
        let (left, rest) = split(&next, row);
        let (_, right) = split(&rest, span.rows);
        next = join(join(left, SumTree::from_item(span, ())), right);
    }
    next
}

fn remap_spans(tree: &SumTree<Span>, edit: impl Fn(&mut Span)) -> SumTree<Span> {
    let mut next = SumTree::new(());
    for mut span in tree.iter().copied() {
        edit(&mut span);
        push_joined(&mut next, span);
    }
    next
}

fn split(tree: &SumTree<Span>, row: usize) -> (SumTree<Span>, SumTree<Span>) {
    let row = row.min(tree.summary().rows);
    let mut cursor = tree.cursor::<Position>(());
    let mut left = cursor.slice(&Row(row), Bias::Right);
    let mut right = SumTree::new(());
    if let Some(span) = cursor.item().copied() {
        let offset = row - cursor.start().rows;
        if offset > 0 {
            let (a, b) = span.split_at(offset);
            left.push(a, ());
            right.push(b, ());
            cursor.next();
        }
    }
    right.append(cursor.suffix(), ());
    (left, right)
}

/// The singleton case of `join`: keep the same append order and summary
/// grouping, without creating a right tree just to split it when it joins.
fn push_joined(tree: &mut SumTree<Span>, span: Span) {
    if tree.last().is_some_and(|last| last.joins(span)) {
        tree.update_last(
            |last| {
                last.rows += span.rows;
                last.pixels += span.pixels;
            },
            (),
        );
    } else {
        tree.push(span, ());
    }
}

fn join(mut left: SumTree<Span>, mut right: SumTree<Span>) -> SumTree<Span> {
    if let Some((a, b)) = left.last().copied().zip(right.first().copied())
        && a.joins(b)
    {
        left.update_last(
            |span| {
                span.rows += b.rows;
                span.pixels += b.pixels;
            },
            (),
        );
        right = split(&right, b.rows).1;
    }
    left.append(right, ());
    left
}

fn coarse(tree: SumTree<Span>) -> SumTree<Span> {
    if tree.summary().spans <= 1 {
        return tree;
    }
    SumTree::from_item(
        Span {
            rows: tree.summary().rows,
            pixels: tree.summary().pixels,
            kind: Kind::Approx,
            // Pressure can broaden an exclusion, never silently drop it.
            persistent: !tree.summary().marks.excluded,
        },
        (),
    )
}

#[cfg(test)]
#[path = "height_map/tests.rs"]
mod tests;
