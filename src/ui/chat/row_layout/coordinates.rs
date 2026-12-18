//! Transcript-independent coordinates shared by the scroller and native probes.
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::chat) enum Direction {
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
    pub(in crate::ui::chat) fn resident(self) -> Range<usize> {
        self.start..self.start + self.rows
    }

    pub(in crate::ui::chat) fn at_tail(self) -> bool {
        self.resident().end == self.total
    }

    pub(in crate::ui::chat) fn local(self, row: usize) -> Option<usize> {
        row.checked_sub(self.start).filter(|ix| *ix < self.rows)
    }
}
