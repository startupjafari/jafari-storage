//! Hierarchical Navigable Small World graph (Malkov & Yashunin, 2016) over
//! L2-normalised `f32` vectors with cosine distance (`1 − a·b`).
//!
//! * Insertion follows the paper: a random top level (`mL = 1/ln M`), a
//!   greedy descent through the upper layers, then a beam search of width
//!   `ef_construction` per layer and the neighbour-selection heuristic
//!   (Algorithm 4), with `M` links per node on the upper layers and `2·M`
//!   on layer 0. Overfull neighbour lists are pruned with the same
//!   heuristic.
//! * Deletion is a tombstone: the node keeps routing searches but is never
//!   returned. The owner rebuilds the graph once tombstones pile up.
//! * Searches take a predicate (tombstones, bucket filter) that only
//!   decides what may be *returned*; traversal ignores it, as in hnswlib's
//!   filtered search, so a selective filter costs time, not correctness.
//!
//! Memory: vectors are stored contiguously (`dims · 4` bytes per node),
//! layer-0 links in one flat array (`2M · 4` bytes per node), the rare
//! upper-layer links per node.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

/// Graph construction parameters.
#[derive(Debug, Clone, Copy)]
pub struct HnswParams {
    /// Links per node on the upper layers (layer 0 keeps `2·m`).
    pub m: usize,
    /// Beam width while inserting.
    pub ef_construction: usize,
    /// Seed of the level generator (deterministic graphs for tests).
    pub seed: u64,
}

impl Default for HnswParams {
    fn default() -> Self {
        Self {
            m: 16,
            ef_construction: 200,
            seed: 0x4A61_6661_7269_414E,
        }
    }
}

/// A distance with a total order (distances are never NaN for finite
/// vectors; `total_cmp` keeps the heaps sound even if one were).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Dist(f32);

impl Eq for Dist {}

impl PartialOrd for Dist {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Dist {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

type Scored = (Dist, u32);

/// Dot product with eight independent accumulators, which the compiler
/// turns into SIMD code (a single running sum would force sequential
/// floating-point adds).
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    let mut sum: f32 = acc.iter().sum();
    for (x, y) in ra.iter().zip(rb) {
        sum += x * y;
    }
    sum
}

/// Reusable "visited" marks: a generation stamp per node, so clearing is
/// O(1) instead of O(nodes).
#[derive(Debug, Default)]
pub struct Visited {
    marks: Vec<u32>,
    generation: u32,
}

impl Visited {
    fn reset(&mut self, nodes: usize) {
        if self.marks.len() < nodes {
            self.marks.resize(nodes, 0);
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.marks.iter_mut().for_each(|m| *m = 0);
            self.generation = 1;
        }
    }

    /// Mark `node`; true if it was not marked yet.
    fn insert(&mut self, node: u32) -> bool {
        let slot = &mut self.marks[node as usize];
        if *slot == self.generation {
            false
        } else {
            *slot = self.generation;
            true
        }
    }
}

#[derive(Debug)]
pub struct Hnsw {
    dims: usize,
    m: usize,
    m0: usize,
    ef_construction: usize,
    level_mult: f64,
    rng: u64,
    /// `nodes · dims` normalised components.
    vectors: Vec<f32>,
    /// Layer-0 links, `m0` slots per node (`len0` of them used).
    links0: Vec<u32>,
    len0: Vec<u16>,
    /// Links of layers `1..=level` per node (empty for level-0 nodes).
    upper: Vec<Vec<Vec<u32>>>,
    deleted: Vec<bool>,
    tombstones: usize,
    entry: Option<u32>,
    max_level: usize,
}

impl Hnsw {
    pub fn new(dims: usize, params: HnswParams) -> Self {
        let m = params.m.clamp(4, 64);
        Self {
            dims,
            m,
            m0: 2 * m,
            ef_construction: params.ef_construction.max(m),
            level_mult: 1.0 / (m as f64).ln(),
            rng: params.seed,
            vectors: Vec::new(),
            links0: Vec::new(),
            len0: Vec::new(),
            upper: Vec::new(),
            deleted: Vec::new(),
            tombstones: 0,
            entry: None,
            max_level: 0,
        }
    }

    pub fn dims(&self) -> usize {
        self.dims
    }

    /// Nodes including tombstones.
    pub fn len(&self) -> usize {
        self.len0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len0.is_empty()
    }

    pub fn tombstones(&self) -> usize {
        self.tombstones
    }

    pub fn live(&self) -> usize {
        self.len() - self.tombstones
    }

    pub fn is_deleted(&self, node: u32) -> bool {
        self.deleted.get(node as usize).copied().unwrap_or(true)
    }

