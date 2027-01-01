//! The chat's virtual list with its own tail following.
//!
//! gpui's `FollowMode::Tail` snaps to the end on every layout. Here the list
//! stays in normal mode and the scroller glides toward the end itself, so a
//! streaming answer scrolls smoothly and following can be switched off.
//!
//! Following stops when the user moves up (the offset drops while content
//! remains below) and resumes once the view reaches the end again.
//!
//! Disclosures keep the reader's top row until the real end of the document
//! enters the viewport. A collapse from below a tall result can instead hold
//! the next row in place and fill upwards from that boundary.

use std::ops::Range;
use std::time::{Duration, Instant};

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::HISTORY_PAGE_ROWS as PAGE_ROWS;

use super::row_layout::{Direction, HistoryRange, RowContext, ScrollTarget};
use crate::ui::floor::TailFloor;
use crate::ui::kit::SelectionCopyMenu as _;
use crate::ui::motion;
use crate::ui::wheel::{fades, middle::Owner as _};

#[path = "scroller/footer.rs"]
mod footer;
#[path = "scroller/jump.rs"]
mod jump;
#[path = "scroller/middle.rs"]
mod middle;
#[path = "scroller/scrollbar.rs"]
mod scrollbar;
#[path = "scroller/wheel.rs"]
mod wheel;
pub(super) use footer::FooterState;
use middle::MiddleScroll;
pub(super) use scrollbar::HeightCacheKey;
pub(super) use scrollbar::HistoryScrollbar;
#[cfg(debug_assertions)]
use scrollbar::scroll_trace;
use sha2::{Digest, Sha256};
use wheel::WheelScroll;

const OVERDRAW: Pixels = px(400.);
/// Time constant of the glide: the remaining distance shrinks by ~63% per τ.
const GLIDE_SECONDS: f32 = 0.08;
/// Distances longer than this many viewports jump instead of gliding.
const JUMP_VIEWPORTS: f32 = 2.;
const SETTLED: Pixels = px(0.5);
const EDGE: Pixels = px(8.);
const STARTUP_FILL_PAGES: u8 = 4;
/// Allow the final disclosure layout to replace provisional row heights.
const HOLD_TAIL: Duration = Duration::from_millis(50);

pub(super) fn height_hash(value: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(value.as_ref()).into()
}

pub(super) fn invalidate_height_cache() {
    scrollbar::invalidate_height_cache();
}

pub(super) struct ChatScroller {
    list: ListState,
    scrollbar: HistoryScrollbar,
    following: bool,
    /// Wheel or middle-button direction. Explicit seeks load their own pages.
    scroll_direction: Option<Direction>,
    autoscroll: bool,
    /// Offset seen on the previous frame, to tell the user's scrolling apart.
    last_offset: Option<Pixels>,
    /// The corresponding item anchor. Heights above it can change the pixel
    /// offset without the reader scrolling; valid while `last_offset` is set.
    last_logical_offset: Option<ListOffset>,
    last_frame: Option<Instant>,
    frame_step_window: Option<WindowId>,
    selection_owner: Option<WeakEntity<FocusHandle>>,
    /// Content changed since the last frame; the new size is known only after
    /// the next layout.
    dirty: bool,
    /// Size of the viewport on the last layout.
    size: Option<gpui_kit::Size<Pixels>>,
    /// Which row identities the gutter was built against. Wheel/layout
    /// notifications leave this unchanged.
    turn_revision: u64,
    hold: Option<Hold>,
    tail: TailFloor,
    wheel: WheelScroll,
    middle: MiddleScroll,
    history_edges: (bool, bool),
    pub(super) history_probe: super::history_probe::Probe,
    /// Extra raw rows in clipped tool runs at either edge. Prefetch only.
    clipped_run_excess: (usize, usize),
    startup_fill: StartupFill,
    archived: bool,
    unseen_live_edit: bool,
    renderer_generation: u64,
    height_key: Option<HeightCacheKey>,
    height_load: Option<Task<()>>,
    height_resize: Option<(Instant, Task<()>)>,
    height_metrics: Option<[u8; 32]>,
    #[cfg(test)]
    height_requests: Option<Vec<HeightCacheKey>>,
    footer: FooterState,
    footer_height: Pixels,
    queue_handoff: Option<(Pixels, Task<()>)>,
    reading_gap: Pixels,
    footer_viewport: Bounds<Pixels>,
    show_jump: bool,
    jump: Option<Entity<jump::JumpButton>>,
}

pub(super) enum HistoryEdge {
    Page(Direction),
    StartupFill,
}
impl EventEmitter<HistoryEdge> for ChatScroller {}
pub(super) struct LatestRequested;
impl EventEmitter<LatestRequested> for ChatScroller {}
pub(super) struct HistorySeek(pub ScrollTarget);
impl EventEmitter<HistorySeek> for ChatScroller {}
pub(super) struct HistorySeekCanceled;
impl EventEmitter<HistorySeekCanceled> for ChatScroller {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupFill {
    Waiting,
    Measure(u8),
    Loading(u8),
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameStep {
    Idle,
    Scroll,
    Layout,
}

/// Keep the reading anchor during a disclosure and its final layout.
enum Hold {
    Rows {
        rows: Range<usize>,
        /// Height above the row following a bottom-edge collapse.
        below: Option<Pixels>,
        // Instant changes reserve the anchor only until the next layout.
        until: Option<Instant>,
    },
}

fn newer_edge(start: usize, threshold: usize, mut row_visible: impl FnMut(usize) -> bool) -> bool {
    if start.saturating_add(1) >= threshold {
        // The reader always protects at least its first resident row.
        return true;
    }

    // A missing or clipped last required row rules out the entire prefix.
    // When it fits, earlier rows can still be missing after remeasurement.
    let last = threshold - 1;
    row_visible(last) && (start..last).all(row_visible)
}

/// Fractions clipped off the first and last measured rows. Keep these with
/// the range so the ruler and its highlight use the same list layout.
#[derive(Default)]
pub(super) struct TimelineViewport {
    pub rows: Range<usize>,
    pub clipped_top: f32,
    pub clipped_bottom: f32,
}

fn measured_timeline_viewport(
    rows: Range<usize>,
    viewport: Bounds<Pixels>,
    mut bounds_for_row: impl FnMut(usize) -> Option<Bounds<Pixels>>,
) -> TimelineViewport {
    let mut visible = TimelineViewport::default();
    if viewport.size.height <= EDGE * 2. {
        return visible;
    }
    for row in rows {
        let Some(bounds) = bounds_for_row(row) else {
            break;
        };
        // Native list bounds omit the padding its prepaint adds.
        let top = bounds.top() + EDGE;
        let bottom = bounds.bottom() + EDGE;
        if top >= viewport.bottom() {
            break;
        }
        if bounds.size.height > px(0.) && bottom > viewport.top() {
            if visible.rows.is_empty() {
                visible.rows.start = row;
                visible.clipped_top = (viewport.top() - top).max(px(0.)) / bounds.size.height;
            }
            visible.rows.end = row + 1;
            if bottom >= viewport.bottom() {
                visible.clipped_bottom = (bottom - viewport.bottom()) / bounds.size.height;
                break;
            }
        }
    }
    visible
}

impl ChatScroller {
    pub(super) fn exclude_document_disk(&self, rows: Range<usize>, total: usize) {
        self.scrollbar.exclude_document_disk(rows, total);
    }

    #[cfg(test)]
    pub(super) fn test_list_state(&self) -> ListState {
        self.list.clone()
    }

    pub(super) fn scrollbar_handle(&self) -> HistoryScrollbar {
        self.scrollbar.clone()
    }

