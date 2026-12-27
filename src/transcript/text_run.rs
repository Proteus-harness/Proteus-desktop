//! Adjacent assistant deltas retain their original envelopes and ordered effects.
use proteus_contracts::app_protocol::AppServerEvent;
use proteus_contracts::domain::{Event, EventEnvelope, MessageId};
use proteus_contracts::model_standard::MessagePhase;

use super::{Change, Transcript};

/// Only compatible text events can enter a run. Every other event is a barrier.
#[cfg_attr(test, derive(Clone))]
pub(crate) struct TextRun {
    storage: Storage,
}

#[cfg_attr(test, derive(Clone))]
enum Storage {
    One(Option<Box<AppServerEvent>>),
    Many(Vec<Box<AppServerEvent>>),
}

impl TextRun {
    pub fn new(event: Box<AppServerEvent>) -> Result<Self, Box<AppServerEvent>> {
        if delta(&event).is_none() {
            return Err(event);
        }
        Ok(Self {
            storage: Storage::One(Some(event)),
        })
    }

    fn accepts(&self, event: &AppServerEvent) -> bool {
        let Some(first) = self.events().first().and_then(|event| delta(event)) else {
            return false;
        };
        let Some(next) = delta(event) else {
            return false;
        };
        first.envelope.schema_version == next.envelope.schema_version
            && first.envelope.session_id == next.envelope.session_id
            && first.envelope.thread_id == next.envelope.thread_id
            && first.envelope.turn_id == next.envelope.turn_id
            && first.message_id == next.message_id
            && first.phase == next.phase
    }

    /// A mismatch belongs to the next run or barrier; return its exact envelope.
    pub fn try_push(&mut self, event: Box<AppServerEvent>) -> Result<(), Box<AppServerEvent>> {
        if !self.accepts(&event) {
            return Err(event);
        }
        match &mut self.storage {
            Storage::One(first) => {
                let mut events = Vec::with_capacity(4);
                events.push(first.take().expect("validated first text event"));
                events.push(event);
                self.storage = Storage::Many(events);
            }
            Storage::Many(events) => events.push(event),
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn into_events(self) -> Vec<Box<AppServerEvent>> {
        match self.storage {
            Storage::One(event) => event.into_iter().collect(),
            Storage::Many(events) => events,
        }
    }

    fn events(&self) -> &[Box<AppServerEvent>] {
        match &self.storage {
            Storage::One(event) => event.as_slice(),
            Storage::Many(events) => events.as_slice(),
        }
    }

    /// Keep the real cursor gate and its source order, including rejected events.
    pub fn retain(&mut self, mut accept: impl FnMut(&AppServerEvent) -> bool) {
        match &mut self.storage {
            Storage::One(event) => {
                if event.as_ref().is_some_and(|item| !accept(item)) {
                    *event = None;
                }
            }
            Storage::Many(events) => events.retain(|event| accept(event)),
        }
    }
}

/// Original per-event effects remain observable even when layout work is reduced.
pub(crate) struct TextRunOutcome {
    pub(crate) feedback_changed: bool,
    changes: Changes,
    layout: Change,
}

#[derive(Clone, Copy)]
enum RunStart {
    Unchanged,
    Updated,
    PushedAt(usize),
}

#[derive(Clone, Copy)]
enum Changes {
    One(Change),
    // Before the first nonempty delta a missing row has no change. Once
    // created (or already resident), every delta updates that same row.
    Run {
        row: usize,
        len: usize,
        start: RunStart,
    },
}

impl TextRunOutcome {
    fn new(changes: Changes, layout: Change) -> Self {
        Self {
            feedback_changed: false,
            changes,
            layout,
        }
    }

    pub fn event_changes(&self) -> impl DoubleEndedIterator<Item = Change> {
        let (first, row, updates) = match self.changes {
            Changes::One(change) => ((change != Change::None).then_some(change), 0, 0),
            Changes::Run {
                start: RunStart::PushedAt(index),
                row,
                len,
            } => (Some(Change::Pushed), row, len - index - 1),
            Changes::Run {
                start: RunStart::Updated,
                row,
                len,
            } => (None, row, len),
            Changes::Run {
                start: RunStart::Unchanged,
                ..
            } => (None, 0, 0),
        };
        first
            .into_iter()
            .chain(std::iter::repeat_n(Change::Updated(row), updates))
    }

    pub fn layout_changes(&self) -> impl Iterator<Item = Change> {
        (self.layout != Change::None)
            .then_some(self.layout)
            .into_iter()
    }

    pub fn shown(&self) -> bool {
        self.feedback_changed || self.event_changes().next().is_some()
    }

    #[cfg(test)]
    fn all_changes(&self) -> Vec<Change> {
        let leading = match self.changes {
            Changes::One(Change::None) => 1,
            Changes::Run {
                start: RunStart::PushedAt(index),
                ..
            } => index,
            Changes::Run {
                start: RunStart::Unchanged,
                len,
                ..
            } => len,
            _ => 0,
        };
        std::iter::repeat_n(Change::None, leading)
            .chain(self.event_changes())
            .collect()
    }
}

struct Delta<'a> {
    envelope: &'a EventEnvelope,
    message_id: MessageId,
    phase: Option<MessagePhase>,
    offset: usize,
    text: &'a str,
}

fn delta(event: &AppServerEvent) -> Option<Delta<'_>> {
    let AppServerEvent::Runtime { envelope } = event else {
        return None;
    };
    let Event::AssistantTextDelta {
        offset,
        message_id,
        phase,
        text,
    } = &envelope.event
    else {
        return None;
    };
    Some(Delta {
        envelope,
        message_id: *message_id,
        phase: *phase,
        offset: *offset,
        text,
    })
}

