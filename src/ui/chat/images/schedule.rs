//! A single fetch/decode budget covers all chats, including closed workers.
use std::collections::VecDeque;
use std::sync::{Arc, Weak, atomic::{AtomicBool, Ordering}};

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

struct Active {
    ticket: u64,
    key: Key,
    owner: Weak<()>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
pub(super) struct Queue {
    active: [Option<Active>; MAX_RUNNING],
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
        // This is the existing owner-retirement path, not ordinary
        // admission. Only an actually orphaned job needs a demand scan.
        // A worker never guesses whether another view still needs its key.
        for active in self.active.iter().flatten() {
            if active.owner.strong_count() == 0 {
                let waiting = self.pending.iter().any(|waiting| {
                    waiting.key == active.key && waiting.owner.strong_count() != 0
                });
                active.cancelled.store(!waiting, Ordering::SeqCst);
            }
        }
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
        // A new exact waiter can reuse a successful orphaned decode. Clear
        // cancellation before admitting it; if the worker already stopped
        // at a frame boundary, this ticket still waits and retries normally.
        if let Some(active) = self.active.iter().flatten()
            .find(|active| active.cancelled.load(Ordering::Relaxed) && active.key == request.key)
        {
            if request.owner.strong_count() != 0 {
                active.cancelled.store(false, Ordering::SeqCst);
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
                    .any(|active| active.key == request.key)
        }) else {
            // No eligible job may mean there are dead waiters, not a full queue.
            self.prune_pending();
            return None;
        };
        let request = self.pending.remove(index)?;
        self.active[free] = Some(Active {
            ticket: request.ticket,
            key: request.key.clone(),
            owner: request.owner.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
        });
        Some(request)
    }

    fn cancellation(&self, ticket: u64) -> Arc<AtomicBool> {
        self.active.iter().flatten().find(|active| active.ticket == ticket)
            .map(|active| Arc::clone(&active.cancelled))
            .expect("thumbnail reservation is active")
    }

    /// A finished worker still owns its active reservation. An exact waiter
    /// can use that already decoded bitmap without acquiring another worker.
    fn take_waiter(&mut self, key: &Key) -> Option<Request> {
        let index = self
            .pending
            .iter()
            .position(|request| request.owner.strong_count() > 0 && &request.key == key)?;
        self.pending.remove(index)
    }

    fn finish(&mut self, ticket: u64) {
        let slot = self
            .active
            .iter_mut()
            .find(|active| active.as_ref().is_some_and(|active| active.ticket == ticket))
            .expect("thumbnail reservation must be active until completion");
        *slot = None;
    }
}

/// A queued row can disappear while its worker waits or reads. Do not keep
/// its owner alive across either boundary just to produce a discarded bitmap.
fn fetch_preview(
    owner: &Weak<()>,
    cancelled: &AtomicBool,
    edge: u32,
    read: impl FnOnce() -> anyhow::Result<Vec<u8>>,
) -> Option<anyhow::Result<super::decode::Preview>> {
    if owner.strong_count() == 0 {
        return None;
    }
    let bytes = read();
    (owner.strong_count() != 0).then(|| {
        bytes.and_then(|bytes| super::decode::prepare_demanded(bytes, edge, &|| {
            !cancelled.load(Ordering::SeqCst)
        }))
    })
}

type Completion = (Key, anyhow::Result<super::decode::Preview>);

fn publish(
    chat: &WeakEntity<Chat>,
    ticket: u64,
    waiter_owner: Option<&Weak<()>>,
    completion: &mut Option<Completion>,
    cx: &mut App,
) {
    chat.update(cx, |chat, cx| {
        let Some((key, _)) = completion.as_ref() else {
            return;
        };
        if waiter_owner.is_some()
            && (chat
                .api
                .as_ref()
                .is_none_or(|api| api.connection_id() != key.connection)
                || chat.session.dir() != key.dir.as_path())
        {
            return;
        }
        let Some(slot) = chat.sent_images.by_id.get_mut(&key.id) else {
            return;
        };
        if !slot.matches(key, ticket)
            || waiter_owner
                .is_some_and(|owner| owner.as_ptr() != std::sync::Arc::as_ptr(&slot.owner))
        {
            return;
        }
        let (key, result) = completion.take().expect("checked completion");
        let result = result
            .map(|preview| {
                let image = SHARED.with(|shared| {
                    shared
                        .borrow_mut()
                        .cache
                        .insert(key, preview, &slot.owner, Some(cx))
                });
                std::sync::Arc::downgrade(&image)
            })
            .map_err(|error| format!("{error:#}").into());
        slot.complete(result);
        cx.notify();
    })
    .ok();
}

