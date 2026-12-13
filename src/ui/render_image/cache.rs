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

pub(in crate::ui) struct BitmapLru<K, V> {
    entries: VecDeque<Entry<K, V>>,
    pixels: u64,
    source_bytes: usize,
}

impl<K, V> Default for BitmapLru<K, V> {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            pixels: 0,
            source_bytes: 0,
        }
    }
}

impl<K: Eq, V: Clone> BitmapLru<K, V> {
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

    /// Only check this key. Chat sweeps after the row, SVG before each lookup.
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

    /// Evict after pruning, before allocating a new bitmap.
    pub fn make_room(
        &mut self,
        (pixels, bytes): (u64, usize),
        (max_pixels, max_bytes): (u64, usize),
    ) {
        while !self.entries.is_empty()
            && (self.pixels + pixels > max_pixels
                || self.source_bytes + bytes > max_bytes
                || self.entries.len() >= MAX_ENTRIES)
        {
            let old = self.entries.pop_front().unwrap();
            self.pixels -= old.pixels;
            self.source_bytes -= old.source_bytes;
        }
    }

    pub fn push(&mut self, key: K, value: V, pixels: u64, source_bytes: usize, owner: &Arc<()>) {
        self.pixels += pixels;
        self.source_bytes += source_bytes;
        self.entries.push_back(Entry {
            key,
            value,
            pixels,
            source_bytes,
            owners: vec![Arc::downgrade(owner)],
        });
    }

    #[cfg(test)]
    pub fn usage(&self) -> (usize, u64, usize) {
        (self.entries.len(), self.pixels, self.source_bytes)
    }
}
