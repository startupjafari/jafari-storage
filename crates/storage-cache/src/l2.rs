//! L2: local disk copies of remote blobs (stored form), LRU within a byte
//! budget, with single-flight fills and pinning of entries being read.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use storage_core::errors::{Result, StorageError, map_io};
use storage_core::types::{BlobId, ByteStream};

use crate::CacheStats;

#[derive(Debug, Clone)]
pub struct L2Config {
    pub dir: PathBuf,
    /// Total bytes on disk (0 disables keeping copies: every read fetches).
    pub capacity_bytes: u64,
}

struct Entry {
    size: u64,
    tick: u64,
    pins: u32,
}

#[derive(Default)]
struct State {
    entries: HashMap<BlobId, Entry>,
    lru: BTreeMap<u64, BlobId>,
    tick: u64,
    bytes: u64,
    stats: CacheStats,
}

struct Inner {
    config: L2Config,
    state: Mutex<State>,
    flights: Mutex<HashMap<BlobId, Arc<tokio::sync::Mutex<()>>>>,
}

/// A cached file, pinned (never evicted) while this handle lives.
pub struct L2Entry {
    pub path: PathBuf,
    pub size: u64,
    /// Filled by this call (not served from the cache): verify before use.
    pub fresh: bool,
    id: BlobId,
    inner: Arc<Inner>,
}

impl Drop for L2Entry {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        if let Some(e) = state.entries.get_mut(&self.id) {
            e.pins = e.pins.saturating_sub(1);
        }
        self.inner.evict(&mut state);
    }
}

#[derive(Clone)]
pub struct L2Cache {
    inner: Arc<Inner>,
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn path(&self, id: &BlobId) -> PathBuf {
        let s = id.as_str();
        self.config.dir.join(&s[..2]).join(s)
    }

    /// Evict unpinned entries, least recently used first, until within budget.
    fn evict(&self, state: &mut State) {
        if state.bytes <= self.config.capacity_bytes {
            return;
        }
        let victims: Vec<(u64, BlobId)> =
            state.lru.iter().map(|(t, id)| (*t, id.clone())).collect();
        for (tick, id) in victims {
            if state.bytes <= self.config.capacity_bytes {
                break;
            }
            let pinned = state.entries.get(&id).is_some_and(|e| e.pins > 0);
            if pinned {
                continue;
            }
            if let Some(e) = state.entries.remove(&id) {
                state.lru.remove(&tick);
                state.bytes -= e.size;
                state.stats.evictions += 1;
                let path = self.path(&id);
                // Open readers keep their file descriptor; the name goes now.
                if let Err(err) = std::fs::remove_file(&path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(%id, error = %err, "cannot evict L2 cache file");
                }
            }
        }
    }

    fn pin(self: &Arc<Self>, id: &BlobId) -> Option<L2Entry> {
        let mut state = self.lock();
        state.tick += 1;
        let tick = state.tick;
        let e = state.entries.get_mut(id)?;
        let old = e.tick;
        e.tick = tick;
        e.pins += 1;
        let size = e.size;
        state.lru.remove(&old);
        state.lru.insert(tick, id.clone());
        Some(L2Entry {
            path: self.path(id),
            size,
            fresh: false,
            id: id.clone(),
            inner: self.clone(),
        })
    }
}

