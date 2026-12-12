//! A scrollbar over a whole paged history, independent of its resident window.
//! Uses the same handle boundary as Zed's crates/ui/src/components/scrollbar.rs;
//! the standard Kit scrollbar still owns painting, hit testing and dragging.
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui_kit::{component::scroll::ScrollbarHandle, *};

#[path = "scrollbar/geometry.rs"]
mod geometry;
use geometry::Geometry;
#[path = "scrollbar/height_cache.rs"]
mod height_cache;
#[path = "scrollbar/height_map.rs"]
mod height_map;
#[path = "scrollbar/height_store.rs"]
mod height_store;
pub(in super::super) use height_store::Key as HeightCacheKey;
#[path = "scrollbar/measurement.rs"]
mod measurement;
use measurement::{MeasuredRow, Measurements};

pub(super) fn invalidate_height_cache() {
    height_store::invalidate();
}
#[cfg(debug_assertions)]
#[path = "scroll_trace.rs"]
pub(super) mod scroll_trace;

/// Stable prior for never measured rows. Learning one row replaces only its
/// own estimate; it never rescales every other message in the history.
const UNKNOWN_ROW_HEIGHT: Pixels = px(100.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HistoryRange {
    pub start: usize,
    pub rows: usize,
    pub total: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollTarget {
    /// `total` addresses the bottom, rather than the top of the last message.
    pub row: usize,
    pub fraction: f32,
}

#[derive(Clone, Copy, Default)]
struct State {
    range: Option<HistoryRange>,
    unit: Option<Pixels>,
    pending: Option<ScrollTarget>,
    displayed: Option<(ScrollTarget, Pixels)>,
    local: Option<ScrollTarget>,
    waiting: bool,
    thumb_input: bool,
    drag_height: Option<Pixels>,
    seek_height: Option<Pixels>,
}

#[derive(Clone)]
pub(crate) struct HistoryScrollbar {
    list: ListState,
    state: Rc<Cell<State>>,
    geometry: Rc<RefCell<Geometry>>,
    measurements: Rc<RefCell<Measurements>>,
    width: Rc<Cell<Pixels>>,
    footer: Rc<Cell<Option<Pixels>>>,
    padding: Pixels,
}

impl HistoryScrollbar {
    pub(super) fn exclude_document_disk(&self, rows: std::ops::Range<usize>, total: usize) {
        self.geometry.borrow().exclude_document_disk(rows, total);
    }

    pub(super) fn exclude_disk(&self, rows: std::ops::Range<usize>) {
        self.geometry.borrow().exclude_disk(rows);
    }

    pub(super) fn unbind_height_cache(&self) {
        self.geometry.borrow().unbind_height_cache();
    }

    pub(super) fn bind_height_cache(
        &self,
        key: HeightCacheKey,
    ) -> Option<async_channel::Receiver<Option<height_store::Snapshot>>> {
        self.geometry.borrow().bind_height_cache(key)
    }

    pub(super) fn import_height_cache(&self, snapshot: height_store::Snapshot) -> bool {
        let total = self.state.get().range.map_or(0, |range| range.total);
        let imported = self
            .geometry
            .borrow_mut()
            .import_height_cache(snapshot, total);
        if imported {
            self.list.remeasure();
            crate::startup_trace::mark("chat.height_cache.restored");
        }
        imported
    }

    pub(super) fn init_height_cache(cx: &mut App) {
        #[derive(Default)]
        struct Initialized;
        impl Global for Initialized {}
        if cx.try_global::<Initialized>().is_some() {
            return;
        }
        cx.set_global(Initialized);
        cx.on_app_quit(|_| {
            height_cache::HeightCache::flush_all();
            if let Some(store) = height_store::global() {
                store.shutdown(std::time::Duration::from_millis(300));
            }
            async {}
        })
        .detach();
    }

    pub fn new(list: ListState, padding: Pixels) -> Self {
        Self {
            list,
            state: Rc::default(),
            geometry: Rc::default(),
            measurements: Rc::default(),
            width: Rc::default(),
            footer: Rc::default(),
            padding,
        }
    }

    pub(super) fn has_document_range(&self) -> bool {
        self.state.get().range.is_some()
    }

    pub(super) fn document_tail_loaded(&self) -> bool {
        self.state
            .get()
            .range
            .is_some_and(|range| range.start + range.rows == range.total)
    }

    pub(super) fn document_start(&self) -> usize {
        self.state.get().range.map_or(0, |range| range.start)
    }

    pub fn set_range(&self, range: Option<HistoryRange>, seeking: bool) -> bool {
        let mut state = self.state.get();
        let changed = state.range != range;
        // Both a shorter snapshot and an empty one discard the old scroll
        // extent. A native list splice does not release its frozen drag.
        let lost_extent = state
            .range
            .is_some_and(|old| range.is_none_or(|new| new.total < old.total));
        if lost_extent && self.list.is_scrollbar_dragging() {
            self.list.scrollbar_drag_ended();
        }
        if lost_extent && range.is_some() {
            let mut geometry = self.geometry.borrow_mut();
            if state.range.is_some_and(|old| geometry.represents(old)) {
                geometry.rebase(None);
            }
            state = State::default();
        }
        if changed {
            self.measurements.borrow_mut().set_range(range);
        }
        state.range = range;
        if range.is_none() {
            state = State::default();
            *self.geometry.borrow_mut() = Geometry::default();
            self.footer.set(None);
        } else if state.waiting && !seeking {
            state.waiting = false;
            // An accepted page still needs layout and fractional positioning.
            // Keep the requested track anchor until settle pins its real pixels.
            // A cancelled/failed seek has no matching resident target.
            // The next pointer event may already be queued for render. A
            // previous request ending cannot release that newer position.
            if state.pending.is_none()
                && !state.displayed.is_some_and(|(target, _)| {
                    range.is_some_and(|range| {
                        (range.start..range.start + range.rows).contains(&target.row)
                    })
                })
            {
                state.displayed = None;
                state.seek_height = None;
                self.geometry.borrow_mut().release_pin();
            }
        }
        self.state.set(state);
        changed
    }

    pub fn pending_target(&self) -> Option<ScrollTarget> {
        self.state.get().pending
    }

    /// ScrollbarHandle records input before the scrollbar notifies its view.
    /// Coalesce drag changes without consuming the list's seek target.
    pub fn take_thumb_input(&self) -> bool {
        let mut state = self.state.get();
        if !state.thumb_input {
            return false;
        }
        state.thumb_input = false;
        self.state.set(state);
        true
    }

    pub fn take_target(&self) -> Option<ScrollTarget> {
        let mut state = self.state.get();
        let target = state.pending.take();
        self.state.set(state);
        target
    }

    /// Physical anti-clamp room is not document content. Queue the natural
    /// footer plus only its required visible floor for the completed layout.
    pub(super) fn set_footer_height(&self, height: Pixels) -> bool {
        self.footer.set(Some(height));
        self.geometry.borrow().footer_height() != height
    }

    pub fn cancel_target(&self) -> bool {
        let mut state = self.state.get();
        let pending = state.waiting || state.pending.is_some() || state.local.is_some();
        state.pending = None;
        state.displayed = None;
        state.local = None;
        state.waiting = false;
        self.state.set(state);
        self.begin_browsing();
        pending
    }

    pub fn invalidate(&self, rows: std::ops::Range<usize>) {
        self.geometry.borrow_mut().invalidate(rows.clone());
        self.measurements.borrow_mut().invalidate(rows);
    }

    /// A new raw document generation is independent of resident page splices.
    pub(super) fn rebase_history(&self, keep_prefix: Option<usize>) -> bool {
        if keep_prefix == Some(usize::MAX) {
            return false;
        }
        let cancelled = self.cancel_target();
        self.geometry.borrow_mut().rebase(keep_prefix);
        self.invalidate_measurements();
        cancelled
    }

    pub(super) fn invalidate_history_rows(&self, rows: std::ops::Range<usize>) {
        self.geometry.borrow_mut().invalidate_document_rows(rows);
        self.invalidate_measurements();
    }

    /// Width/font/renderer changes invalidate estimates outside the viewport,
    /// too. Old wrappers may not publish into the new layout generation.
    pub(super) fn invalidate_layout(&self) {
        self.geometry.borrow_mut().reset_layout();
        self.invalidate_measurements();
    }

    fn invalidate_measurements(&self) {
        let count = self.state.get().range.map_or(0, |range| range.rows + 1);
        self.measurements.borrow_mut().invalidate(0..count);
    }

    /// Called by the viewport before its Auto-sized list prepaints. Reading
    /// ListState here from a row renderer would reborrow GPUI's mutable state.
    pub fn set_viewport_width(&self, width: Pixels) {
        if self.width.replace(width) != width && self.state.get().range.is_some() {
            self.invalidate_layout();
        }
    }

    /// Observe the row's existing layout, also when GPUI only measures it in
    /// the leading overdraw. Rendering and child measurement still happen once.
    pub fn measure_row(&self, index: usize, child: impl IntoElement) -> AnyElement {
        self.measure_child(index, child, true)
    }

    /// The chat owns semantic group/footer context; raw edges also lack the
    /// adjacent row needed for folded groups and turn boundaries.
    pub(super) fn measure_chat_row(
        &self,
        index: usize,
        child: impl IntoElement,
        context_complete: bool,
    ) -> AnyElement {
        let complete = context_complete
            && self.state.get().range.is_none_or(|range| {
                (index != 0 || range.start == 0)
                    && (index + 1 != range.rows || range.start + range.rows == range.total)
            });
        if complete {
            self.measure_row(index, child)
        } else {
            self.measure_child(index, child, false)
        }
    }

    fn measure_child(
        &self,
        index: usize,
        child: impl IntoElement,
        context_complete: bool,
    ) -> AnyElement {
        let child = child.into_any_element();
        let Some(range) = self.state.get().range else {
            return child;
        };
        MeasuredRow::new(
            child,
            self.width.clone(),
            self.measurements.clone(),
            range,
            index,
            self.geometry.clone(),
            context_complete,
        )
        .into_any_element()
    }

    /// A vertical reading gesture takes over from an explicit seek. Height
    /// facts may refine the scrollbar estimate; the content anchor stays native.
    pub(super) fn begin_browsing(&self) {
        let mut state = self.state.get();
        let released = state.seek_height.take().is_some();
        if released {
            self.state.set(state);
        }
        self.geometry.borrow_mut().release_pin();
        if released && let Some(range) = self.state.get().range {
            self.refresh_geometry(range, self.max_offset());
        }
    }

    /// Scroll resident data immediately; an unloaded target goes to the owner.
    pub fn scroll_to(&self, target: ScrollTarget) -> bool {
        let Some(range) = self.state.get().range else {
            return false;
        };
        let mut state = self.state.get();
        if target.row < range.start || target.row >= range.start + range.rows {
            state.waiting = true;
            state.local = None;
            self.state.set(state);
            return false;
        }
        state.waiting = false;
        state.local = Some(target);
        self.state.set(state);
        self.refresh_geometry(range, self.max_offset());
        // Resident drag positions already have real pixel geometry. Do not
        // publish a frame at row offset zero before applying its fraction.
        if target.fraction == 0. || self.native_height(target.row).is_some() {
            self.settle();
            return true;
        }
        self.prepare_fraction();
        true
    }

    /// The first measurement may be a placeholder. A renderer reply,
    /// resize or prepend can invalidate the list's pending position before
    /// it paints the complete row. Reapply just the unresolved fraction.
    pub(super) fn prepare_fraction(&self) {
        let state = self.state.get();
        if let (Some(target), Some(range)) = (state.local, state.range)
            && (range.start..range.start + range.rows).contains(&target.row)
        {
            self.list
                .scroll_to_fraction(target.row - range.start, target.fraction);
        }
    }

    /// Apply the fractional position when the list knows the row's height.
    /// Waiting for another page is not a reason to request another frame.
    pub fn settle(&self) -> bool {
        let mut state = self.state.get();
        let (Some(target), Some(range)) = (state.local, state.range) else {
            return false;
        };
        let Some(index) = target
            .row
            .checked_sub(range.start)
            .filter(|i| *i < range.rows)
        else {
            state.local = None;
            self.state.set(state);
            return false;
        };
        let height = if target.fraction == 0. {
            px(0.)
        } else if let Some(height) = self.native_height(target.row) {
            height
        } else {
            return false;
        };
        self.list.scroll_to(ListOffset {
            item_ix: index,
            offset_in_item: height * target.fraction,
        });
        self.refresh_geometry(range, self.max_offset());
        if let Some((requested, position)) = state.displayed
            && requested == target
        {
            self.geometry
                .borrow_mut()
                .pin(self.list.logical_scroll_top(), position);
        }
        state.local = None;
        state.unit = self.state.get().unit;
        if state.drag_height.is_none() {
            state.displayed = None;
        }
        self.state.set(state);
        true
    }

    fn native_height(&self, row: usize) -> Option<Pixels> {
        let range = self.state.get().range?;
        let index = row.checked_sub(range.start)?;
        // A held placeholder is laid out natively but still contains only a
        // compatible old scalar. It cannot settle a fractional seek.
        if !self.measurements.borrow().fraction_ready(index) {
            return None;
        }
        self.geometry.borrow().measured_height(row).or_else(|| {
            self.list
                .bounds_for_item(index)
                .map(|bounds| bounds.size.height)
        })
    }

    /// Stable coordinates for never measured rows. Only their own completed
    /// measurements replace this prior; resident sampling never rescales it.
    fn unit(&self) -> Pixels {
        if self.state.get().unit.is_none() {
            let mut state = self.state.get();
            state.unit = Some(UNKNOWN_ROW_HEIGHT);
            self.state.set(state);
        }
        UNKNOWN_ROW_HEIGHT
    }

    fn height(&self) -> Pixels {
        let state = self.state.get();
        state.drag_height.or(state.seek_height).unwrap_or_else(|| {
            let height = state.range.map_or(px(0.), |range| {
                self.geometry
                    .borrow()
                    .document_height(range, self.unit(), self.padding)
            });
            height.max(self.list.viewport_bounds().size.height)
        })
    }

    fn max_offset(&self) -> Pixels {
        (self.height() - self.list.viewport_bounds().size.height).max(px(0.))
    }

    fn refresh_geometry(&self, range: HistoryRange, max: Pixels) {
        let unit = self.unit();
        self.geometry.borrow_mut().refresh_observed(
            &self.list,
            range,
            unit,
            self.padding,
            |_, _| max,
            std::iter::empty(),
        );
    }

    fn at_bottom(&self, range: HistoryRange) -> bool {
        let viewport = self.list.viewport_bounds();
        range.start + range.rows == range.total
            && viewport.size.height > px(0.)
            && self
                .list
                .bounds_for_item(range.rows)
                .is_some_and(|bounds| bounds.bottom() + self.padding <= viewport.bottom())
    }

    /// Offset reads during native wheel bubbling are provisional. Only the
    /// real list layout, alongside the wheel's painted anchor, commits ours.
    /// Returns whether the completed layout can settle a pending fraction.
    pub(super) fn did_layout(&self) -> bool {
        let state = self.state.get();
        let Some(range) = state.range else {
            return false;
        };
        let footer = self.footer.get();
        if let Some(height) = footer {
            self.geometry.borrow_mut().set_footer_height(height);
        }
        // The row observer writes into a separate collector during list
        // measurement. Commit it only now; offset queries must never see new
        // heights combined with the mapping of a partially completed layout.
        let unit = self.unit();
        let held = state.drag_height.or(state.seek_height);
        self.geometry.borrow_mut().refresh_observed(
            &self.list,
            range,
            unit,
            self.padding,
            |geometry, viewport| {
                let height = held.unwrap_or_else(|| {
                    geometry
                        .document_height(range, unit, self.padding)
                        .max(viewport)
                });
                (height - viewport).max(px(0.))
            },
            self.measurements
                .borrow_mut()
                .drain()
                .map(|(ix, height, ready)| {
                    (
                        ix,
                        if ix == range.rows {
                            footer.unwrap_or(height)
                        } else {
                            height
                        },
                        ready,
                    )
                }),
        );
        // A new pointer event can arrive between this first painted
        // fraction and deferred settle. Its inverse lookup must start
        // from the position the reader can already see.
        if let Some(target) = state.local {
            let Some(height) = self.native_height(target.row) else {
                return false;
            };
            if state.drag_height.is_some()
                && let Some((requested, position)) = state.displayed
                && requested == target
            {
                let top = self.list.logical_scroll_top();
                if range.start + top.item_ix == target.row
                    && (top.offset_in_item - height * target.fraction).abs() < px(0.5)
                {
                    self.geometry.borrow_mut().pin(top, position);
                }
            }
            return true;
        }
        if state.displayed.is_some() || state.waiting {
            return false;
        }
        #[cfg(debug_assertions)]
        scroll_trace::record(|| {
            let top = self.list.logical_scroll_top();
            // A remounted row can match its cached height without emitting
            // a height delta. Record the native anchor's own current size.
            let row_height = self
                .list
                .bounds_for_item(top.item_ix)
                .map(|bounds| f32::from(bounds.size.height));
            let geometry = self.geometry.borrow();
            serde_json::json!({"phase":"layout", "range":[range.start,range.rows,range.total],
                "row":range.start+top.item_ix,"row_offset":f32::from(top.offset_in_item),
                "row_height":row_height,
                "native_y":f32::from(self.list.scroll_px_offset_for_scrollbar().y),
                "unit":self.state.get().unit.map(f32::from),"max":f32::from(self.max_offset()),
                "track":f32::from(geometry.position(top)),"map":geometry.diagnostic_mapping(),
                "facts_revision":geometry.facts_revision(), "height_cache":geometry.diagnostic_cache(),
                "bottom":self.at_bottom(range), "viewport":f32::from(self.list.viewport_bounds().size.height)})
        });
        false
    }
}

impl ScrollbarHandle for HistoryScrollbar {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.list.viewport_bounds()
    }

    fn content_size(&self) -> Size<Pixels> {
        if self.state.get().range.is_none() {
            return self.list.content_size();
        }
        size(self.list.viewport_bounds().size.width, self.height())
    }

    fn offset(&self) -> Point<Pixels> {
        let state = self.state.get();
        let Some(range) = state.range else {
            return self.list.offset();
        };
        let max = self.max_offset();
        if let Some((_, offset)) = state.displayed {
            return point(px(0.), -offset.min(max));
        }
        let top = self.list.logical_scroll_top();
        if self.at_bottom(range) {
            return point(px(0.), -max);
        }
        let geometry = self.geometry.borrow();
        let offset = if geometry.represents(range) {
            geometry.position(top)
        } else {
            // A range can change before the list lays out. Until did_layout
            // measures it, this is only an estimate, never a new anchor.
            geometry
                .estimated_position(range.start + top.item_ix, top.offset_in_item)
                .clamp(px(0.), max)
        };
        point(px(0.), -offset)
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        let Some(range) = self.state.get().range else {
            self.state.set(State {
                thumb_input: true,
                ..self.state.get()
            });
            return self.list.set_offset(offset);
        };
        let held_height = self.height();
        let max = (held_height - self.list.viewport_bounds().size.height).max(px(0.));
        let offset = (-offset.y).clamp(px(0.), max);
        // The native scrollbar replays the pointer coordinate on grab
        // and release. A trip through thumb geometry can round by one
        // float step. Don't re-project it through newly measured rows.
        if self.state.get().drag_height.is_some()
            && (offset + self.offset().y).abs() <= max * f32::EPSILON
        {
            return;
        }
        // Clamp and map the target using one snapshot of the extent.
        self.refresh_geometry(range, max);
        let ordinal = f32::from(offset / self.unit());
        let target = if offset >= max {
            ScrollTarget {
                row: range.total,
                fraction: 0.,
            }
        } else if offset <= px(0.) {
            ScrollTarget {
                row: 0,
                fraction: 0.,
            }
        } else if let Some(target) = self.geometry.borrow().target(offset) {
            target
        } else {
            ScrollTarget {
                row: ordinal.floor() as usize,
                fraction: ordinal.fract(),
            }
        };
        let mut state = self.state.get();
        state.seek_height = Some(held_height);
        // Supersede the previous fraction before its deferred settle can
        // reposition the list between the pointer event and the next render.
        state.local = None;
        state.pending = Some(target);
        state.displayed = Some((target, offset));
        state.thumb_input = true;
        self.state.set(state);
    }

    fn start_drag(&self) {
        // A fresh gesture starts from the currently displayed extent/position,
        // including an idle explicit seek whose real rows have since resized.
        let height = self.height();
        let position = -self.offset().y;
        self.begin_browsing();
        let mut state = self.state.get();
        state.drag_height = Some(height);
        state.thumb_input = true;
        state.seek_height = Some(height);
        self.state.set(state);
        if let Some(range) = state.range {
            self.refresh_geometry(range, self.max_offset());
            self.geometry
                .borrow_mut()
                .pin(self.list.logical_scroll_top(), position);
        }
        self.list.scrollbar_drag_started();
    }

    fn end_drag(&self) {
        let mut state = self.state.get();
        state.drag_height = None;
        state.thumb_input = true;
        // Keep a seek's display extent while idle: releasing the pointer must
        // not move its visual fraction or the content. New browsing frees it.
        if !state.waiting && state.local.is_none() && state.pending.is_none() {
            state.displayed = None;
        }
        self.state.set(state);
        self.list.scrollbar_drag_ended();
    }
}

#[cfg(test)]
#[path = "scrollbar/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "scrollbar/layout_tests.rs"]
mod layout_tests;

#[cfg(test)]
#[path = "scrollbar/calibration_tests.rs"]
mod calibration_tests;

#[cfg(test)]
#[path = "scrollbar/density_tests.rs"]
mod density_tests;

#[cfg(test)]
#[path = "scrollbar/global_tests.rs"]
mod global_tests;

#[cfg(test)]
#[path = "scrollbar/context_tests.rs"]
mod context_tests;

#[cfg(test)]
#[path = "scrollbar/provisional_tests.rs"]
mod provisional_tests;
