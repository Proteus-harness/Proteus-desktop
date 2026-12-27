//! Browse in 100-row HTTP windows. A whole page of folded calls can occupy
//! just one header. At most one contiguous lookahead can join that header.
use super::{
    AppTranscriptCursor, AppTranscriptPage, BROWSE_ROWS, CACHE_BYTES, CACHE_ROWS, Direction,
    PAGE_ROWS,
};
use crate::transcript::{Entry, Role, incoming_bytes, tool_run};

pub(super) struct Limit {
    rows: usize,
    bytes: usize,
    moving_at_edge: bool,
    separate_older_run: bool,
}

impl Limit {
    pub(super) fn new(protected: &[Entry], moving_at_edge: bool) -> Self {
        let rows = CACHE_ROWS.saturating_sub(protected.len());
        // A lookahead needs a full browse page and at least one extra row.
        // Only motion at a folded edge can exceed the row allowance.
        let bytes = if rows <= BROWSE_ROWS && !moving_at_edge {
            0
        } else {
            // An exhausted budget stays exhausted. Do not walk nested tool
            // arguments in the remaining rows just to subtract from zero.
            protected
                .iter()
                .try_fold(CACHE_BYTES, |left, row| row.remaining_after(left))
                .unwrap_or(0)
        };
        Self {
            rows,
            bytes,
            moving_at_edge,
            separate_older_run: false,
        }
    }

    pub(super) fn with_older_boundary(mut self, entries: &[Entry], archived: bool) -> Self {
        // The archived window is frozen for this request generation. In a
        // live tail, only the user seam is guaranteed not to acquire a late
        // reasoning row before it. A replaced snapshot retires the request.
        self.separate_older_run = entries.first().is_some_and(|edge| {
            edge.role == Role::User
                || (archived && tool_run(std::slice::from_ref(edge), 0).is_none())
        });
        self
    }
}

fn one_run(page: &AppTranscriptPage) -> bool {
    page.messages.len() == BROWSE_ROWS
        && page.messages.iter().all(|row| {
            !row.streaming
                && (row.role == "reasoning"
                    || (row.role == "system" && (row.tool.is_some() || row.subagent.is_some())))
        })
}

/// The legacy server may return its fixed page even for a smaller request.
fn admit(page: AppTranscriptPage, requested_rows: usize) -> anyhow::Result<AppTranscriptPage> {
    anyhow::ensure!(
        page.messages.len() <= requested_rows.max(PAGE_ROWS),
        "history page exceeds its requested row limit"
    );
    Ok(page)
}

