//! A single fetch/decode budget covers all chats, including closed workers.
use std::collections::VecDeque;
use std::sync::Weak;

use gpui_kit::*;

use super::{Chat, Key, SHARED};

pub(super) const MAX_RUNNING: usize = 2;
const MAX_PENDING: usize = 512;

pub(super) struct Request {
    pub chat: WeakEntity<Chat>,
    pub owner: Weak<()>,
    pub key: Key,
    pub ticket: u64,
}

#[derive(Default)]
pub(super) struct Queue {
    active: [Option<(u64, Key)>; MAX_RUNNING],
    pending: VecDeque<Request>,
    capacity_wakeup_needed: bool,
    deferred_drain: bool,
}

impl Queue {
    pub(super) fn defer_drain(&mut self) -> bool {
        !std::mem::replace(&mut self.deferred_drain, true)
    }

    fn prune_pending(&mut self) {
        self.pending
            .retain(|request| request.owner.strong_count() > 0);
    }

    /// A closed view may be the last one to touch this queue. Release its
    /// waiting keys now, without touching reservations held by active workers.
    pub(super) fn release_closed(&mut self) {
        self.prune_pending();
        if self.pending.is_empty() {
            self.pending = VecDeque::new();
        }
    }

    pub fn push(&mut self, request: Request) -> bool {
        if self.pending.len() >= MAX_PENDING {
            // A render can queue many image rows at once. Scan for weak
            // owners only if that work could free a needed slot.
            self.prune_pending();
            if self.pending.len() >= MAX_PENDING {
                self.capacity_wakeup_needed = true;
                return false;
            }
        }
        self.pending.push_back(request);
        true
    }

    pub(super) fn take_capacity_wakeup(&mut self) -> bool {
        if self.capacity_wakeup_needed && self.pending.len() < MAX_PENDING {
            self.capacity_wakeup_needed = false;
            true
        } else {
            false
        }
    }

    fn next(&mut self) -> Option<Request> {
        let free = self.active.iter().position(Option::is_none)?;
        // An exact match may reuse the first worker's cache publication.
        // Skip it for now without blocking unrelated thumbnails behind it.
        let Some(index) = self.pending.iter().position(|request| {
            request.owner.strong_count() > 0
                && !self
                    .active
                    .iter()
                    .flatten()
                    .any(|(_, key)| key == &request.key)
        }) else {
            // No eligible job may mean there are dead waiters, not a full queue.
            self.prune_pending();
            return None;
        };
        let request = self.pending.remove(index)?;
        self.active[free] = Some((request.ticket, request.key.clone()));
        Some(request)
    }

    fn finish(&mut self, ticket: u64) {
        let slot = self
            .active
            .iter_mut()
            .find(|active| active.as_ref().is_some_and(|(id, _)| *id == ticket))
            .expect("thumbnail reservation must be active until completion");
        *slot = None;
    }
}

/// A queued row can disappear while its worker waits or reads. Do not keep
/// its owner alive across either boundary just to produce a discarded bitmap.
fn fetch_preview(
    owner: &Weak<()>,
    edge: u32,
    read: impl FnOnce() -> anyhow::Result<Vec<u8>>,
) -> Option<anyhow::Result<super::decode::Preview>> {
    if owner.strong_count() == 0 {
        return None;
    }
    let bytes = read();
    (owner.strong_count() != 0).then(|| bytes.and_then(|bytes| super::decode::prepare(bytes, edge)))
}

pub(super) fn after_render(cx: &mut App) {
    // Only the deferred callback consumes this marker. A fetch completion
    // may drain before it fires; it must not admit another deferred callback.
    SHARED.with(|shared| shared.borrow_mut().queue.deferred_drain = false);
    drain(cx);
}