impl Transcript {
    pub(crate) fn apply_text_run(&mut self, run: &TextRun) -> TextRunOutcome {
        let events = run.events();
        let len = events.len();
        let unchanged = || {
            TextRunOutcome::new(
                Changes::Run {
                    row: 0,
                    len,
                    start: RunStart::Unchanged,
                },
                Change::None,
            )
        };
        let Some(first) = events.first().and_then(|event| delta(event)) else {
            return unchanged();
        };
        // Do not add a tail buffer to the common singleton arrival path.
        if len == 1 {
            let change = self.apply_assistant_delta(
                first.envelope.thread_id,
                first.message_id,
                first.offset,
                first.text,
            );
            self.stamp(change, first.envelope.timestamp_ms);
            return TextRunOutcome::new(Changes::One(change), change);
        }
        if !self.is_turn_thread(first.envelope.thread_id) {
            return unchanged();
        }
        #[cfg(test)]
        {
            self.text_work.delta_lookups += 1;
        }
        let index = self.entries.iter().rposition(|entry| {
            entry.message_id == Some(first.message_id) && entry.role == super::Role::Assistant
        });
        if first.text.len() >= 1024
            && let Some(index) = index
            && let Some(text) = large_append(&self.entries[index].text, events)
        {
            #[cfg(test)]
            {
                self.text_work.prior_row_prefix_bytes += self.entries[index].text.len();
                self.text_work.delta_row_replacements += 1;
            }
            self.entries[index].text = text;
            self.set_streaming(index, true);
            return TextRunOutcome::new(
                Changes::Run {
                    row: index,
                    len,
                    start: RunStart::Updated,
                },
                Change::Updated(index),
            );
        }
        let base = index.map(|index| self.entries[index].text.clone());
        let mut edit = DeltaEdit::new(base.as_deref().unwrap_or(""));
        let row = index.unwrap_or(self.entries.len());
        let mut created = None;
        for (ordinal, event) in events.iter().enumerate() {
            let item = delta(event).expect("validated text event");
            if index.is_some() || created.is_some() {
                edit.apply(item.offset, item.text);
            } else if !item.text.is_empty() {
                // A first nonempty delta creates a row regardless of offset.
                edit.apply(0, item.text);
                created = Some((ordinal, item.envelope.timestamp_ms));
            }
        }
        let start = if index.is_some() {
            RunStart::Updated
        } else if let Some((ordinal, _)) = created {
            RunStart::PushedAt(ordinal)
        } else {
            return unchanged();
        };
        let changes = Changes::Run { row, len, start };
        // The batch may finish with the same bytes even when the row resumes
        // streaming. Invalidate layout for that state change, not its text.
        if let Some(index) = index
            && edit.matches_base()
        {
            let entry = &mut self.entries[index];
            let layout = if entry.streaming {
                Change::None
            } else {
                self.set_streaming(index, true);
                Change::Updated(index)
            };
            return TextRunOutcome::new(changes, layout);
        }
        #[cfg(test)]
        {
            if !edit.tail.is_empty() {
                self.text_work.prior_row_prefix_bytes += edit.keep;
            }
            self.text_work.delta_row_replacements += 1;
        }
        let text = edit.finish();
        let layout = if let Some(index) = index {
            let entry = &mut self.entries[index];
            entry.text = text;
            self.set_streaming(index, true);
            Change::Updated(index)
        } else {
            let mut entry =
                self.begin_live_row(super::Role::Assistant, Some(first.message_id), text);
            entry.streaming = true;
            entry.time = created.map(|(_, at)| at);
            self.push_entry(entry);
            // Creation survives even if a later empty delta truncates the row.
            Change::Pushed
        };
        TextRunOutcome::new(changes, layout)
    }
}

