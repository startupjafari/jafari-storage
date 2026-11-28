//! Approximate nearest-neighbour index for semantic search (§20).
//!
//! Exact semantic search scores every candidate vector of a query, which
//! is fine for a few thousand documents and too slow (and too much data
//! read from the metadata store) for hundreds of thousands. Above a
//! threshold, [`VectorIndexes`] answers from an in-memory [`hnsw::Hnsw`]
//! graph instead:
//!
//! * **One graph per (tenant, embedding model).** A tenant's graph only
//!   ever holds that tenant's vectors, and every candidate it proposes is
//!   re-read from the metadata store by `(tenant, model, id)` and checked
//!   against the query's filter before it is scored, so a query can never
//!   return another tenant's document, a deleted document or one outside
//!   the caller's buckets, however stale the graph is.
//! * **Threshold.** A graph is built once a tenant holds `threshold`
//!   vectors of the model; a query uses it only when the buckets it may
//!   search hold at least `threshold` vectors, and falls back to exact
//!   search below that (and while a graph is being built).
//! * **Incremental.** Every upsert gives the document a new store-wide
//!   `vector_seq`; before answering, a graph reads the changes after the
//!   last sequence it has seen (new and re-embedded documents; a changed
//!   vector tombstones the old node). Deletions are discovered lazily —
//!   when a proposed id is no longer in the store it is tombstoned — and
//!   by a periodic count check.
//! * **Rebuilds.** In the background when tombstones exceed a quarter of
//!   the live nodes, when the store holds noticeably fewer vectors than
//!   the graph (undiscovered deletions), and every `rebuild_interval`; the
//!   old graph serves until the new one is ready.
//! * **Memory.** Graphs live in memory only and are rebuilt from the stored
//!   vectors at start-up ([`VectorIndexes::warm`]); all graphs together
//!   (including one being rebuilt) stay within `max_bytes`. A tenant that
//!   does not fit is served by exact search.

pub mod hnsw;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::errors::{Result, StorageError};
use crate::ports::{SearchFilter, SearchHit, SearchStore, VectorChange};
use crate::types::{BucketId, TenantId};
use hnsw::{Hnsw, HnswParams, Visited};

/// Changes read per round trip while building or catching up.
const PAGE: u32 = 1000;
/// Change pages applied per query before answering (the rest follows with
/// the next queries).
const SYNC_PAGES: usize = 4;
/// Most candidates one query takes from the graph.
const MAX_K: usize = 2000;
/// Ids per `vectors_by_id` call.
const FETCH: usize = 1000;

#[derive(Debug, Clone)]
pub struct AnnConfig {
    /// Vectors (of a tenant and model, and in the queried buckets) from
    /// which the graph is used instead of exact search.
    pub threshold: u64,
    /// Memory for all graphs together.
    pub max_bytes: u64,
    /// Links per node (layer 0 keeps twice as many).
    pub m: usize,
    /// Beam width while inserting.
    pub ef_construction: usize,
    /// Beam width while searching (at least the number of results).
    pub ef_search: usize,
    /// Full rebuild period (purges deletions no query has discovered).
    pub rebuild_interval: Duration,
    /// How often a tenant's vector count is checked (growth past the
    /// threshold, shrinkage, undiscovered deletions).
    pub check_interval: Duration,
}

impl Default for AnnConfig {
    fn default() -> Self {
        Self {
            threshold: 10_000,
            max_bytes: 1024 * 1024 * 1024,
            m: 16,
            ef_construction: 200,
            ef_search: 128,
            rebuild_interval: Duration::from_secs(6 * 3600),
            check_interval: Duration::from_secs(60),
        }
    }
}

/// One graph and the mapping between its nodes and documents.
struct Index {
    graph: Option<Hnsw>,
    params: HnswParams,
    /// Node → document id.
    docs: Vec<i64>,
    /// Document id → (current node, its `vector_seq`).
    nodes: HashMap<i64, (u32, i64)>,
    bucket_ids: HashMap<BucketId, u32>,
    /// Node → interned bucket.
    bucket_of: Vec<u32>,
    /// Live nodes per interned bucket.
    bucket_live: Vec<u64>,
    synced_seq: i64,
    /// Bytes reserved from the shared budget (released on drop).
    reserved: usize,
    budget: Arc<AtomicUsize>,
}

impl Drop for Index {
    fn drop(&mut self) {
        self.budget.fetch_sub(self.reserved, Ordering::AcqRel);
    }
}