    /// Approximate heap bytes held per node with `dims` dimensions and `m`
    /// links (vectors, layer-0 links, bookkeeping; upper layers amortised).
    pub fn bytes_per_node(dims: usize, m: usize) -> usize {
        dims * 4 + 2 * m * 4 + 2 + 1 + 24 + m * 4 / 8
    }

    pub fn approx_bytes(&self) -> usize {
        self.len() * Self::bytes_per_node(self.dims, self.m)
    }

    fn vector(&self, node: u32) -> &[f32] {
        let start = node as usize * self.dims;
        &self.vectors[start..start + self.dims]
    }

    fn distance(&self, q: &[f32], node: u32) -> Dist {
        Dist(1.0 - dot(q, self.vector(node)))
    }

    fn neighbours(&self, node: u32, layer: usize) -> &[u32] {
        if layer == 0 {
            let start = node as usize * self.m0;
            &self.links0[start..start + self.len0[node as usize] as usize]
        } else {
            &self.upper[node as usize][layer - 1]
        }
    }

    fn set_neighbours(&mut self, node: u32, layer: usize, links: &[u32]) {
        if layer == 0 {
            let start = node as usize * self.m0;
            let n = links.len().min(self.m0);
            self.links0[start..start + n].copy_from_slice(&links[..n]);
            self.len0[node as usize] = n as u16;
        } else {
            let slot = &mut self.upper[node as usize][layer - 1];
            slot.clear();
            slot.extend_from_slice(links);
        }
    }

