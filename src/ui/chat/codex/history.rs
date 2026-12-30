//! Codex history keeps only a bounded window. Cursor metadata contains no text.
use super::super::row_layout::Direction;
use super::*;
use crate::{
    agents::codex::{Error, Page},
    transcript::Entry,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

const ROWS: usize = 200;
const BYTES: usize = 8 * 1024 * 1024;
const MAX_EMPTY_PAGES: usize = 8;

#[derive(Default)]
pub(super) struct PageFlight {
    loading: Option<Direction>,
    queued: Option<Direction>,
}

impl PageFlight {
    fn queue_if_busy(&mut self, direction: Direction, cancel: &AtomicBool) -> bool {
        let Some(loading) = self.loading else {
            return false;
        };
        if direction != loading || self.queued.is_some() {
            // A reversal supersedes the pending splice. Keep just its most
            // recent direction and let the current blocking read retire
            // before starting any replacement worker.
            self.queued = Some(direction);
            cancel.store(true, Ordering::Release);
        }
        true
    }

    fn start(&mut self, direction: Direction) {
        self.loading = Some(direction);
    }

    fn finished(&mut self) -> Option<Direction> {
        self.loading = None;
        self.queued.take()
    }
}

fn retained_bytes(entries: &[Entry]) -> usize {
    entries.iter().map(Entry::retained_bytes).sum()
}

#[cfg(test)]
mod frozen_history_tests {
    use super::*;

    fn frozen_history<T>(
        anchored: bool,
        older: bool,
        canceled: impl Fn() -> bool,
        mut find: impl FnMut(Option<&str>) -> Result<(bool, Page<T>), Error>,
        mut fetch: impl FnMut(Option<&str>) -> Result<Page<T>, Error>,
    ) -> Result<(Option<Page<T>>, Option<String>), Error> {
        read_history_window(
            true,
            1,
            None,
            anchored,
            older,
            &AtomicBool::new(canceled()),
            |cursor, resolving| {
                if resolving {
                    find(cursor)
                } else {
                    fetch(cursor).map(|page| (false, page))
                }
            },
        )
    }

    fn page(data: Vec<u8>, next_cursor: Option<&str>) -> Page<u8> {
        Page {
            data,
            next_cursor: next_cursor.map(str::to_owned),
        }
    }

    #[::core::prelude::v1::test]
    fn frozen_anchor_stops_a_nonadjacent_cursor_cycle_before_refetch() {
        let mut calls = Vec::new();
        let result = frozen_history(
            true,
            true,
            || false,
            |cursor| {
                calls.push(cursor.map(str::to_owned));
                let next = match (cursor, calls.len()) {
                    (None, 1) => "a",
                    (Some("a"), 2) => "b",
                    (Some("b"), 3) => "a",
                    _ => return Err(Error::Protocol("fixture saw a redundant request".into())),
                };
                Ok((false, page(vec![], Some(next))))
            },
            |_| panic!("no older page before finding the anchor"),
        );
        assert_eq!(
            result.unwrap_err(),
            Error::Protocol("Codex history repeated a cursor".into())
        );
        assert_eq!(calls, [None, Some("a".into()), Some("b".into())]);
    }

    #[::core::prelude::v1::test]
    fn a_match_empty_at_the_boundary_may_fetch_only_a_new_continuation() {
        for next in ["older", "a"] {
            let mut loads = 0;
            let result = frozen_history(
                true,
                true,
                || false,
                |cursor| {
                    Ok(match cursor {
                        None => (false, page(vec![], Some("a"))),
                        Some("a") => (false, page(vec![], Some("b"))),
                        Some("b") => (true, page(vec![], Some(next))),
                        _ => unreachable!(),
                    })
                },
                |cursor| {
                    loads += 1;
                    assert_eq!(cursor, Some(next));
                    Ok(page(vec![42], None))
                },
            );
            if next == "older" {
                assert_eq!(loads, 1);
                assert_eq!(
                    result.unwrap(),
                    (Some(page(vec![42], None)), Some(next.into()))
                );
            } else {
                assert_eq!(loads, 0);
                assert_eq!(
                    result.unwrap_err(),
                    Error::Protocol("Codex history repeated a cursor".into())
                );
            }
        }
    }

    #[::core::prelude::v1::test]
    fn anchor_rows_pass_through_and_cancel_stops_before_io() {
        let result = frozen_history(
            true,
            true,
            || false,
            |cursor| {
                Ok(match cursor {
                    None => (false, page(vec![], Some("a"))),
                    Some("a") => (true, page(vec![1, 2], Some("older"))),
                    _ => unreachable!(),
                })
            },
            |_| panic!("anchor page already has rows"),
        )
        .unwrap();
        assert_eq!(
            result,
            (Some(page(vec![1, 2], Some("older"))), Some("a".into()))
        );
        let result: Result<(Option<Page<u8>>, Option<String>), Error> = frozen_history(
            true,
            true,
            || true,
            |_| panic!("canceled"),
            |_| panic!("canceled"),
        );
        assert_eq!(
            result.unwrap_err(),
            Error::Protocol("History request canceled".into())
        );
    }
}

fn trim_archive_pages(
    archive: &mut crate::transcript::Transcript,
    page_rows: &mut std::collections::VecDeque<usize>,
    direction: Direction,
    mut visible: std::ops::Range<usize>,
    oldest: &mut usize,
    newest: &mut usize,
    changes: &mut Vec<Change>,
) {
    let mut retained = None;
    let mut keep = 0..archive.entries().len();
    while page_rows.len() > 1 {
        let entries = &archive.entries()[keep.clone()];
        let (count, range) = match direction {
            Direction::Older => {
                let count = *page_rows.back().unwrap();
                (count, entries.len() - count..entries.len())
            }
            Direction::Newer => {
                let count = *page_rows.front().unwrap();
                (count, 0..count)
            }
        };
        if range.start < visible.end && range.end > visible.start {
            break;
        }
        // The row limit takes precedence. Once accounting
        // starts, rows only leave the window by whole pages.
        let counted = if entries.len() > ROWS {
            None
        } else {
            let (total, edge) = match retained {
                Some(total) => (total, None),
                None if page_rows.len() == 2 => {
                    // At most one page can still leave. Exact totals for an
                    // over-budget window are not used after that eviction.
                    let fits = entries
                        .iter()
                        .try_fold(BYTES, |left, row| left.checked_sub(row.retained_bytes()))
                        .is_some();
                    (if fits { BYTES } else { BYTES + 1 }, None)
                }
                None => {
                    // Count the first evictee during the
                    // initial scan, not again after a breach.
                    let split = match direction {
                        Direction::Older => range.start,
                        Direction::Newer => range.end,
                    };
                    let (left, right) = entries.split_at(split);
                    let left = retained_bytes(left);
                    let right = retained_bytes(right);
                    let edge = match direction {
                        Direction::Older => right,
                        Direction::Newer => left,
                    };
                    (left + right, Some(edge))
                }
            };
            if total <= BYTES {
                break;
            }
            Some((total, edge))
        };
        if page_rows.len() > 2 {
            retained = counted.map(|(total, edge)| {
                // Plain usize sums wrap in release. Modular
                // subtraction gives the same survivor sum.
                total.wrapping_sub(edge.unwrap_or_else(|| retained_bytes(&entries[range.clone()])))
            });
        }
        match direction {
            Direction::Older => {
                keep.end -= count;
                page_rows.pop_back();
                *newest += 1;
            }
            Direction::Newer => {
                keep.start += count;
                page_rows.pop_front();
                *oldest = (*oldest).saturating_sub(1);
                visible = visible.start.saturating_sub(count)..visible.end.saturating_sub(count);
            }
        }
    }
    // Whole pages removed in one direction are adjacent. Make a single
    // entry edit so a front eviction shifts the surviving rows only once.
    let removed = match direction {
        Direction::Older => keep.end..archive.entries().len(),
        Direction::Newer => 0..keep.start,
    };
    if !removed.is_empty() {
        changes.push(archive.remove(removed));
        archive.external_prune();
    }
}

// Resolve the frozen reader's oldest item without retaining skipped bodies.
// Opaque provider cursors can cycle through several values, not just repeat
// the current one. Refuse to request any page twice within this gesture.
fn read_history_window<T>(
    fresh: bool,
    index: usize,
    mut cursor: Option<String>,
    anchored: bool,
    older: bool,
    cancel: &AtomicBool,
    mut fetch: impl FnMut(Option<&str>, bool) -> Result<(bool, Page<T>), Error>,
) -> Result<(Option<Page<T>>, Option<String>), Error> {
    let mut resolving = fresh;
    let mut seen = HashSet::new();
    let mut empty_pages = 0;
    if fresh {
        cursor = None;
    }
    loop {
        if !resolving && index > 0 && cursor.is_none() {
            return Ok((None, cursor));
        }
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Protocol("History request canceled".into()));
        }
        if (fresh || older)
            && let Some(requested) = &cursor
            && !seen.insert(requested.clone())
        {
            return Err(Error::Protocol("Codex history repeated a cursor".into()));
        }
        let page = fetch(cursor.as_deref(), resolving);
        if cancel.load(Ordering::Acquire) {
            // A navigation change may retire this read during the blocking
            // fetch. Drop its page here instead of queueing it for UI dispatch.
            return Err(Error::Protocol("History request canceled".into()));
        }
        let (matched, page) = page?;
        if !resolving || (!anchored && older) {
            // With no resident anchor there is nothing to locate. Use the
            // normal older-read budget and retain an empty page's cursor.
            if !older || !page.data.is_empty() {
                return Ok((Some(page), cursor));
            }
            if page.next_cursor.is_none() {
                return Ok((None, cursor));
            }
            empty_pages += 1;
            if empty_pages >= MAX_EMPTY_PAGES {
                // Publish the continuation if this gesture exhausts its
                // work budget, rather than re-reading the same empty pages.
                return Ok((Some(page), cursor));
            }
            cursor = page.next_cursor;
            resolving = false;
            continue;
        }
        if matched && !page.data.is_empty() {
            return Ok((Some(page), cursor));
        }
        if !matched && page.next_cursor.is_none() {
            return if anchored {
                Err(Error::Protocol(
                    "Reading anchor is no longer in Codex history; use the latest-message button"
                        .into(),
                ))
            } else {
                Ok((None, None))
            };
        }
        resolving = !matched;
        cursor = page.next_cursor;
    }
}

