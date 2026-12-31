//! Sent-message previews have bounded proportional geometry, bounded native bitmaps and
//! application-wide fetch/decode admission. Encoded originals never enter GPUI.
mod cache;
use crate::ui::render_image::decode;
mod schedule;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::*;
use gpui_kit::*;
use proteus_contracts::domain::ImageRef;

use super::Chat;
use crate::ui::prefs;
use crate::ui::render_image::load as render_bitmap;
use crate::ui::tip::Tip as _;

const HEIGHT: f32 = 96.;

/// The image defines the hit box, not the other way around. Normal images
/// share one height; panoramas can also reach the width cap. No matte.
pub(super) fn thumbnail_size(aspect: Option<f32>) -> (f32, f32) {
    let Some(aspect) = aspect.filter(|n| n.is_finite() && *n > 0.) else {
        return (160., HEIGHT);
    };
    let width = (HEIGHT * aspect).clamp(1., decode::PREVIEW_WIDTH);
    (width, (width / aspect).clamp(1., HEIGHT))
}

static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    connection: u64,
    dir: PathBuf,
    id: String,
    edge: u32,
}

enum Stored {
    Loading,
    Waiting,
    Ready(Weak<cache::Bitmap>),
    Failed(SharedString),
}

struct Slot {
    // A stable row identity is only a hint for the next owner reconciliation.
    row_key: u64,
    // Retained elements and their scene leases share the immutable view key.
    key: Rc<Key>,
    ticket: u64,
    owner: Arc<()>,
    /// A reconnect permits one retry if this pre-existing attempt fails.
    rearm_on_failure: bool,
    state: Stored,
}

impl Slot {
    fn matches(&self, key: &Key, ticket: u64) -> bool {
        self.key.as_ref() == key && self.ticket == ticket && matches!(self.state, Stored::Loading)
    }

    /// Another view may have published this exact preview while we waited for a worker.
    fn use_cached(&mut self, cache: &mut cache::Cache) -> bool {
        let Some(bitmap) = cache.get(&self.key, &self.owner) else {
            return false;
        };
        self.complete(Ok(Arc::downgrade(&bitmap)));
        true
    }

    /// Called only after the completion's key/ticket/Loading check.
    fn complete(&mut self, result: std::result::Result<Weak<cache::Bitmap>, SharedString>) {
        let rearm = std::mem::take(&mut self.rearm_on_failure);
        self.state = match result {
            Ok(bitmap) => Stored::Ready(bitmap),
            Err(_) if rearm => Stored::Waiting,
            Err(reason) => Stored::Failed(reason),
        };
    }
}

#[derive(Default)]
struct Shared {
    cache: cache::Cache,
    queue: schedule::Queue,
}

thread_local! {
    static SHARED: RefCell<Shared> = RefCell::default();
}

#[derive(Default)]
pub(super) struct SentImages {
    by_id: HashMap<String, Slot>,
}

impl SentImages {
    /// Rearm demanded rows after stream recovery, without starting work here.
    /// Attempts already queued/running get one chance if their result fails.
    pub(super) fn rearm_after_reconnect(&mut self) {
        for slot in self.by_id.values_mut() {
            match &slot.state {
                Stored::Failed(_) => slot.state = Stored::Waiting,
                Stored::Loading => slot.rearm_on_failure = true,
                Stored::Ready(_) | Stored::Waiting => {}
            }
        }
    }

    /// Returns whether a visible view may now retry a previously full queue.
    pub(super) fn retain(
        &mut self,
        entries: &[crate::transcript::Entry],
        positions: &HashMap<u64, usize>,
    ) -> bool {
        // Shared cache pruning must still run for other, already opened chats.
        let dropped_owners = retain_slots(&mut self.by_id, entries, positions);
        SHARED.with(|shared| {
            let mut shared = shared.borrow_mut();
            shared.cache.prune();
            if dropped_owners {
                // A history splice can retire rows without closing the chat.
                // Leave running reservations alone, but release waiting work.
                shared.queue.release_closed();
                shared.queue.take_capacity_wakeup()
            } else {
                false
            }
        })
    }