    pub(super) fn new(autoscroll: bool) -> Self {
        // A permanent empty final row owns retained room. Large bottom
        // padding cannot do this: gpui skips row prepaint if the padding
        // itself fills the viewport.
        let list = ListState::new(1, ListAlignment::Top, OVERDRAW);
        let scrollbar = HistoryScrollbar::new(list.clone(), EDGE * 2.);
        Self {
            list,
            scrollbar,
            following: true,
            scroll_direction: None,
            autoscroll,
            last_offset: None,
            last_logical_offset: None,
            last_frame: None,
            frame_step_window: None,
            selection_owner: None,
            dirty: false,
            size: None,
            turn_revision: 0,
            hold: None,
            tail: TailFloor::default(),
            wheel: WheelScroll::default(),
            middle: MiddleScroll::default(),
            history_edges: (false, false),
            history_probe: Default::default(),
            clipped_run_excess: (0, 0),
            startup_fill: StartupFill::Waiting,
            archived: false,
            unseen_live_edit: false,
            renderer_generation: 0,
            height_key: None,
            height_load: None,
            height_resize: None,
            height_metrics: None,
            #[cfg(test)]
            height_requests: None,
            footer: FooterState::default(),
            footer_height: px(0.),
            queue_handoff: None,
            reading_gap: px(0.),
            footer_viewport: Bounds::default(),
            show_jump: false,
            jump: None,
        }
    }

    pub(super) fn bind_height_cache(
        &mut self,
        key: Option<HeightCacheKey>,
        cx: &mut Context<Self>,
    ) {
        if self.height_key == key {
            return;
        }
        self.height_load = None;
        self.height_key = key;
        self.refresh_height_binding(cx);
    }

    fn refresh_height_binding(&mut self, cx: &mut Context<Self>) {
        if self.height_key.is_none() {
            self.height_load = None;
            self.height_resize = None;
            self.scrollbar.unbind_height_cache();
            return;
        }
        if self.size.is_none_or(|size| size.width <= px(0.)) {
            return;
        }
        // Font and renderer preferences follow the rendering window. Capture
        // them here so the resize timer can load from the app context later.
        self.height_metrics
            .get_or_insert_with(|| super::height_layout_fingerprint(cx));
        if self.height_resize.is_none() {
            self.load_height_cache(cx);
        }
    }

    fn load_height_cache(&mut self, cx: &mut Context<Self>) {
        let (Some(mut key), Some(metrics), Some(size)) = (
            self.height_key.clone(),
            self.height_metrics,
            self.size.filter(|size| size.width > px(0.)),
        ) else {
            return;
        };
        let mut hash = Sha256::new();
        hash.update(metrics);
        hash.update(f32::from(size.width).to_bits().to_le_bytes());
        key.layout = hash.finalize().into();
        #[cfg(test)]
        if let Some(requests) = self.height_requests.as_mut() {
            requests.push(key);
            return;
        }
        HistoryScrollbar::init_height_cache(cx);
        let Some(receiver) = self.scrollbar.bind_height_cache(key) else {
            return;
        };
        self.height_load = Some(cx.spawn(async move |this, cx| {
            let Ok(Some(snapshot)) = receiver.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.scrollbar.import_height_cache(snapshot) {
                    cx.notify();
                }
            });
        }));
    }