impl Index {
    fn new(params: HnswParams, budget: Arc<AtomicUsize>) -> Self {
        Self {
            graph: None,
            params,
            docs: Vec::new(),
            nodes: HashMap::new(),
            bucket_ids: HashMap::new(),
            bucket_of: Vec::new(),
            bucket_live: Vec::new(),
            synced_seq: 0,
            reserved: 0,
            budget,
        }
    }

    fn live(&self) -> usize {
        self.graph.as_ref().map_or(0, Hnsw::live)
    }

    fn tombstones(&self) -> usize {
        self.graph.as_ref().map_or(0, Hnsw::tombstones)
    }

    fn bytes(&self) -> usize {
        self.graph.as_ref().map_or(0, |g| {
            g.approx_bytes() + self.nodes.len() * 32 + self.docs.len() * 12
        })
    }

    fn remove_doc(&mut self, doc: i64) {
        if let Some((node, _)) = self.nodes.remove(&doc)
            && let Some(g) = self.graph.as_mut()
            && !g.is_deleted(node)
        {
            g.delete(node);
            let b = self.bucket_of[node as usize] as usize;
            self.bucket_live[b] = self.bucket_live[b].saturating_sub(1);
        }
    }

    /// Apply changes (in sequence order). Returns false if the memory
    /// budget does not allow the graph to grow.
    fn apply(&mut self, changes: &[VectorChange], visited: &mut Visited, max_bytes: usize) -> bool {
        for change in changes {
            self.synced_seq = self.synced_seq.max(change.seq);
            if self
                .nodes
                .get(&change.doc_id)
                .is_some_and(|&(_, seq)| seq == change.seq)
            {
                continue;
            }
            self.remove_doc(change.doc_id);
            let params = self.params;
            let graph = self
                .graph
                .get_or_insert_with(|| Hnsw::new(change.vector.len(), params));
            let Some(node) = graph.insert(&change.vector, visited) else {
                continue; // wrong dimension, zero or not finite
            };
            let next = self.bucket_ids.len() as u32;
            let b = *self
                .bucket_ids
                .entry(change.bucket_id.clone())
                .or_insert(next);
            if b as usize == self.bucket_live.len() {
                self.bucket_live.push(0);
            }
            self.bucket_live[b as usize] += 1;
            self.bucket_of.push(b);
            self.docs.push(change.doc_id);
            self.nodes.insert(change.doc_id, (node, change.seq));
        }
        // Account for growth against the shared budget.
        let bytes = self.bytes();
        if bytes > self.reserved {
            let grow = bytes - self.reserved;
            let ok = self
                .budget
                .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                    (used + grow <= max_bytes).then_some(used + grow)
                })
                .is_ok();
            if !ok {
                return false;
            }
            self.reserved = bytes;
        }
        true
    }
}

/// A graph that answers queries.
struct Ready {
    index: RwLock<Index>,
    visited: Mutex<Vec<Visited>>,
    built: Instant,
    checked: Mutex<Instant>,
    syncing: tokio::sync::Mutex<()>,
    rebuilding: AtomicBool,
}

