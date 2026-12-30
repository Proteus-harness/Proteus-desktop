//! A gutter for jumping between turns in a paged or live chat.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ops::Range,
    path::PathBuf,
    rc::Rc,
};

use gpui_kit::assets::IconName;
use gpui_kit::base::{Button, ElementExt as _, Transition, transition};
use gpui_kit::component::{ActiveTheme as _, Icon, IconTone, Sizable as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use proteus_contracts::app_protocol::AppTranscriptTurns;
use proteus_tabs::ChatKey;

use super::{
    Chat,
    row_layout::{HistoryRange, ScrollTarget},
    scroller::ChatScroller,
};
use crate::api::Api;
use crate::sessions::TurnBookmark;
use crate::transcript::{Entry, Role};
use crate::ui::{context::RightClickMenu as _, format, motion, panels::hover_card, prefs};

mod bookmarks;
mod preview;
use bookmarks::{bookmark_menu, marker_bookmark_item, next_bookmark_request};

const MARK_WIDTH: f32 = 6.;
const MARK_HEIGHT: f32 = 8.;
const ARROW_HEIGHT: f32 = 16.;
const TOP_INSET: f32 = 16.;
const MAX_MARKS: usize = 64;

pub(super) struct Timeline {
    chat: WeakEntity<Chat>,
    scroller: Entity<ChatScroller>,
    attempt: Option<IndexAttempt>,
    index: Option<SavedTurns>,
    built_for: Option<(u64, Option<HistoryRange>)>,
    height: Option<Pixels>,
    viewport: RefCell<TurnViewport>,
    strokes: Strokes,
    #[cfg(test)]
    rendered_active: RefCell<Range<usize>>,
    hovered: Option<usize>,
    held_row: Option<usize>,
    // Fraction of a tick already scrolled past the held window origin.
    held_phase: f32,
    session: Option<ChatKey>,
    bookmark_request: u64,
    indexed: usize,
    resident: Vec<usize>,
}

/// The button tree owns interaction, focus and accessibility. Its exact mark
/// bounds survive a retained frame. The buttons move with the ruler; only
/// highlight changes can be painted without moving their hit targets.
#[derive(Default)]
struct Strokes {
    first: usize,
    offset: Pixels,
    bounds: Rc<[Cell<Bounds<Pixels>>]>,
}

#[derive(Default)]
struct TurnViewport {
    active: Range<usize>,
    // First and last visible prompts in document coordinates. An arriving
    // index can renumber both turns without moving the reader.
    focus: Option<(usize, usize)>,
    progress: f64,
}

impl TurnViewport {
    /// Slide the whole ruler from the first to the last window. Rounding only
    /// the slot count would leave every tick stationary between turns.
    fn placement(&self, total: usize, slots: usize, pitch: Pixels) -> (usize, Pixels) {
        if slots == 0 || total <= slots {
            return (0, px(0.));
        }
        let origin = self.progress * (total - slots) as f64;
        let mut first = origin.round() as usize;
        // Don't drop a partially visible prompt at either end of the chat.
        if self.active.len() <= slots {
            first = first.clamp(self.active.end.saturating_sub(slots), self.active.start);
        }
        let offset = (first as f64 - origin).clamp(-0.5, 0.5);
        (first, (pitch * offset as f32).round())
    }
}

enum GutterUpdate {
    KeepMarkers,
    ReplaceMarkers(TurnViewport),
    RefreshSource,
}

#[derive(Clone, PartialEq, Eq)]
struct IndexRequest {
    connection: u64,
    session: PathBuf,
    revision: String,
}

enum IndexAttempt {
    Loading {
        request: IndexRequest,
        retry_if_failed: bool,
    },
    Failed(IndexRequest),
}

impl IndexAttempt {
    fn request(&self) -> &IndexRequest {
        match self {
            Self::Loading { request, .. } | Self::Failed(request) => request,
        }
    }
}

struct SavedTurns {
    session: PathBuf,
    turns: AppTranscriptTurns,
}

// A complete shape check belongs to the reader, not to the layout callback.
struct VerifiedTurns(AppTranscriptTurns);

impl VerifiedTurns {
    fn new(turns: AppTranscriptTurns, revision: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            valid_index(&turns, revision, 0),
            "invalid history turn index"
        );
        Ok(Self(turns))
    }
}

impl IndexRequest {
    fn matches(&self, chat: &Chat, api: &Api, revision: &str) -> bool {
        self.connection == api.connection_id()
            && self.session == chat.session.dir()
            && self.revision == revision
    }
}

impl Timeline {
    pub(super) fn new(chat: WeakEntity<Chat>, scroller: Entity<ChatScroller>) -> Self {
        Self {
            chat,
            scroller,
            attempt: None,
            index: None,
            built_for: None,
            height: None,
            viewport: RefCell::default(),
            strokes: Strokes::default(),
            #[cfg(test)]
            rendered_active: RefCell::new(0..0),
            hovered: None,
            held_row: None,
            held_phase: 0.,
            session: None,
            bookmark_request: 0,
            indexed: 0,
            resident: Vec::new(),
        }
    }

    pub(super) fn hide(&mut self) {
        // Drop the pointer, the turn index and pending attempt. The hidden
        // gutter cannot receive a hover-exit or validate a late index reply.
        let bookmark = self.bookmark_request;
        *self = Self::new(self.chat.clone(), self.scroller.clone());
        self.bookmark_request = bookmark;
    }

    /// Keep the gutter outside the list layer. Its slot has fixed geometry,
    /// so its contents can be built after the list measured the actual rows
    /// and painted in this frame, including during a change of direction.
    pub(super) fn gutter(timeline: Entity<Self>) -> impl IntoElement {
        canvas(
            move |bounds, window, cx| {
                match timeline.read(cx).gutter_update(window, cx) {
                    GutterUpdate::KeepMarkers => {}
                    GutterUpdate::ReplaceMarkers(viewport) => {
                        timeline.update(cx, |state, _| state.set_viewport(viewport));
                    }
                    GutterUpdate::RefreshSource => timeline.update(cx, Self::sync_viewport),
                }
                let mut marks = timeline.clone().into_any_element();
                marks.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
                (marks, timeline)
            },
            |_, (mut marks, timeline), window, cx| {
                marks.paint(window, cx);
                timeline.read(cx).paint_strokes(window, cx);
            },
        )
        .absolute()
        .left_1()
        .top(prefs::scaled(TOP_INSET))
        .bottom(prefs::scaled(TOP_INSET))
        .w(prefs::scaled(19.))
    }