/// Large contiguous appends can borrow the original event strings and write
/// the final shared row once. Corrections and out-of-order offsets stay with
/// the splice reducer, which also handles all ordinary small batches.
fn large_append(base: &str, events: &[Box<AppServerEvent>]) -> Option<std::sync::Arc<str>> {
    let deltas = || {
        events
            .iter()
            .map(|event| delta(event).expect("validated text event"))
    };
    let mut length = base.len();
    for item in deltas() {
        if item.offset != length {
            return None;
        }
        length = length.checked_add(item.text.len())?;
    }
    if length - base.len() < 32 * 1024 {
        return None;
    }
    let parts = std::iter::once(base).chain(deltas().map(|item| item.text));
    Some(super::join_text_parts(length, parts))
}

/// A composition of the existing UTF-8 byte-offset splice rule, without
/// copying the unchanged base until the run is materialized.
struct DeltaEdit<'a> {
    base: &'a str,
    keep: usize,
    tail: String,
}

impl<'a> DeltaEdit<'a> {
    fn new(base: &'a str) -> Self {
        Self {
            base,
            keep: base.len(),
            tail: String::new(),
        }
    }

    fn apply(&mut self, offset: usize, text: &str) {
        let length = self.keep.checked_add(self.tail.len()).expect("text length");
        let valid = if offset <= self.keep {
            self.base.is_char_boundary(offset)
        } else {
            offset <= length && self.tail.is_char_boundary(offset - self.keep)
        };
        let keep = if valid { offset } else { length };
        if keep <= self.keep && &self.base[keep..] == text {
            // A replay can also undo an earlier overwrite in this batch.
            // Borrow the restored original instead of copying its suffix.
            self.keep = self.base.len();
            self.tail.clear();
            return;
        }
        if keep >= self.keep && &self.tail[keep - self.keep..] == text {
            // A repeated correction to the already composed tail does not
            // need another write. Its envelope is still delivered in order.
            return;
        }
        if keep <= self.keep {
            self.keep = keep;
            self.tail.clear();
        } else {
            self.tail.truncate(keep - self.keep);
        }
        self.tail.push_str(text);
    }

    fn matches_base(&self) -> bool {
        &self.base[self.keep..] == self.tail.as_str()
    }

    fn finish(self) -> std::sync::Arc<str> {
        super::join_text(&self.base[..self.keep], &self.tail)
    }
}

/// Deterministic logical work, not wall time or allocator/RSS measurements.
#[cfg(test)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextWork {
    pub delta_lookups: usize,
    /// Prior row-prefix bytes copied; excludes tail buffers and Arc conversion.
    pub prior_row_prefix_bytes: usize,
    /// Final logical delta row-text replacements, not allocation counts.
    pub delta_row_replacements: usize,
}

#[cfg(test)]
impl Transcript {
    pub(crate) fn take_text_work(&mut self) -> TextWork {
        std::mem::take(&mut self.text_work)
    }
}

#[cfg(test)]
mod tests;
