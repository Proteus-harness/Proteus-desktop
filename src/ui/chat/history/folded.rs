//! Browse in 100-row HTTP windows. A whole page of folded calls can occupy
//! just one header. At most one contiguous lookahead can join that header.
use super::{
    AppTranscriptCursor, AppTranscriptPage, BROWSE_ROWS, CACHE_BYTES, CACHE_ROWS, Direction,
    PAGE_ROWS,
};
use crate::transcript::{Entry, foldable_tool, incoming_bytes};

pub(super) struct Limit {
    rows: usize,
    bytes: usize,
    moving_at_edge: bool,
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
                .try_fold(CACHE_BYTES, |left, row| {
                    left.checked_sub(row.retained_bytes())
                        .filter(|&left| left > 0)
                })
                .unwrap_or(0)
        };
        Self {
            rows,
            bytes,
            moving_at_edge,
        }
    }
}

fn one_run(page: &AppTranscriptPage) -> bool {
    page.messages.len() == BROWSE_ROWS
        && page.messages.iter().all(|row| {
            !row.streaming
                && (row.role == "reasoning"
                    || (row.role == "system" && row.tool.as_ref().is_some_and(foldable_tool)))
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
    if !super::page_matches(&cursor, &page) {
        return (cursor, Ok(page));
    }
    if newer_start.is_some_and(|start| page.start != start) {
        if page.messages.len() == PAGE_ROWS && rows != PAGE_ROWS {
            let fallback = fetch(&legacy, PAGE_ROWS);
            return (legacy, fallback);
        }
        return (cursor, Ok(page));
    }
    let Some(limit) = limit.filter(|limit| limit.bytes > 0 && one_run(&page)) else {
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
        && super::page_matches(&next, &adjacent)
        && adjacent.total == page.total
        && adjacent.base == page.base
        && adjacent.messages.len() == extra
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