    fn paint_strokes(&self, window: &mut Window, cx: &App) {
        // A preview stretches its own tick without taking the reading highlight.
        let active = self.viewport.borrow().active.clone();
        let hovered = self.hovered_turn();
        let bright = focus_color(cx);
        let muted = cx.theme().muted_foreground.opacity(0.52);
        // The thumb uses the stationary track, not the moving tick origin.
        let slots = &self.strokes.bounds;
        let total = self.marks().len();
        if slots.len() >= 2 && slots.len() < total {
            let first = slots[0].get();
            let pitch = prefs::scaled(MARK_HEIGHT).to_pixels(window.rem_size());
            let track = pitch * slots.len() as f32;
            let thumb = (track * (slots.len() as f32 / total as f32))
                .max(pitch)
                .min(track);
            let start = self.strokes.first as f32 - self.strokes.offset / pitch;
            let fraction = (start / (total - slots.len()) as f32).clamp(0., 1.);
            let top =
                first.center().y - self.strokes.offset - pitch * 0.5 + (track - thumb) * fraction;
            window.paint_quad(fill(
                Bounds::new(point(first.origin.x - px(3.), top), size(px(1.), thumb)),
                muted,
            ));
        }
        for (slot, bounds) in self.strokes.bounds.iter().enumerate() {
            let turn = self.strokes.first + slot;
            let color = if active.contains(&turn) {
                bright
            } else if hovered == Some(turn) {
                bright.opacity(0.75)
            } else {
                muted
            };
            window.paint_quad(fill(bounds.get(), color));
        }
        #[cfg(test)]
        {
            let slots = self.strokes.first..self.strokes.first + self.strokes.bounds.len();
            *self.rendered_active.borrow_mut() =
                active.start.max(slots.start)..active.end.min(slots.end);
        }
    }

    /// Reuse the buttons until the ruler moves at least one painted pixel.
    fn gutter_update(&self, window: &Window, cx: &App) -> GutterUpdate {
        let Some(chat) = self.chat.upgrade() else {
            return GutterUpdate::KeepMarkers;
        };
        let chat = chat.read(cx);
        let scroller = self.scroller.read(cx);
        let (height, revision) = scroller.timeline_position();
        let range = document_range(chat);
        if self.built_for != Some((revision, range))
            || self.height != height
            || self.session.as_ref() != Some(&chat.session.key)
            || self.index_source(chat).is_some()
        {
            return GutterUpdate::RefreshSource;
        }
        let marks = self.marks();
        let next = turn_viewport(marks, scroller, range);
        if self.held_row.is_some() {
            if next.focus != self.viewport.borrow().focus {
                return GutterUpdate::ReplaceMarkers(next);
            }
        } else if !self.strokes.bounds.is_empty() {
            let pitch = prefs::scaled(MARK_HEIGHT).to_pixels(window.rem_size());
            if next.placement(marks.len(), self.strokes.bounds.len(), pitch)
                != (self.strokes.first, self.strokes.offset)
            {
                return GutterUpdate::ReplaceMarkers(next);
            }
        }
        *self.viewport.borrow_mut() = next;
        GutterUpdate::KeepMarkers
    }

    fn sync_viewport(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.chat.upgrade() else {
            return;
        };
        self.request_index(&chat, cx);
        // The gutter requests its child immediately after this write. Later
        // asynchronous index changes and hover events still notify normally.
        self.refresh_viewport(chat.read(cx), cx);
    }

    fn refresh_viewport(&mut self, chat: &Chat, cx: &App) {
        let scroller = self.scroller.read(cx);
        let (height, revision) = scroller.timeline_position();
        let range = document_range(chat);
        self.update(revision, range, chat);
        if self.session.as_ref() != Some(&chat.session.key) {
            self.session = Some(chat.session.key.clone());
            self.hovered = None;
            self.held_row = None;
            self.held_phase = 0.;
        }
        self.height = height;
        self.set_viewport(turn_viewport(self.marks(), scroller, range));
    }

    fn set_viewport(&mut self, next: TurnViewport) {
        // An explicit ruler scroll is independent while reading the same
        // turns. A jump or chat scroll resumes tracking even under the pointer.
        if self.held_row.is_some() && next.focus != self.viewport.get_mut().focus {
            self.held_row = None;
            self.hovered = None;
        }
        *self.viewport.get_mut() = next;
    }