    /// Keep measuring resident rows at each width, but use a durable cache
    /// key only after the resize settles. Reuse one timer across the gesture.
    fn defer_height_binding(&mut self, cx: &mut Context<Self>) {
        self.height_load = None;
        self.scrollbar.unbind_height_cache();
        if self.height_key.is_none() {
            return;
        }
        let deadline = cx.background_executor().now() + motion::FAST;
        if let Some((settle_at, _)) = self.height_resize.as_mut() {
            *settle_at = deadline;
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            let mut delay = motion::FAST;
            loop {
                cx.background_executor().timer(delay).await;
                let Ok(Some(remaining)) = this.update(cx, |this, cx| {
                    let (settle_at, _) = this.height_resize.as_ref()?;
                    let remaining =
                        settle_at.saturating_duration_since(cx.background_executor().now());
                    if !remaining.is_zero() {
                        return Some(remaining);
                    }
                    this.height_resize = None;
                    this.load_height_cache(cx);
                    None
                }) else {
                    break;
                };
                delay = remaining;
            }
        });
        self.height_resize = Some((deadline, task));
    }

    pub(super) fn set_autoscroll(&mut self, autoscroll: bool, cx: &mut Context<Self>) {
        if self.autoscroll == autoscroll {
            return;
        }
        self.startup_fill = StartupFill::Done;
        self.autoscroll = autoscroll;
        self.scroll_direction = None;
        self.following = autoscroll && self.tail.height() <= SETTLED && self.gap(None) <= SETTLED;
        cx.notify();
    }

    /// Collect wheel movement after nested scrollers have handled their input.
    /// The frame step applies it and checks whether the user reached a history edge.
    fn user_scroll(&mut self, delta: Point<Pixels>) -> Option<bool> {
        self.queue_scroll(delta, true)
    }

    fn held_scroll(&mut self, delta: Point<Pixels>) -> Option<bool> {
        self.queue_scroll(delta, false)
    }

    fn queue_scroll(&mut self, delta: Point<Pixels>, retry_edge: bool) -> Option<bool> {
        if delta.y == px(0.) || delta.x.abs() > delta.y.abs() {
            return None;
        }
        self.startup_fill = StartupFill::Done;
        #[cfg(debug_assertions)]
        scroll_trace::record(
            || serde_json::json!({"phase":"wheel", "delta":f32::from(delta.y), "top":format!("{:?}",self.list.logical_scroll_top())}),
        );
        let canceled_seek = self.scrollbar.cancel_target();
        self.wheel.push(delta.y);
        // Deltas arriving before the first frame can partially cancel.
        // The page request must follow the net distance, including when
        // the final event in the batch points away from the loaded edge.
        let older = self.wheel.pending() < px(0.);
        self.history_probe.wheel(older);
        let direction = Some(if older {
            Direction::Older
        } else {
            Direction::Newer
        });
        // A new gesture can retry a failed page. A held velocity sample is
        // not a fresh gesture; keep the latch unless the reader reverses.
        if retry_edge || direction != self.scroll_direction {
            self.history_edges = (false, false);
        }
        self.scroll_direction = direction;
        // An explicit gesture takes over from a disclosure's stationary
        // anchor. Scrolling down ends at content, not retained empty room.
        self.hold = None;
        if older {
            self.following = false;
        } else {
            self.clear_tail();
        }
        Some(canceled_seek)
    }

    pub(super) fn splice(&mut self, range: Range<usize>, count: usize, cx: &mut Context<Self>) {
        let total = self.row_count();
        if range.start > range.end || range.end > total {
            return;
        }
        // A loaded or reloaded thread opens at its end: the list would show
        // the top, and with rows above still unmeasured the glide would crawl
        // through the whole history.
        let whole = range.start == 0 && range.end == total;
        if whole || (range.end == total && count > 0) {
            self.finish_queue_handoff();
        }
        if whole {
            self.hold = None;
            self.clear_tail();
            self.scrollbar.invalidate(0..total);
        }
        let edge = range.start == 0 || range.end == total;
        let prepend = range.end == 0 && count > 0;
        let trim_tail = range.end == total && count == 0;
        let start = range.start;
        self.history_probe.clear_rows();
        if let Some(Hold::Rows { rows, below, .. }) = &mut self.hold
            && start < rows.end
        {
            // A saved position is not an identity across page splices.
            *below = None;
        }
        self.list.splice(range, count);
        self.turn_revision = self.turn_revision.wrapping_add(1);
        self.history_edges = (false, false);
        self.clipped_run_excess = (0, 0);
        self.last_offset = None;
        if whole && self.following {
            self.list.scroll_to_end();
            self.last_offset = None;
        }
        if whole {
            self.wheel.clear();
        } else if !edge {
            self.wheel.invalidate();
        } else if self.wheel.layout_ready() {
            // A held button supplies its next delta on the frame callback,
            // so an empty queue here does not imply the reader has stopped.
            let layout = match self.wheel.layout.get() {
                // The same page update can evict the far end immediately.
                wheel::Layout::Prepended(anchor) if trim_tail && anchor < start => {
                    wheel::Layout::Prepended(anchor)
                }
                _ if prepend => wheel::Layout::Prepended(self.list.logical_scroll_top().item_ix),
                _ => wheel::Layout::Spliced,
            };
            self.wheel.layout.set(layout);
        }
        self.changed(cx);
    }

    /// After a splice the retained native rows already have their new
    /// indices, while the scrollbar is still bound to the prior history page.
    pub(super) fn remeasure_splice_rows(&mut self, rows: Range<usize>) {
        if rows.end <= self.row_count() {
            self.list.remeasure_items(rows);
        }
    }

    pub(super) fn set_archived(&mut self, archived: bool, cx: &mut Context<Self>) {
        if archived != self.archived {
            self.archived = archived;
            if archived {
                self.startup_fill = StartupFill::Done;
                self.following = false;
            } else {
                self.list.remeasure();
                self.scrollbar.invalidate(0..self.row_count());
            }
            self.last_offset = None;
            cx.notify();
        }
    }

    pub(super) fn reading_paused(&self) -> bool {
        !self.following
    }

    /// A snapshot can replace two provisional rows on either side of an
    /// unchanged reply. The native splice then removes the reply too, so the
    /// list alone cannot retain the reader's offset within that reply.
    pub(super) fn snapshot_anchor(
        &self,
        entries: &[crate::transcript::Entry],
    ) -> Option<(u64, Pixels)> {
        if self.following
            || self.hold.is_some()
            || self.list.is_scrollbar_dragging()
            || self.scrollbar.pending_target().is_some()
        {
            return None;
        }
        let top = self.list.logical_scroll_top();
        Some((entries.get(top.item_ix)?.key, top.offset_in_item))
    }

    /// Restore only a lost anchor. Ordinary prefix trims already move it to
    /// the right index. This is not a jump: leave queued wheel input alone.
    pub(super) fn restore_snapshot_anchor(&self, top: ListOffset) {
        if self.list.logical_scroll_top() != top && top.item_ix < self.row_count() {
            self.list.scroll_to(top);
        }
    }

    /// Geometry relative to the current native anchor, including retained rows.
    /// Unlike a scrollbar coordinate, this does not estimate unseen heights.
    pub(super) fn row_bounds(&self, row: usize) -> Option<Bounds<Pixels>> {
        self.list.bounds_for_item(row)
    }

    pub(super) fn visible_rows(&self) -> Range<usize> {
        let count = self.row_count();
        self.list
            .with_item_bounds(|start, viewport, bounds_for_row| {
                let start = start.min(count);
                let bottom = viewport.bottom();
                let mut end = start;
                while end < count {
                    let Some(bounds) = bounds_for_row(end) else {
                        break;
                    };
                    if bounds.top() >= bottom {
                        break;
                    }
                    end += 1;
                }
                start..end.max(start.saturating_add(1)).min(count)
            })
    }

    /// A parked chat keeps its measured viewport. An incomplete layout cannot
    /// tell us which reply bodies are safe to release.
    pub(super) fn parked_reply_viewport(&self) -> Option<Range<usize>> {
        let count = self.row_count();
        self.list
            .with_item_bounds(|start, viewport, bounds_for_row| {
                if viewport.size.height <= px(0.) || start >= count {
                    return None;
                }
                for row in start..count {
                    let bounds = bounds_for_row(row)?;
                    if bounds.bottom() >= viewport.bottom() {
                        return Some(start..row + 1);
                    }
                }
                Some(start..count)
            })
    }

    pub(super) fn timeline_position(&self) -> (Option<Pixels>, u64) {
        (self.size.map(|size| size.height), self.turn_revision)
    }

    pub(super) fn timeline_rows(&self) -> Range<usize> {
        self.timeline_viewport().rows
    }

    pub(super) fn timeline_viewport(&self) -> TimelineViewport {
        let end = self.row_count();
        self.list
            .with_item_bounds(|start, viewport, bounds_for_row| {
                measured_timeline_viewport(start.min(end)..end, viewport, bounds_for_row)
            })
    }

    pub(super) fn moving_toward(&self, direction: Direction) -> bool {
        if let Some((_, arrow)) = self.middle.marker() {
            return matches!(
                (direction, arrow),
                (Direction::Older, middle::Arrow::Up) | (Direction::Newer, middle::Arrow::Down)
            );
        }
        match direction {
            Direction::Older => self.wheel.pending() < px(0.),
            Direction::Newer => self.wheel.pending() > px(0.),
        }
    }

    /// A hidden tab no longer receives the button release. A fast wheel
    /// burst can also have unspent travel, including at an unloaded page.
    /// Keep the last displayed position when the reader comes back.
    pub(super) fn on_hidden(state: &Entity<Self>, cx: &mut App) {
        let current = state.read(cx);
        current.history_probe.reset();
        if current.middle.origin().is_some() || current.wheel.pending() != px(0.) {
            state.update(cx, |scroller, cx| {
                scroller.frame_step_window = None;
                if !scroller.stop_middle(cx) {
                    scroller.wheel.discard_pending();
                }
            });
        }
    }

    fn page_edges(&self) -> (bool, bool) {
        const PREFETCH_ROWS: usize = 8;
        // Folded rows can put both document edges in one viewport. Only
        // browse in the chosen direction, so a trim cannot reload itself.
        // A resident-only scrollbar still delegates directly to ListState.
        let document = self.scrollbar.has_document_range();
        let check_newer = self.archived
            && (self.scroll_direction == Some(Direction::Newer)
                || !document && self.scroll_direction.is_none());
        if self.following && !check_newer {
            return (false, false);
        }

        // This runs after the wheel step. A steady stream of events
        // can use all its pixels on every frame and leave no backlog.
        // Give the next page up to one page of lead while moving.
        let pending = self.wheel.pending();
        let step = self.wheel.last_step.abs();
        let more = document
            && if check_newer {
                !self.scrollbar.document_tail_loaded()
            } else {
                self.scrollbar.document_start() > 0
            };
        let check_older = if document {
            more && self.scroll_direction == Some(Direction::Older)
        } else {
            // Opaque Codex histories can expose both edges at once. A
            // downward gesture must not fetch the older page first.
            self.scroll_direction != Some(Direction::Newer)
        };
        let prefetch = if more && (pending.abs() >= OVERDRAW || step >= OVERDRAW / 2.) {
            PAGE_ROWS
        } else if more && step >= OVERDRAW / 4. {
            PAGE_ROWS / 2
        } else {
            PREFETCH_ROWS
        };
        // A folded run can hide a whole page inside one overdraw. Use room
        // measured *before* movement: the provisional offset after a full
        // step can already read zero while older rows remain unmeasured.
        let near_edge = more && self.wheel.last_room.is_some_and(|room| room < OVERDRAW);
        let at_head = near_edge && (pending < px(0.) || self.wheel.last_step < px(0.));
        let at_tail = near_edge && (pending > px(0.) || self.wheel.last_step > px(0.));
        // A single header can span more than a page of raw rows. Ask for
        // context before entering it, while the reader is still moving.
        let (leading, trailing) = if more && (step > px(0.) || pending != px(0.)) {
            self.clipped_run_excess
        } else {
            (0, 0)
        };
        let count = self.row_count();
        self.list
            .with_item_bounds(|start, viewport, bounds_for_row| {
                let start = start.min(count);
                // One fast wheel step used to prefetch the entire live page,
                // then drop that archive as soon as the user reversed. Keep
                // short trips within the measured tail local. A held gesture,
                // a folded head or a longer queue still gets the full lead.
                let short_trip = !self.archived
                    && prefetch == PAGE_ROWS
                    && start >= PAGE_ROWS / 2
                    && leading == 0
                    && self.middle.origin().is_none()
                    && bounds_for_row(count).is_some_and(|tail| {
                        let travel = tail.bottom() - viewport.bottom() + EDGE * 2. + pending.abs();
                        // Slow frames can batch several wheel ticks. Count
                        // their pixels in the trip, even when the queue
                        // needs two frames, up to a full overdraw of lead.
                        travel <= OVERDRAW * 2.
                            || (count - start <= PREFETCH_ROWS
                                && pending.abs() < OVERDRAW
                                && travel <= viewport.size.height + OVERDRAW)
                    });
                let older = !self.following
                    && check_older
                    && (at_head || (!short_trip && start.saturating_sub(leading) < prefetch));
                let threshold = count.saturating_sub(trailing).saturating_sub(prefetch);
                // An unmeasured suffix has only an estimated gap.
                let newer = check_newer
                    && ((at_tail && bounds_for_row(count).is_some()) || {
                        let bottom = viewport.bottom();
                        newer_edge(start, threshold, |row| {
                            bounds_for_row(row).is_some_and(|bounds| bounds.top() < bottom)
                        })
                    });
                (older, newer)
            })
    }

    /// A fragment of a longer chat grows upwards as older pages arrive.
    /// The blank space isn't a row: it must not enter the height cache.
    pub(super) fn align_short_tail(&self, clipped: bool, cx: &mut Context<Self>) {
        if self.list.set_align_short_content_to_end(clipped) {
            cx.notify();
        }
    }

    pub(super) fn set_history_range(
        &mut self,
        range: Option<HistoryRange>,
        seeking: bool,
        unseen_live_edit: bool,
        cx: &mut Context<Self>,
    ) {
        let edit_changed =
            std::mem::replace(&mut self.unseen_live_edit, unseen_live_edit) != unseen_live_edit;
        if self.scrollbar.set_range(range, seeking) || edit_changed {
            cx.notify();
        }
    }

    pub(super) fn rebase_history(&mut self, keep_prefix: Option<usize>, cx: &mut Context<Self>) {
        if self.scrollbar.rebase_history(keep_prefix) {
            cx.emit(HistorySeekCanceled);
        }
        cx.notify();
    }

    pub(super) fn invalidate_history_rows(&mut self, rows: Range<usize>, cx: &mut Context<Self>) {
        if self.scrollbar.invalidate_history_rows(rows) {
            cx.notify();
        }
    }

    pub(super) fn scroll_to_history(&mut self, target: ScrollTarget, cx: &mut Context<Self>) {
        self.prepare_jump(cx);
        self.scrollbar.scroll_to(target);
        // Resident positions also supersede any older page request.
        cx.emit(HistorySeek(target));
        self.changed(cx);
    }

    pub(super) fn jump_to_loaded_row(
        &mut self,
        row: usize,
        ordinal: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if row >= self.row_count() {
            return;
        }
        if let Some(row) = ordinal.filter(|_| self.scrollbar.has_document_range()) {
            self.scroll_to_history(ScrollTarget { row, fraction: 0. }, cx);
            return;
        }
        self.prepare_jump(cx);
        self.list.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
        self.changed(cx);
    }

    fn prepare_jump(&mut self, cx: &mut Context<Self>) {
        self.history_probe.reset();
        self.startup_fill = StartupFill::Done;
        self.stop_middle(cx);
        self.following = false;
        self.scroll_direction = None;
        self.hold = None;
        self.clear_tail();
        self.last_offset = None;
        self.wheel.clear();
    }

    pub(super) fn history_ready(&mut self, cx: &mut Context<Self>) {
        self.history_edges = (false, false);
        cx.notify();
    }

    pub(super) fn start_tail_fill(&mut self, can_fill: bool, cx: &mut Context<Self>) {
        // A fresh baseline invalidates an in-flight page. It can also evict
        // earlier pages that filled a viewport of folded calls. Re-measure
        // after every such replacement, never while a reader owns the anchor.
        let initial = self.startup_fill == StartupFill::Waiting;
        let eligible = (initial || self.following)
            && !self.archived
            && !self.list.is_scrollbar_dragging()
            && self.middle.origin().is_none()
            && self.hold.is_none()
            && self.tail.height() <= SETTLED;
        if !can_fill || !eligible {
            self.startup_fill = StartupFill::Done;
            return;
        }
        self.startup_fill = StartupFill::Measure(STARTUP_FILL_PAGES);
        if initial {
            self.list.scroll_to_end();
        }
        self.changed(cx);
    }

    fn startup_tail_underfilled(&self) -> bool {
        let top = self.list.logical_scroll_top();
        !self.list.is_scrollbar_dragging()
            && self.hold.is_none()
            && self.tail.height() <= SETTLED
            && top.item_ix == 0
            && top.offset_in_item <= SETTLED
            // A clipped tail can already touch the bottom while the room
            // above its first row still needs an earlier page.
            && self.list.with_item_bounds(|_, viewport, bounds| {
                let (Some(first), Some(footer)) = (bounds(0), bounds(self.row_count())) else {
                    return false;
                };
                footer.bottom() - first.top() + EDGE * 4. < viewport.size.height
            })
    }

    fn measure_startup_tail(&mut self, cx: &mut Context<Self>) {
        let StartupFill::Measure(left) = self.startup_fill else {
            return;
        };
        if self.startup_tail_underfilled() {
            self.startup_fill = StartupFill::Loading(left - 1);
            cx.emit(HistoryEdge::StartupFill);
        } else {
            self.startup_fill = StartupFill::Done;
        }
    }

    pub(super) fn accepting_tail_fill(&self) -> bool {
        matches!(self.startup_fill, StartupFill::Loading(_)) && self.startup_tail_underfilled()
    }

    /// Wheel input cancels automatic filling, but the reader can be waiting
    /// for exactly the older page that is already on its way.
    pub(super) fn browsing_older_tail(&self) -> bool {
        self.startup_fill == StartupFill::Done
            && !self.archived
            && self.scroll_direction == Some(Direction::Older)
            && self.hold.is_none()
            && !self.list.is_scrollbar_dragging()
            && self.page_edges().0
    }

    pub(super) fn finish_tail_fill(
        &mut self,
        applied: bool,
        can_fill: bool,
        cx: &mut Context<Self>,
    ) {
        self.startup_fill = match self.startup_fill {
            StartupFill::Loading(left) if applied && can_fill && left > 0 => {
                StartupFill::Measure(left)
            }
            _ => StartupFill::Done,
        };
        if applied {
            // Prepending keeps the prior anchor. Open at the natural end of
            // the now measured window, preserving the following preference.
            self.list.scroll_to_end();
            self.last_offset = None;
            self.changed(cx);
        }
        // An explicit wheel edge may have fired while the request gate was
        // occupied. Let the next frame handle it as ordinary archive paging.
        self.history_ready(cx);
    }

    /// A server baseline cancels the matching request even when its identical
    /// revision leaves the resident geometry intact. Do not keep animating an
    /// unresolved fraction after its context loader has been discarded.
    pub(super) fn history_cancelled(&mut self, cx: &mut Context<Self>) {
        // A cursorless replacement cannot restart or finish this request.
        if matches!(self.startup_fill, StartupFill::Loading(_)) {
            self.startup_fill = StartupFill::Done;
        }
        self.scrollbar.cancel_target();
        self.history_ready(cx);
    }

    pub(super) fn append(&mut self, count: usize, cx: &mut Context<Self>) {
        let end = self.row_count();
        self.splice(end..end, count, cx);
    }

    pub(super) fn remeasure(&mut self, cx: &mut Context<Self>) {
        self.wheel.invalidate();
        self.list.remeasure();
        self.scrollbar.invalidate_layout();
        self.height_metrics = None;
        self.refresh_height_binding(cx);
        self.changed(cx);
    }

    pub(super) fn remeasure_items(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        // External providers can update a resident row's role in place.
        self.remeasure_rows(range, true, cx);
    }

    /// The native list must build an unmeasured row again before showing it.
    /// Parked tabs have no visible rows. A visible paused reader needs a
    /// stronger proof: the tail must be outside the measured overdraw too.
    pub(super) fn defer_hidden_tail(&self, row: usize, parked: bool) -> bool {
        if self.archived || row + 1 != self.row_count() || self.list.is_scrollbar_dragging() {
            return false;
        }
        if !parked && !self.tail_below_overdraw(row) {
            return false;
        }
        self.scrollbar.invalidate(row..row + 1);
        if self.list.bounds_for_item(row).is_some() {
            self.list.remeasure_items(row..row + 1);
        }
        true
    }

    fn tail_below_overdraw(&self, row: usize) -> bool {
        if self.following || self.dirty || self.hold.is_some() {
            return false;
        }
        self.list.with_item_bounds(|start, viewport, bounds| {
            if viewport.size.height <= EDGE * 2. {
                return false;
            }
            // Require measured rows through the trailing overdraw. Bound
            // work even when a large folded tool chain has zero-height rows.
            let limit = viewport.bottom() + OVERDRAW - EDGE * 2.;
            for index in (start..row).take(64) {
                let Some(item) = bounds(index) else {
                    return false;
                };
                if item.bottom() >= limit {
                    return true;
                }
            }
            false
        })
    }

    pub(super) fn following_visible_tail(&self, row: usize) -> bool {
        self.following
            && self.autoscroll
            && !self.archived
            && self.hold.is_none()
            && row + 1 == self.row_count()
            && !self.list.is_scrollbar_dragging()
            && self.list.bounds_for_item(row).is_some_and(|bounds| {
                let viewport = self.list.viewport_bounds();
                bounds.bottom() > viewport.top() && bounds.top() < viewport.bottom()
            })
    }

    /// The old pixels are still visible, but their size is no longer a fact
    /// for a history seek. Keep the native scroll anchor until the renderer
    /// publishes the new tree; a change in height emits LayoutChanged.
    pub(super) fn pending_reply(&self, row: usize) {
        self.scrollbar.invalidate(row..row + 1);
    }

    /// Text, footer and renderer layout changes leave row roles unchanged.
    pub(super) fn remeasure_geometry(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.remeasure_rows(range, false, cx);
    }

    fn remeasure_rows(
        &mut self,
        range: Range<usize>,
        roles_may_change: bool,
        cx: &mut Context<Self>,
    ) {
        if range.start > range.end || range.end > self.row_count() {
            return;
        }
        if roles_may_change {
            self.turn_revision = self.turn_revision.wrapping_add(1);
        }
        // The wheel resolves entering rows against the previous visible
        // anchor in layout. Renderer replies alone must not stall input.
        self.scrollbar.invalidate(range.clone());
        self.list.remeasure_items(range);
        self.changed(cx);
    }

    /// Rows the user just opened or closed: they are measured on every frame
    /// anyway while visible, and once more after their motion, so rows that
    /// left the viewport mid-way do not keep a height from the middle. The
    /// list stops following meanwhile: the row stays under the pointer and
    /// grows downwards instead of being pulled up after the end.
    pub(super) fn toggled(&mut self, rows: Range<usize>, animated: bool, cx: &mut Context<Self>) {
        self.startup_fill = StartupFill::Done;
        self.scrollbar.exclude_disk(rows.clone());
        self.wheel.clear();
        self.following = false;
        // Keep the normal top anchor. When the shrinking content no longer
        // fills the window, native backfill moves the header down *during*
        // the transition, not on the reader's next wheel event.
        self.hold = Some(Hold::Rows {
            rows: rows.clone(),
            below: None,
            until: animated.then(|| Instant::now() + motion::SLOW + HOLD_TAIL),
        });
        // Expanding a row changes its height, never its author or turn boundary.
        self.remeasure_rows(rows, false, cx);
    }

    /// The full-output button is at the *bottom* of its block. If the top
    /// of the viewport lies inside this row, preserving its absolute offset
    /// would scroll right past the button and into the answer below it.
    pub(super) fn collapse_result(&mut self, row: usize, animated: bool, cx: &mut Context<Self>) {
        let anchor = self.list.logical_scroll_top();
        let viewport = self.list.viewport_bounds();
        let distance = self
            .list
            .bounds_for_item(row)
            .map(|bounds| bounds.bottom() - viewport.top());
        self.toggled(row..row + 1, animated, cx);
        if anchor.item_ix == row
            && anchor.offset_in_item > px(0.)
            && let Some(distance) = distance.filter(|d| *d > px(0.) && *d < viewport.size.height)
            && let Some(Hold::Rows { below, .. }) = &mut self.hold
        {
            *below = Some(distance);
        }
    }

    /// Ask GPUI to measure backwards from the next row. The new height is
    /// not known yet, so a correction based on last frame's height is late.
    fn anchor_below_result(&self) {
        if let Some(Hold::Rows {
            rows,
            below: Some(distance),
            ..
        }) = &self.hold
            && rows.end <= self.row_count()
        {
            self.list.scroll_to(ListOffset {
                item_ix: rows.end,
                offset_in_item: px(0.),
            });
            self.list.scroll_by_anchored(-*distance);
        }
    }

    /// Bring the latest row into view; follows again when autoscroll is on.
    pub(super) fn scroll_to_end(&mut self, cx: &mut Context<Self>) {
        self.history_probe.reset();
        // Returning from an archive can expose a shorter live page than
        // the one we left. Don't wait for a new SSE baseline to fill it.
        self.startup_fill = if !self.archived && self.scrollbar.document_start() > 0 {
            StartupFill::Measure(STARTUP_FILL_PAGES)
        } else {
            StartupFill::Done
        };
        self.stop_middle(cx);
        if self.scrollbar.cancel_target() {
            cx.emit(HistorySeekCanceled);
        }
        self.wheel.clear();
        self.hold = None;
        self.clear_tail();
        self.following = true;
        self.scroll_direction = None;
        self.dirty = true;
        cx.notify();
    }

    /// A reader already at the end can glide by the height of the new
    /// bubble. Sending from older history still jumps straight to live.
    pub(super) fn reveal_sent_message(&mut self, cx: &mut Context<Self>) {
        if self.following && self.autoscroll && !self.archived {
            self.scroll_to_end(cx);
        } else {
            self.scroll_to_end_immediately(cx);
        }
    }

    pub(super) fn scroll_to_end_immediately(&mut self, cx: &mut Context<Self>) {
        self.scroll_to_end(cx);
        self.list.scroll_to_end();
        self.last_offset = None;
    }

    /// Keep a following list at the end and reserve a paused reader's tail
    /// before native layout. Width remeasurement is handled by update_viewport.
    fn keep_end(&mut self, size: gpui_kit::Size<Pixels>) -> bool {
        self.scrollbar.set_viewport_width(size.width);
        let last = self.size.replace(size);
        let resized = last.is_some_and(|last| last != size);
        // Closing a completed plan grows the viewport. If the reader is
        // above the end, native layout must not pull their anchor upward
        // merely to fill the new room. The ordinary tail consumes this
        // reservation after layout; downward input releases the remainder.
        let retained = !self.following
            && last.is_some_and(|last| size.height > last.height)
            && self.tail.hold(size.height);
        if retained {
            self.remeasure_tail();
            self.dirty = true;
            self.last_offset = None;
        }
        if resized {
            self.wheel.invalidate();
        }
        if resized {
            if self.following {
                self.list.scroll_to_end();
                // Rows above are unmeasured now, so the offset reads lower
                // without the user scrolling.
                self.last_offset = None;
            }
        }
        retained
    }

    fn update_viewport(
        &mut self,
        size: gpui_kit::Size<Pixels>,
        renderer_generation: u64,
        cx: &mut Context<Self>,
    ) {
        let old_width = self.size.map(|previous| previous.width);
        let width_changed = old_width != Some(size.width);
        let height_changed = self
            .size
            .is_none_or(|previous| previous.height != size.height);
        if self.keep_end(size) || height_changed {
            cx.notify();
        }
        let resizing = width_changed
            && (self.height_resize.is_some() || old_width.is_some_and(|width| width > px(0.)));
        if resizing {
            self.defer_height_binding(cx);
        }
        if self.renderer_generation != renderer_generation {
            self.renderer_generation = renderer_generation;
            self.remeasure(cx);
        } else if width_changed {
            if old_width.is_some() && !self.following {
                // Preserve the top row's fraction before native reflow.
                // A renderer change above already remeasures the same rows.
                self.list.remeasure();
            }
            self.refresh_height_binding(cx);
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        cx.notify();
    }

    fn scroll_offset(&self) -> Pixels {
        -self.list.scroll_px_offset_for_scrollbar().y
    }

    fn wheel_boundary(&self) -> Option<wheel::Boundary> {
        let pending = self.wheel.pending();
        if pending == px(0.) || !self.wheel.layout_ready() {
            return None;
        }
        if self.wheel.layout.get().spliced() {
            return Some(wheel::Boundary {
                room: if pending < px(0.) {
                    self.scroll_offset().max(px(0.))
                } else {
                    self.gap(None)
                },
                has_more: true,
            });
        }
        if !self.scrollbar.has_document_range() {
            return None;
        }
        if pending < px(0.) {
            // A full leading overdraw may be followed by unknown rows with
            // zero estimated height. Only a shorter strip proves the edge.
            let room = self.scroll_offset().max(px(0.));
            return (room < OVERDRAW).then(|| wheel::Boundary {
                room,
                has_more: self.scrollbar.document_start() > 0,
            });
        }
        let has_more = self.archived && !self.scrollbar.document_tail_loaded();
        // Only a measured tail proves the end. An unmeasured suffix
        // outside the overdraw can still have zero estimated height.
        (has_more || self.list.bounds_for_item(self.row_count()).is_some()).then(|| {
            wheel::Boundary {
                room: self.gap(None),
                has_more,
            }
        })
    }

    /// Pixels to the scrollable end, including retained blank room.
    fn gap(&self, offset: Option<Pixels>) -> Pixels {
        if let Some(tail) = self.row_bounds(self.row_count()) {
            // Scrollbar maximums omit list padding; using them near the end
            // stops a glide 2 * EDGE early. Item bounds omit top padding too,
            // so account for both edges to match the native end anchor.
            return (tail.bottom() + EDGE * 2. - self.list.viewport_bounds().bottom()).max(px(0.));
        }
        let max = self.list.max_offset_for_scrollbar().y;
        let offset = offset.unwrap_or_else(|| self.scroll_offset());
        (max - offset).max(px(0.))
    }

    fn scrolled_up(&self) -> bool {
        // Removing a status or resizing the viewport can retain blank room.
        // Only actual content below the viewport warrants a jump button.
        (self.archived && (self.unseen_live_edit || !self.scrollbar.document_tail_loaded()))
            || !self.following
                && if self.footer.visible() {
                    self.list.bounds_for_item(self.row_count()).map_or_else(
                        || self.gap(None) > self.trailing_blank() + SETTLED,
                        |bounds| {
                            bounds.top() + self.footer_height + EDGE
                                > self.list.viewport_bounds().bottom() + SETTLED
                        },
                    )
                } else {
                    self.row_count().checked_sub(1).is_some_and(|last| {
                        self.list.bounds_for_item(last).map_or_else(
                            || self.gap(None) > self.trailing_blank() + SETTLED,
                            |bounds| {
                                // Item bounds omit the list's top padding. Prefer
                                // actual row geometry to the frozen scrollbar range.
                                bounds.bottom() + EDGE
                                    > self.list.viewport_bounds().bottom() + SETTLED
                            },
                        )
                    })
                }
    }

    fn schedule_frame_step(&mut self, owner: EntityId, window: &Window, cx: &mut Context<Self>) {
        self.queue_frame_step(owner, false, window, cx);
    }

    fn queue_frame_step(
        &mut self,
        owner: EntityId,
        in_notch_frame: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let window_id = window.window_handle().window_id();
        if self.frame_step_window == Some(window_id) {
            return;
        }
        self.frame_step_window = Some(window_id);
        let weak = cx.weak_entity();
        let step = move |window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |state, cx| {
                if state.frame_step_window == Some(window_id) {
                    state.frame_step_window = None;
                    let now = Instant::now();
                    let was_following = state.following;
                    // Produce held-scroll input before consuming it, so this
                    // frame can use the ordinary offset-only invalidation.
                    state.step_middle(now, window.is_window_active(), cx);
                    let follow_changed = state.following != was_following;
                    let step = state.step_frame(now, window, cx);
                    match step {
                        _ if follow_changed => cx.notify(),
                        FrameStep::Idle => {}
                        FrameStep::Scroll => state.list.notify_scrolled(owner, window, cx),
                        FrameStep::Layout => cx.notify(),
                    }
                }
            });
        };
        if in_notch_frame && self.wheel.layout_ready() {
            // The window already delivered this frame's callback batch. Let
            // nested input and selection finish, then use the measured wheel
            // credit before its draw instead of waiting one more frame.
            window.defer(cx, step);
        } else {
            window.on_next_frame(move |window, cx| {
                if crate::ui::wheel::notch_pending(window) {
                    // A notch callback in this batch can arrive after ours.
                    // Keep one pending step through its dispatch, regardless
                    // of callback order, and consume it in the same frame.
                    window.defer(cx, step);
                } else {
                    step(window, cx);
                }
            });
        }
    }

    fn step_frame(&mut self, now: Instant, window: &Window, cx: &mut Context<Self>) -> FrameStep {
        let (step, before, after) = self.advance_frame(now, motion::plays(cx));
        if let Some(owner) = &self.selection_owner
            && before != after
        {
            let toward_start =
                (after.item_ix, after.offset_in_item) < (before.item_ix, before.offset_in_item);
            gpui_kit::base::TextSelection::prepare_virtual_scroll(
                owner,
                self.list.viewport_bounds(),
                toward_start,
                window,
                cx,
            );
            gpui_kit::base::TextSelection::preserve_on_scroll(
                owner,
                self.list.viewport_bounds(),
                window,
                cx,
            );
        }
        let edges = self.page_edges();
        if edges.0 && !self.history_edges.0 {
            cx.emit(HistoryEdge::Page(Direction::Older));
        } else if edges.1 && !self.history_edges.1 {
            cx.emit(HistoryEdge::Page(Direction::Newer));
        }
        self.history_edges = edges;
        step
    }

    #[cfg(test)]
    fn step(&mut self, now: Instant, animate: bool) -> FrameStep {
        self.advance_frame(now, animate).0
    }

    /// Advance following and report the same anchors to layout and selection.
    fn advance_frame(
        &mut self,
        now: Instant,
        animate: bool,
    ) -> (FrameStep, ListOffset, ListOffset) {
        let before = self.list.logical_scroll_top();
        let positioning = self.scrollbar.settle();
        if self.list.is_scrollbar_dragging() {
            // The thumb can be held for a frame before it first moves.
            self.wheel.clear();
        }
        let boundary = self.wheel_boundary();
        let wheeling = if self.middle.origin().is_some() {
            self.wheel.step_held(&self.list, OVERDRAW, boundary)
        } else {
            let viewport_room = if self.dirty || positioning {
                px(0.)
            } else {
                self.list.viewport_bounds().size.height - EDGE * 2.
            };
            self.wheel
                .step(&self.list, OVERDRAW, viewport_room, boundary)
        };
        let offset = self.scroll_offset();
        let may_resume =
            self.autoscroll && !self.archived && self.scroll_direction != Some(Direction::Older);
        let gap = (self.following || may_resume).then(|| self.gap(Some(offset)));
        let dt = self
            .last_frame
            .map_or(1. / 60., |at| now.duration_since(at).as_secs_f32().min(0.1));
        self.last_frame = Some(now);

        // A dirty layout can change both offsets without user input, e.g.
        // when status moves from the footer into a folded tool header.
        // Require upward anchor movement in an unchanged layout before
        // treating it as native focus/selection scrolling.
        // Wheel and scrollbar input already pause following explicitly.
        if self.following
            && (!self.dirty || self.list.is_scrollbar_dragging())
            && let Some(last) = self.last_offset
            && offset < last - px(1.)
            && gap.is_some_and(|gap| gap > SETTLED)
            && self.last_logical_offset.is_some_and(|last| {
                let current = self.list.logical_scroll_top();
                current.item_ix < last.item_ix
                    || (current.item_ix == last.item_ix
                        && current.offset_in_item < last.offset_in_item)
            })
        {
            self.following = false;
        }
        let dirty = std::mem::take(&mut self.dirty);
        let had_hold = self.hold.is_some();
        if self.hold(now, offset) {
            return (FrameStep::Layout, before, self.list.logical_scroll_top());
        }
        let tail_changed = self.settle_tail();
        let mut moved = wheeling;
        let mut geometry_changed = had_hold || tail_changed;
        if let Some(gap) = gap {
            if !self.following
                && may_resume
                && gap <= SETTLED
                && self.tail.height() <= SETTLED
                && !self.list.is_scrollbar_dragging()
            {
                self.following = true;
            }
            if self.following && gap > SETTLED {
                let viewport = self.list.viewport_bounds().size.height;
                if !animate || gap > viewport * JUMP_VIEWPORTS {
                    self.list.scroll_to_end();
                    // The end anchor reads past the content until laid out.
                    self.last_offset = None;
                    return (FrameStep::Layout, before, self.list.logical_scroll_top());
                }
                let share = 1. - (-dt / GLIDE_SECONDS).exp();
                self.list.scroll_by((gap * share).max(px(1.)).min(gap));
                moved = true;
                geometry_changed = true;
            }
            if self.following && !self.autoscroll && !dirty && gap <= SETTLED {
                // A jump without autoscroll ends once the end is reached.
                self.following = false;
            }
        }
        // An expired hold or a changed tail can rebuild the item tree.
        self.last_offset = Some(if geometry_changed {
            self.scroll_offset()
        } else {
            offset
        });
        let after = self.list.logical_scroll_top();
        self.last_logical_offset = Some(after);
        let step = if dirty || had_hold || tail_changed || positioning {
            FrameStep::Layout
        } else if moved || before != after {
            // The last queued wheel step can move the list with no pixels
            // remaining. Draw that offset even after the queue is empty.
            FrameStep::Scroll
        } else {
            self.last_frame = None;
            FrameStep::Idle
        };
        (step, before, after)
    }
}

