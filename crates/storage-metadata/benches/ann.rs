//! Semantic search: exact scoring versus the HNSW graph (`search.ann`) at
//! 10k and 100k vectors.
//!
//! Vectors come from the built-in hashing embedder (384 dimensions) over
//! synthetic documents on 200 topics, queried with a few topic words, like
//! real searches. Two groups:
//!
//! * `ann-memory`: the scoring alone — a scan over all vectors in memory
//!   versus a graph search (k = 40, the candidates of a 20-result query).
//! * `ann-sqlite`: the whole semantic step against SQLite — read every
//!   candidate vector and score it (exact) versus `VectorIndexes::search`
//!   (graph, then re-reading and re-scoring the proposed rows).
//!
//! Recall@10 against the exact ranking and build times are printed.

use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use storage_core::ann::hnsw::{Hnsw, HnswParams, Visited, dot};
use storage_core::ann::{AnnConfig, VectorIndexes};
use storage_core::ports::{SearchDocument, SearchFilter, SearchStore};
use storage_core::search::HashingEmbedder;
use storage_core::types::{BucketId, TenantId};
use storage_metadata::{SqliteConfig, SqliteMetadataStore, SqliteSync};

const DIMS: usize = 384;
const K: usize = 40;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Pronounceable pseudo-words.
fn word(mut i: usize) -> String {
    const SYL: [&str; 16] = [
        "ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo", "ba", "de", "fu", "go", "hi", "ja", "ze",
        "po",
    ];
    let mut w = String::new();
    loop {
        w.push_str(SYL[i % 16]);
        i /= 16;
        if i == 0 {
            break;
        }
    }
    w
}

struct Corpus {
    docs: Vec<String>,
    queries: Vec<String>,
}

