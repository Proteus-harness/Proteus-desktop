//! Observe the measurement already required by our auto-sized vertical list.
//! GPUI does not expose cached sizes in its leading overdraw through item bounds.
//! Keep those facts separate until the completed list layout commits a batch.
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

use gpui_kit::*;

use super::{Geometry, HistoryRange};

#[derive(Default)]
pub(super) struct Measurements {
    range: Option<HistoryRange>,
    epoch: u64,
    pending: Vec<Option<Pixels>>,
    dirty: Vec<usize>,
    readiness: Vec<crate::ui::layout_readiness::Observation>,
    fraction_ready: Vec<bool>,
}

impl Measurements {
    pub fn set_range(&mut self, range: Option<HistoryRange>) {
        if self.range == range {
            return;
        }
        if let Some((old, new)) = self.range.zip(range) {
            // Reuse the buffer as the reading window moves. A pending
            // observation follows its overlapping raw row, never the
            // newly exposed edge or synthetic footer.
            let old_end = old.start + old.rows;
            let new_end = new.start + new.rows;
            let footer = if old_end == new_end {
                self.readiness.pop().unwrap_or_default()
            } else {
                self.readiness.truncate(old.rows);
                Default::default()
            };
            let first = old.start.max(new.start);
            let overlap = old_end.min(new_end).saturating_sub(first);
            let (from, to) = if overlap == 0 {
                (0, 0)
            } else {
                (first - old.start, first - new.start)
            };
            reserve_for_growth(&mut self.readiness, new.rows + 1);
            if self.readiness.len() < new.rows {
                self.readiness.resize_with(new.rows, Default::default);
            }
            if from < to {
                for offset in (0..overlap).rev() {
                    self.readiness.swap(from + offset, to + offset);
                }
            } else if from > to {
                for offset in 0..overlap {
                    self.readiness.swap(from + offset, to + offset);
                }
            }
            self.readiness.truncate(new.rows);
            self.readiness[..to].fill_with(Default::default);
            self.readiness[to + overlap..].fill_with(Default::default);
            self.readiness.push(footer);
            if self.readiness.len() < self.readiness.capacity() / 4 {
                self.readiness.shrink_to_fit();
            }
        } else {
            self.readiness = vec![Default::default(); range.map_or(0, |range| range.rows + 1)];
        }
        self.range = range;
        self.epoch = self.epoch.wrapping_add(1);
        let slots = range.map_or(0, |range| range.rows + 1);
        reset_slots(&mut self.pending, slots, None);
        reset_slots(&mut self.fraction_ready, slots, false);
        self.dirty.clear();
    }

    pub fn invalidate(&mut self, rows: Range<usize>) {
        self.epoch = self.epoch.wrapping_add(1);
        if rows.start == 0 && rows.end >= self.pending.len() {
            self.pending.fill(None);
            self.fraction_ready.fill(false);
            self.dirty.clear();
            return;
        }
        if rows.len() == 1 {
            // A streamed edit can follow a drain with no pending height.
            // In that case not one dirty index can refer to this row.
            let Some(height) = self.pending.get_mut(rows.start) else {
                return;
            };
            self.fraction_ready[rows.start] = false;
            if height.take().is_none() {
                return;
            }
        } else {
            for index in rows.start..rows.end.min(self.pending.len()) {
                self.pending[index] = None;
                self.fraction_ready[index] = false;
            }
        }
        self.dirty.retain(|index| self.pending[*index].is_some());
    }

    fn record(&mut self, range: HistoryRange, epoch: u64, index: usize, height: Pixels) {
        if self.range != Some(range) || self.epoch != epoch {
            return;
        }
        let Some(slot) = self.pending.get_mut(index) else {
            return;
        };
        if slot.is_none() {
            self.dirty.push(index);
        }
        *slot = Some(height.max(px(0.)));
    }

    pub fn drain(&mut self) -> impl Iterator<Item = (usize, Pixels, bool)> + '_ {
        let Self {
            pending,
            dirty,
            fraction_ready,
            ..
        } = self;
        dirty.drain(..).filter_map(|index| {
            pending[index]
                .take()
                .map(|height| (index, height, fraction_ready[index]))
        })
    }

    pub fn fraction_ready(&self, index: usize) -> bool {
        self.fraction_ready.get(index).copied().unwrap_or(false)
    }
}

