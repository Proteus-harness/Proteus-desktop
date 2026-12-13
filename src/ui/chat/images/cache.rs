//! Application-wide thumbnail LRU. Views retain Weak bitmaps; GPUI's current
//! painted scenes own leases until their cached sprites are no longer used.
use std::sync::Arc;

use gpui_kit::App;

pub(super) use crate::ui::render_image::Bitmap;
use crate::ui::render_image::cache::BitmapLru;

use super::Key;
use super::decode::Preview;

const MAX_PIXELS: u64 = 16 * 1024 * 1024;

pub(super) type Cache = BitmapLru<Key, Arc<Bitmap>>;

impl Cache {
    pub(super) fn insert(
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
        self.make_room((preview.pixels, 0), (MAX_PIXELS, 0));
        let bitmap = Bitmap::new(preview.image, cx);
        self.push(key, bitmap.clone(), preview.pixels, 0, owner);
        bitmap
    }
}

#[cfg(test)]
mod tests;