impl ChatScroller {
    pub(super) fn row_count(&self) -> usize {
        self.list.item_count().saturating_sub(1)
    }

    fn remeasure_tail(&self) {
        let tail = self.row_count();
        self.scrollbar.invalidate(tail..tail + 1);
        self.list.remeasure_items(tail..tail + 1);
    }

    /// The native tail can protect a paused reader during status or
    /// viewport changes. Only real footer content and blank room still
    /// visible below the viewport belong in the document's scrollbar extent.
    fn measure_footer_layout(&mut self, bounds: Bounds<Pixels>) -> bool {
        let changed = self.measure_footer(bounds.size.height);
        let needed = (self.footer_viewport.bottom() - bounds.top() - EDGE * 2.)
            .max(px(0.))
            .min(self.footer_min_height());
        self.scrollbar
            .set_footer_height((self.footer_height + self.reading_gap).max(needed));
        changed
    }

    fn clear_tail(&mut self) {
        if self.tail.clear() {
            self.remeasure_tail();
            self.dirty = true;
        }
    }

    fn settle_tail(&mut self) -> bool {
        if self.tail.height() <= px(0.) {
            return false;
        }
        let Some(tail) = self.row_bounds(self.row_count()) else {
            // The list stopped measuring before reaching its last row:
            // natural content still fills the viewport without this tail.
            self.clear_tail();
            return true;
        };
        // bounds_for_item excludes list padding. Both edges count toward
        // filling its viewport, just as the page padding counts in Floor.
        let viewport = self.list.viewport_bounds();
        let visible = viewport.bottom() - tail.top() - EDGE * 2.;
        // Keep just enough space to avoid clamping the reading anchor.
        // Downward input or a return to live explicitly clears the reserve.
        let changed = self.tail.settle(visible);
        if changed {
            self.remeasure_tail();
        }
        changed
    }