    fn index_source<'a>(&self, chat: &'a Chat) -> Option<(&'a Api, &'a str)> {
        let api = chat.api.as_ref()?;
        let revision = &chat.history.turn_cursor()?.revision;
        if chat.codex.is_some()
            || self.index.as_ref().is_some_and(|index| {
                index.session == chat.session.dir() && index.turns.revision == *revision
            })
            || self
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.request().matches(chat, api, revision))
        {
            return None;
        }
        Some((api, revision))
    }

    fn begin_index(&mut self, chat: &Chat) -> Option<(Api, IndexRequest)> {
        let (api, revision) = self.index_source(chat)?;
        let request = IndexRequest {
            connection: api.connection_id(),
            session: chat.session.dir().to_path_buf(),
            revision: revision.to_owned(),
        };
        self.attempt = Some(IndexAttempt::Loading {
            request: request.clone(),
            retry_if_failed: false,
        });
        self.built_for = None;
        Some((api.clone(), request))
    }

    pub(super) fn rearm_after_reconnect(&mut self, cx: &mut Context<Self>) {
        // Keep the in-flight request useful; a successful result needs no retry.
        match &mut self.attempt {
            Some(IndexAttempt::Loading {
                retry_if_failed, ..
            }) => *retry_if_failed = true,
            Some(IndexAttempt::Failed(_)) => {
                self.attempt = None;
                self.sync_after_layout(cx);
            }
            None => {}
        }
    }

    fn request_index(&mut self, chat: &Entity<Chat>, cx: &mut Context<Self>) {
        let Some((api, request)) = self.begin_index(chat.read(cx)) else {
            return;
        };
        cx.spawn(async move |timeline, cx| {
            let (request, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = api
                        .history_turns(&request.session, &request.revision)
                        .and_then(|turns| VerifiedTurns::new(turns, &request.revision));
                    (request, result)
                })
                .await;
            timeline
                .update(cx, |this, cx| this.finish_index(request, result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_index(
        &mut self,
        request: IndexRequest,
        result: anyhow::Result<VerifiedTurns>,
        cx: &mut Context<Self>,
    ) {
        let Some(IndexAttempt::Loading {
            request: current,
            retry_if_failed,
        }) = &self.attempt
        else {
            return;
        };
        if current != &request {
            return;
        }
        let retry_if_failed = *retry_if_failed;
        let chat = self.chat.upgrade();
        let turns = chat.as_ref().and_then(|chat| {
            let chat = chat.read(cx);
            let api = chat.api.as_ref()?;
            let cursor = chat.history.turn_cursor()?;
            let turns = result.ok()?.0;
            // The worker checked the index shape. The live cursor can still
            // move before this callback, even on the same connection.
            (request.matches(chat, api, &cursor.revision) && turns.total >= cursor.before)
                .then_some(turns)
        });
        self.built_for = None;
        self.attempt = None;
        if let Some(turns) = turns {
            self.index = Some(SavedTurns {
                session: request.session,
                turns,
            });
        } else if retry_if_failed {
            self.sync_after_layout(cx);
            return;
        } else {
            // An unavailable old endpoint (or a failed retry) falls back to
            // resident turns without making another request on each frame.
            self.attempt = Some(IndexAttempt::Failed(request));
        }
        if let Some(chat) = chat {
            self.refresh_viewport(chat.read(cx), cx);
        }
        cx.notify();
    }

    fn sync_after_layout(&self, cx: &mut App) {
        // Retry through the list's layout callback even if the timeline's
        // retained subtree could be refreshed on its own.
        cx.notify(self.scroller.entity_id());
    }

    fn update(&mut self, revision: u64, range: Option<HistoryRange>, chat: &Chat) {
        if self.built_for == Some((revision, range)) {
            return;
        }
        self.built_for = Some((revision, range));
        self.indexed = 0;
        self.resident.clear();

        let saved = self.index.as_ref().and_then(|index| {
            let range = range?;
            let cursor = chat.history.turn_cursor()?;
            if index.session != chat.session.dir() {
                return None;
            }
            let end = if index.turns.revision == cursor.revision {
                index.turns.total
            } else {
                cursor
                    .base
                    .as_ref()
                    .filter(|base| base.revision == index.turns.revision)?
                    .common_prefix
            };
            Some((range, index, end.min(index.turns.total).min(range.total)))
        });
        let entries = chat.display_transcript().entries();
        let start = range.map_or(0, |range| range.start);
        if let Some((range, index, end)) = saved {
            self.indexed = index.turns.user_rows.partition_point(|&row| row < end);
            let live = chat.session.transcript.entries();
            let live_start = range.total - live.len();
            // An append can add live rows while the persisted index is fetched.
            // A still-open archive window may overlap the live tail.
            self.resident
                .extend(user_rows_in(entries, start, end..live_start));
            self.resident
                .extend(user_rows_in(live, live_start, end..range.total));
        } else {
            // Keep resident navigation usable during slow index reads and
            // on older Core versions which cannot return a full index.
            self.resident.extend(user_rows(entries, start));
        }
    }

    fn shift(&mut self, delta: f32, cx: &mut Context<Self>) {
        let total = self.marks().len();
        let slots = self.strokes.bounds.len();
        if slots == 0 || slots >= total {
            return;
        }
        let held = self.held_row.and_then(|row| self.marks().center_at(row));
        let phase = self.held_phase + delta;
        let (first, start) = scroll_mark_window(
            total,
            slots,
            self.strokes.first,
            held,
            phase.round() as isize,
        );
        let mut next_phase = phase - (start as isize - first as isize) as f32;
        if start == 0 {
            next_phase = next_phase.max(0.);
        }
        if start == total - slots {
            next_phase = next_phase.min(0.);
        }
        if first == start && self.held_phase == next_phase {
            return;
        }
        self.held_phase = next_phase;
        self.held_row = self.marks().held_row(start + slots / 2);
        if start != first {
            self.hovered = self.hovered_turn().map(|old| {
                self.marks()
                    .at(start + old.saturating_sub(first).min(slots - 1))
            });
        }
        cx.notify();
    }

    fn hovered_turn(&self) -> Option<usize> {
        let row = self.hovered?;
        let marks = self.marks();
        let turn = marks.partition_point(|&position| position < row);
        (turn < marks.len() && marks.at(turn) == row).then_some(turn)
    }

    fn marks(&self) -> TurnRows<'_> {
        TurnRows {
            saved: self
                .index
                .as_ref()
                .map_or(&[], |index| &index.turns.user_rows[..self.indexed]),
            resident: &self.resident,
        }
    }
}

impl Render for Timeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.strokes = Strokes::default();
        let Some(session) = self.session.as_ref() else {
            return Empty.into_any_element();
        };
        let room = prefs::unscaled(self.height.unwrap_or(window.viewport_size().height), window)
            - TOP_INSET * 2.;
        let marks = self.marks();
        let (capacity, arrows) = mark_layout(room, marks.len());
        let slots = capacity.min(marks.len());
        if slots == 0 {
            return Empty.into_any_element();
        }
        let pitch = prefs::scaled(MARK_HEIGHT).to_pixels(window.rem_size());
        let (first, offset) = match self.held_row.and_then(|row| marks.center_at(row)) {
            Some(center) if slots < marks.len() => (
                display_marks(marks.len(), slots, center).start,
                (pitch * -self.held_phase).round(),
            ),
            _ => self.viewport.borrow().placement(marks.len(), slots, pitch),
        };
        let hovered = self.hovered_turn();
        let shown = first..first + slots;
        let before = shown.start;
        let after = marks.len() - shown.end;
        let active = &self.viewport.borrow().active;
        let above = !active.is_empty() && active.end <= shown.start;
        let below = !active.is_empty() && active.start >= shown.end;
        let step = shown.len().saturating_sub(1).max(1) as isize;
        // Resolve the session key once before constructing the marker tree.
        // Keep only flags so building interactive children can borrow cx anew.
        let bookmarked = marker_bookmarks(
            marks,
            shown.clone(),
            prefs::current(cx).sessions.bookmarks(session),
        );
        let strokes = Strokes {
            first,
            offset,
            bounds: shown
                .clone()
                .map(|_| Cell::new(Bounds::default()))
                .collect(),
        };
        let ticks = v_flex()
            .w_full()
            .flex_none()
            .relative()
            .top(offset)
            .children(shown.zip(bookmarked).map(|(turn, bookmarked)| {
                let row = marks.at(turn);
                marker(
                    &self.chat,
                    row,
                    turn,
                    (turn + 1 < marks.len()).then(|| marks.at(turn + 1)),
                    (strokes.bounds.clone(), turn - strokes.first),
                    {
                        let target = stroke_width(hovered.map(|h| h.abs_diff(turn)));
                        if motion::moves(cx) && !cx.reduce_motion() {
                            transition(
                                ElementId::NamedInteger("turn-wave".into(), row as u64),
                                target,
                                Transition::new(motion::BASE),
                                window,
                                cx,
                            )
                        } else {
                            target
                        }
                    },
                    bookmarked,
                    cx,
                )
            }));
        let body = v_flex()
            .id("chat-timeline")
            .size_full()
            .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
                let held = entered
                    .then(|| {
                        this.marks()
                            .held_row(this.strokes.first + this.strokes.bounds.len() / 2)
                    })
                    .flatten();
                if this.held_row.is_some() != held.is_some() || (!entered && this.hovered.is_some())
                {
                    this.held_phase = -this.strokes.offset / pitch;
                    this.held_row = held;
                    if !entered {
                        this.hovered = None;
                    }
                    cx.notify();
                }
            }))
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, window, cx| {
                let total = this.marks().len();
                let slots = this.strokes.bounds.len();
                let page = prefs::scaled(MARK_HEIGHT * slots as f32).to_pixels(window.rem_size());
                let delta = event
                    .delta
                    .pixel_delta_for_viewport(window.line_height(), size(page, page));
                if slots == 0
                    || total <= slots
                    || delta.y == px(0.)
                    || delta.x.abs() > delta.y.abs()
                {
                    return;
                }
                cx.stop_propagation();
                if this.held_row.is_none() {
                    this.held_phase = -this.strokes.offset / pitch;
                }
                this.shift(-prefs::unscaled(delta.y, window) / MARK_HEIGHT, cx);
            }))
            .justify_center()
            .when(arrows, |body| {
                body.child(page_arrow(-step, before, above, cx))
            })
            .child(div().w_full().flex_none().overflow_hidden().child(ticks))
            .when(arrows, |body| {
                body.child(page_arrow(step, after, below, cx))
            })
            .into_any_element();
        self.strokes = strokes;
        body
    }
}

