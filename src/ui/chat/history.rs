//! A live tail and a bounded, bidirectional window over persisted transcript pages.
use std::ops::Range;

use super::Chat;
use super::row_layout::{Direction, HistoryRange, ScrollTarget};
use crate::transcript::{Change, Transcript, window_changes};
use gpui_kit::*;
use proteus_contracts::app_protocol::{
    AppTranscriptCursor, AppTranscriptMessage, AppTranscriptPage, HISTORY_PAGE_ROWS as PAGE_ROWS,
    MAX_HISTORY_PAGE_ROWS as BROWSE_ROWS,
};

mod context;
mod folded;
use context::ContextSeek;
mod height_key;

const CACHE_ROWS: usize = 200;
const CACHE_BYTES: usize = 8 * 1024 * 1024;

/// A nonempty reply must end exactly at the requested revision's exclusive
/// edge, within the reply's declared document.
/// Each reader separately checks its current window, limits and identity.
pub(super) fn page_matches(cursor: &AppTranscriptCursor, page: &AppTranscriptPage) -> bool {
    page.revision == cursor.revision
        && cursor.before <= page.total
        && !page.messages.is_empty()
        && page.start.checked_add(page.messages.len()) == Some(cursor.before)
}

/// A fractional target on a clipped edge needs its neighboring page before
/// that row can supply an authoritative native height.
fn seek_context(range: HistoryRange, target: ScrollTarget) -> Option<Direction> {
    if target.fraction == 0. {
        None
    } else if target.row == range.start && range.start > 0 {
        Some(Direction::Older)
    } else if target.row + 1 == range.resident().end && range.resident().end < range.total {
        Some(Direction::Newer)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HistoryRead {
    Live,
    Saved { tail: bool },
}

#[derive(Default)]
pub(super) struct History {
    cursor: Option<AppTranscriptCursor>,
    archive: Option<HistoryWindow>,
    /// A snapshot can replace raw row identities without changing the visible
    /// window's indices. Paging alone never queues this document-level rebase.
    height_rebase: Option<Option<usize>>,
    /// Live-tail text may change while the immutable archive revision stays
    /// the same. It still invalidates sizes retained from an earlier visit.
    height_tail: Option<usize>,
    epoch: u64,
    /// Saved reads keep their slot until physical completion even after
    /// their snapshot generation no longer allows the result to be used.
    pending_read: Option<(u64, HistoryRead)>,
    seek: Option<ScrollTarget>,
    context_seek: Option<ContextSeek>,
}

struct HistoryWindow {
    start: usize,
    transcript: Transcript,
    /// A live edit overlapped rows in this frozen reading window.
    unseen_edit: bool,
}

impl HistoryWindow {
    fn end(&self) -> usize {
        self.start + self.transcript.entries().len()
    }

    fn prepend_browsed(&mut self, page: AppTranscriptPage, visible: Range<usize>) -> Vec<Change> {
        let count = page.messages.len();
        let entries = self.transcript.entries();
        let removed = trim_range(
            count + entries.len(),
            Direction::Older,
            visible.start + count..visible.end + count,
            None,
            |row, left| {
                if row < count {
                    crate::transcript::incoming_budget_after(&page.messages[row], left)
                } else {
                    entries[row - count].budget_after(left)
                }
            },
        );
        let removal = if removed.is_empty() {
            None
        } else {
            // The incoming page is protected. Retire only the unseen suffix
            // before inserting it, so a full rolling window can reuse those slots.
            self.transcript
                .remove(removed.start - count..removed.end - count);
            Some(Change::Spliced {
                start: removed.start,
                removed: removed.len(),
                inserted: 0,
            })
        };
        self.start = page.start;
        let mut changes = vec![self.transcript.prepend_archive_page(page.messages)];
        // The native list still sees a prepend followed by a tail trim.
        changes.extend(removal);
        changes
    }

    fn trim(
        &mut self,
        direction: Direction,
        visible: Range<usize>,
        charged: Option<ChargedRows>,
    ) -> Option<Change> {
        let entries = self.transcript.entries();
        let removed = trim_range(entries.len(), direction, visible, charged, |row, left| {
            entries[row].budget_after(left)
        });
        if removed.is_empty() {
            return None;
        }
        self.start += removed.start.eq(&0).then_some(removed.len()).unwrap_or(0);
        Some(self.transcript.remove(removed))
    }
}

/// A context seek already counted these consecutive rows on the retained edge.
struct ChargedRows {
    count: usize,
    bytes: usize,
}

/// Identify rows to evict without taking ownership of their payloads.
fn trim_range(
    rows: usize,
    direction: Direction,
    visible: Range<usize>,
    charged: Option<ChargedRows>,
    budget_after: impl Fn(usize, usize) -> Option<usize>,
) -> Range<usize> {
    // Rows outside the cardinality limit can be dropped without walking
    // their payload, provided the active page and visible rows stay intact.
    let limit = CACHE_ROWS.max(PAGE_ROWS);
    let mut keep = match direction {
        Direction::Older => 0..rows.min(limit.max(visible.end)),
        Direction::Newer => rows.saturating_sub(limit).min(visible.start)..rows,
    };
    // A page and the visible rows are indivisible. A large row is never truncated.
    let required = match direction {
        Direction::Older => visible.end.max(PAGE_ROWS),
        Direction::Newer => rows.saturating_sub(visible.start).max(PAGE_ROWS),
    };
    if keep.len() > required {
        // The sum is sufficient only if all charged rows are required: if
        // their sum exhausts the budget, any earlier cutoff is immaterial.
        let (count, bytes) = charged
            .filter(|edge| edge.count <= required)
            .map_or((0, 0), |edge| (edge.count, edge.bytes));
        let fitting = CACHE_BYTES.checked_sub(bytes).map_or(0, |mut left| {
            // Scan from the edge we keep; extending it can only add bytes.
            let fits = |&row: &usize| {
                let Some(next) = budget_after(row, left) else {
                    return false;
                };
                left = next;
                true
            };
            count
                + match direction {
                    Direction::Older => (keep.start + count..keep.end).take_while(fits).count(),
                    Direction::Newer => (keep.start..keep.end - count)
                        .rev()
                        .take_while(fits)
                        .count(),
                }
        });
        let retained = fitting.max(required);
        match direction {
            Direction::Older => keep.end = retained,
            Direction::Newer => keep.start = keep.end - retained,
        }
    }
    match direction {
        Direction::Older => keep.end..rows,
        Direction::Newer => 0..keep.start,
    }
}

/// A disclosure can change earlier rows (folded reasoning, a tool's peer).
/// Visit disclosures in row order, but merge every span they reach backwards.
fn disclosed_ranges(
    entries: &[crate::transcript::Entry],
    is_disclosed: impl Fn(u64) -> bool,
) -> Vec<Range<usize>> {
    let mut excluded: Vec<Range<usize>> = Vec::new();
    for (row, entry) in entries.iter().enumerate() {
        if is_disclosed(entry.key) {
            // Every tool in an open chain is an anchor. Avoid rescanning its
            // whole run for each member. Task aliases may reach other rows.
            if excluded.last().is_some_and(|span| span.contains(&row))
                && entry
                    .tool
                    .as_deref()
                    .is_some_and(|tool| !crate::transcript::subagent::is_task(tool))
            {
                continue;
            }
            let mut rows = crate::transcript::affected_rows(entries, row);
            // Each span contains its visited row: only the suffix can intersect.
            while let Some(previous) = excluded.pop_if(|last| last.end >= rows.start) {
                rows.start = rows.start.min(previous.start);
                rows.end = rows.end.max(previous.end);
            }
            excluded.push(rows);
        }
    }
    excluded
}

fn seek_page_end(row: usize, live_start: usize) -> usize {
    row.saturating_add(PAGE_ROWS / 2).min(live_start)
}

impl History {
    fn take_height_rebase(&mut self) -> Option<Option<usize>> {
        self.height_rebase.take()
    }

    fn take_live_height_rows(&mut self) -> Option<Range<usize>> {
        self.height_tail.take().map(|start| start..usize::MAX)
    }

    fn queue_height_rebase(&mut self, prefix: Option<usize>) {
        if prefix == Some(usize::MAX) {
            return;
        }
        // The final unchanged row may acquire a footer when its successor
        // changes. Old sizes remain estimates; do not keep it as a proven
        // unchanged measurement across the new document generation.
        let prefix = prefix.map(|prefix| prefix.saturating_sub(1));
        self.height_rebase = Some(match self.height_rebase.take() {
            None => prefix,
            Some(previous) => previous.zip(prefix).map(|(a, b)| a.min(b)),
        });
    }

    pub(super) fn live_start(&self) -> usize {
        self.cursor.as_ref().map_or(0, |cursor| cursor.before)
    }

    pub(super) fn window_start(&self) -> usize {
        self.archive
            .as_ref()
            .map_or_else(|| self.live_start(), |window| window.start)
    }

    pub(super) fn mutable_tail(&self) -> Range<usize> {
        self.live_start().saturating_sub(1)..usize::MAX
    }

    pub(super) fn seeking(&self) -> bool {
        self.seek.is_some()
    }
    fn loading(&self) -> bool {
        self.pending_read.is_some_and(|(id, _)| id == self.epoch)
    }

    pub(super) fn page_blocked(&self) -> bool {
        self.loading() || self.seek.is_some()
    }

    pub(super) fn request_pending(&self) -> bool {
        self.page_blocked() || self.context_seek.is_some()
    }

    pub(super) fn read_in_flight(&self) -> bool {
        self.pending_read.is_some()
    }

    pub(super) fn saved_tail_read(&self) -> Option<u64> {
        let (id, read) = self.pending_read?;
        matches!(read, HistoryRead::Saved { tail: true }).then_some(id)
    }

    pub(super) fn begin_request(&mut self, read: HistoryRead) -> Option<u64> {
        if self.read_in_flight() {
            return None;
        }
        self.epoch += 1;
        self.pending_read = Some((self.epoch, read));
        Some(self.epoch)
    }

    pub(super) fn finish_request(&mut self, request: u64) -> Option<(HistoryRead, bool)> {
        let (_, read) = self.pending_read.take_if(|(id, _)| *id == request)?;
        Some((read, self.epoch == request))
    }

    /// A replaced backend cannot complete a read in this history. Unlike
    /// canceling a seek, it may not keep the new connection's read slot busy.
    pub(super) fn retire_read_connection(&mut self) {
        self.invalidate_request();
        self.pending_read = None;
    }

    fn invalidate_request(&mut self) {
        self.epoch += 1;
        if matches!(self.pending_read, Some((_, HistoryRead::Live))) {
            self.pending_read = None;
        }
    }

    pub(super) fn displayed<'a>(&'a self, live: &'a Transcript) -> &'a Transcript {
        self.archive
            .as_ref()
            .map_or(live, |window| &window.transcript)
    }

    pub(super) fn archived(&self) -> bool {
        self.archive.is_some()
    }

    pub(super) fn note_live_change(&mut self, change: Change) -> bool {
        let row = match change {
            Change::Updated(row) | Change::Spliced { start: row, .. } => self.live_start() + row,
            Change::None | Change::Pushed => return false,
        };
        let Some(window) = &mut self.archive else {
            return false;
        };
        if row >= window.end() || (row < window.start && matches!(change, Change::Updated(_))) {
            return false;
        }
        !std::mem::replace(&mut window.unseen_edit, true)
    }

    /// Request the page before the displayed window, without moving it.
    pub(super) fn older_cursor(&self) -> Option<AppTranscriptCursor> {
        let cursor = self.cursor.as_ref()?;
        let before = self.window_start();
        (before != 0).then(|| AppTranscriptCursor {
            before,
            ..cursor.clone()
        })
    }

    pub(super) fn turn_cursor(&self) -> Option<&AppTranscriptCursor> {
        self.cursor.as_ref().filter(|cursor| cursor.before > 0)
    }

    pub(super) fn at_live_tail(&self, live: &Transcript) -> bool {
        self.range(live).is_none_or(HistoryRange::at_tail)
    }

    pub(super) fn range(&self, live: &Transcript) -> Option<HistoryRange> {
        // No cursor still means a virtual list with unmeasured earlier rows.
        let rows = self.displayed(live).entries().len();
        if rows == 0 {
            return None;
        }
        Some(HistoryRange {
            start: self.window_start(),
            rows,
            total: self.live_start() + live.entries().len(),
        })
    }

    fn shared_prefix(&self, next: Option<&AppTranscriptCursor>) -> Option<usize> {
        match (&self.cursor, next) {
            (Some(old), Some(next)) if old.revision == next.revision => Some(usize::MAX),
            (Some(old), Some(next)) => next
                .base
                .as_ref()
                .filter(|base| base.revision == old.revision)
                .map(|base| base.common_prefix),
            _ => None,
        }
    }

    /// A turn can push the reading row out of the live page before the
    /// requested older page arrives. Freeze only verified history, within
    /// the same bounds as ordinary paging. The new live page stays separate.
    pub(super) fn retain_evicted_reader(
        &mut self,
        live: &Transcript,
        next: Option<&AppTranscriptCursor>,
        visible: Range<usize>,
    ) -> Option<Change> {
        let start = self.live_start();
        if self.archived() || visible.is_empty() || start + visible.start >= next?.before {
            return None;
        }
        let rows = live.entries();
        let verified = self
            .shared_prefix(next)?
            .saturating_sub(start)
            .min(rows.len());
        if visible.start >= verified {
            return None;
        }
        let keep = trim_range(verified, Direction::Older, visible, None, |i, left| {
            rows[i].budget_after(left)
        })
        .start;
        let mut transcript = live.empty_window();
        transcript.complete_history_window(live, keep);
        self.archive = Some(HistoryWindow {
            start,
            transcript,
            unseen_edit: false,
        });
        (keep < rows.len()).then_some(Change::Spliced {
            start: keep,
            removed: rows.len() - keep,
            inserted: 0,
        })
    }

    pub(super) fn apply(
        &mut self,
        live: &mut Transcript,
        messages: Vec<AppTranscriptMessage>,
        next: Option<AppTranscriptCursor>,
    ) -> (Change, Vec<Change>) {
        let old_live_start = self.live_start();
        let prefix = self.shared_prefix(next.as_ref());
        self.queue_height_rebase(prefix);
        // The verified prefix is independent of the incoming live rows. Drop any
        // invalid archive suffix before allocating text for the new live tail.
        let preserved = match (&mut self.archive, prefix) {
            (Some(window), Some(prefix)) if prefix > window.start => {
                let keep = prefix - window.start;
                let rows = window.transcript.entries().len();
                Some((keep < rows).then(|| window.transcript.remove(keep..rows)))
            }
            _ => None,
        };
        let starts = self
            .cursor
            .as_ref()
            .zip(next.as_ref())
            .map(|(old, new)| (old.before, new.before));
        let (change, live_display, live_splice) =
            live.reset_window(messages, !self.archived(), starts);
        if change != Change::None {
            let next_start = next.as_ref().map_or(0, |cursor| cursor.before);
            let start = old_live_start.min(next_start).saturating_sub(1);
            self.height_tail = Some(self.height_tail.map_or(start, |old| old.min(start)));
        }
        let display = match preserved {
            Some(trim) => trim.into_iter().collect(),
            None if self.archive.is_some() => self.latest(live),
            None if live_display.is_empty() => vec![Change::None],
            None => live_display,
        };
        // A late footer alone does not mark the frozen window as out of date.
        if let Some(change @ Change::Spliced { .. }) = live_splice {
            self.note_live_change(change);
        }
        self.cursor = next;
        self.invalidate_request();
        self.seek = None;
        self.context_seek = None;
        (change, display)
    }

    fn latest(&mut self, live: &Transcript) -> Vec<Change> {
        self.invalidate_request();
        self.seek = None;
        self.context_seek = None;
        self.archive.take().map_or_else(Vec::new, |window| {
            window_changes(window.transcript.entries(), live.entries())
        })
    }

    fn request(&self, direction: Direction, live: &Transcript) -> Option<AppTranscriptCursor> {
        if direction == Direction::Older {
            return self.older_cursor();
        }
        let cursor = self.cursor.as_ref()?;
        let end = self.archive.as_ref()?.end();
        // The overlap with the live tail is already in memory.
        (end < cursor.before).then(|| AppTranscriptCursor {
            before: (end + PAGE_ROWS).min(cursor.before + live.entries().len()),
            ..cursor.clone()
        })
    }

    /// A recovered exchange may start at a reply or a tool, even when the
    /// final cursor has no older rows. Keep the same placement through
    /// verification without inferring a page number from the first row.
    fn align_short_tail(&self, live: &Transcript) -> bool {
        use crate::transcript::Role;

        !self.archived()
            && (self.live_start() > 0
                || live.entries().first().is_some_and(|row| {
                    matches!(row.role, Role::Assistant | Role::Reasoning)
                        || row.tool.is_some()
                        || row.subagent.is_some()
                }))
    }

    fn can_fill_startup_tail(&self, live: &Transcript) -> bool {
        // A folded tool or reasoning row can hold megabytes behind a single
        // line. Let the measured footer decide whether the viewport is full.
        // Only a literal user message can take the old large-text shortcut.
        let entries = live.entries();
        self.live_start() > 0
            && !self.archived()
            && entries.len() < CACHE_ROWS
            && !entries.iter().any(|entry| {
                entry.role == crate::transcript::Role::User && entry.text.len() > 128 * 1024
            })
    }

    /// Return the list edit and whether we admitted the entire reply. A
    /// partial fit ends prefetch: another page would retry the same large row.
    fn prepend_startup_page(
        &mut self,
        live: &mut Transcript,
        requested: &AppTranscriptCursor,
        page: AppTranscriptPage,
    ) -> Option<(Change, bool)> {
        let cursor = self.cursor.as_mut()?;
        if self.archive.is_some()
            || cursor.before != requested.before
            || cursor.revision != requested.revision
            || !page_matches(requested, &page)
            || page.messages.len() > PAGE_ROWS
        {
            return None;
        }
        // The live tail can grow while the request is in flight. Admit only
        // its contiguous neighbour; never skip rows at either budget limit.
        let room = CACHE_ROWS.saturating_sub(live.entries().len());
        let (change, inserted) = live.prepend_within_budget(page.messages, room, CACHE_BYTES)?;
        cursor.before -= inserted;
        Some((change, cursor.before == page.start))
    }

    fn accept_page(
        &mut self,
        live: &Transcript,
        direction: Direction,
        requested: &AppTranscriptCursor,
        page: AppTranscriptPage,
        visible: Range<usize>,
    ) -> Option<Vec<Change>> {
        if self.cursor.as_ref()?.revision != requested.revision || !page_matches(requested, &page) {
            return None;
        }
        let loaded_count = page.messages.len();
        let visible = self.context_visible(visible);
        if direction == Direction::Older
            && self.archive.is_none()
            && requested.before == self.live_start()
        {
            return Some(self.accept_first_older(live, page, visible));
        }
        // Only an adjacent older page can leave the live view. Other pages
        // must already have an archive to extend.
        let window = self.archive.as_mut()?;
        let (change, visible) = match direction {
            Direction::Older if requested.before == window.start && self.context_seek.is_none() => {
                return Some(window.prepend_browsed(page, visible));
            }
            Direction::Older if requested.before == window.start => {
                let count = page.messages.len();
                window.start = page.start;
                (
                    window.transcript.prepend_archive_page(page.messages),
                    visible.start + count..visible.end + count,
                )
            }
            Direction::Newer if page.start == window.end() => {
                (window.transcript.append_page(page.messages, live), visible)
            }
            _ => return None,
        };
        let mut changes = vec![change];
        let charged = self.context_seek.as_mut().map(|seek| {
            let entries = window.transcript.entries();
            let loaded = match direction {
                Direction::Older => &entries[..loaded_count],
                Direction::Newer => &entries[entries.len() - loaded_count..],
            };
            seek.loaded(loaded)
        });
        if let Some(change) = window.trim(direction, visible, charged) {
            changes.push(change);
        }
        Some(changes)
    }

    fn accept_first_older(
        &mut self,
        live: &Transcript,
        page: AppTranscriptPage,
        visible: Range<usize>,
    ) -> Vec<Change> {
        let count = page.messages.len();
        // This is a display window, with the same key space as a seek page.
        let mut transcript = live.empty_window();
        let mut changes = vec![transcript.prepend(page.messages)];
        let rows = count + live.entries().len();
        let charged = self
            .context_seek
            .as_mut()
            .map(|seek| seek.loaded(&transcript.entries()[..count]));
        let removed = trim_range(
            rows,
            Direction::Older,
            visible.start + count..visible.end + count,
            charged,
            |row, left| {
                if row < count {
                    transcript.entries()[row].budget_after(left)
                } else {
                    live.entries()[row - count].budget_after(left)
                }
            },
        );
        // The whole older page is inside the required visible-prefix bound.
        // Clone only live rows that remain after the corresponding trim.
        transcript.complete_history_window(live, removed.start - count);
        self.archive = Some(HistoryWindow {
            start: page.start,
            transcript,
            unseen_edit: false,
        });
        if !removed.is_empty() {
            changes.push(Change::Spliced {
                start: removed.start,
                removed: removed.len(),
                inserted: 0,
            });
        }
        changes
    }

    fn merge_tail(&mut self, live: &Transcript, visible: Range<usize>) -> Vec<Change> {
        let visible = self.context_visible(visible);
        let Some(cursor) = &self.cursor else {
            return Vec::new();
        };
        let Some(window) = &mut self.archive else {
            return Vec::new();
        };
        let offset = window.end().saturating_sub(cursor.before);
        if offset >= live.entries().len() {
            // A folded live tail can fit below older, still-visible rows.
            // Dropping that prefix would remove the reading anchor.
            if window.start.saturating_add(visible.start) < cursor.before {
                return Vec::new();
            }
            return self.latest(live);
        }
        let tail = &live.entries()[offset..];
        let cached = window.transcript.entries();
        let before = cached.len();
        let charged = self.context_seek.as_mut().map(|seek| seek.loaded(tail));
        let dropped = trim_range(
            before + tail.len(),
            Direction::Newer,
            visible,
            charged,
            |row, left| {
                cached
                    .get(row)
                    .unwrap_or_else(|| &tail[row - before])
                    .budget_after(left)
            },
        )
        .len();
        if dropped == 0 {
            return vec![window.transcript.append_known(tail)];
        }
        window.start += dropped;
        let removal = window.transcript.remove(0..dropped.min(before));
        let append = window
            .transcript
            .append_known(&tail[dropped.saturating_sub(before)..]);
        if dropped < before {
            // The live seam is measured against the final transcript. Apply
            // the head trim first so the append's old edge lands on that seam.
            return vec![removal, append];
        }
        // When nothing survives from the old list, insert before removing it
        // to avoid an intermediate whole-list reset of wheel and hold state.
        vec![
            Change::Spliced {
                start: before,
                removed: 0,
                inserted: tail.len(),
            },
            Change::Spliced {
                start: 0,
                removed: dropped,
                inserted: 0,
            },
        ]
    }

    fn seek_cursor(&self) -> Option<AppTranscriptCursor> {
        let target = self.seek?;
        let mut cursor = self.cursor.clone()?;
        cursor.before = seek_page_end(target.row, cursor.before);
        Some(cursor)
    }

    fn requests_seek_endpoint(&self, requested: &AppTranscriptCursor) -> bool {
        self.seek
            .zip(self.cursor.as_ref())
            .is_some_and(|(target, head)| {
                head.revision == requested.revision
                    && seek_page_end(target.row, head.before) == requested.before
            })
    }

    /// Follow a moved pointer only when its page is missing and its next
    /// request differs. A short reply cannot repair itself by being reread.
    fn needs_new_seek_page(&self, requested_before: usize, page: &AppTranscriptPage) -> bool {
        let (Some(target), Some(head)) = (self.seek, &self.cursor) else {
            return false;
        };
        let end = page.start.saturating_add(page.messages.len());
        !(page.start..end).contains(&target.row)
            && seek_page_end(target.row, head.before) != requested_before
    }

    fn cancel_seek(&mut self) -> bool {
        let seek = self.seek.take();
        let context = self.context_seek.take();
        if seek.is_none() && context.is_none() {
            return false;
        }
        self.invalidate_request();
        true
    }

    fn accept_seek(
        &mut self,
        live: &Transcript,
        requested: &AppTranscriptCursor,
        page: AppTranscriptPage,
    ) -> Option<(Vec<Change>, ScrollTarget)> {
        let target = self.seek?;
        if self.cursor.as_ref()?.revision != requested.revision
            || !page_matches(requested, &page)
            || !(page.start..requested.before).contains(&target.row)
        {
            return None;
        }
        // A seek creates fresh row keys even when two pages contain the same
        // message. Only the displayed count is needed for the replacement.
        // Release the old archive before projecting the new wire payload.
        let removed = self.displayed(live).entries().len();
        self.archive = None;
        let mut transcript = live.empty_window();
        transcript.reset(page.messages);
        let changes = vec![Change::Spliced {
            start: 0,
            removed,
            inserted: transcript.entries().len(),
        }];
        self.archive = Some(HistoryWindow {
            start: page.start,
            transcript,
            unseen_edit: false,
        });
        self.seek = None;
        Some((changes, target))
    }
}

// The UI needs the exact request again when it validates a reply. Move it
// through the worker, instead of retaining a second copy while the read runs.
fn read_history_page(
    executor: &BackgroundExecutor,
    api: crate::api::Api,
    dir: std::path::PathBuf,
    cursor: AppTranscriptCursor,
) -> Task<(AppTranscriptCursor, anyhow::Result<AppTranscriptPage>)> {
    executor.spawn(async move {
        let page = api.history_page_with_limit(&dir, &cursor, BROWSE_ROWS);
        (cursor, page)
    })
}

impl Chat {
    /// A saved page is still a preview until the first authoritative snapshot,
    /// even when it starts at row zero and there is nothing older to fetch.
    pub(super) fn showing_saved_history(&self) -> bool {
        self.codex.is_none()
            && self.session.durable_id().is_none()
            && self.history.cursor.is_some()
            && !self.session.transcript.entries().is_empty()
    }

    pub(in crate::ui) fn apply_saved_tail(
        &mut self,
        page: AppTranscriptPage,
        cx: &mut Context<Self>,
    ) {
        let cursor = AppTranscriptCursor {
            revision: page.revision,
            before: page.start,
            base: page.base,
        };
        // A saved child can advance while its reader inspects an open tool.
        // Keep the verified reading window just as we do for an SSE snapshot.
        let scroller = self.scroller.read(cx);
        let mut anchor = None;
        let trim = if self.readonly.is_some() && scroller.reading_paused() {
            anchor = scroller.snapshot_anchor(self.display_transcript().entries());
            self.history.retain_evicted_reader(
                &self.session.transcript,
                Some(&cursor),
                scroller.visible_rows(),
            )
        } else {
            None
        };
        let (_, mut changes) =
            self.history
                .apply(&mut self.session.transcript, page.messages, Some(cursor));
        if let Some(trim) = trim {
            changes.insert(0, trim);
        }
        self.apply_history_baseline(changes, anchor, cx);
    }

    pub(super) fn display_transcript(&self) -> &Transcript {
        super::displayed(self.codex.as_ref(), &self.history, &self.session)
    }

    pub(super) fn show_latest(&mut self, cx: &mut Context<Self>) {
        if self.codex.is_some() {
            self.codex_latest(cx);
            return;
        }
        self.show_live_history(cx);
        self.scroller
            .update(cx, |state, cx| state.scroll_to_end(cx));
    }

    pub(super) fn show_sent_message(&mut self, cx: &mut Context<Self>) {
        self.show_live_history(cx);
        self.scroller
            .update(cx, |state, cx| state.reveal_sent_message(cx));
    }

    fn show_live_history(&mut self, cx: &mut Context<Self>) {
        let changes = self.history.latest(&self.session.transcript);
        self.apply_history_changes(changes, cx);
    }

    pub(super) fn apply_history_changes(&mut self, changes: Vec<Change>, cx: &mut Context<Self>) {
        self.sync_height_rebase(cx);
        self.apply_changes(changes, cx);
        self.scroller.update(cx, |state, cx| {
            state.set_archived(self.history.archived(), cx);
        });
        self.sync_history_range(cx);
        let rows = self.display_transcript().entries();
        crate::startup_trace::history_window(
            self.history.window_start(),
            rows.len(),
            || rows.iter().map(|row| row.retained_bytes()).sum(),
            self.session.transcript.entries().len(),
        );
        cx.notify();
    }

    pub(super) fn apply_history_baseline(
        &mut self,
        changes: Vec<Change>,
        anchor: Option<(u64, Pixels)>,
        cx: &mut Context<Self>,
    ) {
        self.apply_history_changes(changes, cx);
        // Resolve by row identity only after the whole edit batch. A deleted
        // row's former ordinal may now belong to a different message.
        if let Some((key, offset_in_item)) = anchor
            && let Some(item_ix) = self.row_of(key)
        {
            self.scroller.read(cx).restore_snapshot_anchor(ListOffset {
                item_ix,
                offset_in_item,
            });
        }
        // Only a server snapshot or saved tail changes the persisted cursor or
        // durable session identity. Paging and live deltas update the range.
        let height_key = self
            .history
            .cursor
            .as_ref()
            .and_then(|cursor| height_key::key(&self.session, cursor));
        self.scroller.update(cx, |state, cx| {
            state.bind_height_cache(height_key, cx);
            // A saved page can precede the connection, and the first SSE
            // snapshot can identify the session before its archive is verified.
            // Neither should spend the initial fill: by the next snapshot a
            // list with autoscroll off may already have stopped following.
            // A saved child has no pump: its history page *is* the baseline.
            // Waiting for an SSE identity here leaves a short folded tail alone
            // at the very bottom, even when its prompt is one page away.
            if (self.readonly.is_some() || self.session.durable_id().is_some())
                && self.history.cursor.is_some()
            {
                state.start_tail_fill(
                    self.history.can_fill_startup_tail(&self.session.transcript),
                    cx,
                );
            }
        });
    }

    pub(super) fn sync_history_range(&self, cx: &mut Context<Self>) {
        let range = self.history.range(&self.session.transcript);
        let unseen_edit = self
            .history
            .archive
            .as_ref()
            .is_some_and(|window| window.unseen_edit);
        self.scroller.update(cx, |state, cx| {
            // A read-only document starts at the top even if its first row
            // is a tool. The live-chat tail alignment hides snapshot handoffs.
            state.align_short_tail(
                self.readonly.is_none() && self.history.align_short_tail(&self.session.transcript),
                cx,
            );
            state.set_history_range(range, self.history.seek.is_some(), unseen_edit, cx);
        });
    }

    fn sync_height_rebase(&mut self, cx: &mut Context<Self>) {
        if let Some(prefix) = self.history.take_height_rebase() {
            self.scroller
                .update(cx, |state, cx| state.rebase_history(prefix, cx));
            // A rewritten suffix may move still-open view state to another
            // ordinal. Rebind only the bounded resident disclosure identities;
            // do not retain IDs for the whole history or scan on each layout.
            if let Some(range) = self.history.range(&self.session.transcript) {
                let exclusions = self.disclosed_height_rows();
                self.scroller.update(cx, |state, _| {
                    for rows in exclusions {
                        state.exclude_document_disk(
                            range.start + rows.start..range.start + rows.end,
                            range.total,
                        );
                    }
                });
            }
        }
        if let Some(rows) = self.history.take_live_height_rows() {
            self.scroller
                .update(cx, |state, cx| state.invalidate_history_rows(rows, cx));
        }
    }

    fn disclosed_height_rows(&self) -> Vec<Range<usize>> {
        let tool_diffs = self.tool_diffs.borrow();
        if self.expanded.is_empty()
            && self.full_blocks.is_empty()
            && self.open_chains.is_empty()
            && tool_diffs.is_empty()
        {
            return Vec::new();
        }
        disclosed_ranges(self.display_transcript().entries(), |key| {
            self.expanded.contains(&key)
                || self.full_blocks.contains_key(&key)
                || self.open_chains.contains(&key)
                || tool_diffs.contains_key(&key)
        })
    }

    pub(super) fn seek_history(&mut self, target: ScrollTarget, cx: &mut Context<Self>) {
        let Some(range) = self.history.range(&self.session.transcript) else {
            return;
        };
        if target.row >= range.total {
            self.show_latest(cx);
        } else if range.resident().contains(&target.row) {
            self.cancel_history_seek(cx);
            if target.fraction != 0. {
                self.history.context_seek = Some(ContextSeek::new(target));
                self.resume_history_context(cx);
            }
        } else if target.row >= self.history.cursor.as_ref().unwrap().before {
            let changes = self.history.latest(&self.session.transcript);
            self.apply_history_changes(changes, cx);
            self.scroller
                .update(cx, |state, cx| state.scroll_to_history(target, cx));
        } else {
            self.history.context_seek = None;
            self.history.seek = Some(target);
            self.load_history_seek(cx);
        }
    }

    pub(super) fn cancel_history_seek(&mut self, cx: &mut Context<Self>) {
        if self.history.cancel_seek() {
            self.sync_history_range(cx);
            self.scroller
                .update(cx, |state, cx| state.history_ready(cx));
        }
    }

    /// Completion of an older read may find a newer scrollbar target. A
    /// retained child resumes it on its next visible paint, not while parked.
    fn continue_history_seek(&mut self, cx: &mut Context<Self>) {
        if self
            .readonly
            .as_ref()
            .is_none_or(|binding| binding.visible(&self.workspace, cx))
        {
            self.load_history_seek(cx);
        }
    }

    /// A pointer move can arrive between a request and the render which
    /// consumes it. Never splice a superseded page for that single frame.
    fn finish_history_page(
        &mut self,
        request: u64,
        page: Option<&AppTranscriptPage>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.finish_history_request(request, cx) {
            return false;
        }
        if page.is_some() {
            self.notice.clear_problem(super::notice::Problem::History);
        }
        let scrollbar = self.scroller.read(cx).scrollbar_handle();
        let Some(latest) = scrollbar.pending_target() else {
            return true;
        };
        // A seek response can already contain the new position. Let the
        // usual revision and endpoint checks validate it before display.
        if self.history.seek.is_some()
            && page.is_some_and(|page| {
                (page.start..page.start.saturating_add(page.messages.len())).contains(&latest.row)
            })
            && self
                .history
                .range(&self.session.transcript)
                .is_some_and(|range| !range.resident().contains(&latest.row))
        {
            self.history.seek = scrollbar.take_target();
            return true;
        }
        // Keep the pending pointer event and its visual position intact.
        // Render will resolve it against the still resident window.
        self.cancel_history_seek(cx);
        cx.notify();
        false
    }

    pub(super) fn load_history_seek(&mut self, cx: &mut Context<Self>) {
        if self.history.loading() {
            return;
        }
        let Some(cursor) = self.history.seek_cursor() else {
            return;
        };
        let Some(request) = self.begin_history_request(false) else {
            self.stop_history_context(cx);
            return;
        };
        let Some(api) = self.api.clone() else {
            self.finish_history_request(request, cx);
            self.stop_history_context(cx);
            return;
        };
        let dir = self.session.dir().to_path_buf();
        cx.spawn(async move |this, cx| {
            let (cursor, page) =
                read_history_page(cx.background_executor(), api, dir, cursor).await;
            this.update(cx, |this, cx| {
                if !this.finish_history_page(request, page.as_ref().ok(), cx) {
                    return;
                }
                match page {
                    Ok(page) => {
                        if this.history.needs_new_seek_page(cursor.before, &page) {
                            this.continue_history_seek(cx);
                            return;
                        }
                        if !this.display_seek_page(&cursor, page, cx) {
                            this.history.seek = None;
                            this.sync_history_range(cx);
                            this.history_changed(cx);
                        }
                    }
                    Err(_) if !this.history.requests_seek_endpoint(&cursor) => {
                        this.continue_history_seek(cx);
                    }
                    Err(error) => {
                        this.history.seek = None;
                        this.sync_history_range(cx);
                        this.notice.problem(
                            super::notice::Problem::History,
                            format!("Не удалось загрузить историю: {error:#}"),
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn display_seek_page(
        &mut self,
        cursor: &AppTranscriptCursor,
        page: AppTranscriptPage,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((changes, target)) =
            self.history
                .accept_seek(&self.session.transcript, cursor, page)
        else {
            return false;
        };
        self.apply_history_changes(changes, cx);
        self.scroller
            .update(cx, |state, cx| state.scroll_to_history(target, cx));
        true
    }

    pub(super) fn load_history(&mut self, direction: Direction, cx: &mut Context<Self>) {
        if self.codex.is_some() {
            self.codex_history(direction, cx);
            return;
        }
        if self.history.page_blocked() {
            return;
        }
        let Some(cursor) = self.history.request(direction, &self.session.transcript) else {
            if direction == Direction::Newer && self.history.archived() {
                let visible = self.scroller.read(cx).visible_rows();
                let changes = self.history.merge_tail(&self.session.transcript, visible);
                let progressed = !changes.is_empty();
                self.apply_history_changes(changes, cx);
                if progressed {
                    self.resume_history_context(cx);
                } else {
                    self.stop_history_context(cx);
                }
            } else {
                self.stop_history_context(cx);
            }
            return;
        };
        if self
            .request_history_page(cursor, direction, false, cx)
            .is_none()
        {
            self.stop_history_context(cx);
        }
    }

    pub(super) fn fill_startup_tail(&mut self, cx: &mut Context<Self>) {
        if !self.history.request_pending()
            && self.scroller.read(cx).accepting_tail_fill()
            && self.history.can_fill_startup_tail(&self.session.transcript)
            && self.session.transcript.remaining_bytes(CACHE_BYTES) > 0
            && let Some(cursor) = self.history.older_cursor()
            && self
                .request_history_page(cursor, Direction::Older, true, cx)
                .is_some()
        {
            return;
        }
        self.finish_startup_tail(None, cx);
    }

    fn request_history_page(
        &mut self,
        cursor: AppTranscriptCursor,
        direction: Direction,
        startup: bool,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let api = self.api.clone()?;
        let connection = api.connection_id();
        let request = self.begin_history_request(false)?;
        let dir = self.session.dir().to_path_buf();
        let browsing = !startup && self.history.context_seek.is_none();
        let newer = (browsing && direction == Direction::Newer)
            .then(|| self.history.archive.as_ref().map(HistoryWindow::end))
            .flatten();
        let live_start = self.history.live_start();
        let startup_rows =
            PAGE_ROWS.min(CACHE_ROWS.saturating_sub(self.session.transcript.entries().len()));
        let compact = browsing
            && self.open_chains.is_empty()
            && crate::ui::prefs::visual(cx).view.compact_tools;
        let limit = compact.then(|| {
            let scroller = self.scroller.read(cx);
            let visible = scroller.visible_rows();
            let entries = self.display_transcript().entries();
            let protected = match direction {
                Direction::Older => &entries[..visible.end.min(entries.len())],
                Direction::Newer => &entries[visible.start.min(entries.len())..],
            };
            let touching = match direction {
                Direction::Older => visible.start == 0,
                Direction::Newer => visible.end >= entries.len(),
            };
            let limit =
                folded::Limit::new(protected, touching && scroller.moving_toward(direction));
            if direction == Direction::Older {
                limit.with_older_boundary(entries, self.history.archived())
            } else {
                limit
            }
        });
        let probe = (browsing && direction == Direction::Older)
            .then(|| {
                self.scroller
                    .read(cx)
                    .history_probe
                    .begin(super::history_probe::Source::Core)
            })
            .flatten();
        cx.spawn(async move |this, cx| {
            let ((cursor, page), probe) = cx
                .background_executor()
                .spawn(async move {
                    super::history_probe::run(probe, || {
                        if !browsing {
                            let page = if startup {
                                api.older_history_page(&dir, &cursor, startup_rows)
                            } else {
                                api.history_page(&dir, &cursor)
                            };
                            return (cursor, page);
                        }
                        folded::browse(cursor, newer, live_start, limit, |at, rows| {
                            if direction == Direction::Older {
                                api.older_history_page(&dir, at, rows)
                            } else {
                                api.history_page_with_limit(&dir, at, rows)
                            }
                        })
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.finish_history_page(request, page.as_ref().ok(), cx) {
                    return;
                }
                // Both reads ask for a bounded older page at this cursor.
                // If the reader reached the edge during prefetch, let normal
                // browsing preserve their anchor instead of requesting it again.
                let reader_took_over = startup
                    && !this.history.request_pending()
                    && this.scroller.read(cx).browsing_older_tail()
                    && page.as_ref().is_ok_and(|page| {
                        page.messages.len() <= PAGE_ROWS && page_matches(&cursor, page)
                    });
                if startup && !reader_took_over {
                    let update = if this.scroller.read(cx).accepting_tail_fill()
                        && this.history.seek.is_none()
                        && this.history.context_seek.is_none()
                    {
                        page.ok().and_then(|page| {
                            this.history.prepend_startup_page(
                                &mut this.session.transcript,
                                &cursor,
                                page,
                            )
                        })
                    } else {
                        None
                    };
                    this.finish_startup_tail(update, cx);
                    if this.history.seek.is_some() {
                        this.continue_history_seek(cx);
                    } else {
                        this.resume_history_context(cx);
                    }
                    return;
                }
                if this.history.seek.is_some() {
                    // A scrub may have queued precisely the ordinary page that just arrived.
                    // Keep the independent retry for a changed endpoint or unusable response.
                    if this.readonly.is_none()
                        && this.session.connected
                        && this.core_connection() == Some(connection)
                        && this.history.requests_seek_endpoint(&cursor)
                        && let Ok(page) = page
                        && this.display_seek_page(&cursor, page, cx)
                    {
                        cx.notify();
                    } else {
                        this.continue_history_seek(cx);
                    }
                    return;
                }
                match page {
                    Ok(page) => {
                        let inserted = page.messages.len();
                        let visible = this.scroller.read(cx).visible_rows();
                        if let Some(changes) = this.history.accept_page(
                            &this.session.transcript,
                            direction,
                            &cursor,
                            page,
                            visible,
                        ) {
                            this.apply_history_changes(changes, cx);
                            if reader_took_over || probe.is_some() {
                                this.scroller.update(cx, |state, _| {
                                    if reader_took_over {
                                        state.history_probe.adopted_startup_rows(inserted);
                                    } else {
                                        state.history_probe.await_rows(probe, inserted);
                                    }
                                });
                            }
                            this.resume_history_context(cx);
                        } else {
                            this.stop_history_context(cx);
                            this.history_changed(cx);
                        }
                    }
                    Err(error) => {
                        this.stop_history_context(cx);
                        this.notice.problem(
                            super::notice::Problem::History,
                            format!("Не удалось загрузить историю: {error:#}"),
                        )
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        Some(())
    }

    fn finish_startup_tail(&mut self, update: Option<(Change, bool)>, cx: &mut Context<Self>) {
        let can_fill = if let Some((change, complete)) = update {
            self.apply_history_changes(vec![change], cx);
            complete && self.history.can_fill_startup_tail(&self.session.transcript)
        } else {
            false
        };
        self.scroller.update(cx, |state, cx| {
            state.finish_tail_fill(update.is_some(), can_fill, cx)
        });
    }

    fn history_changed(&mut self, cx: &mut Context<Self>) {
        if self.readonly.is_some() {
            self.refresh_readonly(cx);
        } else {
            self.notice.problem(
                super::notice::Problem::HistoryChanged,
                "История изменилась; ожидаю новый снимок сессии",
            );
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests;