    /// One frame of a held list; false once nothing is held. The list does
    /// not scroll while held.
    fn hold(&mut self, now: Instant, offset: Pixels) -> bool {
        let Some(Hold::Rows { rows, until, .. }) = &self.hold else {
            return false;
        };
        if until.is_none_or(|deadline| now >= deadline) {
            if until.is_some() && rows.end <= self.row_count() {
                let rows = rows.clone();
                self.scrollbar.invalidate(rows.clone());
                self.list.remeasure_items(rows);
            }
            self.hold = None;
            // Draw one settled frame without the transient combined rows.
            return true;
        }
        self.last_offset = Some(offset);
        self.last_logical_offset = Some(self.list.logical_scroll_top());
        true
    }
}

type RenderRow = Box<dyn FnMut(usize, &mut Window, &mut App) -> AnyElement>;
type RenderFooter = Box<dyn FnMut(&mut Window, &mut App) -> AnyElement>;

/// The list element; the caller's renderer supplies each row's layout.
#[derive(IntoElement)]
pub(super) struct ChatList {
    id: ElementId,
    state: Entity<ChatScroller>,
    render_row: RenderRow,
    row_context: RowContext,
    footer: Option<(FooterState, RenderFooter)>,
    timeline: Option<Entity<super::timeline::Timeline>>,
    running: bool,
    scrollbar: bool,
    step_on_frame: bool,
    copy_source: Option<gpui_kit::base::VirtualListCopySource>,
}