fn valid_index(index: &AppTranscriptTurns, revision: &str, oldest_known_row: usize) -> bool {
    index.revision == revision
        && index.total >= oldest_known_row
        && index.user_rows.last().is_none_or(|&row| row < index.total)
        && index.user_rows.windows(2).all(|rows| rows[0] < rows[1])
}

fn document_range(chat: &Chat) -> Option<HistoryRange> {
    if chat.codex.is_some() {
        return None;
    }
    chat.history.range(&chat.session.transcript)
}

fn offset_rows(rows: Range<usize>, range: Option<HistoryRange>) -> Range<usize> {
    let offset = range.map_or(0, |range| range.start);
    rows.start + offset..rows.end + offset
}

fn user_rows(entries: &[Entry], start: usize) -> impl Iterator<Item = usize> + '_ {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.role == Role::User)
        .map(move |(row, _)| start + row)
}

/// Limit the scan to the intersection of the logical range and this window.
fn user_rows_in(
    entries: &[Entry],
    start: usize,
    wanted: Range<usize>,
) -> impl Iterator<Item = usize> + '_ {
    let first = wanted.start.saturating_sub(start).min(entries.len());
    let last = wanted.end.saturating_sub(start).min(entries.len());
    user_rows(entries.get(first..last).unwrap_or_default(), start + first)
}

#[derive(Clone, Copy)]
struct TurnRows<'a> {
    saved: &'a [usize],
    resident: &'a [usize],
}

impl TurnRows<'_> {
    fn len(self) -> usize {
        self.saved.len() + self.resident.len()
    }

    fn at(self, index: usize) -> usize {
        self.saved
            .get(index)
            .copied()
            .unwrap_or_else(|| self.resident[index - self.saved.len()])
    }

    // The saved index can insert thousands of earlier marks during a
    // hover. Keep the document row instead of an ordinal in the old index.
    fn held_row(self, center: usize) -> Option<usize> {
        let last = self.len().checked_sub(1)?;
        Some(self.at(center.min(last)))
    }

    fn center_at(self, row: usize) -> Option<usize> {
        let last = self.len().checked_sub(1)?;
        Some(self.partition_point(|&position| position < row).min(last))
    }

    fn partition_point(self, before: impl Fn(&usize) -> bool) -> usize {
        // A viewport in the live tail is past every saved turn. Route by
        // the boundary instead of searching the saved index and then the tail.
        if let Some((last, prefix)) = self.saved.split_last()
            && !before(last)
        {
            prefix.partition_point(before)
        } else {
            self.saved.len() + self.resident.partition_point(before)
        }
    }
}

fn turn_viewport(
    marks: TurnRows<'_>,
    scroller: &ChatScroller,
    range: Option<HistoryRange>,
) -> TurnViewport {
    if marks.len() == 0 {
        return TurnViewport::default();
    }
    let view = scroller.timeline_viewport();
    let rows = offset_rows(view.rows, range);
    let total_rows = range.map_or_else(|| scroller.row_count(), |range| range.total);
    let active = visible_marks(marks, rows.clone());
    if active.is_empty() {
        return TurnViewport::default();
    }
    // A turn can contain several replies or tools. Interpolate the two
    // measured edges in document coordinates, without reading offscreen rows.
    let edge = |turn: usize, row: usize, fraction: f32| {
        let start = marks.at(turn);
        let end = if turn + 1 < marks.len() {
            marks.at(turn + 1)
        } else {
            total_rows
        };
        let span = end.saturating_sub(start).max(1);
        turn as f64
            + ((row as f64 - start as f64 + f64::from(fraction)) / span as f64).clamp(0., 1.)
    };
    let before = edge(active.start, rows.start, view.clipped_top);
    let after = marks.len() as f64 - edge(active.end - 1, rows.end, -view.clipped_bottom);
    // Reserve space for the visible turns themselves. Unlike centering a
    // fixed window, this moves even near the first and last page.
    let progress = if before + after > 0. {
        before / (before + after)
    } else {
        0.
    };
    let focus = Some((marks.at(active.start), marks.at(active.end - 1)));
    TurnViewport {
        active,
        focus,
        progress,
    }
}

fn visible_marks(marks: TurnRows<'_>, rows: Range<usize>) -> Range<usize> {
    if rows.is_empty() {
        return 0..0;
    }
    // The first visible row may be the reply to a prompt above the viewport.
    let first = marks
        .partition_point(|&row| row <= rows.start)
        .saturating_sub(1);
    let end = marks.partition_point(|&row| row < rows.end);
    first..end
}

fn scroll_mark_window(
    total: usize,
    slots: usize,
    painted: usize,
    held_center: Option<usize>,
    steps: isize,
) -> (usize, usize) {
    // The next event can arrive before render updates Strokes::first.
    let first = held_center
        .map(|center| display_marks(total, slots, center).start)
        .unwrap_or_else(|| painted.min(total - slots));
    (first, first.saturating_add_signed(steps).min(total - slots))
}

