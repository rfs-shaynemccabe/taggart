//! The access-epoch cache.
//!
//! Every read or write through a cached port advances one epoch counter.
//! An entry remembers the epoch it was last touched, and each touch is
//! queued. Entries not touched within the last `window` epochs are dropped:
//! the queue is popped from the front while its oldest touch is outside the
//! window, and an entry goes only if that touch was its latest. Age is
//! counted in accesses, never in wall time.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

pub(crate) struct EpochCache<K, V> {
    entries: HashMap<K, (V, u64)>,
    touches: VecDeque<(u64, K)>,
}

impl<K, V> Default for EpochCache<K, V> {
    fn default() -> Self {
        EpochCache { entries: HashMap::new(), touches: VecDeque::new() }
    }
}

impl<K: Hash + Eq + Clone, V: Clone> EpochCache<K, V> {
    /// The cached value, touched at `epoch`.
    pub fn get(&mut self, key: &K, epoch: u64) -> Option<V> {
        let (value, last) = self.entries.get_mut(key)?;
        *last = epoch;
        let value = value.clone();
        self.touches.push_back((epoch, key.clone()));
        Some(value)
    }

    /// Caches a value, touched at `epoch`.
    pub fn put(&mut self, key: K, value: V, epoch: u64) {
        self.touches.push_back((epoch, key.clone()));
        self.entries.insert(key, (value, epoch));
    }

    /// Changes a cached value in place, touching it; does nothing if the
    /// key is not cached.
    pub fn update(&mut self, key: &K, epoch: u64, f: impl FnOnce(&mut V)) {
        if let Some((value, last)) = self.entries.get_mut(key) {
            f(value);
            *last = epoch;
            self.touches.push_back((epoch, key.clone()));
        }
    }

    pub fn remove(&mut self, key: &K) {
        self.entries.remove(key);
    }

    /// Keeps only the values `keep` accepts.
    pub fn retain(&mut self, mut keep: impl FnMut(&V) -> bool) {
        self.entries.retain(|_, (v, _)| keep(v));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.touches.clear();
    }

    /// Drops entries last touched before `epoch - window`.
    pub fn evict(&mut self, epoch: u64, window: u64) {
        while let Some((at, _)) = self.touches.front() {
            if at + window >= epoch {
                break;
            }
            let (at, key) = self.touches.pop_front().unwrap();
            if self.entries.get(&key).is_some_and(|(_, last)| *last == at) {
                self.entries.remove(&key);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_untouched_for_a_window_of_accesses_are_dropped() {
        let mut c: EpochCache<&str, u32> = EpochCache::default();
        c.put("a", 1, 1);
        c.put("b", 2, 2);
        assert_eq!(c.get(&"a", 3), Some(1));
        c.evict(5, 2);
        assert_eq!(c.len(), 1, "b was last touched at 2, outside 5 - 2");
        assert_eq!(c.get(&"a", 5), Some(1), "a was touched at 3, inside the window");
        c.update(&"a", 6, |v| *v = 7);
        c.evict(8, 2);
        assert_eq!(c.get(&"a", 8), Some(7), "an update is a touch");
        c.evict(100, 2);
        assert_eq!(c.len(), 0);
        assert!(c.touches.is_empty(), "the queue drains with the entries");
    }
}