impl Ready {
    fn new(index: Index) -> Self {
        Self {
            index: RwLock::new(index),
            visited: Mutex::new(Vec::new()),
            built: Instant::now(),
            checked: Mutex::new(Instant::now()),
            syncing: tokio::sync::Mutex::new(()),
            rebuilding: AtomicBool::new(false),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Index> {
        self.index.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Index> {
        self.index.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_visited(&self) -> Visited {
        self.visited
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default()
    }

    fn give_visited(&self, visited: Visited) {
        let mut pool = self.visited.lock().unwrap_or_else(PoisonError::into_inner);
        if pool.len() < 16 {
            pool.push(visited);
        }
    }
}

enum State {
    /// Below the threshold (or the last build failed): exact search.
    Small {
        checked: Instant,
    },
    /// Does not fit the memory budget: exact search.
    OverBudget {
        checked: Instant,
    },
    Building,
    Ready(Arc<Ready>),
}

type Key = (TenantId, String);

/// Status of one graph (admin API).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnIndexStats {
    pub tenant: String,
    pub model: String,
    /// `ready`, `building`, `small` or `overBudget`.
    pub state: &'static str,
    pub vectors: u64,
    pub tombstones: u64,
    pub bytes: u64,
}

/// The approximate nearest-neighbour graphs of every tenant and model.
pub struct VectorIndexes {
    config: AnnConfig,
    store: Arc<dyn SearchStore>,
    states: Mutex<HashMap<Key, State>>,
    budget: Arc<AtomicUsize>,
}

impl VectorIndexes {
    pub fn new(config: AnnConfig, store: Arc<dyn SearchStore>) -> Arc<Self> {
        Arc::new(Self {
            config,
            store,
            states: Mutex::new(HashMap::new()),
            budget: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn config(&self) -> &AnnConfig {
        &self.config
    }

    fn states(&self) -> std::sync::MutexGuard<'_, HashMap<Key, State>> {
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn params(&self) -> HnswParams {
        HnswParams {
            m: self.config.m,
            ef_construction: self.config.ef_construction,
            ..HnswParams::default()
        }
    }

    fn max_bytes(&self) -> usize {
        usize::try_from(self.config.max_bytes).unwrap_or(usize::MAX)
    }

    /// Bytes held by all graphs (estimate).
    pub fn used_bytes(&self) -> usize {
        self.budget.load(Ordering::Acquire)
    }

    pub fn stats(&self) -> Vec<AnnIndexStats> {
        let states = self.states();
        let mut out: Vec<AnnIndexStats> = states
            .iter()
            .map(|((tenant, model), state)| {
                let (name, vectors, tombstones, bytes) = match state {
                    State::Ready(r) => {
                        let idx = r.read();
                        ("ready", idx.live(), idx.tombstones(), idx.reserved)
                    }
                    State::Building => ("building", 0, 0, 0),
                    State::Small { .. } => ("small", 0, 0, 0),
                    State::OverBudget { .. } => ("overBudget", 0, 0, 0),
                };
                AnnIndexStats {
                    tenant: tenant.to_string(),
                    model: model.clone(),
                    state: name,
                    vectors: vectors as u64,
                    tombstones: tombstones as u64,
                    bytes: bytes as u64,
                }
            })
            .collect();
        out.sort_by(|a, b| (&a.tenant, &a.model).cmp(&(&b.tenant, &b.model)));
        out
    }

    /// Build the graphs of every tenant at or above the threshold (at
    /// start-up: graphs are not persisted). Returns how many were built.
    pub async fn warm(self: &Arc<Self>, model: &str) -> Result<usize> {
        let mut built = 0;
        for (tenant, count) in self.store.vector_tenants(model).await? {
            if count < self.config.threshold {
                continue;
            }
            let key = (tenant, model.to_owned());
            {
                let mut states = self.states();
                if matches!(states.get(&key), Some(State::Building | State::Ready(_))) {
                    continue;
                }
                states.insert(key.clone(), State::Building);
            }
            if self.clone().build(key).await {
                built += 1;
            }
        }
        Ok(built)
    }

    /// Semantic search through the graph: up to `want` hits of the filter
    /// scored by cosine similarity (best first), or `None` when the query
    /// should use exact search (below the threshold, graph not ready, or a
    /// filter too selective for the graph).
    pub async fn search(
        self: &Arc<Self>,
        filter: &SearchFilter,
        model: &str,
        query: &[f32],
        want: usize,
    ) -> Result<Option<Vec<SearchHit>>> {
        if want == 0 || filter.buckets.is_empty() {
            return Ok(None);
        }
        let key = (filter.tenant_id.clone(), model.to_owned());
        let Some(ready) = self.ready_or_schedule(&key).await? else {
            return Ok(None);
        };
        self.sync(&ready, &key).await?;
        if !self.maintain(&ready, &key).await? {
            return Ok(None);
        }

        let (allowed, in_buckets) = {
            let idx = ready.read();
            let allowed: HashSet<u32> = filter
                .buckets
                .iter()
                .filter_map(|b| idx.bucket_ids.get(b).copied())
                .collect();
            let n: u64 = allowed.iter().map(|&b| idx.bucket_live[b as usize]).sum();
            (allowed, n)
        };
        if in_buckets < self.config.threshold {
            return Ok(None);
        }
        let allowed = Arc::new(allowed);
        let extra =
            filter.prefix.is_some() || filter.content_type.is_some() || filter.intent.is_some();
        let mut k = if extra { want * 4 } else { want }.clamp(1, MAX_K);
        let query: Arc<Vec<f32>> = Arc::new(query.to_vec());
        loop {
            let proposed = {
                let ready = ready.clone();
                let allowed = allowed.clone();
                let query = query.clone();
                let ef = self.config.ef_search.max(k);
                tokio::task::spawn_blocking(move || {
                    let mut visited = ready.take_visited();
                    let out: Vec<(i64, u32)> = {
                        let idx = ready.read();
                        match idx.graph.as_ref() {
                            Some(g) => {
                                let keep = |n: u32| allowed.contains(&idx.bucket_of[n as usize]);
                                g.search(&query, k, ef, &mut visited, &keep)
                                    .into_iter()
                                    .map(|(n, _)| (idx.docs[n as usize], n))
                                    .collect()
                            }
                            None => Vec::new(),
                        }
                    };
                    ready.give_visited(visited);
                    out
                })
                .await
                .map_err(|e| StorageError::Internal(format!("vector search task: {e}")))?
            };
            let ids: Vec<i64> = proposed.iter().map(|&(d, _)| d).collect();
            let mut found = Vec::with_capacity(ids.len());
            for part in ids.chunks(FETCH) {
                found.extend(
                    self.store
                        .vectors_by_id(&filter.tenant_id, model, part)
                        .await?,
                );
            }
            // Proposed documents the store no longer has (under this
            // tenant and model): tombstone them.
            let present: HashSet<i64> = found.iter().map(|c| c.doc_id).collect();
            let gone: Vec<i64> = ids
                .iter()
                .copied()
                .filter(|d| !present.contains(d))
                .collect();
            if !gone.is_empty() {
                let mut idx = ready.write();
                for doc in gone {
                    idx.remove_doc(doc);
                }
            }
            let mut hits: Vec<SearchHit> = found
                .into_iter()
                .filter(|c| filter.matches(&c.hit))
                .map(|c| {
                    let mut hit = c.hit;
                    hit.score = f64::from(crate::search::cosine(&query, &c.vector));
                    hit
                })
                .collect();
            hits.sort_by(|a, b| b.score.total_cmp(&a.score));
            let exhausted = proposed.len() < k;
            if hits.len() >= want || exhausted {
                hits.truncate(want);
                return Ok(Some(hits));
            }
            if k >= MAX_K {
                // A filter the graph cannot apply leaves too few matches
                // among the nearest candidates: exact search finds them.
                return Ok(if extra {
                    None
                } else {
                    hits.truncate(want);
                    Some(hits)
                });
            }
            k = (k * 4).min(MAX_K);
        }
    }

    /// The tenant's graph if it is ready; otherwise decide whether one
    /// should be built (and start building it).
    async fn ready_or_schedule(self: &Arc<Self>, key: &Key) -> Result<Option<Arc<Ready>>> {
        {
            let states = self.states();
            match states.get(key) {
                Some(State::Ready(r)) => return Ok(Some(r.clone())),
                Some(State::Building) => return Ok(None),
                Some(State::Small { checked } | State::OverBudget { checked })
                    if checked.elapsed() < self.config.check_interval =>
                {
                    return Ok(None);
                }
                _ => {}
            }
        }
        let count = self.store.vector_count(&key.0, &key.1).await?;
        let mut states = self.states();
        if matches!(states.get(key), Some(State::Building | State::Ready(_))) {
            return Ok(None);
        }
        if count < self.config.threshold {
            states.insert(
                key.clone(),
                State::Small {
                    checked: Instant::now(),
                },
            );
            return Ok(None);
        }
        states.insert(key.clone(), State::Building);
        drop(states);
        let this = self.clone();
        let key = key.clone();
        tokio::spawn(async move {
            this.build(key).await;
        });
        Ok(None)
    }

    /// Build the graph of `key` from the stored vectors and install it.
    /// Returns true if a graph was installed.
    async fn build(self: Arc<Self>, key: Key) -> bool {
        let started = Instant::now();
        let outcome = self.build_index(&key).await;
        let mut states = self.states();
        match outcome {
            Ok(Some(index)) => {
                tracing::info!(tenant = %key.0, model = %key.1, vectors = index.live(),
                    bytes = index.reserved, secs = started.elapsed().as_secs_f64(),
                    "vector index built");
                metrics::gauge!("jafari_search_ann_bytes").set(self.used_bytes() as f64);
                states.insert(key, State::Ready(Arc::new(Ready::new(index))));
                true
            }
            Ok(None) => {
                tracing::warn!(tenant = %key.0, model = %key.1,
                    max_bytes = self.config.max_bytes,
                    "vector index does not fit search.ann.max_bytes; using exact search");
                states.insert(
                    key,
                    State::OverBudget {
                        checked: Instant::now(),
                    },
                );
                false
            }
            Err(err) => {
                tracing::warn!(tenant = %key.0, model = %key.1, error = %err,
                    "cannot build vector index; using exact search");
                states.insert(
                    key,
                    State::Small {
                        checked: Instant::now(),
                    },
                );
                false
            }
        }
    }

    /// Read every stored vector of `key` into a new graph (`None` if it
    /// does not fit the memory budget).
    async fn build_index(&self, key: &Key) -> Result<Option<Index>> {
        let mut index = Index::new(self.params(), self.budget.clone());
        let mut visited = Visited::default();
        loop {
            let page = self
                .store
                .vector_changes(&key.0, &key.1, index.synced_seq, PAGE)
                .await?;
            let full = page.len() == PAGE as usize;
            if page.is_empty() {
                break;
            }
            let max = self.max_bytes();
            let (back, fits, v) = tokio::task::spawn_blocking(move || {
                let fits = index.apply(&page, &mut visited, max);
                (index, fits, visited)
            })
            .await
            .map_err(|e| StorageError::Internal(format!("vector index build task: {e}")))?;
            index = back;
            visited = v;
            if !fits {
                return Ok(None);
            }
            if !full {
                break;
            }
        }
        Ok(Some(index))
    }

    /// Catch the graph up with the store (bounded per query; one query
    /// syncs at a time, the others answer from the graph as it is).
    async fn sync(&self, ready: &Arc<Ready>, key: &Key) -> Result<()> {
        let Ok(_guard) = ready.syncing.try_lock() else {
            return Ok(());
        };
        for _ in 0..SYNC_PAGES {
            let after = ready.read().synced_seq;
            let page = self
                .store
                .vector_changes(&key.0, &key.1, after, PAGE)
                .await?;
            if page.is_empty() {
                break;
            }
            let full = page.len() == PAGE as usize;
            let max = self.max_bytes();
            let r = ready.clone();
            let fits = tokio::task::spawn_blocking(move || {
                let mut visited = r.take_visited();
                let fits = r.write().apply(&page, &mut visited, max);
                r.give_visited(visited);
                fits
            })
            .await
            .map_err(|e| StorageError::Internal(format!("vector index sync task: {e}")))?;
            if !fits {
                tracing::warn!(tenant = %key.0, model = %key.1,
                    "vector index outgrew search.ann.max_bytes; using exact search");
                self.replace(
                    key,
                    ready,
                    State::OverBudget {
                        checked: Instant::now(),
                    },
                );
                break;
            }
            if !full {
                break;
            }
        }
        metrics::gauge!("jafari_search_ann_bytes").set(self.used_bytes() as f64);
        Ok(())
    }

    /// Replace `ready` (if it is still installed for `key`) by `state`.
    fn replace(&self, key: &Key, ready: &Arc<Ready>, state: State) {
        let mut states = self.states();
        if let Some(State::Ready(current)) = states.get(key)
            && Arc::ptr_eq(current, ready)
        {
            states.insert(key.clone(), state);
        }
    }

    /// Periodic checks: drop a graph whose tenant shrank well below the
    /// threshold, rebuild one with many tombstones, undiscovered deletions
    /// or of a certain age. Returns false if the graph was dropped.
    async fn maintain(self: &Arc<Self>, ready: &Arc<Ready>, key: &Key) -> Result<bool> {
        {
            let mut checked = ready.checked.lock().unwrap_or_else(PoisonError::into_inner);
            if checked.elapsed() < self.config.check_interval {
                return Ok(true);
            }
            *checked = Instant::now();
        }
        let count = self.store.vector_count(&key.0, &key.1).await?;
        if count < self.config.threshold / 2 {
            self.replace(
                key,
                ready,
                State::Small {
                    checked: Instant::now(),
                },
            );
            return Ok(false);
        }
        let (live, tombstones) = {
            let idx = ready.read();
            (idx.live() as u64, idx.tombstones() as u64)
        };
        let rebuild = tombstones > live / 4
            || live > count + count / 10
            || ready.built.elapsed() >= self.config.rebuild_interval;
        if rebuild && !ready.rebuilding.swap(true, Ordering::AcqRel) {
            let this = self.clone();
            let key = key.clone();
            let old = ready.clone();
            tokio::spawn(async move {
                match this.build_index(&key).await {
                    Ok(Some(index)) => {
                        tracing::info!(tenant = %key.0, model = %key.1, vectors = index.live(),
                            "vector index rebuilt");
                        this.replace(&key, &old, State::Ready(Arc::new(Ready::new(index))));
                    }
                    Ok(None) => {
                        tracing::warn!(tenant = %key.0, model = %key.1,
                            "no memory budget left to rebuild the vector index; keeping it");
                        old.rebuilding.store(false, Ordering::Release);
                    }
                    Err(err) => {
                        tracing::warn!(tenant = %key.0, model = %key.1, error = %err,
                            "vector index rebuild failed");
                        old.rebuilding.store(false, Ordering::Release);
                    }
                }
            });
        }
        Ok(true)
    }

    /// Wait until no graph is being built (tests and benchmarks).
    pub async fn settle(&self) {
        loop {
            let busy = {
                let states = self.states();
                states.values().any(|s| match s {
                    State::Building => true,
                    State::Ready(r) => r.rebuilding.load(Ordering::Acquire),
                    _ => false,
                })
            };
            if !busy {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