fn mark_layout(room: f32, total: usize) -> (usize, bool) {
    let fits = ((room / MARK_HEIGHT) as usize).min(MAX_MARKS);
    // On tiny split panes preserve at least one mark and wheel navigation.
    if total <= fits || room < 2. * ARROW_HEIGHT + MARK_HEIGHT {
        return (fits, false);
    }
    (
        (((room - 2. * ARROW_HEIGHT) / MARK_HEIGHT) as usize).min(MAX_MARKS),
        true,
    )
}

fn focus_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        white()
    } else {
        cx.theme().foreground
    }
}

fn page_arrow(step: isize, hidden: usize, toward_focus: bool, cx: &Context<Timeline>) -> Div {
    // A blank slot at the boundary keeps every other hit target stationary.
    let slot = div().flex_none().w_full().h(prefs::scaled(ARROW_HEIGHT));
    if hidden == 0 {
        return slot;
    }
    let (id, label, icon) = if step < 0 {
        ("turns-up", "Предыдущие метки", IconName::ChevronUp)
    } else {
        ("turns-down", "Следующие метки", IconName::ChevronDown)
    };
    slot.child(
        Button::new(id)
            .accessibility_label(format!("{label} · ещё {hidden}"))
            .size_full()
            .cursor_pointer()
            .justify_start()
            .when(!toward_focus, |button| {
                button.opacity(0.6).hover(|button| button.opacity(0.8))
            })
            // Align the glyph to the resting tick, not the wider hit target.
            .child(
                div()
                    .flex()
                    .justify_center()
                    .w(prefs::scaled(MARK_WIDTH))
                    .child(
                        Icon::new(icon)
                            .xsmall()
                            .tone(IconTone::Custom(focus_color(cx))),
                    ),
            )
            .on_click(cx.listener(move |timeline, _, _, cx| {
                cx.stop_propagation();
                timeline.held_phase = 0.;
                timeline.shift(step as f32, cx);
            })),
    )
}

fn display_marks(count: usize, capacity: usize, center: usize) -> Range<usize> {
    let slots = count.min(capacity);
    let start = center.saturating_sub(slots / 2).min(count - slots);
    start..start + slots
}

fn marker_bookmarks(
    marks: TurnRows<'_>,
    shown: Range<usize>,
    saved: Option<&BTreeMap<usize, TurnBookmark>>,
) -> [bool; MAX_MARKS] {
    let mut flags = [false; MAX_MARKS];
    if let Some(saved) = saved {
        for (flag, turn) in flags.iter_mut().zip(shown) {
            *flag = saved.contains_key(&marks.at(turn));
        }
    }
    flags
}

fn stroke_width(distance: Option<usize>) -> f32 {
    match distance {
        Some(0) => 16.,
        Some(1) => 12.,
        Some(2) => 9.,
        Some(3) => 7.,
        _ => MARK_WIDTH,
    }
}

fn marker(
    chat: &WeakEntity<Chat>,
    row: usize,
    ordinal: usize,
    next: Option<usize>,
    stroke: (Rc<[Cell<Bounds<Pixels>>]>, usize),
    width: f32,
    bookmarked: bool,
    cx: &Context<Timeline>,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let preview_chat = chat.clone();
    let jump_chat = chat.clone();
    let bookmark_chat = chat.clone();
    let trigger = Button::new(ElementId::NamedInteger("chat-turn".into(), row as u64))
        .accessibility_label(format!("К сообщению пользователя {}", ordinal + 1))
        .w_full()
        .h_full()
        .justify_start()
        .cursor_pointer()
        .child(
            div()
                .relative()
                .w(prefs::scaled(width))
                .h(prefs::scaled(2.))
                .on_prepaint(move |bounds, _, _| stroke.0[stroke.1].set(bounds))
                .when(bookmarked, |mark| {
                    mark.child(
                        div()
                            .absolute()
                            .right(prefs::scaled(-3.))
                            .top_0()
                            .size(prefs::scaled(2.))
                            .bg(theme.foreground),
                    )
                }),
        )
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let _ = jump_chat.update(cx, |chat, cx| {
                next_bookmark_request(chat, cx);
                jump(chat, row, cx);
            });
        })
        .right_click_menu(move |menu, window, cx| {
            let Some(item) = marker_bookmark_item(&bookmark_chat, row, ordinal, cx) else {
                return menu;
            };
            bookmark_menu(menu.item(item), &bookmark_chat, window, cx)
        })
        .trigger_style(
            StyleRefinement::default()
                .w_full()
                .h(prefs::scaled(MARK_HEIGHT))
                .flex_none(),
        );
    let trigger = div()
        .id(("turn-hit", row))
        .w_full()
        .h(prefs::scaled(MARK_HEIGHT))
        .on_hover(cx.listener(move |this, entered: &bool, _, cx| {
            let next = if *entered {
                Some(row)
            } else {
                this.hovered.filter(|n| *n != row)
            };
            if this.hovered != next {
                this.hovered = next;
                cx.notify();
            }
        }))
        .child(trigger);
    hover_card::row(("turn-card", row).into(), trigger, cx)
        .flex_none()
        .h(prefs::scaled(MARK_HEIGHT))
        .content(move |_, window, cx| {
            let card = preview::card(&preview_chat, row, ordinal, next, window, cx);
            div()
                .id("turn-preview")
                .child(motion::switch_in(card, "turn-enter"))
        })
}

fn jump(chat: &mut Chat, row: usize, cx: &mut Context<Chat>) {
    let range = document_range(chat);
    let loaded =
        loaded_user_row(chat.display_transcript().entries(), row, range).map(|(local, _)| local);
    let can_seek = range.is_some_and(|range| row < range.total && !range.resident().contains(&row))
        && chat.history.turn_cursor().is_some()
        && chat.api.is_some();
    chat.scroller.update(cx, |scroll, cx| {
        if let Some(local) = loaded {
            scroll.jump_to_loaded_row(local, range.map(|_| row), cx);
        } else if can_seek {
            scroll.scroll_to_history(ScrollTarget { row, fraction: 0. }, cx);
        }
    });
}

fn loaded_user_row(
    entries: &[Entry],
    row: usize,
    range: Option<HistoryRange>,
) -> Option<(usize, &Entry)> {
    let local = row.checked_sub(range.map_or(0, |range| range.start))?;
    let entry = entries.get(local)?;
    (entry.role == Role::User).then_some((local, entry))
}