impl Chat {
    pub(in crate::ui::chat) fn pause_codex_before_eviction(
        &mut self,
        event: &Event,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = &mut self.codex else {
            return;
        };
        if binding.archive.is_some()
            || self.session.transcript.entries().is_empty()
            || !self.scroller.read(cx).reading_paused()
        {
            return;
        }
        let incoming = match event {
            Event::ItemUpsert(item) => Some((&item.turn_id, &item.id)),
            Event::Delta(delta) => Some((&delta.turn_id, &delta.id)),
            _ => None,
        };
        if incoming.is_none_or(|(turn, id)| self.session.transcript.external_contains(turn, id)) {
            return;
        }
        binding.archive = Some(self.session.transcript.clone());
        binding
            .page_rows
            .push_back(self.session.transcript.entries().len());
        // No list splice occurs: these are the exact rows the reader saw.
        // Future live eviction changes only the separate bounded tail.
        self.scroller
            .update(cx, |state, cx| state.set_archived(true, cx));
    }

    pub(in crate::ui::chat) fn codex_latest(&mut self, cx: &mut Context<Self>) {
        let binding = self.codex.as_mut().unwrap();
        binding.history_epoch = binding.history_epoch.wrapping_add(1);
        binding
            .history_cancel
            .store(true, std::sync::atomic::Ordering::Release);
        binding.history_flight = Default::default();
        binding.history_exhausted = false;
        let old = binding.archive.take();
        binding.cursor_chain = vec![None];
        binding.page_rows.clear();
        binding.oldest_page = 0;
        binding.newest_page = 0;
        let changes = old.map_or_else(Vec::new, |old| {
            crate::transcript::window_changes(old.entries(), self.session.transcript.entries())
        });
        self.apply_changes(changes, cx);
        self.scroller.update(cx, |state, cx| {
            state.set_archived(false, cx);
            state.history_ready(cx);
            state.scroll_to_end(cx);
        });
    }