fn complete_worker(
    chat: &WeakEntity<Chat>,
    owner: &Weak<()>,
    ticket: u64,
    key: Key,
    result: Option<anyhow::Result<super::decode::Preview>>,
    cx: &mut App,
) {
    let Some(result) = result else { return };
    let mut completion = Some((key, result));
    publish(chat, ticket, None, &mut completion, cx);
    // Do not transfer errors or override an owner that is still alive. A
    // read/decoder can finish just after its original row was retired; an
    // exact queued request would otherwise fetch and decode the same bytes.
    if completion.is_none() || owner.strong_count() != 0 {
        return;
    }
    while let Some((key, Ok(_))) = completion.as_ref() {
        let Some(waiter) = SHARED.with(|shared| shared.borrow_mut().queue.take_waiter(key)) else {
            break;
        };
        // The same checks as normal admission, plus matching the exact owner
        // of this queued ticket. Publishing creates the normal cache lease;
        // nothing is retained for stale or unowned data.
        publish(
            &waiter.chat,
            waiter.ticket,
            Some(&waiter.owner),
            &mut completion,
            cx,
        );
    }
}

pub(super) fn after_render(cx: &mut App) {
    // Only the deferred callback consumes this marker. A fetch completion
    // may drain before it fires; it must not admit another deferred callback.
    SHARED.with(|shared| shared.borrow_mut().queue.deferred_drain = false);
    drain(cx);
}