    fn random_level(&mut self) -> usize {
        // SplitMix64 → uniform in (0, 1].
        self.rng = self.rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let uniform = ((z >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
        ((-uniform.ln() * self.level_mult) as usize).min(16)
    }

    /// Normalise a vector to unit length (cosine = dot product).
    pub fn normalised(&self, v: &[f32]) -> Option<Vec<f32>> {
        if v.len() != self.dims {
            return None;
        }
        let norm = dot(v, v).sqrt();
        if !norm.is_finite() || norm == 0.0 {
            return None;
        }
        Some(v.iter().map(|x| x / norm).collect())
    }

    /// Insert a vector; returns its node id, or `None` if the vector has
    /// the wrong dimension, is zero or not finite.
    pub fn insert(&mut self, v: &[f32], visited: &mut Visited) -> Option<u32> {
        let q = self.normalised(v)?;
        let node = u32::try_from(self.len()).ok()?;
        let level = self.random_level();
        self.vectors.extend_from_slice(&q);
        self.links0.extend(std::iter::repeat_n(0, self.m0));
        self.len0.push(0);
        self.upper.push(vec![Vec::new(); level]);
        self.deleted.push(false);

        let Some(entry) = self.entry else {
            self.entry = Some(node);
            self.max_level = level;
            return Some(node);
        };

        let mut ep: Scored = (self.distance(&q, entry), entry);
        for layer in (level + 1..=self.max_level).rev() {
            ep = self.greedy(&q, ep, layer);
        }
        let mut entries = vec![ep];
        for layer in (0..=level.min(self.max_level)).rev() {
            let found =
                self.search_layer(&q, &entries, self.ef_construction, layer, visited, &|_| {
                    true
                });
            // `found` is sorted by distance to the new node.
            let chosen = self.select_sorted(&found, self.m);
            let links: Vec<u32> = chosen.iter().map(|&(_, n)| n).collect();
            self.set_neighbours(node, layer, &links);
            let cap = if layer == 0 { self.m0 } else { self.m };
            for &(d, other) in &chosen {
                self.link(other, node, d, layer, cap);
            }
            entries = found;
        }
        if level > self.max_level {
            self.max_level = level;
            self.entry = Some(node);
        }
        Some(node)
    }

    /// Add `node` (at distance `d`) to `target`'s links, pruning with the
    /// heuristic when the list is full.
    fn link(&mut self, target: u32, node: u32, d: Dist, layer: usize, cap: usize) {
        let current = self.neighbours(target, layer);
        if current.len() < cap {
            let mut links = current.to_vec();
            links.push(node);
            self.set_neighbours(target, layer, &links);
            return;
        }
        let base = self.vector(target).to_vec();
        let mut candidates: Vec<Scored> = current
            .iter()
            .map(|&n| (self.distance(&base, n), n))
            .collect();
        candidates.push((d, node));
        candidates.sort_unstable();
        let chosen = self.select_sorted(&candidates, cap);
        let links: Vec<u32> = chosen.iter().map(|&(_, n)| n).collect();
        self.set_neighbours(target, layer, &links);
    }

    /// Neighbour-selection heuristic over candidates sorted by distance to
    /// the base: keep a candidate only if it is closer to the base than to
    /// every neighbour kept so far (diversifies the links across clusters).
    fn select_sorted(&self, sorted: &[Scored], m: usize) -> Vec<Scored> {
        let mut kept: Vec<Scored> = Vec::with_capacity(m);
        for &(d, c) in sorted {
            if kept.len() >= m {
                break;
            }
            let cv = self.vector(c);
            if kept
                .iter()
                .all(|&(_, k)| Dist(1.0 - dot(cv, self.vector(k))) > d)
            {
                kept.push((d, c));
            }
        }
        kept
    }

    /// Greedy walk on an upper layer: move to the closest neighbour until
    /// none is closer.
    fn greedy(&self, q: &[f32], mut best: Scored, layer: usize) -> Scored {
        loop {
            let mut improved = false;
            for &n in self.neighbours(best.1, layer) {
                let d = self.distance(q, n);
                if d < best.0 {
                    best = (d, n);
                    improved = true;
                }
            }
            if !improved {
                return best;
            }
        }
    }

    /// Beam search on one layer (Algorithm 2). Returns up to `ef` nodes
    /// accepted by `keep`, closest first; every node is traversed.
    fn search_layer(
        &self,
        q: &[f32],
        entries: &[Scored],
        ef: usize,
        layer: usize,
        visited: &mut Visited,
        keep: &dyn Fn(u32) -> bool,
    ) -> Vec<Scored> {
        visited.reset(self.len());
        let mut candidates: BinaryHeap<Reverse<Scored>> = BinaryHeap::new();
        let mut results: BinaryHeap<Scored> = BinaryHeap::new();
        for &e in entries {
            if visited.insert(e.1) {
                candidates.push(Reverse(e));
                if keep(e.1) {
                    results.push(e);
                }
            }
        }
        while results.len() > ef {
            results.pop();
        }
        while let Some(Reverse((d, c))) = candidates.pop() {
            if results.len() >= ef && results.peek().is_some_and(|w| d > w.0) {
                break;
            }
            for &n in self.neighbours(c, layer) {
                if !visited.insert(n) {
                    continue;
                }
                let dn = self.distance(q, n);
                let full = results.len() >= ef;
                if !full || results.peek().is_some_and(|w| dn < w.0) {
                    candidates.push(Reverse((dn, n)));
                    if keep(n) {
                        results.push((dn, n));
                        if results.len() > ef {
                            results.pop();
                        }
                    }
                }
            }
        }
        let mut out = results.into_vec();
        out.sort_unstable();
        out
    }

    /// The `k` nearest live nodes accepted by `keep`, as `(node, cosine
    /// similarity)`, best first. `ef` (≥ k) trades time for recall.
    pub fn search(
        &self,
        query: &[f32],
        k: usize,
        ef: usize,
        visited: &mut Visited,
        keep: &dyn Fn(u32) -> bool,
    ) -> Vec<(u32, f32)> {
        let (Some(entry), Some(q)) = (self.entry, self.normalised(query)) else {
            return Vec::new();
        };
        if k == 0 {
            return Vec::new();
        }
        let mut ep: Scored = (self.distance(&q, entry), entry);
        for layer in (1..=self.max_level).rev() {
            ep = self.greedy(&q, ep, layer);
        }
        let accept = |n: u32| !self.deleted[n as usize] && keep(n);
        let mut found = self.search_layer(&q, &[ep], ef.max(k), 0, visited, &accept);
        found.truncate(k);
        found.into_iter().map(|(d, n)| (n, 1.0 - d.0)).collect()
    }

    /// Tombstone a node (it keeps routing but is never returned).
    pub fn delete(&mut self, node: u32) {
        if let Some(flag) = self.deleted.get_mut(node as usize)
            && !*flag
        {
            *flag = true;
            self.tombstones += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random source for synthetic vectors.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        /// Roughly normal (sum of uniforms).
        fn gauss(&mut self) -> f32 {
            (0..4)
                .map(|_| (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32)
                .sum::<f32>()
                - 2.0
        }
    }

    /// `n` vectors around `clusters` random centres (like embeddings of
    /// documents on a limited number of topics).
    fn clustered(n: usize, dims: usize, clusters: usize, seed: u64) -> Vec<Vec<f32>> {
        let mut rng = Rng(seed);
        let centres: Vec<Vec<f32>> = (0..clusters)
            .map(|_| (0..dims).map(|_| rng.gauss()).collect())
            .collect();
        (0..n)
            .map(|i| {
                let c = &centres[(rng.next_u64() as usize + i) % clusters];
                c.iter().map(|x| x + 0.6 * rng.gauss()).collect()
            })
            .collect()
    }

    fn unit(v: &[f32]) -> Vec<f32> {
        let n = dot(v, v).sqrt();
        v.iter().map(|x| x / n).collect()
    }

    /// Exact top `k` of unit vectors `data` for `q`.
    fn exact_top(
        data: &[Vec<f32>],
        q: &[f32],
        k: usize,
        keep: &dyn Fn(usize) -> bool,
    ) -> Vec<usize> {
        let q = unit(q);
        let mut scored: Vec<(f32, usize)> = data
            .iter()
            .enumerate()
            .filter(|(i, _)| keep(*i))
            .map(|(i, v)| (dot(&q, v), i))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.into_iter().take(k).map(|(_, i)| i).collect()
    }

    fn build(data: &[Vec<f32>]) -> Hnsw {
        let mut g = Hnsw::new(data[0].len(), HnswParams::default());
        let mut visited = Visited::default();
        for (i, v) in data.iter().enumerate() {
            assert_eq!(g.insert(v, &mut visited), Some(i as u32));
        }
        g
    }

    fn recall(g: &Hnsw, data: &[Vec<f32>], queries: &[Vec<f32>], ef: usize) -> f64 {
        let data: Vec<Vec<f32>> = data.iter().map(|v| unit(v)).collect();
        let mut visited = Visited::default();
        let mut hits = 0;
        for q in queries {
            let truth = exact_top(&data, q, 10, &|_| true);
            let got: Vec<usize> = g
                .search(q, 10, ef, &mut visited, &|_| true)
                .into_iter()
                .map(|(n, _)| n as usize)
                .collect();
            hits += truth.iter().filter(|t| got.contains(t)).count();
        }
        hits as f64 / (queries.len() * 10) as f64
    }

    #[test]
    fn recall_at_10_on_20k_vectors() {
        let data = clustered(20_000, 32, 64, 1);
        let queries = clustered(100, 32, 64, 2);
        let g = build(&data);
        assert_eq!(g.live(), 20_000);
        let r = recall(&g, &data, &queries, 128);
        assert!(r >= 0.95, "recall@10 = {r}");
    }

    #[test]
    fn recall_at_10_on_high_dimensional_vectors() {
        // 384 dimensions like the built-in hashing embedder (fewer vectors
        // to keep the debug-build test fast; the benchmark covers 100k).
        let data = clustered(3_000, 384, 32, 3);
        let queries = clustered(50, 384, 32, 4);
        let g = build(&data);
        let r = recall(&g, &data, &queries, 128);
        assert!(r >= 0.95, "recall@10 = {r}");
    }

    #[test]
    fn tombstones_and_filters_are_never_returned() {
        let data = clustered(2_000, 16, 8, 5);
        let mut g = build(&data);
        for n in (0..2_000).step_by(3) {
            g.delete(n);
        }
        g.delete(0); // idempotent
        assert_eq!(g.tombstones(), 667);
        assert_eq!(g.live(), 1_333);
        let mut visited = Visited::default();
        let mut hits = 0;
        for q in clustered(30, 16, 8, 6) {
            let even = |n: u32| n.is_multiple_of(2);
            let got = g.search(&q, 10, 64, &mut visited, &even);
            assert_eq!(got.len(), 10);
            for (n, _) in &got {
                assert!(!n.is_multiple_of(3) && n.is_multiple_of(2), "{n}");
            }
            let units: Vec<Vec<f32>> = data.iter().map(|v| unit(v)).collect();
            let truth = exact_top(&units, &q, 10, &|i| {
                !i.is_multiple_of(3) && i.is_multiple_of(2)
            });
            hits += truth
                .iter()
                .filter(|t| got.iter().any(|(n, _)| *n as usize == **t))
                .count();
            // Scores are cosine similarities, best first.
            assert!(got.windows(2).all(|w| w[0].1 >= w[1].1));
        }
        assert!(hits as f64 / 300.0 >= 0.9, "{hits}");
    }

    #[test]
    fn degenerate_inputs() {
        let mut g = Hnsw::new(4, HnswParams::default());
        let mut visited = Visited::default();
        assert!(
            g.search(&[1.0, 0.0, 0.0, 0.0], 5, 10, &mut visited, &|_| true)
                .is_empty()
        );
        assert_eq!(g.insert(&[0.0; 4], &mut visited), None, "zero vector");
        assert_eq!(g.insert(&[1.0, 2.0], &mut visited), None, "wrong dimension");
        assert_eq!(g.insert(&[f32::NAN, 0.0, 0.0, 1.0], &mut visited), None);
        assert_eq!(g.insert(&[2.0, 0.0, 0.0, 0.0], &mut visited), Some(0));
        let got = g.search(&[1.0, 0.0, 0.0, 0.0], 5, 10, &mut visited, &|_| true);
        assert_eq!(got.len(), 1);
        assert!((got[0].1 - 1.0).abs() < 1e-6, "normalised on insert");
        g.delete(0);
        assert!(
            g.search(&[1.0, 0.0, 0.0, 0.0], 5, 10, &mut visited, &|_| true)
                .is_empty()
        );
    }
}
