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
    pub running: usize,
    pending: VecDeque<Request>,
    capacity_wakeup_needed: bool,
}

impl Queue {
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
        self.prune_pending();
        if self.pending.len() >= MAX_PENDING {
            self.capacity_wakeup_needed = true;
            return false;
        }
        self.pending.push_back(request);
        true
    }

    fn take_capacity_wakeup(&mut self) -> bool {
        if self.capacity_wakeup_needed && self.pending.len() < MAX_PENDING {
            self.capacity_wakeup_needed = false;
            true
        } else {
            false
        }
    }

    fn begin(&mut self) -> bool {
        if self.running >= MAX_RUNNING {
            return false;
        }
        self.running += 1;
        true
    }

    fn next(&mut self) -> Option<Request> {
        if self.running >= MAX_RUNNING {
            return None;
        }
        while let Some(request) = self.pending.pop_front() {
            if request.owner.strong_count() > 0 {
                assert!(self.begin());
                return Some(request);
            }
        }
        None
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
            SHARED.with(|shared| shared.borrow_mut().queue.running -= 1);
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
                SHARED.with(|shared| shared.borrow_mut().queue.running -= 1);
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

    #[::core::prelude::v1::test]
    fn one_global_budget_covers_owners_and_stale_active_results() {
        // Owner cancellation removes pending metadata, but an already admitted
        // operation is released only after its actual result has been consumed.
        let mut queue = Queue::default();
        assert!(queue.begin()); // first owner
        assert!(queue.begin()); // another owner
        assert!(!queue.begin());
        let _cancelled_owner = (); // cancellation intentionally does not decrement
        assert!(!queue.begin());
        queue.running -= 1; // first worker completes, even if its owner is gone
        assert!(queue.begin());
        assert_eq!(queue.running, MAX_RUNNING);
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
            assert!(queue.begin() && queue.begin());
            for ticket in 1u64..=4 {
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
            assert!(queue.pending.iter().map(|req| req.ticket).eq([2, 4]));
            assert!(queue.next().is_none());
        });
        drop(live);
        SHARED.with_borrow_mut(|shared| {
            let queue = std::mem::replace(&mut shared.queue, previous);
            assert_eq!(queue.pending.capacity(), 0);
            assert_eq!(queue.running, MAX_RUNNING);
        });
    }

    #[::core::prelude::v1::test]
    fn full_queue_waits_then_wakes_once_and_accepts_retry_without_busy_loop() {
        let owner = std::sync::Arc::new(());
        let request = || Request {
            chat: WeakEntity::new_invalid(),
            owner: std::sync::Arc::downgrade(&owner),
            key: Key {
                connection: 1,
                dir: "session".into(),
                id: "image".into(),
                edge: 96,
            },
            ticket: 1,
        };
        let mut queue = Queue::default();
        assert!(queue.begin());
        assert!(queue.begin());
        for _ in 0..MAX_PENDING {
            assert!(queue.push(request()));
        }
        assert!(!queue.push(request()));
        assert!(queue.next().is_none()); // both workers are still running
        assert!(!queue.take_capacity_wakeup()); // no self-refresh while full
        assert!(!queue.take_capacity_wakeup());
        queue.running -= 1; // real worker completion
        assert!(queue.next().is_some()); // frees one pending slot and starts work
        assert!(queue.take_capacity_wakeup());
        assert!(!queue.take_capacity_wakeup()); // one shared wakeup only
        assert!(queue.push(request())); // previously refused row can retry
        assert_eq!(queue.pending.len(), MAX_PENDING);
        assert!(!queue.take_capacity_wakeup());
    }
}