    pub(super) fn missing(
        &mut self,
        images: &[ImageRef],
        connection: u64,
        dir: &std::path::Path,
        edge: u32,
    ) -> Vec<String> {
        // Text-only rows do not change any thumbnail owner.
        if images.is_empty() {
            return Vec::new();
        }
        let mut missing = Vec::new();
        let mut dropped_owner = false;
        // A row may display the same image more than once. It still has one
        // slot and owner: replacing a queued duplicate would cancel the
        // already admitted fetch and consume another queue position.
        let mut seen = (images.len() > 8).then(std::collections::HashSet::new);
        for (index, image) in images.iter().enumerate() {
            let first = seen.as_mut().map_or_else(
                || {
                    !images[..index]
                        .iter()
                        .any(|previous| previous.id == image.id)
                },
                |seen| seen.insert(image.id.as_str()),
            );
            if !first {
                continue;
            }
            let slot = match self.by_id.get_mut(&image.id) {
                Some(slot)
                    if slot.key.connection == connection
                        && slot.key.dir.as_path() == dir
                        && slot.key.id == image.id
                        && slot.key.edge == edge =>
                {
                    Some(slot)
                }
                Some(_) => {
                    self.by_id.remove(&image.id);
                    dropped_owner = true;
                    None
                }
                None => None,
            };
            if let Some(slot) = slot {
                if let Some(image) =
                    SHARED.with(|shared| shared.borrow_mut().cache.get(&slot.key, &slot.owner))
                {
                    slot.state = Stored::Ready(Arc::downgrade(&image));
                    continue;
                }
                if let Stored::Ready(bitmap) = &slot.state
                    && bitmap
                        .upgrade()
                        .is_some_and(|bitmap| bitmap.has_scene_lease())
                {
                    // Replayed GPUI scenes keep their bitmap safe after LRU
                    // eviction; reloading would also reset GIF frame timing.
                    continue;
                }
                if !matches!(&slot.state, Stored::Ready(_) | Stored::Waiting) {
                    continue;
                }
                // A raw frame/deferred cleanup Arc has no scene lease and
                // cannot make an evicted bitmap safe to upload again.
                slot.state = Stored::Loading;
            }
            missing.push(image.id.clone());
        }
        // A stable key cannot retire an owner. When scale or connection
        // replaces one, release its obsolete waiting key before admitting
        // the new request. Active HTTP/decode reservations still finish.
        if dropped_owner {
            SHARED.with(|shared| {
                let mut shared = shared.borrow_mut();
                shared.cache.prune();
                shared.queue.release_closed();
            });
        }
        missing
    }
}

fn retain_slots(
    by_id: &mut HashMap<String, Slot>,
    entries: &[crate::transcript::Entry],
    positions: &HashMap<u64, usize>,
) -> bool {
    if by_id.is_empty() {
        return false;
    }
    // A sparse set of demanded owners can usually prove its survival from
    // the row index that reconciliation just built. It is only a witness:
    // duplicate image IDs or a removed/replaced row use the exact scan.
    let sparse = entries.len() >= 1024
        && by_id.len() <= entries.len() / 16
        && by_id.capacity() <= entries.len() / 8;
    if sparse && by_id.iter().all(|(id, slot)| {
            positions
                .get(&slot.row_key)
                .and_then(|&row| entries.get(row))
                .is_some_and(|row| {
                    row.key == slot.row_key && row.images.iter().any(|image| image.id == *id)
                })
        })
    {
        return false;
    }
    let mut live = std::collections::HashSet::new();
    let count = by_id.len();
    'rows: for row in entries {
        for image in &row.images {
            let id = image.id.as_str();
            if let Some(slot) = by_id.get_mut(id)
                && live.insert(id)
            {
                if sparse {
                    slot.row_key = row.key;
                }
                if live.len() == count {
                    break 'rows;
                }
            }
        }
    }
    if live.len() == count {
        return false;
    }
    by_id.retain(|id, _| live.contains(id.as_str()));
    true
}

impl Drop for SentImages {
    fn drop(&mut self) {
        self.by_id.clear();
        let _ = SHARED.try_with(|shared| {
            if let Ok(mut shared) = shared.try_borrow_mut() {
                shared.cache.prune();
                shared.queue.release_closed();
            }
        });
    }
}

impl Chat {
    pub(super) fn fetch_images(
        &mut self,
        ids: Vec<String>,
        edge: u32,
        row_key: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = &self.api else { return };
        for id in ids {
            let key = Key {
                connection: api.connection_id(),
                dir: self.session.dir().to_path_buf(),
                id: id.clone(),
                edge,
            };
            let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
            let owner = Arc::new(());
            let request = schedule::Request {
                chat: cx.entity().downgrade(),
                owner: Arc::downgrade(&owner),
                key: key.clone(),
                ticket,
            };
            let accepted = SHARED.with(|shared| shared.borrow_mut().queue.push(request));
            self.sent_images.by_id.insert(
                id,
                Slot {
                    row_key,
                    key: Rc::new(key),
                    ticket,
                    owner,
                    rearm_on_failure: false,
                    state: if accepted {
                        Stored::Loading
                    } else {
                        Stored::Waiting
                    },
                },
            );
        }
        // The current Chat is borrowed during rendering. One deferred
        // application-wide drain covers all image rows drawn in this pass.
        if SHARED.with(|shared| shared.borrow_mut().queue.defer_drain()) {
            cx.defer(schedule::after_render);
        }
    }
}

