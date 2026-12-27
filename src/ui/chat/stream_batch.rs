//! Bound one ready batch and partition it without crossing any non-text event.
use crate::connection::PumpItem;
use crate::transcript::TextRun;
use proteus_contracts::{
    app_protocol::AppServerEvent,
    domain::{Event, ToolContent},
};

// Share the limits between startup and live feeds. Large known text bodies
// should not keep the foreground in one poll just because few events arrived.
// The byte count is a soft limit: do not split or dequeue past a complete event.
const MAX_READY_EVENTS: usize = 256;
const MAX_READY_TEXT_BYTES: usize = 1024 * 1024;

fn ready_text_bytes(item: &PumpItem) -> usize {
    let PumpItem::Event(event) = item else {
        return 0;
    };
    match event.as_ref() {
        AppServerEvent::UserMessageSubmitted { text, .. } => text.len(),
        AppServerEvent::Runtime { envelope } => match &envelope.event {
            Event::AssistantTextDelta { text, .. }
            | Event::AssistantReasoningTextDelta { text, .. }
            | Event::AssistantReasoningDelta { text }
            | Event::AssistantMessageCompleted { text, .. }
            | Event::AssistantToolArgsDelta {
                args_delta: text, ..
            } => text.len(),
            Event::ToolFinished { result } => {
                // The body has already been decoded. Use cheap known lengths
                // without formatting or walking arbitrary JSON on this thread.
                let mut bytes = result
                    .output
                    .len()
                    .saturating_add(result.error.as_ref().map_or(0, String::len));
                for body in &result.content {
                    if bytes >= MAX_READY_TEXT_BYTES {
                        break;
                    }
                    bytes = bytes.saturating_add(match body {
                        ToolContent::Text { text } => text.len(),
                        ToolContent::Json { value } => value.as_str().map_or(0, str::len),
                        ToolContent::Image { data, .. } | ToolContent::Binary { data, .. } => {
                            data.len()
                        }
                        _ => 0,
                    });
                }
                bytes
            }
            _ => 0,
        },
        _ => 0,
    }
}

/// Fold a ready baseline before first paint, without waiting for the first
/// item. Leave overflow in the same receiver for the live pump.
pub(super) fn initial_batch(events: &async_channel::Receiver<PumpItem>) -> ReadyBatch {
    match events.try_recv() {
        Ok(first) => ready_batch(first, events),
        Err(_) => ReadyBatch::Many(Vec::new()),
    }
}

pub(super) fn ready_batch(
    first: PumpItem,
    events: &async_channel::Receiver<PumpItem>,
) -> ReadyBatch {
    let mut bytes = ready_text_bytes(&first);
    if bytes >= MAX_READY_TEXT_BYTES {
        return ReadyBatch::One(first);
    }
    let Ok(second) = events.try_recv() else {
        return ReadyBatch::One(first);
    };
    bytes = bytes.saturating_add(ready_text_bytes(&second));
    let mut batch = Vec::with_capacity(4);
    batch.push(first);
    batch.push(second);
    for _ in 2..MAX_READY_EVENTS {
        if bytes >= MAX_READY_TEXT_BYTES {
            break;
        }
        let Ok(item) = events.try_recv() else {
            break;
        };
        bytes = bytes.saturating_add(ready_text_bytes(&item));
        batch.push(item);
    }
    ReadyBatch::Many(batch)
}

/// A ready receiver must not keep the foreground task in one unbounded poll.
/// Requeue without a timer; the executor decides when other UI work runs.
pub(in crate::ui) async fn yield_after_batch() {
    let mut yielded = false;
    std::future::poll_fn(move |cx| {
        if std::mem::replace(&mut yielded, true) {
            std::task::Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await
}

pub(super) enum BatchItem {
    Text(TextRun),
    Barrier(PumpItem),
}

pub(super) enum ReadyBatch {
    One(PumpItem),
    Many(Vec<PumpItem>),
}

impl ReadyBatch {
    pub(super) fn for_each(self, mut apply: impl FnMut(BatchItem)) {
        match self {
            Self::One(item) => apply(BatchItem::from_item(item)),
            Self::Many(items) => batches(items).for_each(apply),
        }
    }
}

impl BatchItem {
    fn from_item(item: PumpItem) -> Self {
        let PumpItem::Event(event) = item else {
            return Self::Barrier(item);
        };
        match TextRun::new(event) {
            Ok(run) => Self::Text(run),
            Err(event) => Self::Barrier(PumpItem::Event(event)),
        }
    }
}

pub(super) struct Batches {
    items: std::iter::Peekable<std::vec::IntoIter<PumpItem>>,
}

pub(super) fn batches(items: Vec<PumpItem>) -> Batches {
    Batches {
        items: items.into_iter().peekable(),
    }
}

impl Iterator for Batches {
    type Item = BatchItem;

    fn next(&mut self) -> Option<Self::Item> {
        let mut run = match BatchItem::from_item(self.items.next()?) {
            BatchItem::Text(run) => run,
            barrier => return Some(barrier),
        };
        // next_if_map leaves the first rejected item at the front of the
        // iterator, without testing a compatible event again to append it.
        while self
            .items
            .next_if_map(|item| match item {
                PumpItem::Event(event) => run.try_push(event).map_err(PumpItem::Event),
                barrier => Err(barrier),
            })
            .is_some()
        {}
        Some(BatchItem::Text(run))
    }
}

#[cfg(test)]
mod tests;