/// These facts are generation-local. Reuse their allocation, not their values.
fn reset_slots<T: Copy>(slots: &mut Vec<T>, len: usize, empty: T) {
    if len == 0 || len < slots.capacity() / 4 {
        *slots = vec![empty; len];
    } else {
        slots.truncate(len);
        slots.fill(empty);
        reserve_for_growth(slots, len);
        slots.resize(len, empty);
    }
}

/// Reserve modest headroom for consecutive appends, not a second whole
/// history window. An already large jump still reserves only what it needs.
fn reserve_for_growth<T>(slots: &mut Vec<T>, len: usize) {
    let capacity = slots.capacity();
    if len > capacity {
        let target = len.max(capacity.saturating_add((capacity / 8).max(8)));
        slots.reserve_exact(target - slots.len());
    }
}

/// Only for a List's Auto vertical sizing: its current parent supplies an exact
/// width before List.prepaint. The child is laid out once, including overdraw;
/// prepaint reuses that layout rather than measuring the child a second time.
pub(super) struct MeasuredRow {
    child: AnyElement,
    width: Rc<Cell<Pixels>>,
    measurements: Rc<RefCell<Measurements>>,
    range: HistoryRange,
    epoch: u64,
    index: usize,
    geometry: Rc<RefCell<Geometry>>,
    context_complete: bool,
}

impl MeasuredRow {
    pub fn new(
        child: AnyElement,
        width: Rc<Cell<Pixels>>,
        measurements: Rc<RefCell<Measurements>>,
        range: HistoryRange,
        index: usize,
        geometry: Rc<RefCell<Geometry>>,
        context_complete: bool,
    ) -> Self {
        let epoch = measurements.borrow().epoch;
        Self {
            child,
            width,
            measurements,
            range,
            epoch,
            index,
            geometry,
            context_complete,
        }
    }
}