impl L2Cache {
    /// Open the cache directory, re-indexing copies left by a previous run
    /// (oldest first) and removing unfinished fills.
    pub async fn open(config: L2Config) -> Result<Self> {
        let dir = config.dir.clone();
        let found = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<_>> {
            std::fs::create_dir_all(&dir)?;
            let mut found = Vec::new();
            for shard in std::fs::read_dir(&dir)? {
                let shard = shard?;
                if !shard.file_type()?.is_dir() {
                    continue;
                }
                for f in std::fs::read_dir(shard.path())? {
                    let f = f?;
                    let name = f.file_name();
                    match name.to_str().and_then(BlobId::parse) {
                        Some(id) => {
                            let meta = f.metadata()?;
                            found.push((meta.modified()?, id, meta.len()));
                        }
                        None => {
                            let _ = std::fs::remove_file(f.path());
                        }
                    }
                }
            }
            found.sort_by_key(|(t, _, _)| *t);
            Ok(found)
        })
        .await
        .map_err(|e| StorageError::internal(e.to_string()))?
        .map_err(map_io)?;
        let inner = Arc::new(Inner {
            config,
            state: Mutex::new(State::default()),
            flights: Mutex::new(HashMap::new()),
        });
        {
            let mut state = inner.lock();
            for (_, id, size) in found {
                state.tick += 1;
                let tick = state.tick;
                state.lru.insert(tick, id.clone());
                state.entries.insert(
                    id,
                    Entry {
                        size,
                        tick,
                        pins: 0,
                    },
                );
                state.bytes += size;
            }
            inner.evict(&mut state);
        }
        Ok(Self { inner })
    }

    /// The cached copy, pinned while the returned entry lives.
    pub fn get(&self, id: &BlobId) -> Option<L2Entry> {
        let found = self.inner.pin(id);
        let mut state = self.inner.lock();
        if found.is_some() {
            state.stats.hits += 1;
        } else {
            state.stats.misses += 1;
        }
        drop(state);
        let outcome = if found.is_some() { "hit" } else { "miss" };
        metrics::counter!("jafari_cache_requests_total", "tier" => "l2", "outcome" => outcome)
            .increment(1);
        found
    }

    /// The cached copy, or fetch it with `fetch` (once, even when many
    /// readers miss at the same time).
    pub async fn get_or_fetch<F, Fut>(&self, id: &BlobId, fetch: F) -> Result<L2Entry>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ByteStream>>,
    {
        if let Some(hit) = self.get(id) {
            return Ok(hit);
        }
        let flight = {
            let mut flights = self.inner.flights.lock().unwrap_or_else(|p| p.into_inner());
            flights.entry(id.clone()).or_default().clone()
        };
        let _guard = flight.lock().await;
        let result = self.fill(id, fetch).await;
        self.inner
            .flights
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        result
    }

    async fn fill<F, Fut>(&self, id: &BlobId, fetch: F) -> Result<L2Entry>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<ByteStream>>,
    {
        // Another reader may have filled it while we waited.
        if let Some(hit) = self.inner.pin(id) {
            return Ok(hit);
        }
        let path = self.inner.path(id);
        let tmp = path.with_extension("fill");
        let body = fetch().await?;
        let written = match storage_engine::files::write_stream(&tmp, body, false, None).await {
            Ok(n) => n,
            Err(err) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(err);
            }
        };
        tokio::fs::rename(&tmp, &path).await.map_err(map_io)?;
        let mut state = self.inner.lock();
        state.tick += 1;
        let tick = state.tick;
        state.lru.insert(tick, id.clone());
        state.entries.insert(
            id.clone(),
            Entry {
                size: written,
                tick,
                pins: 1,
            },
        );
        state.bytes += written;
        state.stats.admissions += 1;
        self.inner.evict(&mut state);
        Ok(L2Entry {
            path,
            size: written,
            fresh: true,
            id: id.clone(),
            inner: self.inner.clone(),
        })
    }

    /// Drop a copy (e.g. it failed verification). Pinned readers keep
    /// their open file.
    pub fn remove(&self, id: &BlobId) {
        let mut state = self.inner.lock();
        if let Some(e) = state.entries.remove(id) {
            state.lru.remove(&e.tick);
            state.bytes -= e.size;
            let _ = std::fs::remove_file(self.inner.path(id));
        }
    }

    /// Remove every unpinned copy.
    pub fn purge(&self) -> u64 {
        let mut state = self.inner.lock();
        let ids: Vec<BlobId> = state
            .entries
            .iter()
            .filter(|(_, e)| e.pins == 0)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            if let Some(e) = state.entries.remove(id) {
                state.lru.remove(&e.tick);
                state.bytes -= e.size;
                let _ = std::fs::remove_file(self.inner.path(id));
            }
        }
        ids.len() as u64
    }

    pub fn stats(&self) -> CacheStats {
        let state = self.inner.lock();
        CacheStats {
            entries: state.entries.len() as u64,
            bytes: state.bytes,
            capacity_bytes: self.inner.config.capacity_bytes,
            ..state.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bytes::Bytes;
    use storage_core::types::stream::once_stream;

    use super::*;

    fn body(n: usize) -> ByteStream {
        once_stream(Bytes::from(vec![7u8; n]))
    }

    #[tokio::test]
    async fn fills_once_evicts_lru_and_respects_pins() {
        let dir = tempfile::tempdir().unwrap();
        let cache = L2Cache::open(L2Config {
            dir: dir.path().to_path_buf(),
            capacity_bytes: 250,
        })
        .await
        .unwrap();
        let fetches = Arc::new(AtomicUsize::new(0));
        let a = BlobId::generate();
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let (cache, a, fetches) = (cache.clone(), a.clone(), fetches.clone());
            tasks.push(tokio::spawn(async move {
                let entry = cache
                    .get_or_fetch(&a, || async move {
                        fetches.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        Ok(body(100))
                    })
                    .await
                    .unwrap();
                assert_eq!(std::fs::read(&entry.path).unwrap().len(), 100);
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 1, "single flight");

        // Pin a, then overflow: a survives, b (unpinned, older) goes.
        let pinned = cache.get(&a).unwrap();
        let b = BlobId::generate();
        drop(
            cache
                .get_or_fetch(&b, || async { Ok(body(100)) })
                .await
                .unwrap(),
        );
        let c = BlobId::generate();
        drop(
            cache
                .get_or_fetch(&c, || async { Ok(body(100)) })
                .await
                .unwrap(),
        );
        assert!(cache.get(&b).is_none(), "b evicted");
        assert!(pinned.path.exists());
        drop(pinned);
        let s = cache.stats();
        assert!(s.bytes <= 250, "{s:?}");

        // Re-opening re-indexes what is on disk.
        drop(cache);
        let again = L2Cache::open(L2Config {
            dir: dir.path().to_path_buf(),
            capacity_bytes: 250,
        })
        .await
        .unwrap();
        assert!(again.get(&c).is_some());
        assert_eq!(again.purge(), 2);
        assert_eq!(again.stats().bytes, 0);
    }

    #[tokio::test]
    async fn failed_fetch_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let cache = L2Cache::open(L2Config {
            dir: dir.path().to_path_buf(),
            capacity_bytes: 1000,
        })
        .await
        .unwrap();
        let id = BlobId::generate();
        let err = cache
            .get_or_fetch(&id, || async { Err(StorageError::internal("peer down")) })
            .await;
        assert!(err.is_err());
        assert!(cache.get(&id).is_none());
        assert_eq!(cache.stats().entries, 0);
    }
}