#[cfg(test)]
mod tests {
    #[test]
    fn marker_bookmarks_follow_visible_turns_across_the_saved_live_seam() {
        use super::{BTreeMap, MAX_MARKS, TurnBookmark, marker_bookmarks};
        let marks = TurnRows {
            saved: &[0, 7, 11],
            resident: &[18, 29, 71],
        };
        let shown = 1..5;
        let mut bookmarks = BTreeMap::from_iter([0usize, 7, 18, 20, 71].map(|row| {
            (
                row,
                TurnBookmark {
                    message_id: None,
                    revision: None,
                    title: row.to_string(),
                },
            )
        }));
        let flags = marker_bookmarks(marks, shown.clone(), Some(&bookmarks));
        assert_eq!(flags[..shown.len()], [true, false, true, false]);
        assert!(flags[shown.len()..].iter().all(|flag| !flag));
        bookmarks.remove(&7);
        let flags = marker_bookmarks(marks, shown.clone(), Some(&bookmarks));
        assert_eq!(flags[..shown.len()], [false, false, true, false]);
        assert_eq!(marker_bookmarks(marks, shown, None), [false; MAX_MARKS]);
    }

    use super::{
        AppTranscriptTurns, TurnRows, TurnViewport, display_marks, valid_index, visible_marks,
    };

    #[test]
    fn wave_falls_off_without_changing_the_hit_area() {
        let widths = (0..=4)
            .map(|d| super::stroke_width(Some(d)))
            .collect::<Vec<_>>();
        assert!(widths.windows(2).all(|w| w[0] > w[1]));
        assert_eq!(widths[4], super::stroke_width(None));
    }

    #[test]
    fn ruler_keeps_fractional_movement_across_slot_boundaries() {
        let pos = |origin: f64| {
            TurnViewport {
                active: 98..102,
                focus: Some((98, 101)),
                progress: origin / 136.,
            }
            .placement(200, 64, super::px(8.))
        };
        assert_eq!(pos(68.), (68, super::px(0.)));
        assert_eq!(pos(68.375), (68, super::px(-3.)));
        assert_eq!(pos(68.625), (69, super::px(3.)));
    }

