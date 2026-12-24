//! Bitmap owners and eviction are shared, not the actual cache or its budgets.
//! Painted scenes may hold a lease beyond eviction, never revive a dead owner.
use std::collections::VecDeque;
use std::sync::{Arc, Weak};

pub(in crate::ui) const MAX_ENTRIES: usize = 64;

struct Entry<K, V> {
    key: K,
    value: V,
    pixels: u64,
    source_bytes: usize,
    owners: Vec<Weak<()>>,
}

pub(in crate::ui) struct BitmapLru<K, V, const PIXELS: u64, const BYTES: usize> {
    entries: VecDeque<Entry<K, V>>,
    pixels: u64,
    source_bytes: usize,
}

impl<K, V, const PIXELS: u64, const BYTES: usize> Default for BitmapLru<K, V, PIXELS, BYTES> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            pixels: 0,
            source_bytes: 0,
        }
    }
}

impl<K: Eq, V: Clone, const PIXELS: u64, const BYTES: usize> BitmapLru<K, V, PIXELS, BYTES> {
    pub fn prune(&mut self) {
        self.entries.retain_mut(|entry| {
            entry.owners.retain(|owner| owner.strong_count() > 0);
            if entry.owners.is_empty() {
                self.pixels -= entry.pixels;
                self.source_bytes -= entry.source_bytes;
                return false;
            }
            true
        });
    }

    /// Only check this key. Chat sweeps when owners retire; SVG before each lookup.
    pub fn get(&mut self, key: &K, owner: &Arc<()>) -> Option<V> {
        let position = self.entries.iter().position(|entry| &entry.key == key)?;
        let mut entry = self.entries.remove(position)?;
        if !entry.owners.iter().any(|old| old.strong_count() > 0) {
            self.pixels -= entry.pixels;
            self.source_bytes -= entry.source_bytes;
            return None;
        }
        if !entry
            .owners
            .iter()
            .any(|old| old.as_ptr() == Arc::as_ptr(owner))
        {
            entry.owners.push(Arc::downgrade(owner));
        }
        let value = entry.value.clone();
        self.entries.push_back(entry);
        Some(value)
    }

    /// Resolve once on the UI thread, making room before a synchronous
    /// rasterization without holding the cache borrow across the renderer.
    pub fn get_or_reserve(
        &mut self,
        key: &K,
        pixels: u64,
        bytes: usize,
        owner: &Arc<()>,
    ) -> Option<V> {
        self.prune();
        let found = self.get(key, owner);
        if found.is_none() {
            self.make_room(pixels, bytes);
        }
        found
    }

    fn make_room(&mut self, pixels: u64, bytes: usize) {
        while !self.entries.is_empty()
            && (pixels > PIXELS - self.pixels
                || bytes > BYTES - self.source_bytes
                || self.entries.len() >= MAX_ENTRIES)
        {
            let old = self.entries.pop_front().unwrap();
            self.pixels -= old.pixels;
            self.source_bytes -= old.source_bytes;
        }
    }

    /// Publish a miss. Recheck capacity, not the key: asynchronous producers
    /// resolve duplicates at completion; synchronous ones before rendering.
    pub fn insert_with(
        &mut self,
        key: K,
        pixels: u64,
        source_bytes: usize,
        owner: &Arc<()>,
        build: impl FnOnce() -> V,
    ) -> V {
        if pixels > PIXELS || source_bytes > BYTES {
            return build();
        }
        self.make_room(pixels, source_bytes);
        let value = build();
        self.pixels += pixels;
        self.source_bytes += source_bytes;
        self.entries.push_back(Entry {
            key,
            value: value.clone(),
            pixels,
            source_bytes,
            owners: vec![Arc::downgrade(owner)],
        });
        value
    }

    #[cfg(test)]
    pub fn usage(&self) -> (usize, u64, usize) {
        (self.entries.len(), self.pixels, self.source_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_never_charges_an_oversized_result_or_overflows_the_budget() {
        let owner = Arc::new(());
        let mut cache = BitmapLru::<_, _, 8, 3>::default();
        cache.insert_with(1, 4, 2, &owner, || 7);
        for (pixels, bytes) in [(u64::MAX, 0), (1, usize::MAX)] {
            assert_eq!(cache.insert_with(2, pixels, bytes, &owner, || 9), 9);
            assert_eq!(cache.get(&2, &owner), None);
            assert_eq!(cache.usage(), (1, 4, 2));
        }
        assert_eq!(cache.get_or_reserve(&1, 8, 3, &owner), Some(7));
        assert_eq!(cache.get_or_reserve(&2, u64::MAX, 3, &owner), None);
        assert_eq!(cache.usage(), (0, 0, 0));
    }
}