impl ChatList {
    pub(super) fn new(
        id: impl Into<ElementId>,
        state: Entity<ChatScroller>,
        render_row: impl FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            state,
            render_row: Box::new(render_row),
            row_context: RowContext::default(),
            footer: None,
            timeline: None,
            running: false,
            scrollbar: true,
            step_on_frame: false,
            copy_source: None,
        }
    }

    pub(super) fn footer(
        mut self,
        state: FooterState,
        render: impl FnMut(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.footer = Some((state, Box::new(render)));
        self
    }

    pub(super) fn row_context(mut self, context: RowContext) -> Self {
        self.row_context = context;
        self
    }

    pub(super) fn copy_source(mut self, source: gpui_kit::base::VirtualListCopySource) -> Self {
        self.copy_source = Some(source);
        self
    }

    pub(super) fn timeline(mut self, timeline: Entity<super::timeline::Timeline>) -> Self {
        self.timeline = Some(timeline);
        self
    }

    pub(super) fn running(mut self, running: bool) -> Self {
        self.running = running;
        self
    }

    pub(super) fn step_on_frame(mut self) -> Self {
        self.step_on_frame = true;
        self
    }

    pub(super) fn scrollbar(mut self, visible: bool) -> Self {
        self.scrollbar = visible;
        self
    }
}