fn corpus(n: usize) -> Corpus {
    let mut rng = Rng(42);
    let topics = 200;
    let vocabulary = 20_000;
    let topic_words: Vec<Vec<usize>> = (0..topics)
        .map(|_| (0..30).map(|_| rng.below(vocabulary)).collect())
        .collect();
    let docs = (0..n)
        .map(|_| {
            let t = &topic_words[rng.below(topics)];
            let len = 20 + rng.below(40);
            (0..len)
                .map(|_| {
                    if rng.below(2) == 0 {
                        word(t[rng.below(t.len())])
                    } else {
                        // Roughly Zipf-distributed background words.
                        let r = rng.below(vocabulary) + 1;
                        word(vocabulary / r)
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let queries = (0..200)
        .map(|_| {
            let t = &topic_words[rng.below(topics)];
            let mut q: Vec<String> = (0..3).map(|_| word(t[rng.below(t.len())])).collect();
            q.push(word(rng.below(vocabulary)));
            q.join(" ")
        })
        .collect();
    Corpus { docs, queries }
}

fn exact_top(vectors: &[Vec<f32>], q: &[f32], k: usize) -> Vec<usize> {
    let mut scored: Vec<(f32, usize)> = vectors
        .iter()
        .enumerate()
        .map(|(i, v)| (dot(q, v), i))
        .collect();
    let k = k.min(scored.len());
    scored.select_nth_unstable_by(k.saturating_sub(1), |a, b| b.0.total_cmp(&a.0));
    scored.truncate(k);
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// Whether the command line selects `group` (the setup of a group takes
/// minutes at 100k vectors, so it is skipped when filtered out).
fn selected(group: &str) -> bool {
    let filters: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-') && a.parse::<f64>().is_err())
        .collect();
    filters.is_empty()
        || filters
            .iter()
            .any(|f| group.contains(f.as_str()) || f.contains(group))
}

fn memory(c: &mut Criterion) {
    if !selected("ann-memory") {
        return;
    }
    let embedder = HashingEmbedder { dims: DIMS };
    let mut group = c.benchmark_group("ann-memory");
    group.sample_size(20);
    for n in [10_000usize, 100_000] {
        let corpus = corpus(n);
        let vectors: Vec<Vec<f32>> = corpus.docs.iter().map(|d| embedder.embed_one(d)).collect();
        let queries: Vec<Vec<f32>> = corpus
            .queries
            .iter()
            .map(|q| embedder.embed_one(q))
            .collect();
        let started = Instant::now();
        let mut graph = Hnsw::new(DIMS, HnswParams::default());
        let mut visited = Visited::default();
        for v in &vectors {
            graph.insert(v, &mut visited);
        }
        let build = started.elapsed();
        for ef in [64usize, 128, 256] {
            let mut hits = 0;
            for q in &queries {
                let truth = exact_top(&vectors, q, 10);
                let got = graph.search(q, 10, ef, &mut visited, &|_| true);
                hits += truth
                    .iter()
                    .filter(|t| got.iter().any(|(n, _)| *n as usize == **t))
                    .count();
            }
            println!(
                "n={n}: build {:.1}s ({} MiB), ef={ef}: recall@10 = {:.3}",
                build.as_secs_f64(),
                graph.approx_bytes() / (1024 * 1024),
                hits as f64 / (queries.len() * 10) as f64
            );
        }
        let mut i = 0;
        group.bench_with_input(BenchmarkId::new("exact", n), &n, |b, _| {
            b.iter(|| {
                i = (i + 1) % queries.len();
                exact_top(&vectors, &queries[i], K)
            })
        });
        group.bench_with_input(BenchmarkId::new("hnsw", n), &n, |b, _| {
            b.iter(|| {
                i = (i + 1) % queries.len();
                graph.search(&queries[i], K, 128, &mut visited, &|_| true)
            })
        });
    }
    group.finish();
}

fn sqlite(c: &mut Criterion) {
    if !selected("ann-sqlite") {
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let embedder = HashingEmbedder { dims: DIMS };
    let mut group = c.benchmark_group("ann-sqlite");
    group.sample_size(10);
    for n in [10_000usize, 100_000] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = SqliteConfig::new(dir.path().join("meta.db"));
        config.sync = SqliteSync::Normal;
        let store = Arc::new(rt.block_on(SqliteMetadataStore::open(config)).unwrap());
        let tenant = TenantId::from_raw("ten_bench");
        let bucket = BucketId::from_raw("bkt_bench");
        let corpus = corpus(n);
        rt.block_on(async {
            for (i, text) in corpus.docs.iter().enumerate() {
                let doc = SearchDocument {
                    tenant_id: tenant.clone(),
                    bucket_id: bucket.clone(),
                    key: format!("docs/{i:07}.txt"),
                    version_id: "v".into(),
                    version_seq: 1,
                    content_type: Some("text/plain".into()),
                    intent: None,
                    size: text.len() as u64,
                    last_modified: Utc::now(),
                    title: String::new(),
                    body: text.clone(),
                };
                let v = embedder.embed_one(text);
                store
                    .upsert_search_document(&doc, Some(("hashing-384", &v)))
                    .await
                    .unwrap();
            }
        });
        let filter = SearchFilter {
            tenant_id: tenant.clone(),
            buckets: vec![bucket.clone()],
            prefix: None,
            content_type: None,
            intent: None,
        };
        let indexes = VectorIndexes::new(
            AnnConfig {
                threshold: 1_000,
                ..AnnConfig::default()
            },
            store.clone() as Arc<dyn SearchStore>,
        );
        let started = Instant::now();
        rt.block_on(indexes.warm("hashing-384")).unwrap();
        println!(
            "n={n}: graph built from SQLite in {:.1}s",
            started.elapsed().as_secs_f64()
        );
        let queries: Vec<Vec<f32>> = corpus
            .queries
            .iter()
            .map(|q| embedder.embed_one(q))
            .collect();
        let mut i = 0;
        group.bench_with_input(BenchmarkId::new("exact", n), &n, |b, _| {
            b.to_async(&rt).iter(|| {
                i = (i + 1) % queries.len();
                let (store, filter, q) = (store.clone(), filter.clone(), queries[i].clone());
                async move {
                    let mut scored: Vec<(f32, i64)> = store
                        .vector_candidates(&filter, "hashing-384", n as u32)
                        .await
                        .unwrap()
                        .into_iter()
                        .map(|c| (dot(&q, &c.vector), c.doc_id))
                        .collect();
                    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
                    scored.truncate(K);
                    scored
                }
            })
        });
        group.bench_with_input(BenchmarkId::new("hnsw", n), &n, |b, _| {
            b.to_async(&rt).iter(|| {
                i = (i + 1) % queries.len();
                let (indexes, filter, q) = (indexes.clone(), filter.clone(), queries[i].clone());
                async move {
                    let hits = indexes.search(&filter, "hashing-384", &q, K).await.unwrap();
                    assert!(hits.is_some(), "graph in use");
                    hits
                }
            })
        });
    }
    group.finish();
}

criterion_group!(benches, memory, sqlite);
criterion_main!(benches);