pub(super) fn thumbnail_edge(window: &Window, cx: &App) -> u32 {
    decode::edge(window.scale_factor() * prefs::scale(cx))
}

fn sent_image_tooltip(name: &str, state: Option<&Stored>) -> Option<SharedString> {
    let detail = match state {
        Some(Stored::Failed(reason)) if !reason.trim().is_empty() => Some(reason.as_ref()),
        Some(Stored::Failed(_)) => Some("Не удалось загрузить миниатюру"),
        Some(Stored::Loading | Stored::Waiting) => Some("Ожидание миниатюры"),
        _ => None,
    };
    match (name.trim().is_empty(), detail) {
        (true, None) => None,
        (true, Some(detail)) => Some(detail.into()),
        (false, None) => Some(name.into()),
        (false, Some(detail)) => Some(format!("{name}: {detail}").into()),
    }
}

fn sent_image_placeholder_icon(state: &Stored) -> Lucide {
    if matches!(state, Stored::Failed(_)) {
        Lucide::ImageOff
    } else {
        Lucide::LoaderCircle
    }
}

pub(super) fn render_sent_images(
    images: &[ImageRef],
    store: &SentImages,
    cx: &Context<Chat>,
) -> Option<AnyElement> {
    if images.is_empty() {
        return None;
    }
    let theme = cx.theme();
    let thumbs = images.iter().enumerate().map(|(index, image)| {
        let slot = store.by_id.get(&image.id);
        let aspect = match slot.map(|slot| &slot.state) {
            Some(Stored::Ready(bitmap)) => render_bitmap(bitmap).map(|image| {
                let size = image.size(0);
                size.width.0 as f32 / size.height.0 as f32
            }),
            _ => None,
        };
        let (width, height) = thumbnail_size(aspect);
        let frame = div()
            // Repeated bytes share a bitmap, not a hover/animation owner.
            .id(ElementId::named_usize(image.id.clone(), index))
            .w(prefs::scaled(width))
            .max_w_full()
            .h(prefs::scaled(height))
            .flex_none()
            .rounded(theme.radius);
        let frame = match sent_image_tooltip(&image.name, slot.map(|slot| &slot.state)) {
            Some(tooltip) => frame.tip_text(tooltip),
            None => frame,
        };
        let frame = if let Some(slot) = slot {
            let key = slot.key.clone();
            let name = SharedString::from(image.name.clone());
            frame
                .cursor_pointer()
                .on_click(cx.listener(move |chat, _, window, cx| {
                    cx.stop_propagation();
                    let Some(api) = chat.api.clone() else { return };
                    if api.connection_id() != key.connection || chat.session.dir() != key.dir {
                        return;
                    }
                    let (dir, id) = (key.dir.clone(), key.id.clone());
                    crate::ui::render_image::open(
                        name.clone(),
                        move || api.image(&dir, &id),
                        window,
                        cx,
                    );
                }))
        } else {
            frame
        };
        match slot.map(|slot| (&slot.key, &slot.state)) {
            Some((key, Stored::Ready(bitmap))) if bitmap.strong_count() > 0 => frame
                .child({
                    let source = bitmap.clone();
                    let image =
                        img(move |_: &mut Window, _: &mut App| render_bitmap(&source).map(Ok));
                    crate::ui::render_image::retain(
                        "bitmap-lease",
                        key.clone(),
                        bitmap.clone(),
                        crate::ui::render_image::contained(
                            image.rounded(theme.radius),
                            width / height,
                        )
                        .id("bitmap"),
                    )
                })
                .into_any_element(),
            Some((_, state @ (Stored::Failed(_) | Stored::Loading | Stored::Waiting))) => {
                // Waiting includes rearmed failures and requests not yet admitted.
                // A static icon distinguishes waiting from failure without a ticker.
                let icon = sent_image_placeholder_icon(state);
                frame
                    .bg(theme.muted)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).small().tone(IconTone::Muted))
                    .into_any_element()
            }
            _ => frame.into_any_element(),
        }
    });
    Some(
        h_flex()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .children(thumbs)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests;
