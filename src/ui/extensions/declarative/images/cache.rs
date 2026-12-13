//! One UI-thread LRU owns managed bitmap tokens; canvases hold Weak owners.
//! Eviction drops the LRU lease; the last cache/painted-scene lease schedules
//! atlas cleanup. Raw pixels alone cannot revive the managed lifetime.
use std::sync::Arc;

use crate::ui::render_image::cache::BitmapLru;

pub(super) const MAX_CACHE_PIXELS: u64 = 8 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;

pub(super) type Cache<K, V> = BitmapLru<K, V>;

impl<K: Eq, V: Clone> Cache<K, V> {
    pub(super) fn get_raster(&mut self, key: &K, owner: &Arc<()>) -> Option<V> {
        self.prune();
        self.get(key, owner)
    }

    pub(super) fn reserve(&mut self, pixels: u64, source_bytes: usize) {
        self.prune();
        self.make_room((pixels, source_bytes), (MAX_CACHE_PIXELS, MAX_SOURCE_BYTES));
    }

    pub(super) fn insert_raster(
        &mut self,
        key: K,
        value: V,
        pixels: u64,
        source_bytes: usize,
        owner: &Arc<()>,
    ) {
        if pixels > MAX_CACHE_PIXELS || source_bytes > MAX_SOURCE_BYTES {
            return;
        }
        self.reserve(pixels, source_bytes);
        self.push(key, value, pixels, source_bytes, owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::render_image::cache::MAX_ENTRIES;

    #[test]
    fn lru_eviction_releases_the_old_bitmap_before_allocation() {
        let owner = Arc::new(());
        let mut cache = Cache::default();
        let images: Vec<_> = (0..4).map(|_| Arc::new(())).collect();
        for (index, image) in images.iter().enumerate() {
            cache.insert_raster(index, image.clone(), 2 * 1024 * 1024, 1, &owner);
        }
        assert!(cache.get_raster(&0, &owner).is_some()); // 1 is now least recently used.
        cache.reserve(2 * 1024 * 1024, 1);
        assert_eq!(Arc::strong_count(&images[1]), 1);
        assert_eq!(Arc::strong_count(&images[0]), 2);
        assert!(cache.usage().1 + 2 * 1024 * 1024 <= MAX_CACHE_PIXELS);
    }

    #[test]
    fn dpi_prune_keeps_other_view_owners_and_releases_last_owner() {
        let first = Arc::new(());
        let second = Arc::new(());
        let mut cache = Cache::default();
        cache.insert_raster("old-dpi", 1, 100, 1, &first);
        assert_eq!(cache.get_raster(&"old-dpi", &second), Some(1));
        drop(first);
        cache.prune();
        assert_eq!(cache.usage().0, 1);
        drop(second);
        cache.prune();
        assert_eq!(cache.usage().1, 0);
        assert_eq!(cache.usage().0, 0);
    }

    #[test]
    fn tiny_bitmaps_cannot_grow_key_memory_or_entry_count_without_bound() {
        let owner = Arc::new(());
        let mut cache = Cache::default();
        for index in 0..200 {
            cache.insert_raster(index, index, 1, 100_000, &owner);
        }
        assert!(cache.usage().0 <= MAX_ENTRIES);
        assert!(cache.usage().2 <= MAX_SOURCE_BYTES);
        drop(owner);
        cache.reserve(1, 1);
        assert_eq!(cache.usage().0, 0);
    }
}
