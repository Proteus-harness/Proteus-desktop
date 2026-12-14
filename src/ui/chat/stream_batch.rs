//! Bound one ready batch and partition it without crossing any non-text event.
use crate::connection::PumpItem;
use crate::transcript::TextRun;

// One event-count budget for startup and live feeds. This is not a payload-byte budget.
const MAX_READY_EVENTS: usize = 256;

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
    let Ok(second) = events.try_recv() else {
        return ReadyBatch::One(first);
    };
    let mut batch = Vec::with_capacity(4);
    batch.push(first);
    batch.push(second);
    for _ in 2..MAX_READY_EVENTS {
        let Ok(item) = events.try_recv() else {
            break;
        };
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