    pub(in crate::ui::chat) fn codex_history(
        &mut self,
        direction: Direction,
        cx: &mut Context<Self>,
    ) {
        let binding = self.codex.as_mut().unwrap();
        if !self.session.connected
            || (direction == Direction::Older && binding.history_exhausted)
            || binding
                .history_flight
                .queue_if_busy(direction, &binding.history_cancel)
        {
            return;
        }
        if direction == Direction::Newer && binding.newest_page == 0 {
            if binding.archive.is_some() {
                self.codex_latest(cx);
            }
            return;
        }
        let fresh = binding.cursor_chain.len() == 1;
        let anchor = if fresh {
            binding
                .archive
                .as_ref()
                .unwrap_or(&self.session.transcript)
                .external_first_identity()
        } else {
            None
        };
        let index = match direction {
            Direction::Older => binding.oldest_page + 1,
            Direction::Newer => binding.newest_page - 1,
        };
        let cursor = binding
            .cursor_chain
            .get(index)
            .cloned()
            .flatten()
            .or_else(|| {
                (direction == Direction::Older)
                    .then(|| binding.next_cursor.clone())
                    .flatten()
            });
        if !fresh && index > 0 && cursor.is_none() {
            return;
        }
        binding.history_flight.start(direction);
        binding.history_epoch += 1;
        binding
            .history_cancel
            .store(true, std::sync::atomic::Ordering::Release);
        binding.history_cancel = Default::default();
        let cancel = binding.history_cancel.clone();
        let epoch = binding.history_epoch;
        let handle = binding.handle.clone();
        let probe = (direction == Direction::Older)
            .then(|| {
                self.scroller
                    .read(cx)
                    .history_probe
                    .begin(super::super::history_probe::Source::Codex)
            })
            .flatten();
        cx.spawn(async move |this, cx| {
            let (result, probe) = cx
                .background_executor()
                .spawn(async move {
                    super::super::history_probe::run(probe, || {
                        let marker = anchor
                            .as_ref()
                            .map(|(turn, id)| (turn.as_str(), id.as_str()));
                        read_history_window(
                            fresh,
                            index,
                            cursor,
                            marker.is_some(),
                            direction == Direction::Older,
                            &cancel,
                            |cursor, resolving| {
                                if resolving {
                                    handle.history_before_anchor(cursor, marker)
                                } else {
                                    handle.history(cursor).map(|page| (false, page))
                                }
                            },
                        )
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                let binding = this.codex.as_mut().unwrap();
                if binding.history_epoch != epoch {
                    return;
                }
                if let Some(direction) = binding.history_flight.finished() {
                    // The retired reply must never extend or trim the
                    // frozen viewport after the reader turned back.
                    this.scroller
                        .update(cx, |state, cx| state.history_ready(cx));
                    this.codex_history(direction, cx);
                    return;
                }
                if result.is_ok() {
                    this.notice
                        .clear_problem(super::super::notice::Problem::History);
                }
                match result {
                    Ok((Some(page), requested)) => {
                        if binding.archive.is_none() {
                            binding.archive = Some(this.session.transcript.clone());
                            binding
                                .page_rows
                                .push_back(this.session.transcript.entries().len());
                        }
                        while binding.cursor_chain.len() <= index {
                            binding.cursor_chain.push(None);
                        }
                        binding.cursor_chain[index] = requested;
                        if direction == Direction::Older {
                            binding.next_cursor = page.next_cursor.clone();
                            if binding.cursor_chain.len() == index + 1 {
                                binding.cursor_chain.push(page.next_cursor);
                            }
                        }
                        let mut visible = this.scroller.read(cx).visible_rows();
                        let archive = binding.archive.as_mut().unwrap();
                        let before = archive.entries().len();
                        let mut changes = Vec::new();
                        match direction {
                            Direction::Older => {
                                changes.push(archive.external_prepend(page.data));
                                let inserted = archive.entries().len() - before;
                                binding.page_rows.push_front(inserted);
                                binding.oldest_page = index;
                                visible = visible.start + inserted..visible.end + inserted;
                            }
                            Direction::Newer => {
                                for item in page.data {
                                    if let Change::Updated(row) = archive.external_upsert(item)
                                        && row < before
                                    {
                                        changes.push(Change::Updated(row));
                                    }
                                }
                                let inserted = archive.entries().len() - before;
                                binding.page_rows.push_back(inserted);
                                binding.newest_page = index;
                                // The page inserts one range. A live push would index
                                // only the final row on each replay of the batch.
                                if inserted != 0 {
                                    this.apply_change(
                                        Change::Spliced {
                                            start: before,
                                            removed: 0,
                                            inserted,
                                        },
                                        cx,
                                    );
                                }
                                // Apply changes to existing rows before trimming shifts
                                // their indices or drops them from the resident window.
                                for change in changes.drain(..) {
                                    this.apply_change(change, cx);
                                }
                            }
                        }
                        let binding = this.codex.as_mut().unwrap();
                        let archive = binding.archive.as_mut().unwrap();
                        trim_archive_pages(
                            archive,
                            &mut binding.page_rows,
                            direction,
                            visible,
                            &mut binding.oldest_page,
                            &mut binding.newest_page,
                            &mut changes,
                        );
                        let older = match changes.first() {
                            Some(Change::Spliced {
                                start: 0, inserted, ..
                            }) => *inserted,
                            _ => 0,
                        };
                        this.apply_changes(changes, cx);
                        this.scroller.update(cx, |state, cx| {
                            state.set_archived(true, cx);
                            state.history_probe.await_rows(probe, older);
                            state.history_ready(cx);
                        });
                    }
                    Ok((None, _)) => {
                        binding.history_exhausted = true;
                        this.scroller
                            .update(cx, |state, cx| state.history_ready(cx));
                    }
                    Err(error) => {
                        this.notice.problem(
                            super::super::notice::Problem::History,
                            format!("Не удалось загрузить историю Codex: {error}"),
                        );
                        // A fresh wheel gesture retries. Do not repeatedly
                        // issue a failed request from stationary prepaint.
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::codex::{Item, ItemKind};
    use std::collections::VecDeque;

    #[::core::prelude::v1::test]
    fn retired_codex_history_read_drops_its_completed_page_in_the_worker() {
        use std::cell::Cell;

        struct Payload<'a> {
            dropped: &'a Cell<bool>,
            _body: Vec<u8>,
        }
        impl Drop for Payload<'_> {
            fn drop(&mut self) {
                self.dropped.set(true);
            }
        }

        for (fresh, older) in [(true, true), (false, true), (false, false)] {
            let cancel = AtomicBool::new(false);
            let dropped = Cell::new(false);
            let mut requests = 0;
            let result = read_history_window(
                fresh,
                1,
                Some("before".into()),
                fresh,
                older,
                &cancel,
                |_, resolving| {
                    assert_eq!(resolving, fresh);
                    requests += 1;
                    let payload = Payload {
                        dropped: &dropped,
                        _body: vec![1; 1024 * 1024],
                    };
                    cancel.store(true, Ordering::Release);
                    Ok((
                        true,
                        Page {
                            data: vec![payload],
                            next_cursor: None,
                        },
                    ))
                },
            );
            assert_eq!(requests, 1);
            assert!(dropped.get(), "the retired page escaped the worker");
            assert!(
                matches!(result, Err(Error::Protocol(reason)) if reason == "History request canceled")
            );
        }
    }

    #[::core::prelude::v1::test]
    fn codex_older_history_does_not_request_a_cyclic_cursor_twice() {
        for match_at_end in [false, true] {
            let mut requests = Vec::new();
            let result = read_history_window(
                true,
                1,
                None,
                true,
                true,
                &AtomicBool::new(false),
                |cursor, resolving| {
                    requests.push((cursor.map(str::to_owned), resolving));
                    assert!(requests.len() <= 3, "cursor A must not be requested twice");
                    let (matched, next) = match cursor {
                        None => (false, "A"),
                        Some("A") => (false, "B"),
                        Some("B") => (match_at_end, "A"),
                        _ => panic!("unexpected cursor"),
                    };
                    Ok((
                        matched,
                        Page::<u8> {
                            data: vec![],
                            next_cursor: Some(next.into()),
                        },
                    ))
                },
            );
            assert_eq!(
                requests,
                [
                    (None, true),
                    (Some("A".into()), true),
                    (Some("B".into()), true)
                ]
            );
            assert!(
                matches!(result, Err(Error::Protocol(message)) if message.contains("repeated a cursor"))
            );
        }
    }

    #[::core::prelude::v1::test]
    fn codex_older_history_continues_after_anchor_without_older_rows_in_its_page() {
        let mut requests = Vec::new();
        let (page, requested) = read_history_window(
            true,
            1,
            None,
            true,
            true,
            &AtomicBool::new(false),
            |cursor, resolving| {
                requests.push((cursor.map(str::to_owned), resolving));
                Ok(if resolving {
                    (
                        true,
                        Page {
                            data: vec![],
                            next_cursor: Some("older".into()),
                        },
                    )
                } else {
                    (
                        false,
                        Page {
                            data: vec![42],
                            next_cursor: None,
                        },
                    )
                })
            },
        )
        .unwrap();
        assert_eq!(requests, [(None, true), (Some("older".into()), false)]);
        assert_eq!(requested.as_deref(), Some("older"));
        assert_eq!(page.unwrap().data, [42]);
    }

    #[::core::prelude::v1::test]
    fn codex_older_browse_skips_projected_empty_pages_before_publishing() {
        let mut requests = Vec::new();
        let (page, requested) = read_history_window(
            false,
            2,
            Some("unsupported".into()),
            false,
            true,
            &AtomicBool::new(false),
            |cursor, resolving| {
                assert!(!resolving);
                requests.push(cursor.map(str::to_owned));
                Ok((
                    false,
                    match cursor {
                        Some("unsupported") => Page {
                            data: vec![],
                            next_cursor: Some("empty".into()),
                        },
                        Some("empty") => Page {
                            data: vec![],
                            next_cursor: Some("older".into()),
                        },
                        Some("older") => Page {
                            data: vec![42],
                            next_cursor: None,
                        },
                        _ => panic!("unexpected cursor"),
                    },
                ))
            },
        )
        .unwrap();
        assert_eq!(requested.as_deref(), Some("older"));
        assert_eq!(page.unwrap().data, [42]);
        assert_eq!(requests.len(), 3);
    }

    #[::core::prelude::v1::test]
    fn codex_empty_page_budget_keeps_next_cursor_for_later_browsing() {
        let mut calls = 0;
        let (page, requested) = read_history_window(
            false,
            2,
            Some("0".into()),
            false,
            true,
            &AtomicBool::new(false),
            |cursor, _| {
                assert_eq!(cursor, Some(calls.to_string().as_str()));
                calls += 1;
                Ok((
                    false,
                    Page::<u8> {
                        data: vec![],
                        next_cursor: Some(calls.to_string()),
                    },
                ))
            },
        )
        .unwrap();
        assert_eq!(calls, MAX_EMPTY_PAGES);
        assert_eq!(requested.unwrap(), (MAX_EMPTY_PAGES - 1).to_string());
        assert_eq!(
            page.unwrap().next_cursor.unwrap(),
            MAX_EMPTY_PAGES.to_string()
        );
    }

    #[::core::prelude::v1::test]
    fn fresh_unanchored_history_bounds_empty_pages_and_resumes_at_the_saved_cursor() {
        let cancel = AtomicBool::new(false);
        let mut requests = Vec::new();
        let mut fetch = |cursor: Option<&str>, resolving: bool| {
            let offset = cursor.map_or(0, |value| value.parse::<usize>().unwrap());
            requests.push((offset, resolving));
            Ok((
                false,
                if offset < MAX_EMPTY_PAGES + 1 {
                    Page {
                        data: vec![],
                        next_cursor: Some((offset + 1).to_string()),
                    }
                } else {
                    Page {
                        data: vec![42],
                        next_cursor: None,
                    }
                },
            ))
        };
        let (first, requested) =
            read_history_window(true, 1, None, false, true, &cancel, &mut fetch).unwrap();
        let first = first.unwrap();
        assert!(first.data.is_empty());
        assert_eq!(requested.unwrap(), (MAX_EMPTY_PAGES - 1).to_string());
        assert_eq!(first.next_cursor, Some(MAX_EMPTY_PAGES.to_string()));
        let (next, requested) =
            read_history_window(false, 2, first.next_cursor, false, true, &cancel, fetch).unwrap();
        assert_eq!(requested.unwrap(), (MAX_EMPTY_PAGES + 1).to_string());
        assert_eq!(next.unwrap().data, [42]);
        assert_eq!(
            requests,
            (0..MAX_EMPTY_PAGES + 2)
                .map(|offset| (offset, offset == 0))
                .collect::<Vec<_>>()
        );
    }

    #[::core::prelude::v1::test]
    fn a_real_anchor_is_still_located_beyond_the_empty_page_budget() {
        let mut requests = 0;
        let (page, _) = read_history_window(
            true,
            1,
            None,
            true,
            true,
            &AtomicBool::new(false),
            |_, resolving| {
                assert!(resolving);
                requests += 1;
                let found = requests == MAX_EMPTY_PAGES + 2;
                Ok((
                    found,
                    Page {
                        data: if found { vec![42] } else { vec![] },
                        next_cursor: (!found).then(|| requests.to_string()),
                    },
                ))
            },
        )
        .unwrap();
        assert_eq!(page.unwrap().data, [42]);
        assert_eq!(requests, MAX_EMPTY_PAGES + 2);
    }

    fn make_archive(count: usize, text_size: Option<usize>) -> Transcript {
        let mut archive = Transcript::default();
        for i in 0..count {
            archive.external_upsert(Item {
                id: i.to_string(),
                turn_id: "turn".into(),
                status: "completed".into(),
                timestamp_ms: None,
                kind: ItemKind::Assistant {
                    text: text_size.map_or_else(|| i.to_string(), |size| "x".repeat(size)),
                },
            });
        }
        archive
    }

    #[::core::prelude::v1::test]
    fn byte_budget_respects_the_first_visible_page_after_an_offscreen_trim() {
        for direction in [Direction::Older, Direction::Newer] {
            for protect_second in [false, true] {
                let mut archive = make_archive(90, Some(115 * 1024));
                assert!(retained_bytes(archive.entries()) > BYTES);
                let (mut pages, visible, expected_start, mut oldest, mut newest) = match direction {
                    Direction::Older => (
                        VecDeque::from([62, 12, 16]),
                        if protect_second { 65..67 } else { 30..35 },
                        if protect_second { 74 } else { 62 },
                        7,
                        2,
                    ),
                    Direction::Newer => (
                        VecDeque::from([16, 12, 62]),
                        if protect_second { 22..24 } else { 60..65 },
                        0,
                        7,
                        2,
                    ),
                };
                let anchor = archive.entries()[visible.start].key;
                let mut changes = Vec::new();
                trim_archive_pages(
                    &mut archive,
                    &mut pages,
                    direction,
                    visible.clone(),
                    &mut oldest,
                    &mut newest,
                    &mut changes,
                );
                let removed = if protect_second { 16 } else { 28 };
                let dropped_before = if direction == Direction::Newer {
                    removed
                } else {
                    0
                };
                assert_eq!(
                    archive.entries()[visible.start - dropped_before].key,
                    anchor
                );
                assert_eq!(archive.entries().len(), 90 - removed);
                assert_eq!(retained_bytes(archive.entries()) > BYTES, protect_second);
                assert_eq!(
                    changes,
                    [Change::Spliced {
                        start: expected_start,
                        removed,
                        inserted: 0
                    }]
                );
            }
        }
    }

    #[::core::prelude::v1::test]
    fn archive_discards_multiple_offscreen_pages_with_one_splice() {
        for direction in [Direction::Older, Direction::Newer] {
            let mut archive = make_archive(260, None);
            let (
                visible,
                keep,
                expected_drop,
                expected_pages,
                mut oldest,
                mut newest,
                expected_indices,
            ) = match direction {
                Direction::Older => (
                    10..30,
                    0..190,
                    190..260,
                    VecDeque::from([190]),
                    7,
                    2,
                    (7, 4),
                ),
                Direction::Newer => (
                    230..250,
                    70..260,
                    0..70,
                    VecDeque::from([190]),
                    7,
                    2,
                    (5, 2),
                ),
            };
            let mut pages = match direction {
                Direction::Older => VecDeque::from([190, 30, 40]),
                Direction::Newer => VecDeque::from([40, 30, 190]),
            };
            let expected: Vec<_> = archive.entries()[keep].iter().map(|e| e.key).collect();
            let mut edits = Vec::new();
            trim_archive_pages(
                &mut archive,
                &mut pages,
                direction,
                visible,
                &mut oldest,
                &mut newest,
                &mut edits,
            );
            assert_eq!(pages, expected_pages);
            assert_eq!((oldest, newest), expected_indices);
            assert_eq!(
                archive.entries().iter().map(|e| e.key).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                edits,
                [Change::Spliced {
                    start: expected_drop.start,
                    removed: 70,
                    inserted: 0
                }]
            );
            assert_eq!(
                archive.external_contains("turn", "0"),
                direction == Direction::Older
            );
            assert_eq!(
                archive.external_contains("turn", "259"),
                direction == Direction::Newer
            );
        }
    }
}
