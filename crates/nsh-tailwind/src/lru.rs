//! Bounded O(1) least-recently-used cache backed by an intrusive doubly-linked
//! list in a dense slot vector and a `FxHashMap` index.

#[cfg(test)]
use std::ops::Index;
use std::{borrow::Borrow, fmt, hash::Hash};

use rustc_hash::FxHashMap;

const NONE: u32 = u32::MAX;

struct Entry<K, V> {
    key: K,
    value: V,
    prev: u32,
    next: u32,
}

enum Slot<K, V> {
    Occupied(Entry<K, V>),
    Vacant { next_free: u32 },
}

/// Bounded O(1) LRU cache with `Borrow`-based lookups and order-preserving
/// [`Self::retain`].
#[doc(hidden)]
pub struct LruCache<K, V> {
    map: FxHashMap<K, u32>,
    slots: Vec<Slot<K, V>>,
    head: u32,
    tail: u32,
    free: u32,
    len: usize,
    cap: usize,
}

impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for LruCache<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LruCache")
            .field("len", &self.len)
            .field("cap", &self.cap)
            .finish()
    }
}

impl<K, V> LruCache<K, V> {
    /// Creates an empty LRU cache with maximum capacity `cap`.
    #[doc(hidden)]
    pub fn new(cap: usize) -> Self {
        Self {
            map: FxHashMap::default(),
            slots: Vec::new(),
            head: NONE,
            tail: NONE,
            free: NONE,
            len: 0,
            cap,
        }
    }

    /// Number of entries currently stored.
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Maximum number of entries retained before evicting the least-recently-used.
    #[doc(hidden)]
    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Whether the cache holds no entries.
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Removes all entries.
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.map.clear();
        self.slots.clear();
        self.head = NONE;
        self.tail = NONE;
        self.free = NONE;
        self.len = 0;
    }

    #[inline]
    fn entry(&self, idx: u32) -> &Entry<K, V> {
        match &self.slots[idx as usize] {
            Slot::Occupied(e) => e,
            Slot::Vacant { .. } => unreachable!("LRU index points to vacant slot"),
        }
    }

    #[inline]
    fn entry_mut(&mut self, idx: u32) -> &mut Entry<K, V> {
        match &mut self.slots[idx as usize] {
            Slot::Occupied(e) => e,
            Slot::Vacant { .. } => unreachable!("LRU index points to vacant slot"),
        }
    }

    /// Unlinks `idx` from the doubly-linked list without freeing the slot.
    fn unlink(&mut self, idx: u32) {
        let (prev, next) = {
            let e = self.entry(idx);
            (e.prev, e.next)
        };
        if prev != NONE {
            self.entry_mut(prev).next = next;
        } else {
            self.head = next;
        }
        if next != NONE {
            self.entry_mut(next).prev = prev;
        } else {
            self.tail = prev;
        }
        let e = self.entry_mut(idx);
        e.prev = NONE;
        e.next = NONE;
    }

    /// Attaches a detached `idx` at the MRU head of the list.
    fn push_front(&mut self, idx: u32) {
        let old_head = self.head;
        {
            let e = self.entry_mut(idx);
            e.prev = NONE;
            e.next = old_head;
        }
        if old_head != NONE {
            self.entry_mut(old_head).prev = idx;
        } else {
            self.tail = idx;
        }
        self.head = idx;
    }

    /// Promotes `idx` to MRU head in O(1).
    #[inline]
    fn touch(&mut self, idx: u32) {
        if self.head == idx {
            return;
        }
        self.unlink(idx);
        self.push_front(idx);
    }
}

impl<K: Eq + Hash, V> LruCache<K, V> {
    /// Returns whether `key` is cached without changing recency.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: ?Sized + Eq + Hash,
    {
        self.map.contains_key(key)
    }

    /// Looks up `key` without changing recency.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn peek<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Eq + Hash,
    {
        let &idx = self.map.get(key)?;
        Some(&self.entry(idx).value)
    }