impl RenderOnce for ChatList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (footer_state, mut render_footer) = match self.footer {
            Some((state, render)) => (state, Some(render)),
            None => (FooterState::default(), None),
        };
        let reading_gap =
            crate::ui::prefs::scaled(super::spacing::INPUT_GAP).to_pixels(window.rem_size());
        let owner = self.step_on_frame.then(|| window.current_view());
        let selection_focus = window.use_keyed_state(
            ("chat-selection-scroll", self.state.entity_id()),
            cx,
            |_, cx| cx.focus_handle(),
        );
        let focus = selection_focus.read(cx).clone();
        let drag_owner = selection_focus.downgrade();
        let selection_owner = selection_focus.entity_id();
        let copy_source = self.copy_source;
        let (running, middle_active) = self.state.update(cx, |state, cx| {
            state.selection_owner = Some(drag_owner.clone());
            state.clipped_run_excess = self.row_context.clipped_run_excess();
            let gap_changed = state.set_reading_gap(reading_gap);
            if state.update_footer(footer_state) || gap_changed {
                cx.notify();
            }
            if let Some(target) = state.scrollbar.take_target() {
                state.scroll_to_history(target, cx);
            }
            state.anchor_below_result();
            if let Some(owner) = owner {
                state.schedule_frame_step(owner, window, cx);
                (false, false)
            } else {
                let now = Instant::now();
                let middle_active = state.step_middle(now, window.is_window_active(), cx);
                (
                    state.step_frame(now, window, cx) != FrameStep::Idle,
                    middle_active,
                )
            }
        });
        if running {
            window.request_animation_frame();
        }
        if middle_active {
            middle::next_frame(self.state.clone(), window);
        }
        let (list_state, scrollbar, scrolled_up, tail_row, layout_ready, middle_marker) = {
            let state = self.state.read(cx);
            (
                state.list.clone(),
                state.scrollbar.clone(),
                state.show_jump,
                state.row_count(),
                state.wheel.layout.clone(),
                state.middle.marker(),
            )
        };
        let mut render_row = self.render_row;
        let measured_footer = self.state.clone();
        let measured_rows = scrollbar.clone();
        let row_context = self.row_context;
        let rows = list(list_state.clone(), move |ix, window, cx| {
            if ix == tail_row {
                // keep_end runs immediately before native list prepaint.
                // Read its reservation now, not from a render-time snapshot
                // made before a growing viewport could reserve any room.
                let tail_height = measured_footer.read(cx).footer_min_height();
                let measured = measured_footer.clone();
                return measured_rows.measure_chat_row(
                    ix,
                    div().w_full().min_h(tail_height).child(
                        div().w_full().pb(reading_gap).child(
                            div()
                                .w_full()
                                .on_prepaint(move |bounds, _, cx| {
                                    measured.update(cx, |state, cx| {
                                        if state.measure_footer_layout(bounds) {
                                            cx.notify();
                                        }
                                    });
                                })
                                .children(render_footer.as_mut().map(|render| render(window, cx))),
                        ),
                    ),
                    true,
                );
            }
            let row = gpui_kit::base::TextSelection::virtual_list_row(
                selection_owner,
                measured_rows.document_start() + ix,
                render_row(ix, window, cx),
            );
            measured_rows.measure_chat_row(ix, row, row_context.is_complete(ix))
        })
        .with_wheel_scrolling(false)
        .with_raster_tiles(cfg!(target_os = "linux"))
        .size_full()
        .min_h_0()
        .py(EDGE);
        let wheel = self.state.clone();
        let resized = self.state.clone();
        let press = self.state.clone();
        let selection = self.state.clone();
        let laid_out_scrollbar = scrollbar.clone();
        let laid_out_scroller = self.state.downgrade();
        let background = cx.theme().background;
        let viewport_origin = list_state.viewport_bounds().origin;
        let drag_list = list_state.clone();
        let jump = self.state.update(cx, |state, cx| {
            let status = jump::JumpStatus::new(self.running, state.footer.thinking, scrolled_up);
            if scrolled_up && state.jump.is_none() {
                let weak = cx.entity().downgrade();
                state.jump = Some(cx.new(|_| jump::JumpButton::new(weak, status)));
            }
            if let Some(button) = &state.jump {
                // Update hidden controls as well. In particular, mounting it
                // again invalidates its cached render and renews ticker work.
                button.update(cx, |button, cx| button.set_status(status, cx));
            }
            scrolled_up.then(|| state.jump.clone()).flatten()
        });
        div()
            .id(self.id.clone())
            .track_focus(&focus)
            .relative()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                selection.update(cx, |state, _| state.startup_fill = StartupFill::Done);
                if event.click_count == 1 && !event.modifiers.shift {
                    gpui_kit::base::TextSelection::begin_virtual_scroll(
                        &drag_owner,
                        drag_list.viewport_bounds(),
                        event.position,
                        copy_source.clone(),
                        window,
                        cx,
                    );
                }
            })
            .on_mouse_down(MouseButton::Middle, move |event, window, cx| {
                press.update(cx, |state, cx| {
                    state.begin_middle(event.position, window, cx)
                });
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_scroll(move |event, window, cx| {
                wheel.update(cx, |state, cx| {
                    let delta = event.delta.pixel_delta_for_viewport(
                        window.line_height(),
                        state.list.viewport_bounds().size,
                    );
                    let was_following = state.following;
                    if let Some(canceled) = state.user_scroll(delta) {
                        if canceled {
                            cx.emit(HistorySeekCanceled);
                        }
                        if let Some(owner) = owner {
                            state.queue_frame_step(
                                owner,
                                crate::ui::wheel::replaying_notch_frame(),
                                window,
                                cx,
                            );
                            if state.dirty || state.following != was_following {
                                cx.notify();
                            }
                        } else {
                            cx.notify();
                        }
                    }
                });
            })
            .child(middle::boundary(self.state.clone()))
            .child(
                div()
                    .id((self.id.clone(), "viewport"))
                    .size_full()
                    .min_h_0()
                    .min_w_0()
                    // Ahead of the rows, so it runs before the list lays out.
                    .on_prepaint(move |bounds, _, cx| {
                        resized.update(cx, |state, cx| {
                            state.footer_viewport = bounds;
                            let generation = crate::ui::extensions::render_generation(cx);
                            state.update_viewport(bounds.size, generation, cx);
                            state.scrollbar.prepare_fraction();
                            // The footer itself may be outside native
                            // overdraw. Start with its real content; visible
                            // footer layout refines only the needed floor.
                            state
                                .scrollbar
                                .set_footer_height(state.footer_height + state.reading_gap);
                        })
                    })
                    .child(rows)
                    .child(
                        canvas(
                            move |_, window, cx| {
                                layout_ready.set(wheel::Layout::Ready);
                                let settle_seek = laid_out_scrollbar.did_layout();
                                // Read row bounds after layout so the list owner can
                                // reuse its rows for scroll-only frames.
                                let (edges, jump_visibility, startup_fill) = laid_out_scroller
                                    .read_with(cx, |state, _| {
                                        state.history_probe.after_layout(|inserted| {
                                            state.list.with_item_bounds(
                                                |start, viewport, bounds| {
                                                    let end = inserted.min(state.row_count());
                                                    !measured_timeline_viewport(
                                                        start..end,
                                                        viewport,
                                                        bounds,
                                                    )
                                                    .rows
                                                    .is_empty()
                                                },
                                            )
                                        });
                                        let edges = state.scroll_fades();
                                        (
                                            edges,
                                            (edges.bottom != state.show_jump)
                                                .then_some(edges.bottom),
                                            matches!(state.startup_fill, StartupFill::Measure(_)),
                                        )
                                    })
                                    .unwrap_or_default();
                                if settle_seek || jump_visibility.is_some() || startup_fill {
                                    let scroller = laid_out_scroller.clone();
                                    // The current rows have already been positioned. Apply
                                    // the measured fraction after this draw has finished.
                                    window.defer(cx, move |_, cx| {
                                        let _ = scroller.update(cx, |state, cx| {
                                            let repositioned =
                                                settle_seek && state.scrollbar.settle();
                                            if let Some(visible) = jump_visibility {
                                                state.show_jump = visible;
                                            }
                                            if repositioned || jump_visibility.is_some() {
                                                cx.notify();
                                            }
                                            if startup_fill {
                                                state.measure_startup_tail(cx);
                                            }
                                        });
                                    });
                                }
                                edges
                            },
                            move |bounds, edges, window, _| {
                                fades::paint(bounds, edges, background, fades::CHAT, window);
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .when(self.scrollbar, |view| view.vertical_scrollbar(&scrollbar)),
            )
            .when_some(middle_marker, |this, marker| {
                this.child(middle::indicator(marker, viewport_origin, window, cx))
            })
            .children(self.timeline.map(super::timeline::Timeline::gutter))
            .when_some(jump, |this, jump| {
                this.child(
                    h_flex()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_3()
                        .justify_center()
                        .child(motion::rise_in(
                            div().child(jump),
                            (self.id, "jump-enter"),
                            cx,
                        )),
                )
            })
            .selection_copy_menu()
            .only_on_right_click(gpui_kit::base::TextSelection::is_selected_at)
            .at_pointer()
            .size_full()
            .min_h_0()
            .min_w_0()
    }
}

#[cfg(test)]
#[path = "scroller/tests.rs"]
mod tests;