pub(super) fn drain(cx: &mut App) {
    loop {
        let Some(request) = SHARED.with(|shared| shared.borrow_mut().queue.next()) else {
            break;
        };
        let input = request
            .chat
            .update(cx, |chat, cx| {
                let current = chat.sent_images.by_id.get_mut(&request.key.id)?;
                if !current.matches(&request.key, request.ticket) {
                    return None;
                }
                let api = chat.api.as_ref()?;
                if api.connection_id() != request.key.connection
                    || chat.session.dir() != request.key.dir.as_path()
                {
                    return None;
                }
                if SHARED.with(|shared| current.use_cached(&mut shared.borrow_mut().cache)) {
                    cx.notify();
                    return None;
                }
                Some(api.clone())
            })
            .ok()
            .flatten();
        let Some(api) = input else {
            SHARED.with(|shared| shared.borrow_mut().queue.finish(request.ticket));
            continue;
        };
        cx.spawn(async move |cx| {
            let key = request.key;
            let owner = request.owner;
            let (key, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = fetch_preview(&owner, key.edge, || api.image(&key.dir, &key.id));
                    (key, result)
                })
                .await;
            cx.update(|cx| {
                request
                    .chat
                    .update(cx, |chat, cx| {
                        let Some(result) = result else { return };
                        let Some(slot) = chat.sent_images.by_id.get_mut(&key.id) else {
                            return;
                        };
                        if !slot.matches(&key, request.ticket) {
                            return;
                        }
                        let result = result
                            .map(|preview| {
                                let image = SHARED.with(|shared| {
                                    shared.borrow_mut().cache.insert(
                                        key,
                                        preview,
                                        &slot.owner,
                                        Some(cx),
                                    )
                                });
                                std::sync::Arc::downgrade(&image)
                            })
                            .map_err(|error| format!("{error:#}").into());
                        slot.complete(result);
                        cx.notify();
                    })
                    .ok();
                // Retain the reservation through HTTP, decode, completed result
                // and owner validation. Cancellation never frees an active worker.
                SHARED.with(|shared| shared.borrow_mut().queue.finish(request.ticket));
                drain(cx);
            });
        })
        .detach();
    }
    if SHARED.with(|shared| shared.borrow_mut().queue.take_capacity_wakeup()) {
        // Full-queue rows retry lazily during their next render. One shared
        // wakeup after capacity becomes available avoids a waiter list and
        // cannot spin while the queue remains full. Hidden views retry on open.
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn abandoned_previews_do_not_fetch_or_decode_after_the_owner_goes_away() {
        let owner = std::sync::Arc::new(());
        let weak = std::sync::Arc::downgrade(&owner);
        // An abandoned request ignores these invalid bytes instead of decoding.
        assert!(
            fetch_preview(&weak, 96, || {
                drop(owner);
                Ok(vec![0])
            })
            .is_none()
        );
        assert!(fetch_preview(&weak, 96, || panic!("fetch after removal")).is_none());
        let live = std::sync::Arc::new(());
        assert!(
            fetch_preview(&std::sync::Arc::downgrade(&live), 96, || Ok(vec![0]))
                .expect("live owner gets its decoder error")
                .is_err()
        );
    }

    fn queued(owner: &std::sync::Arc<()>, id: &str, ticket: u64) -> Request {
        Request {
            chat: WeakEntity::new_invalid(),
            owner: std::sync::Arc::downgrade(owner),
            key: Key {
                connection: 1,
                dir: "session".into(),
                id: id.into(),
                edge: 96,
            },
            ticket,
        }
    }

    fn start_two(queue: &mut Queue, owner: &std::sync::Arc<()>) {
        assert!(queue.push(queued(owner, "running one", 1)));
        assert!(queue.push(queued(owner, "running two", 2)));
        assert_eq!(queue.next().unwrap().ticket, 1);
        assert_eq!(queue.next().unwrap().ticket, 2);
        assert!(queue.next().is_none());
    }

    #[::core::prelude::v1::test]
    fn exact_duplicates_wait_but_do_not_block_unrelated_previews() {
        let first = std::sync::Arc::new(());
        let waiting = std::sync::Arc::new(());
        let mut queue = Queue::default();
        for (id, ticket) in [("a", 1), ("a", 2), ("b", 3), ("c", 4)] {
            let owner = if ticket == 1 { &first } else { &waiting };
            assert!(queue.push(queued(owner, id, ticket)));
        }
        assert_eq!(queue.next().unwrap().ticket, 1);
        assert_eq!(queue.next().unwrap().ticket, 3);
        assert!(queue.next().is_none());
        queue.finish(3);
        assert_eq!(queue.next().unwrap().ticket, 4);
        queue.finish(4);
        // Owner cancellation does not release capacity held by an active worker.
        drop(first);
        queue.release_closed();
        assert!(queue.next().is_none());
        queue.finish(1);
        assert_eq!(queue.next().unwrap().ticket, 2);
        queue.finish(2);
        assert!(queue.next().is_none());
    }

    #[::core::prelude::v1::test]
    fn identical_image_ids_at_different_connections_paths_or_scales_are_independent() {
        let owner = std::sync::Arc::new(());
        for change in 0..3 {
            let mut queue = Queue::default();
            assert!(queue.push(queued(&owner, "same", 1)));
            let mut independent = queued(&owner, "same", 2);
            match change {
                0 => independent.key.connection += 1,
                1 => independent.key.dir.push("other session"),
                _ => independent.key.edge *= 2,
            }
            assert!(queue.push(independent));
            assert_eq!(queue.next().unwrap().ticket, 1);
            assert_eq!(queue.next().unwrap().ticket, 2);
        }
    }

    #[::core::prelude::v1::test]
    fn closing_views_releases_only_their_queued_keys_not_active_workers() {
        use super::super::{SentImages, Slot, Stored};
        use std::{rc::Rc, sync::Arc};

        let mut closing = SentImages::default();
        let mut live = SentImages::default();
        let previous = SHARED.with_borrow_mut(|shared| {
            let queue = &mut shared.queue;
            let previous = std::mem::take(queue);
            start_two(queue, &std::sync::Arc::new(()));
            for ticket in 3u64..=6 {
                let view = if ticket % 2 == 0 {
                    &mut live
                } else {
                    &mut closing
                };
                let key = Key {
                    connection: 1,
                    dir: "session".into(),
                    id: ticket.to_string(),
                    edge: 96,
                };
                let slot = Slot {
                    key: Rc::new(key.clone()),
                    ticket,
                    owner: Arc::new(()),
                    rearm_on_failure: false,
                    state: Stored::Loading,
                };
                assert!(queue.push(Request {
                    chat: WeakEntity::new_invalid(),
                    owner: Arc::downgrade(&slot.owner),
                    key,
                    ticket,
                }));
                view.by_id.insert(ticket.to_string(), slot);
            }
            previous
        });
        drop(closing);
        SHARED.with_borrow_mut(|shared| {
            let queue = &mut shared.queue;
            assert!(queue.pending.iter().map(|req| req.ticket).eq([4, 6]));
            assert!(queue.next().is_none());
        });
        drop(live);
        SHARED.with_borrow_mut(|shared| {
            let queue = std::mem::replace(&mut shared.queue, previous);
            assert_eq!(queue.pending.capacity(), 0);
            assert_eq!(queue.active.iter().flatten().count(), MAX_RUNNING);
        });
    }

    #[::core::prelude::v1::test]
    fn history_replacement_discards_waiting_previews_without_releasing_active_jobs() {
        use super::super::{SentImages, Slot, Stored};
        use std::{rc::Rc, sync::Arc};

        let running = Arc::new(());
        let retained = Arc::new(());
        let mut images = SentImages::default();
        let previous = SHARED.with_borrow_mut(|shared| {
            let queue = &mut shared.queue;
            let previous = std::mem::take(queue);
            start_two(queue, &running);
            assert!(queue.push(queued(&retained, "keep", 3)));
            let owner = Arc::new(());
            let request = queued(&owner, "evicted", 4);
            images.by_id.insert(
                request.key.id.clone(),
                Slot {
                    key: Rc::new(request.key.clone()),
                    ticket: request.ticket,
                    owner,
                    rearm_on_failure: false,
                    state: Stored::Loading,
                },
            );
            assert!(queue.push(request));
            for ticket in 5..MAX_PENDING as u64 + 3 {
                assert!(queue.push(queued(&retained, "keep", ticket)));
            }
            assert_eq!(queue.pending.len(), MAX_PENDING);
            assert!(!queue.push(queued(&retained, "retry later", u64::MAX)));
            previous
        });
        let wake_waiter = images.retain(&[]);
        let (pending, active, double_wake) = SHARED.with_borrow_mut(|shared| {
            let mut queue = std::mem::replace(&mut shared.queue, previous);
            let double_wake = queue.take_capacity_wakeup();
            (
                queue
                    .pending
                    .iter()
                    .map(|req| req.ticket)
                    .collect::<Vec<_>>(),
                queue.active.iter().flatten().count(),
                double_wake,
            )
        });
        assert!(
            pending
                .into_iter()
                .eq(std::iter::once(3).chain(5..MAX_PENDING as u64 + 3))
        );
        assert!(wake_waiter);
        assert!(!double_wake);
        assert_eq!(active, MAX_RUNNING);
    }

    #[::core::prelude::v1::test]
    fn admission_prunes_abandoned_rows_only_when_a_slot_is_needed() {
        let orphan = std::sync::Arc::new(());
        let live = std::sync::Arc::new(());
        let mut queue = Queue::default();
        assert!(queue.push(queued(&orphan, "abandoned", 1)));
        drop(orphan);
        for i in 1..MAX_PENDING {
            assert!(queue.push(queued(&live, "live", 1 + i as u64)));
        }
        // A whole render batch can enqueue without scanning the backlog.
        assert_eq!(queue.pending.len(), MAX_PENDING);
        assert!(queue.push(queued(&live, "incoming", u64::MAX)));
        assert_eq!(queue.pending.len(), MAX_PENDING);
        assert_eq!(queue.next().unwrap().ticket, 2);
    }

    #[::core::prelude::v1::test]
    fn full_queue_waits_then_wakes_once_and_accepts_retry_without_busy_loop() {
        let owner = std::sync::Arc::new(());
        let request = |ticket| queued(&owner, "image", ticket);
        let mut queue = Queue::default();
        start_two(&mut queue, &owner);
        for i in 0..MAX_PENDING {
            assert!(queue.push(request(3 + i as u64)));
        }
        assert!(!queue.push(request(u64::MAX)));
        assert!(queue.next().is_none()); // both workers are still running
        assert!(!queue.take_capacity_wakeup()); // no self-refresh while full
        assert!(!queue.take_capacity_wakeup());
        queue.finish(1); // real worker completion
        assert!(queue.next().is_some()); // frees one pending slot and starts work
        assert!(queue.take_capacity_wakeup());
        assert!(!queue.take_capacity_wakeup()); // one shared wakeup only
        assert!(queue.push(request(u64::MAX))); // previously refused row can retry
        assert_eq!(queue.pending.len(), MAX_PENDING);
        assert!(!queue.take_capacity_wakeup());
    }
}