    /// Looks up `key` and promotes it to most-recently-used.
    #[doc(hidden)]
    pub fn get<Q>(&mut self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Eq + Hash,
    {
        let &idx = self.map.get(key)?;
        self.touch(idx);
        Some(&self.entry(idx).value)
    }

    /// Retains only entries matching `pred`, preserving the relative LRU order
    /// of surviving entries.
    #[doc(hidden)]
    pub fn retain(&mut self, mut pred: impl FnMut(&K, &V) -> bool) {
        let mut cur = self.head;
        while cur != NONE {
            let next = self.entry(cur).next;
            let keep = {
                let e = self.entry(cur);
                pred(&e.key, &e.value)
            };
            if !keep {
                self.unlink(cur);
                let prev_slot = std::mem::replace(
                    &mut self.slots[cur as usize],
                    Slot::Vacant {
                        next_free: self.free,
                    },
                );
                self.free = cur;
                self.len -= 1;
                if let Slot::Occupied(entry) = prev_slot {
                    self.map.remove(&entry.key);
                }
            }
            cur = next;
        }
    }
}

impl<K: Clone + Eq + Hash, V> LruCache<K, V> {
    /// Inserts `(key, value)` as most-recently-used, evicting the
    /// least-recently-used entry if at capacity.
    #[doc(hidden)]
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if self.cap == 0 {
            return None;
        }
        if let Some(&idx) = self.map.get(&key) {
            let old = std::mem::replace(&mut self.entry_mut(idx).value, value);
            self.touch(idx);
            return Some(old);
        }
        let idx = if self.len >= self.cap {
            // Evict LRU tail and reuse its slot in O(1).
            let victim = self.tail;
            debug_assert!(victim != NONE);
            self.unlink(victim);
            let old_slot = std::mem::replace(
                &mut self.slots[victim as usize],
                Slot::Occupied(Entry {
                    key: key.clone(),
                    value,
                    prev: NONE,
                    next: NONE,
                }),
            );
            if let Slot::Occupied(old_entry) = old_slot {
                self.map.remove(&old_entry.key);
            }
            self.len -= 1;
            victim
        } else if self.free != NONE {
            let idx = self.free;
            let next_free = match self.slots[idx as usize] {
                Slot::Vacant { next_free } => next_free,
                Slot::Occupied(_) => unreachable!("free list points to occupied slot"),
            };
            self.free = next_free;
            self.slots[idx as usize] = Slot::Occupied(Entry {
                key: key.clone(),
                value,
                prev: NONE,
                next: NONE,
            });
            idx
        } else {
            let idx = u32::try_from(self.slots.len()).expect("LRU capacity fits in u32");
            self.slots.push(Slot::Occupied(Entry {
                key: key.clone(),
                value,
                prev: NONE,
                next: NONE,
            }));
            idx
        };
        self.map.insert(key, idx);
        self.push_front(idx);
        self.len += 1;
        None
    }
}

#[cfg(test)]
impl<K, V, Q> Index<&Q> for LruCache<K, V>
where
    K: Borrow<Q> + Eq + Hash,
    Q: ?Sized + Eq + Hash,
{
    type Output = V;

    fn index(&self, key: &Q) -> &Self::Output {
        self.peek(key).expect("no entry found for key")
    }
}

#[cfg(test)]
mod tests {
    use super::LruCache;

    #[test]
    fn evicts_least_recently_used_and_keeps_hot_entries() {
        let mut cache = LruCache::new(3);
        cache.insert("a", 1);
        cache.insert("b", 2);
        cache.insert("c", 3);
        // Touch "a" so "b" is now least-recently-used.
        assert_eq!(cache.get(&"a"), Some(&1));
        cache.insert("d", 4);
        assert_eq!(cache.len(), 3);
        assert!(cache.contains_key(&"a"));
        assert!(!cache.contains_key(&"b"));
        assert!(cache.contains_key(&"c"));
        assert!(cache.contains_key(&"d"));
    }

    #[test]
    fn retain_drops_matching_and_preserves_lru_order() {
        let mut cache = LruCache::new(3);
        cache.insert("a", 1);
        cache.insert("b", 2);
        cache.insert("c", 3);
        cache.retain(|_, v| *v != 2);
        assert_eq!(cache.len(), 2);
        assert!(!cache.contains_key(&"b"));
        // Remaining order: MRU "c", LRU "a".
        cache.insert("d", 4);
        cache.insert("e", 5);
        assert_eq!(cache.len(), 3);
        assert!(!cache.contains_key(&"a"));
        assert!(cache.contains_key(&"c"));
        assert!(cache.contains_key(&"d"));
        assert!(cache.contains_key(&"e"));
    }

    #[test]
    fn overwrite_updates_value_and_promotes_to_mru() {
        let mut cache = LruCache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.insert("a", 10), Some(1));
        // "b" is now LRU.
        cache.insert("c", 3);
        assert_eq!(cache.peek(&"a"), Some(&10));
        assert!(!cache.contains_key(&"b"));
        assert_eq!(cache.peek(&"c"), Some(&3));
    }
}
