//! Document coordinates and layout of resident transcript rows.
use std::ops::Range;

use crate::transcript::{Change, Entry, Role, affected_rows, tool_chain, tool_run};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Older,
    Newer,
}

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

impl HistoryRange {
    /// Document rows in memory, excluding the list's synthetic footer.
    pub(super) fn resident(self) -> Range<usize> {
        self.start..self.start + self.rows
    }

    pub(super) fn at_tail(self) -> bool {
        self.resident().end == self.total
    }

    pub(super) fn local(self, row: usize) -> Option<usize> {
        row.checked_sub(self.start).filter(|ix| *ix < self.rows)
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct RowContext {
    leading: Range<usize>,
    trailing: Range<usize>,
    footer: Range<usize>,
}

impl RowContext {
    pub(super) fn missing(&self, row: usize) -> Option<Direction> {
        if self.leading.contains(&row) {
            Some(Direction::Older)
        } else if self.trailing.contains(&row) || self.footer.contains(&row) {
            Some(Direction::Newer)
        } else {
            None
        }
    }

    pub(super) fn is_complete(&self, row: usize) -> bool {
        self.missing(row).is_none()
    }

    /// A clipped tool run may occupy just its header. Count it as one row
    /// when deciding when to ask for context, never when moving the list.
    pub(super) fn clipped_run_excess(&self) -> (usize, usize) {
        (
            self.leading.len().saturating_sub(1),
            self.trailing.len().saturating_sub(1),
        )
    }
}

/// A page can clip a whole semantic group, including members which are not
/// raw edge rows. Their temporary layout must not replace document heights.
pub(super) fn row_context(
    entries: &[Entry],
    compact: bool,
    range: Option<HistoryRange>,
    last_visible: impl FnOnce(&[Entry]) -> Option<usize>,
) -> RowContext {
    let Some(range) = range.filter(|_| !entries.is_empty()) else {
        return RowContext::default();
    };
    let mut context = RowContext::default();
    if range.start > 0 {
        context.leading = if compact {
            crate::transcript::tool_run(entries, 0).unwrap_or(0..1)
        } else {
            0..1
        };
    }
    if range.resident().end < range.total {
        let last = entries.len() - 1;
        context.trailing = if context.leading.end == entries.len() {
            // Both edges clip the same run; the leading scan found it already.
            context.leading.clone()
        } else if compact {
            crate::transcript::tool_run(entries, last).unwrap_or(last..last + 1)
        } else {
            last..last + 1
        };
        // The footer belongs to the last visible row (or its folded head),
        // even if duplicate child-progress rows form an invisible suffix.
        if let Some(last) = last_visible(entries)
            // A footer in the trailing run is already marked incomplete.
            .filter(|row| !context.trailing.contains(row))
        {
            context.footer = if compact {
                crate::transcript::tool_chain(entries, last).unwrap_or(last..last + 1)
            } else {
                last..last + 1
            };
        }
    }
    context
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RowLayout {
    pub fresh_key: Option<u64>,
    pub chain: Option<Range<usize>>,
}

/// Only splices reconcile retained row state; live text needs no snapshot pass.
pub(super) fn reconciles_rows(change: Change) -> bool {
    matches!(change, Change::Spliced { .. })
}

pub(super) fn row_layout(entries: &[Entry], change: Change) -> Option<RowLayout> {
    let row = match change {
        Change::Pushed => entries.len().checked_sub(1),
        Change::Updated(row) => Some(row),
        Change::None | Change::Spliced { .. } => return None,
    };
    let fresh_key = (change == Change::Pushed)
        .then(|| entries.last().map(|entry| entry.key))
        .flatten();
    let chain = row.and_then(|row| {
        let rows = affected_rows(entries, row);
        if rows.len() > 1 {
            return Some(rows);
        }
        // Appending another row settles the previously streaming tail.
        // Its group may grow even if the appended row is independent.
        let previous = row.checked_sub(1)?;
        if change == Change::Pushed && entries[previous].role == Role::Reasoning {
            tool_chain(entries, previous)
        } else {
            None
        }
    });
    Some(RowLayout { fresh_key, chain })
}

/// Adjacent retained candidates may gain or lose members on a splice, even
/// if the new rows themselves are independent or the group is now too short.
pub(super) fn spliced_tool_runs(
    entries: &[Entry],
    start: usize,
    inserted: usize,
) -> [Option<Range<usize>>; 2] {
    let left = start.checked_sub(1).and_then(|row| tool_run(entries, row));
    let next = start + inserted;
    let right = if left.as_ref().is_some_and(|rows| rows.contains(&next)) {
        None
    } else {
        tool_run(entries, next)
    };
    [left, right]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Transcript;
    use proteus_contracts::app_protocol::{AppTranscriptMessage, AppTranscriptTool};

    #[test]
    fn settling_reasoning_remeasures_the_retained_group() {
        let mut transcript = Transcript::default();
        transcript.reset(
            ["reasoning", "system", "system", "reasoning", "assistant"]
                .into_iter()
                .enumerate()
                .map(|(row, role)| AppTranscriptMessage {
                    timestamp_ms: None,
                    message_id: None,
                    phase: None,
                    role: role.into(),
                    text: role.into(),
                    images: Vec::new(),
                    tool: (role == "system").then(|| AppTranscriptTool {
                        parent_call_id: None,
                        terminal: None,
                        call_id: format!("call-{row}"),
                        name: "read_file".into(),
                        args: serde_json::Value::Null,
                        effective_args: None,
                        status: "done".into(),
                        result: None,
                        metadata: serde_json::Value::Null,
                    }),
                    subagent: None,
                    turn_metrics: None,
                    streaming: false,
                })
                .collect(),
        );
        let mut rows = transcript.entries().to_vec();
        rows[3].streaming = true;
        assert_eq!(
            row_layout(&rows[..4], Change::Updated(3)).unwrap().chain,
            None
        );
        rows[3].streaming = false;
        assert_eq!(
            row_layout(&rows[..4], Change::Updated(3)).unwrap().chain,
            Some(0..4),
        );
        assert_eq!(row_layout(&rows, Change::Pushed).unwrap().chain, Some(0..4));
        assert_eq!(spliced_tool_runs(&rows, 0, 1), [None, Some(0..4)]);
        assert_eq!(spliced_tool_runs(&rows[1..], 0, 0), [None, Some(0..3)]);
    }

    #[test]
    fn layout_measurements_are_incomplete_only_inside_each_clipped_range() {
        let context = RowContext {
            leading: 0..3,
            trailing: 7..9,
            footer: 5..7,
        };
        let complete: Vec<_> = (0..=9).filter(|&row| context.is_complete(row)).collect();
        assert_eq!(complete, [3, 4, 9]);
        assert_eq!(context.missing(1), Some(Direction::Older));
        assert_eq!(context.missing(5), Some(Direction::Newer));
        assert_eq!(context.clipped_run_excess(), (2, 1));
        assert_eq!(RowContext::default().clipped_run_excess(), (0, 0));
        assert_eq!(context.missing(7), Some(Direction::Newer));
    }
}