pub(super) fn drain(cx: &mut App) {
    loop {
        let Some((request, cancelled)) = SHARED.with(|shared| {
            let mut shared = shared.borrow_mut();
            let request = shared.queue.next()?;
            let cancelled = shared.queue.cancellation(request.ticket);
            Some((request, cancelled))
        }) else {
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
            let (key, owner, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = fetch_preview(&owner, &cancelled, key.edge, || {
                        api.image_while_owned(&key.dir, &key.id, &owner)
                    });
                    (key, owner, result)
                })
                .await;
            cx.update(|cx| {
                complete_worker(&request.chat, &owner, request.ticket, key, result, cx);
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
            fetch_preview(&weak, &AtomicBool::new(false), 96, || {
                drop(owner);
                Ok(vec![0])
            })
            .is_none()
        );
        assert!(fetch_preview(&weak, &AtomicBool::new(false), 96, || panic!("fetch after removal")).is_none());
        let live = std::sync::Arc::new(());
        assert!(
            fetch_preview(&std::sync::Arc::downgrade(&live), &AtomicBool::new(false), 96, || Ok(vec![0]))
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
    fn animated_worker_cancels_only_after_queue_proves_no_live_owner() {
        let first = Arc::new(());
        let waiter = Arc::new(());
        let other = Arc::new(());
        let mut queue = Queue::default();
        assert!(queue.push(queued(&first, "same", 1)));
        assert!(queue.push(queued(&waiter, "same", 2)));
        assert_eq!(queue.next().unwrap().ticket, 1);
        let cancelled = queue.cancellation(1);
        assert!(!cancelled.load(Ordering::SeqCst));

        drop(first);
        // Another exact waiter already queued before admission still needs
        // the same decode. An orphan alone is not cancellation authority.
        queue.release_closed();
        assert!(!cancelled.load(Ordering::SeqCst));
        drop(waiter);
        let mut unrelated = queued(&other, "same", 3);
        unrelated.key.edge *= 2;
        assert!(queue.push(unrelated));
        queue.release_closed();
        assert!(cancelled.load(Ordering::SeqCst));
        assert_eq!(queue.next().unwrap().ticket, 3);
        queue.finish(3);

        // A late exact waiter either reuses a successful result or gets its
        // own worker after a cancellation that has already linearized.
        assert!(queue.push(queued(&other, "same", 4)));
        assert!(!cancelled.load(Ordering::SeqCst));
        assert!(queue.next().is_none());
        queue.finish(1);
        assert_eq!(queue.next().unwrap().ticket, 4);
        assert!(!queue.cancellation(4).load(Ordering::SeqCst));
        queue.release_closed();
        assert!(!queue.cancellation(4).load(Ordering::SeqCst));
    }

    #[::core::prelude::v1::test]
    fn completed_preview_moves_to_replacement_owner_without_another_fetch() {
        use super::super::{Slot, Stored};
        use crate::api::Api;
        use crate::ui::chat::{ComposerExtras, Session};
        use std::rc::Rc;
        use std::sync::Arc;

        let mut app = ::gpui::TestAppContext::single();
        app.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::prefs::init_in_memory(cx);
        });
        let window = app.add_empty_window();
        let chat = window.update(|window, cx| {
            cx.new(|cx| {
                let extras: ComposerExtras = Rc::new(|_, _, _| None);
                Chat::base(
                    None,
                    WeakEntity::new_invalid(),
                    Session::new("preview-referral".into()),
                    extras,
                    window,
                    cx,
                )
            })
        });
        let api = Api::new("http://127.0.0.1:1", "synthetic-unused-preview-token");
        let key = Key {
            connection: api.connection_id(),
            dir: "preview-referral".into(),
            id: "same-image".into(),
            edge: 96,
        };
        let slot = |ticket| Slot {
            row_key: 0,
            key: Rc::new(key.clone()),
            ticket,
            owner: Arc::new(()),
            rearm_on_failure: false,
            state: Stored::Loading,
        };
        let old = slot(1);
        let original = Request {
            chat: chat.downgrade(),
            owner: Arc::downgrade(&old.owner),
            key: key.clone(),
            ticket: old.ticket,
        };
        chat.update(&mut app, |chat, _| {
            chat.api = Some(api.clone());
            chat.sent_images.by_id.insert(key.id.clone(), old);
        });
        let previous = SHARED.with_borrow_mut(|shared| {
            let previous = std::mem::take(&mut shared.queue);
            assert!(shared.queue.push(original));
            previous
        });
        let (active, cancelled) = SHARED.with_borrow_mut(|shared| {
            let active = shared.queue.next().unwrap();
            let cancelled = shared.queue.cancellation(active.ticket);
            (active, cancelled)
        });
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            12,
            8,
            image::Rgba([11, 37, 101, 255]),
        ))
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
        let mut reads = 0;
        let preview = fetch_preview(&active.owner, &cancelled, key.edge, || {
            reads += 1;
            Ok(encoded.into_inner())
        })
        .unwrap()
        .unwrap();
        assert_eq!(reads, 1);
        let rendered = Arc::downgrade(&preview.image);
        // Retiring and recreating the row while the worker owns its completed
        // decode creates a fresh ticket, not an authorization to write old state.
        let replacement = slot(2);
        let waiting = Request {
            chat: chat.downgrade(),
            owner: Arc::downgrade(&replacement.owner),
            key: key.clone(),
            ticket: replacement.ticket,
        };
        chat.update(&mut app, |chat, _| {
            chat.sent_images.by_id.insert(key.id.clone(), replacement);
        });
        assert_eq!(active.owner.strong_count(), 0);
        SHARED.with_borrow_mut(|shared| shared.queue.release_closed());
        assert!(cancelled.load(Ordering::SeqCst));
        // An error from the retired ticket cannot fail the replacement.
        let mut orphan_error = Some((key.clone(), Err(anyhow::anyhow!("image viewer was closed"))));
        app.update(|cx| {
            publish(&active.chat, active.ticket, None, &mut orphan_error, cx);
        });
        assert!(orphan_error.is_some());
        assert!(chat.read_with(&app, |chat, _| {
            matches!(chat.sent_images.by_id[&key.id].state, Stored::Loading)
        }));
        // A same-key queue entry is not enough: authenticate the live API
        // and exact owner of the replacement before taking the payload.
        let mut rejected = Some((
            key.clone(),
            Ok(super::super::decode::Preview {
                image: preview.image.clone(),
                pixels: preview.pixels,
            }),
        ));
        chat.update(&mut app, |chat, _| {
            chat.api = Some(Api::new(
                "http://127.0.0.1:1",
                "different-fixture-connection",
            ));
        });
        app.update(|cx| {
            publish(
                &waiting.chat,
                waiting.ticket,
                Some(&waiting.owner),
                &mut rejected,
                cx,
            );
        });
        assert!(rejected.is_some());
        chat.update(&mut app, |chat, _| chat.api = Some(api));
        let unrelated_owner = Arc::new(());
        app.update(|cx| {
            publish(
                &waiting.chat,
                waiting.ticket,
                Some(&Arc::downgrade(&unrelated_owner)),
                &mut rejected,
                cx,
            );
        });
        assert!(rejected.is_some());
        drop(rejected);
        let stale_ticket = Request {
            chat: waiting.chat.clone(),
            key: waiting.key.clone(),
            owner: waiting.owner.clone(),
            ticket: 99,
        };
        SHARED.with_borrow_mut(|shared| {
            assert!(shared.queue.push(queued(&unrelated_owner, "unrelated", 3)));
            assert!(shared.queue.push(stale_ticket));
            assert!(shared.queue.push(waiting));
        });
        assert!(!cancelled.load(Ordering::SeqCst));
        app.update(|cx| {
            complete_worker(
                &active.chat,
                &active.owner,
                active.ticket,
                key.clone(),
                Some(Ok(preview)),
                cx,
            );
        });
        let published = chat.read_with(&app, |chat, _| {
            let slot = &chat.sent_images.by_id[&key.id];
            assert_eq!(slot.ticket, 2);
            let Stored::Ready(bitmap) = &slot.state else {
                panic!("the replacement receives the completed preview")
            };
            assert!(Arc::ptr_eq(
                &bitmap.upgrade().unwrap().image(),
                &rendered.upgrade().unwrap()
            ));
            bitmap.clone()
        });
        SHARED.with_borrow_mut(|shared| {
            // The original reservation, not ticket 2, stayed active until
            // completion. The live exact waiter never acquires a worker.
            assert_eq!(
                shared
                    .queue
                    .active
                    .iter()
                    .flatten()
                    .map(|active| active.ticket)
                    .collect::<Vec<_>>(),
                [1]
            );
            shared.queue.finish(active.ticket);
            assert_eq!(shared.queue.next().unwrap().ticket, 3);
            shared.queue.finish(3);
            assert!(shared.queue.next().is_none());
            shared.queue = previous;
        });
        chat.update(&mut app, |chat, _| chat.sent_images.by_id.clear());
        SHARED.with_borrow_mut(|shared| shared.cache.prune());
        assert!(published.upgrade().is_none());
    }

    #[::core::prelude::v1::test]
    fn stale_failures_and_live_initiators_never_consume_an_exact_waiter() {
        use std::sync::Arc;
        let mut app = ::gpui::TestAppContext::single();
        let owner = Arc::new(());
        let waiting = Arc::new(());
        let previous = SHARED.with_borrow_mut(|shared| {
            let previous = std::mem::take(&mut shared.queue);
            assert!(shared.queue.push(queued(&owner, "referral", 1)));
            previous
        });
        let active = SHARED.with_borrow_mut(|shared| shared.queue.next().unwrap());
        SHARED.with_borrow_mut(|shared| {
            assert!(shared.queue.push(queued(&waiting, "referral", 2)));
        });
        let preview = || super::super::decode::Preview {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )])),
            pixels: 1,
        };
        // An invalid initiating entity with a still-live owner is not proof
        // that its result is orphaned. Leave pending admission unchanged.
        app.update(|cx| {
            complete_worker(
                &active.chat,
                &active.owner,
                1,
                active.key.clone(),
                Some(Ok(preview())),
                cx,
            );
        });
        drop(owner);
        app.update(|cx| {
            complete_worker(
                &active.chat,
                &active.owner,
                1,
                active.key.clone(),
                Some(Err(anyhow::anyhow!("fixture error"))),
                cx,
            );
        });
        SHARED.with_borrow_mut(|shared| {
            shared.queue.finish(1);
            assert_eq!(shared.queue.next().unwrap().ticket, 2);
            shared.queue.finish(2);
            assert!(shared.queue.next().is_none());
            shared.queue = previous;
        });
    }

    #[::core::prelude::v1::test]
    fn referral_selects_only_exact_live_waiters_and_preserves_fifo() {
        use std::sync::Arc;
        let owner = Arc::new(());
        let dead = Arc::new(());
        let mut queue = Queue::default();
        assert!(queue.push(queued(&owner, "exact", 1)));
        let active = queue.next().unwrap();
        for variant in 0..4 {
            let mut request = queued(&owner, "exact", variant + 2);
            match variant {
                0 => request.key.connection += 1,
                1 => request.key.dir.push("other-session"),
                2 => request.key.id.push('x'),
                _ => request.key.edge += 1,
            }
            assert!(queue.push(request));
        }
        assert!(queue.push(queued(&dead, "exact", 6)));
        assert!(queue.push(queued(&owner, "exact", 7)));
        drop(dead);
        assert_eq!(queue.take_waiter(&active.key).unwrap().ticket, 7);
        assert!(queue.take_waiter(&active.key).is_none());
        assert!(queue.pending.iter().map(|request| request.ticket).eq(2..=6));
        queue.finish(active.ticket);
        for ticket in 2..=5 {
            assert_eq!(queue.next().unwrap().ticket, ticket);
            queue.finish(ticket);
        }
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
                    row_key: 0,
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
                    row_key: 0,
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
        let wake_waiter = images.retain(&[], &std::collections::HashMap::new());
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