impl Element for MeasuredRow {
    type RequestLayoutState = bool;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, bool) {
        // As in Collapse, measure before constructing the outer leaf. Nested
        // compute_layout inside a request_measured_layout callback is invalid.
        let previous = self
            .measurements
            .borrow()
            .readiness
            .get(self.index)
            .cloned()
            .unwrap_or_default();
        let (natural, observation) = crate::ui::layout_readiness::observe(previous, || {
            self.child.layout_as_root(
                size(
                    AvailableSpace::Definite(self.width.get()),
                    AvailableSpace::MinContent,
                ),
                window,
                cx,
            )
        });
        // A clipped semantic group or footer lacks its surrounding context.
        // Its temporary layout is not a document-level height fact, including
        // when its owner is an interior raw row of the resident window.
        let ready = observation.is_ready() && self.context_complete;
        let current = {
            let measurements = self.measurements.borrow();
            measurements.range == Some(self.range) && measurements.epoch == self.epoch
        };
        if current {
            let mut measurements = self.measurements.borrow_mut();
            measurements.readiness[self.index] = observation;
            measurements.fraction_ready[self.index] = ready;
        }
        // A remounted asynchronous surface may briefly lay out source text or
        // an incomplete nested preview. Keep its compatible scalar placeholder
        // until the rendered layout is ready; it cannot become a fresh fact.
        // A canonical scalar can belong to a hidden member of a clipped tool
        // group, while this partial page temporarily renders its header here.
        // Hold only asynchronous content with the same semantic surroundings.
        let placeholder =
            if current && self.context_complete && !ready && self.index < self.range.rows {
                self.geometry
                    .borrow()
                    .estimated_height(self.range.start + self.index)
            } else {
                None
            };
        let height = placeholder.unwrap_or(natural.height);
        if current {
            self.measurements
                .borrow_mut()
                .record(self.range, self.epoch, self.index, height);
        }
        let mut style = Style::default();
        style.flex_shrink = 0.;
        style.size.width = natural.width.into();
        style.size.height = height.into();
        (
            window.request_layout(style, None, cx),
            placeholder.is_some(),
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        held: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(held.then_some(ContentMask { bounds }), |window| {
            self.child.prepaint_at(bounds.origin, window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        held: &mut bool,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(held.then_some(ContentMask { bounds }), |window| {
            self.child.paint(window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn extending_history_behind_the_archive_reuses_its_layout_observations() {
        use crate::ui::layout_readiness::{Observation, Token, observe, track};

        let archived = HistoryRange {
            start: 50,
            rows: 2,
            total: 100,
        };
        let mut measurements = Measurements::default();
        measurements.set_range(Some(archived));
        let content = Token::default();
        let footer = Token::default();
        measurements.readiness[0] = observe(Observation::default(), || track(&content)).1;
        measurements.readiness[2] = observe(Observation::default(), || track(&footer)).1;
        let storage = measurements.readiness.as_ptr();
        let old_epoch = measurements.epoch;
        measurements.fraction_ready[0] = true;
        measurements.record(archived, old_epoch, 0, px(99.));

        let extended = HistoryRange {
            total: 102,
            ..archived
        };
        measurements.set_range(Some(extended));
        assert_eq!(measurements.readiness.as_ptr(), storage);
        assert!(!measurements.readiness[0].is_ready());
        assert!(!measurements.readiness[2].is_ready());
        assert!(!measurements.fraction_ready(0));
        measurements.record(extended, old_epoch, 0, px(99.));
        assert!(measurements.drain().next().is_none());

        content.set_ready(true);
        assert!(measurements.readiness[0].is_ready());
        assert!(!measurements.readiness[2].is_ready());
    }

    #[::core::prelude::v1::test]
    fn paging_reuses_observation_storage_without_promoting_raw_rows_to_footer() {
        use crate::ui::layout_readiness::{Token, observe, track};

        let mut measurements = Measurements::default();
        let mut range = HistoryRange {
            start: 48_000,
            rows: 200,
            total: 50_000,
        };
        measurements.set_range(Some(range));
        let storage = measurements.readiness.as_ptr();
        let survivor = Token::default();
        let dropped = Token::default();
        measurements.readiness[105] = observe(Default::default(), || track(&survivor)).1;
        measurements.readiness[150] = observe(Default::default(), || track(&dropped)).1;
        let mut same_storage = true;
        for step in 0..120 {
            range.start = if step % 2 == 0 { 47_950 } else { 48_000 };
            measurements.set_range(Some(range));
            same_storage &= measurements.readiness.as_ptr() == storage;
            assert!(!measurements.readiness[48_105 - range.start].is_ready());
            assert!(measurements.readiness[200].is_ready());
        }
        assert!(
            measurements.readiness[150].is_ready(),
            "evicted content did not return"
        );

        // Retiring the raw suffix cannot attach an old pending token to
        // the synthetic footer, even when its slot was a raw row.
        range.rows = 105;
        measurements.set_range(Some(range));
        same_storage &= measurements.readiness.as_ptr() == storage;
        assert!(measurements.readiness[105].is_ready());
        assert!(same_storage, "paging reuses the resident observation buffer");
    }

    #[::core::prelude::v1::test]
    fn growing_a_resident_tail_keeps_raw_observations_not_the_previous_footer() {
        use crate::ui::layout_readiness::{Token, observe, track};

        let old = HistoryRange {
            start: 50,
            rows: 2,
            total: 52,
        };
        let mut measurements = Measurements::default();
        measurements.set_range(Some(old));
        measurements.readiness.reserve(8);
        measurements.pending.reserve(8);
        measurements.fraction_ready.reserve(8);
        let raw = Token::default();
        let footer = Token::default();
        measurements.readiness[0] = observe(Default::default(), || track(&raw)).1;
        measurements.readiness[2] = observe(Default::default(), || track(&footer)).1;
        let raw_storage = measurements.readiness.as_ptr();
        let pending_storage = measurements.pending.as_ptr();
        let fraction_storage = measurements.fraction_ready.as_ptr();
        let old_epoch = measurements.epoch;
        measurements.fraction_ready[0] = true;
        measurements.record(old, old_epoch, 0, px(42.));

        let next = HistoryRange {
            rows: 3,
            total: 53,
            ..old
        };
        measurements.set_range(Some(next));
        assert_eq!(measurements.readiness.as_ptr(), raw_storage);
        assert_eq!(measurements.pending.as_ptr(), pending_storage);
        assert_eq!(measurements.fraction_ready.as_ptr(), fraction_storage);
        assert!(!measurements.readiness[0].is_ready());
        assert!(measurements.readiness[2].is_ready());
        assert!(measurements.readiness[3].is_ready());
        assert!(!measurements.fraction_ready(0));
        measurements.record(next, old_epoch, 0, px(999.));
        assert!(measurements.drain().next().is_none());
        raw.set_ready(true);
        assert!(measurements.readiness[0].is_ready());
    }

    #[::core::prelude::v1::test]
    fn hidden_live_edits_expire_document_facts_without_revoking_archive_observations() {
        let bar = super::super::HistoryScrollbar::new(
            ListState::new(3, ListAlignment::Top, px(400.)),
            px(0.),
        );
        let archive = HistoryRange {
            start: 30,
            rows: 2,
            total: 100,
        };
        let tail = HistoryRange {
            start: 98,
            ..archive
        };
        let measured_page = |range| {
            bar.set_range(Some(range), false);
            {
                let mut observations = bar.measurements.borrow_mut();
                let epoch = observations.epoch;
                for index in 0..range.rows {
                    observations.fraction_ready[index] = true;
                    observations.record(range, epoch, index, px(32.));
                }
            }
            bar.did_layout();
        };
        measured_page(tail);
        measured_page(archive);
        let before = bar.geometry.borrow().facts_revision();
        let callback = bar.measurements.borrow().epoch;

        assert!(bar.invalidate_history_rows(98..usize::MAX));
        assert!(!bar.invalidate_history_rows(98..usize::MAX));
        assert_eq!(bar.native_height(archive.start), Some(px(32.)));
        {
            let mut observations = bar.measurements.borrow_mut();
            observations.record(archive, callback, 0, px(34.));
        }
        bar.did_layout();
        assert!(bar.geometry.borrow().facts_revision() > before);
        assert_eq!(bar.native_height(archive.start), Some(px(34.)));

        // An interval including the final resident row (the live boundary
        // predecessor) is not remote. Fence its old callback and seek height.
        assert!(bar.invalidate_history_rows(31..usize::MAX));
        let mut observations = bar.measurements.borrow_mut();
        observations.record(archive, callback, 1, px(999.));
        assert!(observations.drain().next().is_none());
        drop(observations);
        assert_eq!(bar.native_height(31), None);

        // A page can be selected before its geometry mounts.
        bar.set_range(
            Some(HistoryRange {
                start: 50,
                ..archive
            }),
            true,
        );
        let callback = bar.measurements.borrow().epoch;
        assert!(bar.invalidate_history_rows(98..usize::MAX));
        assert_ne!(bar.measurements.borrow().epoch, callback);
    }

    #[::core::prelude::v1::test]
    fn measurements_are_deduplicated_and_stale_layouts_cannot_publish() {
        let range = HistoryRange {
            start: 50,
            rows: 3,
            total: 100,
        };
        let mut measurements = Measurements::default();
        measurements.set_range(Some(range));
        let epoch = measurements.epoch;
        measurements.record(range, epoch, 0, px(20.));
        measurements.record(range, epoch, 0, px(24.));
        measurements.record(range, epoch, 1, px(0.));
        measurements.invalidate(0..1);
        measurements.record(range, epoch, 0, px(999.));
        assert_eq!(
            measurements.drain().collect::<Vec<_>>(),
            vec![(1, px(0.), false)]
        );
        measurements.set_range(Some(HistoryRange { start: 60, ..range }));
        measurements.record(range, epoch, 2, px(999.));
        assert!(measurements.drain().next().is_none());
        assert_eq!(measurements.pending.len(), range.rows + 1);
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::*;
    use crate::ui::layout_readiness::{Token, track};

    struct Pending(Token);
    impl Render for Pending {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            track(&self.0);
            div().w(px(320.)).h(px(1042.))
        }
    }

    #[::core::prelude::v1::test]
    fn a_partial_window_footer_is_not_published_as_a_changed_document_height() {
        let mut app = ::gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let range = HistoryRange {
            start: 150,
            rows: 50,
            total: 245,
        };
        let measurements = Rc::new(RefCell::new(Measurements::default()));
        measurements.borrow_mut().set_range(Some(range));
        let geometry = Rc::new(RefCell::new(Geometry::default()));
        // Both a clipped row and a ready row use their natural height.
        // Keeping the map borrowed catches any eager placeholder lookup.
        let _guard = geometry.borrow_mut();
        let paint = |cx: &mut ::gpui::VisualTestContext, complete| {
            cx.draw(point(px(0.), px(0.)), size(px(320.), px(700.)), |_, _| {
                MeasuredRow::new(
                    div().h(px(52.)).into_any_element(),
                    Rc::new(Cell::new(px(320.))),
                    measurements.clone(),
                    range,
                    49,
                    geometry.clone(),
                    complete,
                )
            })
            .0
        };
        assert!(!paint(cx, false));
        assert_eq!(
            measurements.borrow_mut().drain().collect::<Vec<_>>(),
            vec![(49, px(52.), false)]
        );
        assert!(!paint(cx, true));
        assert_eq!(
            measurements.borrow_mut().drain().collect::<Vec<_>>(),
            vec![(49, px(52.), true)]
        );
    }

    #[::core::prelude::v1::test]
    fn paging_preserves_only_the_readiness_of_overlapping_raw_rows() {
        let mut measurements = Measurements::default();
        measurements.set_range(Some(HistoryRange {
            start: 20,
            rows: 2,
            total: 100,
        }));
        let token = Token::default();
        measurements.readiness[1] =
            crate::ui::layout_readiness::observe(Default::default(), || track(&token)).1;
        measurements.set_range(Some(HistoryRange {
            start: 21,
            rows: 2,
            total: 100,
        }));
        assert!(!measurements.readiness[0].is_ready());
        assert!(measurements.readiness[1].is_ready());
        measurements.invalidate(0..1);
        assert!(!measurements.readiness[0].is_ready());
        measurements.set_range(Some(HistoryRange {
            start: 80,
            rows: 2,
            total: 100,
        }));
        assert!(measurements.readiness.iter().all(|row| row.is_ready()));
    }

    #[::core::prelude::v1::test]
    fn remounted_and_retained_pending_content_keeps_its_placeholder_without_publishing_a_fact() {
        let mut app = ::gpui::TestAppContext::single();
        let cx = app.add_empty_window();
        let range = HistoryRange {
            start: 20,
            rows: 1,
            total: 21,
        };
        let measurements = Rc::new(RefCell::new(Measurements::default()));
        measurements.borrow_mut().set_range(Some(range));
        let width = Rc::new(Cell::new(px(320.)));
        let token = Token::default();
        let view = cx.update(|_, cx| cx.new(|_| Pending(token.clone())));
        let geometry = Rc::new(RefCell::new(Geometry::default()));
        geometry.borrow_mut().refresh(
            &ListState::new(range.rows + 1, ListAlignment::Top, px(0.)),
            range,
            px(0.),
            px(0.),
            [(0, px(437.))].into_iter(),
        );
        let make = |child| {
            MeasuredRow::new(
                child,
                width.clone(),
                measurements.clone(),
                range,
                0,
                geometry.clone(),
                true,
            )
        };
        let (held, ()) = cx.draw(point(px(0.), px(0.)), size(px(320.), px(1200.)), |_, _| {
            make(view.into_any_element())
        });
        assert!(held);
        assert_eq!(
            measurements.borrow_mut().drain().collect::<Vec<_>>(),
            vec![(0, px(437.), false)]
        );
        // The retained subtree can skip Render entirely. Its previous owner's
        // token must still prevent this temporary height from being committed.
        let (held, ()) = cx.draw(point(px(0.), px(0.)), size(px(320.), px(1200.)), |_, _| {
            make(div().h(px(809.)).into_any_element())
        });
        assert!(held);
        assert_eq!(
            measurements.borrow_mut().drain().collect::<Vec<_>>(),
            vec![(0, px(437.), false)]
        );
        token.set_ready(true);
        let (held, ()) = cx.draw(point(px(0.), px(0.)), size(px(320.), px(1200.)), |_, _| {
            make(div().h(px(437.)).into_any_element())
        });
        assert!(!held);
        assert_eq!(
            measurements.borrow_mut().drain().collect::<Vec<_>>(),
            vec![(0, px(437.), true)]
        );
    }
}
