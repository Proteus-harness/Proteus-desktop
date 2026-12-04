//! Application-wide thumbnail LRU. Views retain Weak bitmaps; GPUI's current
//! painted scenes own leases until their cached sprites are no longer used.
use std::collections::VecDeque;
use std::sync::{Arc, Weak};

use gpui_kit::App;

pub(super) use crate::ui::render_image::Bitmap;

use super::Key;
use super::decode::Preview;

const MAX_ENTRIES: usize = 64;
const MAX_PIXELS: u64 = 16 * 1024 * 1024;

struct Entry {
    key: Key,
    bitmap: Arc<Bitmap>,
    pixels: u64,
    owners: Vec<Weak<()>>,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: VecDeque<Entry>,
    pixels: u64,
}

impl Cache {
    pub fn prune(&mut self) {
        let pixels = &mut self.pixels;
        self.entries.retain_mut(|entry| {
            entry.owners.retain(|owner| owner.strong_count() > 0);
            if entry.owners.is_empty() {
                *pixels -= entry.pixels;
                return false;
            }
            true
        });
    }

    /// Check only the requested key, not other owners in the LRU. The
    /// caller finishes the row with a sweep, and insertion prunes before
    /// applying the entry and pixel limits.
    pub fn get(&mut self, key: &Key, owner: &Arc<()>) -> Option<Arc<Bitmap>> {
        let position = self.entries.iter().position(|entry| entry.key == *key)?;
        let mut entry = self.entries.remove(position)?;
        if !entry.owners.iter().any(|old| old.strong_count() > 0) {
            // A new owner cannot revive an abandoned bitmap, even if an old
            // painted scene still holds the last Arc after this eviction.
            self.pixels -= entry.pixels;
            return None;
        }
        if !entry
            .owners
            .iter()
            .any(|old| old.as_ptr() == Arc::as_ptr(owner))
        {
            entry.owners.push(Arc::downgrade(owner));
        }
        let image = entry.bitmap.clone();
        self.entries.push_back(entry);
        Some(image)
    }

    pub fn insert(
        &mut self,
        key: Key,
        preview: Preview,
        owner: &Arc<()>,
        cx: Option<&App>,
    ) -> Arc<Bitmap> {
        self.prune();
        // Concurrent readers can finish the same thumbnail. Reuse the one
        // already published; the duplicate has never reached an atlas.
        if let Some(image) = self.get(&key, owner) {
            return image;
        }
        assert!(preview.pixels <= MAX_PIXELS);
        while self.entries.len() >= MAX_ENTRIES || self.pixels + preview.pixels > MAX_PIXELS {
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.pixels -= old.pixels;
        }
        let bitmap = Bitmap::new(preview.image, cx);
        self.pixels += preview.pixels;
        self.entries.push_back(Entry {
            key,
            bitmap: bitmap.clone(),
            pixels: preview.pixels,
            owners: vec![Arc::downgrade(owner)],
        });
        bitmap
    }
}

#[cfg(test)]
mod tests;