    #[::core::prelude::v1::test]
    fn gutter_renders_measured_turns_without_followup_notification() {
        use ::gpui::TestAppContext;
        use gpui_kit::*;
        use proteus_contracts::app_protocol::AppTranscriptMessage;
        use std::{cell::Cell, rc::Rc};

        use super::Chat;
        use crate::ui::chat::Session;

        let mut app = TestAppContext::single();
        app.disable_accessibility();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
            cx.set_reduce_motion(true);
        });
        let visual = app.add_empty_window();
        visual.simulate_resize(size(px(1000.), px(660.)));
        let timeline = visual.update(|window, cx| {
            let mut session = Session::new("/synthetic/turn-range".into());
            let rows = (0..192)
                .map(|i| AppTranscriptMessage {
                    timestamp_ms: None,
                    message_id: Some(uuid::Uuid::from_u128(i + 1)),
                    role: "user".into(),
                    text: format!("Turn {i}"),
                    phase: None,
                    images: vec![],
                    subagent: None,
                    tool: None,
                    turn_metrics: None,
                    streaming: false,
                })
                .collect();
            let change = session.transcript.reset(rows);
            let chat = cx.new(|cx| {
                let mut chat = Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    session,
                    Rc::new(|_, _, _| None),
                    window,
                    cx,
                );
                chat.apply_change(change, cx);
                chat
            });
            let timeline = chat.read(cx).thread_view.read(cx).timeline.clone();
            window.replace_root(cx, |window, cx| {
                gpui_kit::component::Root::new(chat, window, cx)
            });
            timeline
        });
        let tick = |visual: &mut ::gpui::VisualTestContext| {
            visual.update(|window, cx| window.simulate_next_frame(cx));
            visual.run_until_parked();
        };
        for _ in 0..6 {
            tick(visual);
        }
        let notifications = Rc::new(Cell::new(0));
        let counter = notifications.clone();
        let _subscription = visual
            .update(|_, cx| cx.observe(&timeline, move |_, _| counter.set(counter.get() + 1)));
        let displayed = |visual: &mut ::gpui::VisualTestContext| {
            visual.update(|_, cx| {
                let state = timeline.read(cx);
                let visible = state.scroller.read(cx).timeline_rows();
                assert!(!visible.is_empty());
                assert_eq!(*state.rendered_active.borrow(), visible);
                let slots = state.strokes.first..state.strokes.first + state.strokes.bounds.len();
                assert!(slots.start <= visible.start && slots.end >= visible.end);
                assert!(
                    state
                        .strokes
                        .bounds
                        .iter()
                        .all(|bounds| bounds.get().size.width > px(0.))
                );
                visible
            })
        };
        let initial = displayed(visual);
        visual.update(|_, cx| {
            let state = timeline.read(cx);
            let width = state.strokes.bounds[0].get().size.width;
            assert!(
                state
                    .strokes
                    .bounds
                    .iter()
                    .all(|tick| tick.get().size.width == width)
            );
        });
        // Near the tail the old centered window kept the same 64 ticks
        // stationary. Compare the real screen position of one shared prompt.
        let tick_y = |visual: &mut ::gpui::VisualTestContext| {
            visual.update(|_, cx| {
                let state = timeline.read(cx);
                state.strokes.bounds[169 - state.strokes.first]
                    .get()
                    .center()
                    .y
            })
        };
        let mut previous_y = tick_y(visual);
        for delta in [180., 180., -120.] {
            visual.update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: point(px(500.), px(260.)),
                        delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                        touch_phase: TouchPhase::Moved,
                        ..Default::default()
                    }),
                    cx,
                );
            });
            tick(visual);
            assert_ne!(displayed(visual), initial);
            let next_y = tick_y(visual);
            assert!(
                (next_y - previous_y) * delta > px(0.),
                "{previous_y:?} -> {next_y:?} for {delta}"
            );
            previous_y = next_y;
        }
        // Move the entire button window twice while the gutter bounds stay
        // identical. Do not force a refresh: the retained child must notice
        // the layout-time write even when it occupied the same pixels.
        let scroller = visual.update(|_, cx| timeline.read(cx).scroller.clone());
        for row in [3, 100] {
            scroller.update(visual, |state, cx| state.jump_to_loaded_row(row, None, cx));
            tick(visual);
            assert!(displayed(visual).contains(&row));
        }
        assert_eq!(notifications.get(), 0);

        // The measured stroke must still sit on the native button for
        // the corresponding turn after reuse, hover and a reversal.
        let (target, hit) = visual.update(|_, cx| {
            let state = timeline.read(cx);
            let slot = state.strokes.bounds.len() / 6;
            (
                state.strokes.first + slot,
                state.strokes.bounds[slot].get().center(),
            )
        });
        assert!(!displayed(visual).contains(&target));
        visual.simulate_mouse_move(hit, None, Default::default());
        tick(visual);
        assert_eq!(
            visual.update(|_, cx| timeline.read(cx).hovered),
            Some(target)
        );
        visual.update(|_, cx| {
            let state = timeline.read(cx);
            assert_eq!(
                *state.rendered_active.borrow(),
                state.viewport.borrow().active
            );
            assert!(!state.rendered_active.borrow().contains(&target));
        });
        visual.simulate_mouse_move(point(px(500.), px(260.)), None, Default::default());
        tick(visual);
        assert!(!displayed(visual).contains(&target));
        visual.simulate_mouse_move(hit, None, Default::default());
        tick(visual);
        let first = visual.update(|_, cx| timeline.read(cx).strokes.first);
        let before = visual.update(|_, cx| scroller.read(cx).timeline_rows());
        for delta in [2., 54.] {
            visual.update(|window, cx| {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: hit,
                        delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                        touch_phase: TouchPhase::Moved,
                        ..Default::default()
                    }),
                    cx,
                );
            });
            tick(visual);
            visual.update(|_, cx| {
                let state = timeline.read(cx);
                let slot = target - state.strokes.first;
                let now = state.strokes.bounds[slot].get().center().y;
                if delta == 2. {
                    assert_eq!(now, hit.y + px(2.));
                } else {
                    assert!(state.strokes.first < first);
                }
                assert_eq!(scroller.read(cx).timeline_rows(), before);
            });
        }
        let (page_up, was) = visual.update(|window, cx| {
            let state = timeline.read(cx);
            let hit = state.strokes.bounds[0].get().center();
            let dy = crate::ui::prefs::scaled((super::MARK_HEIGHT + super::ARROW_HEIGHT) / 2.)
                .to_pixels(window.rem_size());
            (point(hit.x, hit.y - dy), state.strokes.first)
        });
        visual.simulate_mouse_move(page_up, None, Default::default());
        tick(visual);
        visual.simulate_click(page_up, Default::default());
        tick(visual);
        visual.update(|_, cx| {
            let state = timeline.read(cx);
            assert_eq!(
                state.strokes.first,
                was.saturating_sub(state.strokes.bounds.len() - 1)
            );
            assert_eq!(scroller.read(cx).timeline_rows(), before);
            assert!(state.rendered_active.borrow().is_empty());
        });
        // No mouse exit: follow real chat movement out of a manually browsed
        // window, then reverse across the other edge while still hovering.
        for row in [160, 4, 100] {
            scroller.update(visual, |state, cx| state.jump_to_loaded_row(row, None, cx));
            tick(visual);
            assert!(displayed(visual).contains(&row));
        }
        visual.simulate_mouse_move(point(px(500.), px(260.)), None, Default::default());
        tick(visual);
        visual.simulate_mouse_move(hit, None, Default::default());
        tick(visual);
        visual.simulate_click(hit, Default::default());
        tick(visual);
        visual.update(|_, cx| {
            let state = timeline.read(cx);
            assert!(state.scroller.read(cx).timeline_rows().contains(&target));
            crate::ui::prefs::update_settings(cx, |prefs| prefs.view.turn_markers = false);
        });
        tick(visual);
        visual.update(|_, cx| {
            assert!(timeline.read(cx).strokes.bounds.is_empty());
            assert!(timeline.read(cx).held_row.is_none());
            assert_eq!(timeline.read(cx).marks().len(), 0);
            crate::ui::prefs::update_settings(cx, |prefs| prefs.view.turn_markers = true);
        });
        tick(visual);
        visual.update(|_, cx| assert!(!timeline.read(cx).strokes.bounds.is_empty()));
    }

    #[::core::prelude::v1::test]
    fn turn_index_only_retries_on_stream_recovery() {
        use ::gpui::TestAppContext;
        use gpui_kit::*;
        use proteus_contracts::app_protocol::{AppTranscriptMessage, AppTranscriptPage};

        use super::{Api, Chat};
        use crate::connection::PumpItem;
        use crate::ui::chat::Session;

        let mut app = TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        let chat = window.update(|window, cx| {
            cx.new(|cx| {
                Chat::base(
                    Some(Api::new("http://127.0.0.1:1", "unused")),
                    WeakEntity::new_invalid(),
                    Session::new("/synthetic/turn-index-retry".into()),
                    std::rc::Rc::new(|_, _, _| None),
                    window,
                    cx,
                )
            })
        });
        let timeline = chat.update(&mut app, |chat, cx| {
            chat.apply_saved_tail(
                AppTranscriptPage {
                    revision: "saved".into(),
                    start: 1,
                    total: 2,
                    base: None,
                    messages: vec![AppTranscriptMessage {
                        message_id: None,
                        role: "assistant".into(),
                        text: "saved reply".into(),
                        timestamp_ms: None,
                        phase: None,
                        images: vec![],
                        tool: None,
                        subagent: None,
                        turn_metrics: None,
                        streaming: false,
                    }],
                },
                cx,
            );
            chat.thread_view.read(cx).timeline.clone()
        });
        let stream = |app: &mut TestAppContext, item| {
            chat.update(app, |chat, cx| {
                // Keep stream events real but don't launch config HTTP.
                let api = chat.api.take();
                chat.apply(item, cx);
                chat.api = api;
            });
        };
        let begin = |app: &mut TestAppContext| {
            // Enter the same attempt state as a viewport sync, without HTTP or timers.
            timeline.update(app, |this, cx| {
                this.begin_index(chat.read(cx)).map(|(_, key)| key)
            })
        };
        let fail = |app: &mut TestAppContext, key| {
            timeline.update(app, |this, cx| {
                this.finish_index(key, Err(anyhow::anyhow!("endpoint unavailable")), cx);
            });
        };
        let disconnect = |app: &mut TestAppContext| {
            stream(app, PumpItem::Disconnected("fixture disconnect".into()));
        };

        let first = begin(&mut app).unwrap();
        fail(&mut app, first);
        stream(&mut app, PumpItem::Connected); // initial connection
        assert!(begin(&mut app).is_none());
        disconnect(&mut app);
        assert!(begin(&mut app).is_none());
        stream(&mut app, PumpItem::Connected);
        let second = begin(&mut app).unwrap();

        disconnect(&mut app);
        stream(&mut app, PumpItem::Connected); // request still in flight
        assert!(begin(&mut app).is_none(), "must not issue a duplicate");
        fail(&mut app, second);
        let third = begin(&mut app).unwrap();
        stream(&mut app, PumpItem::Connected); // duplicate, not a recovery
        fail(&mut app, third);
        for _ in 0..3 {
            assert!(
                begin(&mut app).is_none(),
                "do not retry at rendering cadence"
            );
        }

        disconnect(&mut app);
        stream(&mut app, PumpItem::Connected);
        let fourth = begin(&mut app).unwrap();
        disconnect(&mut app);
        stream(&mut app, PumpItem::Connected);
        timeline.update(&mut app, |this, cx| {
            this.finish_index(
                fourth,
                super::VerifiedTurns::new(
                    AppTranscriptTurns {
                        revision: "saved".into(),
                        total: 2,
                        user_rows: vec![0],
                    },
                    "saved",
                ),
                cx,
            );
            assert_eq!(this.index.as_ref().unwrap().turns.user_rows, [0]);
            assert_eq!(this.marks().saved, [0]);
        });
        assert!(
            begin(&mut app).is_none(),
            "successful in-flight result needs no retry"
        );
    }

    #[::core::prelude::v1::test]
    fn index_arrival_retains_the_held_marker_in_a_long_open_chat() {
        let local = TurnRows {
            saved: &[],
            resident: &[49_863, 49_884, 49_917, 49_960],
        };
        let held_row = local.held_row(2).unwrap();
        let saved: Vec<_> = (0..49_850).step_by(3).collect();
        let indexed = TurnRows {
            saved: &saved,
            resident: local.resident,
        };
        let center = indexed.center_at(held_row).unwrap();
        assert_eq!(center, saved.len() + 2);
        assert_eq!(indexed.at(center), 49_917);

        // If eviction removed the center, retain the nearest following marker.
        let trimmed = TurnRows {
            saved: &[],
            resident: &[49_863, 49_960],
        };
        assert_eq!(trimmed.center_at(held_row), Some(1));
        assert_eq!(trimmed.center_at(99_999), Some(1));
        assert_eq!(
            TurnRows {
                saved: &[],
                resident: &[],
            }
            .center_at(held_row),
            None,
        );
    }

    #[test]
    fn all_visible_turns_light_even_when_the_first_prompt_is_above_the_view() {
        let marks = TurnRows {
            saved: &[2, 7],
            resident: &[11, 17],
        };
        assert_eq!(visible_marks(marks, 6..15), 0..3);
        assert_eq!(visible_marks(marks, 7..11), 1..2);
        assert_eq!(visible_marks(marks, 1..2), 0..0);
        assert_eq!(visible_marks(marks, 20..21), 3..4);
    }

    #[test]
    fn named_index_stays_complete_when_the_resident_turns_change_pages() {
        let index = AppTranscriptTurns {
            revision: "current".into(),
            total: 121,
            user_rows: vec![2, 12, 20, 33, 52, 61, 76, 90, 119],
        };
        assert!(valid_index(&index, "current", 71));
        assert!(!valid_index(&index, "other", 71));
        assert!(!valid_index(&index, "current", 122));
        let marks = TurnRows {
            saved: &index.user_rows,
            resident: &[],
        };
        for (rows, expected) in [(71..83, 5..7), (19..30, 1..3), (91..105, 7..8)] {
            let active = visible_marks(marks, rows);
            assert_eq!(active, expected);
            let displayed: Vec<_> = display_marks(marks.len(), 12, active.start)
                .map(|turn| marks.at(turn))
                .collect();
            assert_eq!(displayed, index.user_rows);
        }
    }

    #[test]
    fn invalid_indices_cannot_supply_history_jump_targets() {
        for rows in [vec![1, 1], vec![2, 0], vec![4]] {
            let index = AppTranscriptTurns {
                revision: "current".into(),
                total: 4,
                user_rows: rows,
            };
            assert!(!valid_index(&index, "current", 0));
        }
    }
    #[test]
    fn crowded_timeline_moves_a_bounded_contiguous_window() {
        assert_eq!(display_marks(0, 16, 0), 0..0);
        assert_eq!(display_marks(2, 16, 1), 0..2);
        assert_eq!(display_marks(100_000, 16, 0), 0..16);
        assert_eq!(display_marks(100_000, 16, 500), 492..508);
        assert_eq!(display_marks(100_000, 16, 501), 493..509);
        assert_eq!(display_marks(100_000, 16, 99_999), 99_984..100_000);
    }

    #[test]
    fn crowded_timeline_keeps_visible_turns_in_the_window() {
        for start in 0..=97 {
            let active = start..start + 3;
            let view = TurnViewport {
                active: active.clone(),
                focus: Some((start, start + 2)),
                progress: start as f64 / 97.,
            };
            let (first, _) = view.placement(100, 16, super::px(8.));
            assert!(first <= active.start && first + 16 >= active.end);
        }
    }

    #[test]
    fn only_the_same_revision_or_its_certified_prefix_can_reuse_a_bookmark_row() {
        use proteus_contracts::app_protocol::{AppTranscriptBase, AppTranscriptCursor};

        let cursor = AppTranscriptCursor {
            revision: "now".into(),
            before: 50,
            base: Some(AppTranscriptBase {
                revision: "previous".into(),
                common_prefix: 24,
            }),
        };
        assert!(super::bookmarks::bookmark_revision_matches(
            &cursor,
            Some("now"),
            36
        ));
        assert!(super::bookmarks::bookmark_revision_matches(
            &cursor,
            Some("previous"),
            23
        ));
        assert!(!super::bookmarks::bookmark_revision_matches(
            &cursor,
            Some("previous"),
            24
        ));
        assert!(!super::bookmarks::bookmark_revision_matches(
            &cursor,
            Some("old"),
            3
        ));
        assert!(!super::bookmarks::bookmark_revision_matches(
            &cursor, None, 3
        ));
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn arrows_only_consume_slots_when_the_mark_window_overflows() {
    assert_eq!(mark_layout(80., 10), (10, false));
    assert_eq!(mark_layout(80., 11), (6, true));
    assert_eq!(mark_layout(720., 65), (64, true));
    assert_eq!(mark_layout(32., 65), (4, false));
    assert_eq!(mark_layout(40., 65), (1, true));
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn timeline_wheel_steps_accumulate_before_a_new_paint() {
    let (first, next) = scroll_mark_window(100, 8, 10, None, 3);
    assert_eq!((first, next), (10, 13));
    // The second wheel event arrives before Strokes::first is redrawn.
    let (first, next) = scroll_mark_window(100, 8, 10, Some(next + 4), 3);
    assert_eq!((first, next), (13, 16));
    let (first, next) = scroll_mark_window(100, 8, 10, Some(next + 4), -4);
    assert_eq!((first, next), (16, 12));
    assert_eq!(scroll_mark_window(100, 8, 10, Some(96), 5), (92, 92));
}
