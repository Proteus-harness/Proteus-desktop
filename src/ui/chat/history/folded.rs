//! Browse in 100-row HTTP windows. A whole page of folded calls can occupy
//! just one header. At most one contiguous lookahead can join that header.
use super::{
    AppTranscriptCursor, AppTranscriptPage, BROWSE_ROWS, CACHE_BYTES, CACHE_ROWS, Direction,
    PAGE_ROWS,
};
use crate::transcript::{Entry, incoming_bytes};

pub(super) struct Limit {
    rows: usize,
    bytes: usize,
    moving_at_edge: bool,
}

impl Limit {
    pub(super) fn new(protected: &[Entry], moving_at_edge: bool) -> Self {
        Self {
            rows: CACHE_ROWS.saturating_sub(protected.len()),
            bytes: protected.iter().fold(CACHE_BYTES, |budget, r| {
                budget.saturating_sub(r.retained_bytes())
            }),
            moving_at_edge,
        }
    }
}

fn one_run(page: &AppTranscriptPage) -> bool {
    page.messages.len() == BROWSE_ROWS
        && page.messages.iter().all(|row| {
            !row.streaming
                && (row.role == "reasoning"
                    || (row.role == "system"
                        && row.tool.as_ref().is_some_and(|tool| {
                            !crate::transcript::subagent::is_task(tool)
                                && (tool.terminal.is_none()
                                    || matches!(
                                        tool.status.as_str(),
                                        "done" | "failed" | "denied" | "interrupted"
                                    ))
                        })))
        })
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
    let mut page = match fetch(&cursor, rows) {
        Ok(p) => p,
        Err(e) => return (cursor, Err(e)),
    };
    if page.revision != cursor.revision
        || page.start.checked_add(page.messages.len()) != Some(cursor.before)
    {
        return (cursor, Ok(page));
    }
    if newer_start.is_some_and(|start| page.start != start) {
        if page.messages.len() == PAGE_ROWS && rows != PAGE_ROWS {
            let fallback = fetch(&legacy, PAGE_ROWS);
            return (legacy, fallback);
        }
        return (cursor, Ok(page));
    }
    let Some(limit) = limit.filter(|_| one_run(&page)) else {
        return (cursor, Ok(page));
    };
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
    let clipped = limit.moving_at_edge && page.messages.iter().any(|r| r.tool.is_some());
    if page.messages.len() + extra > limit.rows && !clipped {
        return (cursor, Ok(page));
    }
    // Tool arguments and metadata are recursive. Charge each page only once
    // and stop as soon as a row exceeds the available budget.
    let remaining = |p: &AppTranscriptPage, bytes: usize| {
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
        && adjacent.revision == page.revision
        && adjacent.total == page.total
        && adjacent.base == page.base
        && adjacent.messages.len() == extra
        && adjacent.start.checked_add(extra) == Some(before)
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