/// `legacy` also works against a Core which ignores the optional limit.
/// A newer page is addressed by its exclusive end, so ask for only the gap
/// up to the live tail. Never drop a gap when an older server returns 50.
pub(super) fn browse(
    legacy: AppTranscriptCursor,
    newer_start: Option<usize>,
    live_start: usize,
    limit: Option<Limit>,
    mut fetch: impl FnMut(&AppTranscriptCursor, usize) -> anyhow::Result<AppTranscriptPage>,
) -> (AppTranscriptCursor, anyhow::Result<AppTranscriptPage>) {
    let (mut cursor, rows, direction) = match newer_start {
        Some(start) => {
            let end = start.saturating_add(BROWSE_ROWS).min(live_start);
            if end <= start {
                return (
                    legacy,
                    Err(anyhow::anyhow!("history page must precede the live tail")),
                );
            }
            (
                AppTranscriptCursor {
                    before: end,
                    ..legacy.clone()
                },
                end - start,
                Direction::Newer,
            )
        }
        None => (legacy.clone(), BROWSE_ROWS, Direction::Older),
    };
    let mut page = match fetch(&cursor, rows).and_then(|page| admit(page, rows)) {
        Ok(p) => p,
        Err(e) => return (cursor, Err(e)),
    };
    if !super::page_matches(&cursor, &page) {
        return (cursor, Ok(page));
    }
    if let Some(start) = newer_start.filter(|&start| page.start != start) {
        if page.start < start {
            // A legacy Core can return more than requested even if its
            // fixed page was clamped at the start of the document. The
            // validated exclusive end is unchanged; only drop the overlap.
            page.messages.drain(..start - page.start);
            page.start = start;
            return (cursor, Ok(page));
        }
        if page.messages.len() == PAGE_ROWS && rows != PAGE_ROWS {
            let fallback = fetch(&legacy, PAGE_ROWS).and_then(|page| admit(page, PAGE_ROWS));
            return (legacy, fallback);
        }
        return (cursor, Ok(page));
    }
    let Some(limit) = limit.filter(|limit| limit.bytes > 0 && one_run(&page)) else {
        return (cursor, Ok(page));
    };
    // This full page already has its own display header. Publish it like
    // any ordinary page, without waiting for speculative history beyond it.
    // A later viewport edge requests that neighbor normally, using the
    // accepted window's seam and current visit rather than this old plan.
    if direction == Direction::Older
        && limit.separate_older_run
        // Keep lookahead for a run whose projected head might be hidden by
        // tool nesting or an unusual reasoning row carrying a tool binding.
        && page.messages.first().is_some_and(|head| match head.tool.as_ref() {
            None => head.role == "reasoning",
            Some(tool) => head.role == "system" && tool.parent_call_id.is_none(),
        })
        && page
            .messages
            .iter()
            .any(|row| row.role == "system" && (row.tool.is_some() || row.subagent.is_some()))
    {
        return (cursor, Ok(page));
    }
    let (before, extra) = match direction {
        Direction::Older if page.start > 0 => (page.start, page.start.min(BROWSE_ROWS)),
        Direction::Newer if cursor.before < live_start => {
            let extra = BROWSE_ROWS.min(live_start - cursor.before);
            (cursor.before + extra, extra)
        }
        _ => return (cursor, Ok(page)),
    };
    // Only a visible, moving folded run can outgrow the ordinary row count.
    // Its hidden members already belong to the protected viewport. Plain
    // reasoning pages are not collapsed in the absence of a tool.
    let clipped = limit.moving_at_edge
        && page
            .messages
            .iter()
            .any(|r| r.tool.is_some() || r.subagent.is_some());
    if page.messages.len() + extra > limit.rows && !clipped {
        return (cursor, Ok(page));
    }
    // Tool arguments and metadata are recursive. Charge each page only once
    // and stop as soon as a row exceeds the available budget.
    let remaining = |p: &AppTranscriptPage, bytes: usize| {
        // A later message body or output can prove this entire candidate
        // cannot fit. Check all cheap mandatory lengths before walking the
        // recursive arguments of any earlier message in the same page.
        p.messages.iter().try_fold(bytes, |left, row| {
            let output = row
                .tool
                .as_ref()
                .and_then(|tool| tool.result.as_ref())
                .map_or(0, String::len);
            left.checked_sub(row.text.len())?.checked_sub(output)
        })?;
        p.messages
            .iter()
            .try_fold(bytes, |left, row| left.checked_sub(incoming_bytes(row)))
    };
    let Some(left) = remaining(&page, limit.bytes).filter(|&left| left > 0) else {
        return (cursor, Ok(page));
    };
    let next = AppTranscriptCursor {
        before,
        ..cursor.clone()
    };
    // A failed or stale lookahead cannot invalidate the good first page.
    if let Ok(mut adjacent) = fetch(&next, extra)
        && super::page_matches(&next, &adjacent)
        && adjacent.total == page.total
        && adjacent.base == page.base
        // The bounded older endpoint can shorten from the front without
        // leaving a gap. A short newer reply skips rows at the seam.
        && match direction {
            Direction::Older => adjacent.messages.len() <= extra,
            Direction::Newer => adjacent.messages.len() == extra,
        }
        && remaining(&adjacent, left).is_some()
    {
        match direction {
            Direction::Older => {
                adjacent.messages.append(&mut page.messages);
                page = adjacent;
            }
            Direction::Newer => {
                page.messages.append(&mut adjacent.messages);
                cursor = next;
            }
        }
    }
    (cursor, Ok(page))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Role;

    fn row(text: &str) -> Entry {
        Entry {
            key: 1,
            message_id: None,
            role: Role::Assistant,
            text: text.into(),
            images: Vec::new(),
            tool: None,
            subagent: None,
            turn_metrics: None,
            streaming: false,
            time: None,
        }
    }

    #[test]
    fn lookahead_allowance_keeps_the_moving_edge_exception_without_a_byte_exception() {
        let protected = vec![row("preview"); CACHE_ROWS.saturating_sub(BROWSE_ROWS)];
        assert_eq!(Limit::new(&protected, false).bytes, 0);
        assert!(Limit::new(&protected, true).bytes > 0);

        let large = row(&"x".repeat(CACHE_BYTES));
        assert_eq!(Limit::new(&[large], true).bytes, 0);
    }
}

#[cfg(test)]
mod page_size_tests {
    use super::*;
    use proteus_contracts::app_protocol::AppTranscriptMessage;

    fn cursor(before: usize) -> AppTranscriptCursor {
        AppTranscriptCursor {
            revision: "test".into(),
            before,
            base: None,
        }
    }

    fn page(cursor: &AppTranscriptCursor, len: usize) -> AppTranscriptPage {
        AppTranscriptPage {
            revision: cursor.revision.clone(),
            start: cursor.before - len,
            total: 50_000,
            messages: (0..len)
                .map(|_| AppTranscriptMessage {
                    timestamp_ms: None,
                    message_id: None,
                    phase: None,
                    role: "assistant".into(),
                    text: "old row".into(),
                    images: Vec::new(),
                    tool: None,
                    subagent: None,
                    turn_metrics: None,
                    streaming: false,
                })
                .collect(),
            base: None,
        }
    }

    #[::core::prelude::v1::test]
    fn rejects_first_page_larger_than_the_requested_browse_limit() {
        let (_, result) = browse(cursor(40_000), None, 49_000, None, |at, rows| {
            assert_eq!(rows, BROWSE_ROWS);
            Ok(page(at, rows + 1))
        });
        assert!(result.is_err());
    }

    #[::core::prelude::v1::test]
    fn a_short_newer_gap_still_accepts_and_clips_the_legacy_page() {
        let (at, result) = browse(cursor(491), Some(490), 491, None, |at, rows| {
            assert_eq!(rows, 1);
            Ok(page(at, PAGE_ROWS))
        });
        let page = result.unwrap();
        assert_eq!((at.before, page.start, page.messages.len()), (491, 490, 1));
    }

    #[::core::prelude::v1::test]
    fn rejects_over_limit_legacy_retry_without_returning_its_rows() {
        let mut requested = Vec::new();
        let (at, result) = browse(cursor(450), Some(400), 600, None, |at, rows| {
            requested.push((at.before, rows));
            let len = if requested.len() == 1 {
                PAGE_ROWS
            } else {
                PAGE_ROWS + 1
            };
            Ok(page(at, len))
        });
        assert_eq!(
            requested,
            [(400 + BROWSE_ROWS, BROWSE_ROWS), (450, PAGE_ROWS)]
        );
        assert_eq!(at.before, 450);
        assert!(result.is_err());
    }
}
