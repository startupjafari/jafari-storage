//! L1: in-memory LRU of small whole blobs with frequency admission.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use bytes::Bytes;
use storage_core::types::BlobId;

use crate::CacheStats;

#[derive(Debug, Clone)]
pub struct L1Config {
    /// Total bytes held (0 disables the cache).
    pub capacity_bytes: u64,
    /// Largest blob admitted.
    pub max_item_bytes: u64,
    /// How many recent first requests the doorkeeper remembers.
    pub doorkeeper: usize,
}

impl Default for L1Config {
    fn default() -> Self {
        Self {
            capacity_bytes: 64 * 1024 * 1024,
            max_item_bytes: 256 * 1024,
            doorkeeper: 65_536,
        }
    }
}

struct Entry {
    bytes: Bytes,
    tick: u64,
}

#[derive(Default)]
struct State {
    entries: HashMap<BlobId, Entry>,
    lru: BTreeMap<u64, BlobId>,
    seen: HashSet<BlobId>,
    seen_order: VecDeque<BlobId>,
    tick: u64,
    bytes: u64,
    stats: CacheStats,
}

pub struct L1Cache {
    config: L1Config,
    state: Mutex<State>,
}

impl L1Cache {
    pub fn new(config: L1Config) -> Self {
        Self {
            config,
            state: Mutex::new(State::default()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.config.capacity_bytes > 0
    }

    /// Whether a blob of `size` bytes may live in L1 at all.
    pub fn fits(&self, size: u64) -> bool {
        self.enabled() && size <= self.config.max_item_bytes && size <= self.config.capacity_bytes
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self, id: &BlobId) -> Option<Bytes> {
        if !self.enabled() {
            return None;
        }
        let mut state = self.lock();
        state.tick += 1;
        let tick = state.tick;
        let found = state.entries.get_mut(id).map(|e| {
            let old = e.tick;
            e.tick = tick;
            (old, e.bytes.clone())
        });
        match found {
            Some((old, bytes)) => {
                state.lru.remove(&old);
                state.lru.insert(tick, id.clone());
                state.stats.hits += 1;
                metrics::counter!("jafari_cache_requests_total", "tier" => "l1", "outcome" => "hit")
                    .increment(1);
                Some(bytes)
            }
            None => {
                state.stats.misses += 1;
                metrics::counter!("jafari_cache_requests_total", "tier" => "l1", "outcome" => "miss")
                    .increment(1);
                None
            }
        }
    }

    /// Record a request for a blob that missed. Returns true when the blob
    /// has been requested recently enough to deserve a place (the caller
    /// then reads it whole and calls [`L1Cache::insert`]).
    pub fn should_admit(&self, id: &BlobId, size: u64) -> bool {
        if !self.fits(size) {
            return false;
        }
        let mut state = self.lock();
        if state.seen.remove(id) {
            return true;
        }
        state.seen.insert(id.clone());
        state.seen_order.push_back(id.clone());
        while state.seen_order.len() > self.config.doorkeeper.max(1) {
            if let Some(old) = state.seen_order.pop_front() {
                state.seen.remove(&old);
            }
        }
        false
    }

    pub fn insert(&self, id: BlobId, bytes: Bytes) {
        let size = bytes.len() as u64;
        if !self.fits(size) {
            return;
        }
        let mut state = self.lock();
        if state.entries.contains_key(&id) {
            return;
        }
        while state.bytes + size > self.config.capacity_bytes {
            let Some((_, victim)) = state.lru.pop_first() else {
                break;
            };
            if let Some(e) = state.entries.remove(&victim) {
                state.bytes -= e.bytes.len() as u64;
                state.stats.evictions += 1;
            }
        }
        state.tick += 1;
        let tick = state.tick;
        state.lru.insert(tick, id.clone());
        state.entries.insert(id, Entry { bytes, tick });
        state.bytes += size;
        state.stats.admissions += 1;
    }

    pub fn remove(&self, id: &BlobId) {
        let mut state = self.lock();
        if let Some(e) = state.entries.remove(id) {
            state.lru.remove(&e.tick);
            state.bytes -= e.bytes.len() as u64;
        }
    }

    pub fn clear(&self) {
        let mut state = self.lock();
        state.entries.clear();
        state.lru.clear();
        state.bytes = 0;
    }

    pub fn stats(&self) -> CacheStats {
        let state = self.lock();
        CacheStats {
            entries: state.entries.len() as u64,
            bytes: state.bytes,
            capacity_bytes: self.config.capacity_bytes,
            ..state.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(capacity: u64) -> L1Cache {
        L1Cache::new(L1Config {
            capacity_bytes: capacity,
            max_item_bytes: 100,
            doorkeeper: 4,
        })
    }

    #[test]
    fn admits_on_second_request_and_evicts_lru() {
        let c = cache(250);
        let (a, b, d) = (BlobId::generate(), BlobId::generate(), BlobId::generate());
        assert!(!c.should_admit(&a, 100), "one-hit wonders stay out");
        assert!(c.should_admit(&a, 100));
        c.insert(a.clone(), Bytes::from(vec![1; 100]));
        assert!(!c.should_admit(&b, 101), "too large");
        c.insert(b.clone(), Bytes::from(vec![2; 100]));
        assert_eq!(c.get(&a).unwrap()[0], 1); // a is now most recent
        c.insert(d.clone(), Bytes::from(vec![3; 100]));
        assert!(c.get(&b).is_none(), "b was least recently used");
        assert!(c.get(&a).is_some() && c.get(&d).is_some());
        let s = c.stats();
        assert_eq!((s.entries, s.bytes, s.evictions), (2, 200, 1));
        assert!(s.hits >= 3 && s.misses >= 1);
    }

    #[test]
    fn doorkeeper_forgets_old_requests() {
        let c = cache(1000);
        let first = BlobId::generate();
        assert!(!c.should_admit(&first, 10));
        for _ in 0..4 {
            c.should_admit(&BlobId::generate(), 10);
        }
        assert!(
            !c.should_admit(&first, 10),
            "window passed: counts as first again"
        );
    }

    #[test]
    fn disabled_cache_holds_nothing() {
        let c = cache(0);
        let id = BlobId::generate();
        c.insert(id.clone(), Bytes::from_static(b"x"));
        assert!(c.get(&id).is_none());
    }
}
