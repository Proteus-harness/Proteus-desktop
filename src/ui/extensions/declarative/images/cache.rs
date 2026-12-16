//! One UI-thread LRU owns managed bitmap tokens; canvases hold Weak owners.
//! Eviction drops the LRU lease; the last cache/painted-scene lease schedules
//! atlas cleanup. Raw pixels alone cannot revive the managed lifetime.
use crate::ui::render_image::cache::BitmapLru;

pub(super) const MAX_CACHE_PIXELS: u64 = 8 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;

pub(super) type Cache<K, V> = BitmapLru<K, V, MAX_CACHE_PIXELS, MAX_SOURCE_BYTES>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::render_image::cache::MAX_ENTRIES;
    use std::sync::Arc;

    #[test]
    fn lru_eviction_releases_the_old_bitmap_before_allocation() {
        let owner = Arc::new(());
        let mut cache = Cache::default();
        let images: Vec<_> = (0..4).map(|_| Arc::new(())).collect();
        for (index, image) in images.iter().enumerate() {
            cache.insert_with(index, 2 * 1024 * 1024, 1, &owner, || image.clone());
        }
        assert!(
            cache
                .get_or_reserve(&0, 2 * 1024 * 1024, 1, &owner)
                .is_some()
        ); // 1 is now least recently used.
        assert!(
            cache
                .get_or_reserve(&4, 2 * 1024 * 1024, 1, &owner)
                .is_none()
        );
        assert_eq!(Arc::strong_count(&images[1]), 1);
        assert_eq!(Arc::strong_count(&images[0]), 2);
        assert!(cache.usage().1 + 2 * 1024 * 1024 <= MAX_CACHE_PIXELS);
    }

    #[test]
    fn dpi_prune_keeps_other_view_owners_and_releases_last_owner() {
        let first = Arc::new(());
        let second = Arc::new(());
        let mut cache = Cache::default();
        cache.insert_with("old-dpi", 100, 1, &first, || 1);
        assert_eq!(cache.get_or_reserve(&"old-dpi", 100, 1, &second), Some(1));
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
            cache.insert_with(index, 1, 100_000, &owner, || index);
        }
        assert!(cache.usage().0 <= MAX_ENTRIES);
        assert!(cache.usage().2 <= MAX_SOURCE_BYTES);
        drop(owner);
        assert!(cache.get_or_reserve(&201, 1, 1, &Arc::new(())).is_none());
        assert_eq!(cache.usage().0, 0);
    }
}
