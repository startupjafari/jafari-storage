//! Search (§20): full-text search over keys, metadata, tags and the text
//! content of documents, plus semantic search over embeddings, combined by
//! reciprocal rank fusion.
//!
//! * The index holds one document per key (its latest version); the
//!   [`SearchIndexer`] keeps it current from the outbox, idempotently and
//!   independent of event order (it always indexes what is latest now).
//! * Text content is extracted from text-like types (plain text, Markdown,
//!   CSV, JSON, XML, HTML, YAML, source code) up to a size limit.
//! * Embeddings come from an [`Embedder`]: the built-in
//!   [`HashingEmbedder`] (feature hashing of words and character
//!   trigrams — typo- and morphology-tolerant similarity with no model to
//!   download), or a local model server (configured in the server).

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use serde::Serialize;

use crate::StorageCore;
use crate::errors::{Result, StorageError};
use crate::events::{EventSubscriber, OutboxEvent, StorageEvent};
use crate::ports::{KeyStart, SearchDocument, SearchFilter, SearchHit};
use crate::types::{Bucket, ObjectVersion};

/// Produces embedding vectors (L2-normalised) for texts.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Stable model id stored with each vector (`hashing-384`, …).
    fn model(&self) -> String;
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}

/// Deterministic feature-hashing embedder: words and character trigrams
/// hashed into `dims` signed buckets, log-scaled, L2-normalised.
pub struct HashingEmbedder {
    pub dims: usize,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
}

impl HashingEmbedder {
    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut counts: HashMap<u64, f32> = HashMap::new();
        for word in terms(text, 4096) {
            *counts.entry(fnv1a(word.as_bytes())).or_default() += 1.0;
            let chars: Vec<char> = format!("^{word}$").chars().collect();
            for w in chars.windows(3) {
                let tri: String = w.iter().collect();
                *counts
                    .entry(fnv1a(format!("#{tri}").as_bytes()))
                    .or_default() += 0.5;
            }
        }
        let mut v = vec![0f32; self.dims.max(8)];
        for (h, c) in counts {
            let idx = (h % v.len() as u64) as usize;
            let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
            v[idx] += sign * (1.0 + c).ln();
        }
        normalize(&mut v);
        v
    }
}

#[async_trait]
impl Embedder for HashingEmbedder {
    fn model(&self) -> String {
        format!("hashing-{}", self.dims)
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| self.embed_one(t)).collect())
    }
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Lower-cased alphanumeric words of `text` (at most `max`), with letters
/// that people commonly type without their diacritic folded (`ё` → `е`;
/// the index folds Latin diacritics itself).
pub fn terms(text: &str, max: usize) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(max)
        .map(|w| fold(&w.to_lowercase()))
        .collect()
}

/// Fold letters the full-text tokenizers keep distinct.
pub fn fold(text: &str) -> String {
    text.replace('ё', "е").replace('Ё', "Е")
}

#[derive(Debug, Clone)]
pub struct SearchConfig {
    /// Read the content of text-like objects up to this size.
    pub max_content_bytes: u64,
    /// Characters of extracted text kept in the index per document.
    pub max_body_chars: usize,
    /// Vectors scanned per semantic query.
    pub max_vector_candidates: u32,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            max_content_bytes: 1024 * 1024,
            max_body_chars: 64 * 1024,
            max_vector_candidates: 20_000,
        }
    }
}

pub struct SearchSettings {
    pub config: SearchConfig,
    pub embedder: Option<Arc<dyn Embedder>>,
    /// Approximate nearest-neighbour graphs for large vector sets; `None`
    /// scores every candidate exactly.
    pub ann: Option<Arc<crate::ann::VectorIndexes>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Text,
    Semantic,
    Hybrid,
}

impl SearchMode {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            // `keyword` is accepted as another name for full-text search.
            "text" | "keyword" => Self::Text,
            "semantic" => Self::Semantic,
            "hybrid" => Self::Hybrid,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexReport {
    pub buckets: u64,
    pub indexed: u64,
    pub unchanged: u64,
    pub errors: u64,
}

/// Is this content type worth reading for text?
pub fn textual(content_type: &str) -> bool {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    ct.starts_with("text/")
        || ct.ends_with("+json")
        || ct.ends_with("+xml")
        || matches!(
            ct.as_str(),
            "application/json"
                | "application/xml"
                | "application/x-ndjson"
                | "application/yaml"
                | "application/x-yaml"
                | "application/javascript"
                | "application/sql"
                | "application/x-sh"
                | "application/toml"
        )
}

/// Visible text of HTML/XML (tags, scripts and styles removed).
pub fn strip_markup(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let lower = raw.to_ascii_lowercase();
    let mut i = 0;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            for skip in ["<script", "<style"] {
                if lower[i..].starts_with(skip) {
                    let close = format!("</{}", &skip[1..]);
                    if let Some(end) = lower[i..].find(&close) {
                        i += end;
                    }
                }
            }
            match raw[i..].find('>') {
                Some(end) => {
                    i += end + 1;
                    out.push(' ');
                }
                None => break,
            }
        } else {
            let next = raw[i..].find('<').map_or(raw.len(), |n| i + n);
            out.push_str(&raw[i..next]);
            i = next;
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
}

/// The key as words: `reports/2026/q3-budget.xlsx` → `reports 2026 q3 budget xlsx`.
pub fn key_words(key: &str) -> String {
    terms(key, 256).join(" ")
}

/// Deepest result a query can page to; refine the query to see further.
/// Hybrid queries also fuse lists of this depth, so every page of one
/// query ranks the same candidates.
pub const SEARCH_MAX_RESULTS: u32 = 200;
/// Largest page.
pub const SEARCH_MAX_LIMIT: u32 = 100;

/// One page of ranked results.
#[derive(Debug, Clone, Default)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    /// More results follow (within [`SEARCH_MAX_RESULTS`]).
    pub more: bool,
}

fn identity(a: &SearchHit, b: &SearchHit) -> std::cmp::Ordering {
    (a.bucket_id.as_str(), a.key.as_str()).cmp(&(b.bucket_id.as_str(), b.key.as_str()))
}

/// Reciprocal rank fusion of ranked lists (k = 60).
pub fn fuse(lists: Vec<Vec<SearchHit>>, limit: usize) -> Vec<SearchHit> {
    let mut scores: HashMap<(String, String), (f64, SearchHit)> = HashMap::new();
    for list in lists {
        for (rank, hit) in list.into_iter().enumerate() {
            let k = (hit.bucket_id.to_string(), hit.key.clone());
            let add = 1.0 / (60.0 + rank as f64 + 1.0);
            scores
                .entry(k)
                .and_modify(|(s, existing)| {
                    *s += add;
                    if existing.snippet.is_none() {
                        existing.snippet.clone_from(&hit.snippet);
                    }
                })
                .or_insert((add, hit));
        }
    }
    let mut out: Vec<(f64, SearchHit)> = scores.into_values().collect();
    // Ties are common in rank fusion: break them by identity so that the
    // order (and so every page of it) is the same on every request.
    out.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| identity(&a.1, &b.1)));
    out.into_iter()
        .take(limit)
        .map(|(s, mut h)| {
            h.score = s;
            h
        })
        .collect()
}

impl StorageCore {
    /// Configure search (once, at start-up).
    pub fn set_search(&self, settings: SearchSettings) {
        let _ = self.search.set(Arc::new(settings));
    }

    pub fn search_settings(&self) -> Option<&Arc<SearchSettings>> {
        self.search.get()
    }

    async fn extract_text(&self, version: &ObjectVersion, max: u64) -> Option<String> {
        let ct = version.attributes.content_type.as_deref()?;
        if !textual(ct) || version.size == 0 || version.size > max {
            return None;
        }
        let mut bytes = Vec::with_capacity(version.size as usize);
        for segment in &version.segments {
            if segment.health.is_damaged() {
                return None;
            }
            let mut stream = self.blobs.open(segment, None, true).await.ok()?;
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk.ok()?);
            }
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let lower = ct.to_ascii_lowercase();
        Some(if lower.contains("html") || lower.contains("xml") {
            strip_markup(&text)
        } else {
            text
        })
    }

    async fn search_document(
        &self,
        version: &ObjectVersion,
        config: &SearchConfig,
    ) -> SearchDocument {
        let mut body = String::new();
        for (k, v) in &version.attributes.user_metadata {
            body.push_str(&format!("{k} {v}\n"));
        }
        for tag in &version.tags {
            body.push_str(&format!("{} {}\n", tag.key, tag.value));
        }
        if let Some(text) = self.extract_text(version, config.max_content_bytes).await {
            body.push_str(&text);
        }
        if body.len() > config.max_body_chars {
            let mut cut = config.max_body_chars;
            while !body.is_char_boundary(cut) {
                cut -= 1;
            }
            body.truncate(cut);
        }
        SearchDocument {
            tenant_id: version.tenant_id.clone(),
            bucket_id: version.bucket_id.clone(),
            key: version.key.clone(),
            version_id: version.version_id.clone(),
            version_seq: version.seq,
            content_type: version.attributes.content_type.clone(),
            intent: version.attributes.intent.clone(),
            size: version.size,
            last_modified: version.last_modified,
            title: format!("{} {}", version.key, key_words(&version.key)),
            body: fold(&body),
        }
    }

    /// Bring the index entry of `(bucket, key)` up to date with what is
    /// latest now. Returns true if the entry changed.
    pub async fn index_key(&self, bucket: &Bucket, key: &str) -> Result<bool> {
        let Some(settings) = self.search.get() else {
            return Ok(false);
        };
        let latest = match self.meta.get_version(&bucket.id, key, None).await {
            Ok(v) => v.filter(|v| !v.is_delete_marker),
            Err(StorageError::NoSuchKey { .. } | StorageError::NoSuchVersion { .. }) => None,
            Err(err) => return Err(err),
        };
        let Some(version) = latest else {
            self.meta.delete_search_document(&bucket.id, key).await?;
            return Ok(true);
        };
        let model = settings.embedder.as_ref().map(|e| e.model());
        if let Some((seq, indexed_model)) = self.meta.search_document_state(&bucket.id, key).await?
            && seq == version.seq
            && indexed_model == model
        {
            return Ok(false);
        }
        let doc = self.search_document(&version, &settings.config).await;
        let vector = match &settings.embedder {
            Some(embedder) => {
                let text = format!("{}\n{}", doc.title, doc.body);
                match embedder.embed(&[text]).await {
                    Ok(mut v) if !v.is_empty() => Some(v.swap_remove(0)),
                    Ok(_) => None,
                    Err(err) => {
                        // Text search still works; the next reindex retries.
                        tracing::warn!(%key, error = %err, "embedding failed");
                        None
                    }
                }
            }
            None => None,
        };
        let embedding = match (&model, &vector) {
            (Some(m), Some(v)) => Some((m.as_str(), v.as_slice())),
            _ => None,
        };
        self.meta.upsert_search_document(&doc, embedding).await?;
        metrics::counter!("jafari_search_indexed_total").increment(1);
        Ok(true)
    }

    /// Index every latest object of every bucket (idempotent; unchanged
    /// entries are skipped).
    pub async fn reindex(&self) -> Result<ReindexReport> {
        let mut report = ReindexReport::default();
        if self.search.get().is_none() {
            return Ok(report);
        }
        for bucket in self.meta.list_buckets(None).await? {
            report.buckets += 1;
            let mut start = KeyStart {
                key: String::new(),
                inclusive: true,
            };
            loop {
                let page = self
                    .meta
                    .scan_objects(&bucket.id, &start, None, 500)
                    .await?;
                for object in &page {
                    match self.index_key(&bucket, &object.key).await {
                        Ok(true) => report.indexed += 1,
                        Ok(false) => report.unchanged += 1,
                        Err(err) => {
                            report.errors += 1;
                            tracing::warn!(bucket = %bucket.name, key = %object.key, error = %err,
                                "cannot index object");
                        }
                    }
                }
                match page.last() {
                    Some(last) if page.len() == 500 => {
                        start = KeyStart {
                            key: last.key.clone(),
                            inclusive: false,
                        };
                    }
                    _ => break,
                }
            }
        }
        Ok(report)
    }

    /// Run a query: the first `limit` results. The filter already limits
    /// the buckets to those the caller may read.
    pub async fn search(
        &self,
        filter: &SearchFilter,
        query: &str,
        mode: SearchMode,
        limit: u32,
    ) -> Result<Vec<SearchHit>> {
        Ok(self.search_page(filter, query, mode, 0, limit).await?.hits)
    }

    /// One page of a query: results `offset .. offset + limit` of the
    /// ranking (`limit` 1–[`SEARCH_MAX_LIMIT`], never past
    /// [`SEARCH_MAX_RESULTS`]). The ranking is deterministic, so pages of
    /// one query join up while the index is unchanged.
    pub async fn search_page(
        &self,
        filter: &SearchFilter,
        query: &str,
        mode: SearchMode,
        offset: u32,
        limit: u32,
    ) -> Result<SearchPage> {
        let settings = self
            .search
            .get()
            .ok_or(StorageError::NotImplemented("search is disabled"))?;
        let limit = limit.clamp(1, SEARCH_MAX_LIMIT);
        let words = terms(query, 16);
        if words.is_empty() || offset >= SEARCH_MAX_RESULTS {
            return Ok(SearchPage::default());
        }
        let end = (offset + limit).min(SEARCH_MAX_RESULTS);
        // One more than the page tells whether more follow. Fused lists
        // always have the full depth, so every page fuses the same lists.
        let depth = if mode == SearchMode::Hybrid {
            SEARCH_MAX_RESULTS
        } else {
            (end + 1).min(SEARCH_MAX_RESULTS)
        };
        let mut lists = Vec::new();
        if mode != SearchMode::Semantic {
            lists.push(self.meta.search_text(filter, &words, depth).await?);
        }
        if mode != SearchMode::Text {
            let embedder = settings.embedder.as_ref().ok_or_else(|| {
                StorageError::invalid_argument(
                    "semantic search needs an embedder (search.embedder)",
                )
            })?;
            let q = embedder
                .embed(&[query.to_owned()])
                .await?
                .pop()
                .unwrap_or_default();
            let model = embedder.model();
            let want = depth as usize;
            let approximate = match &settings.ann {
                Some(ann) => ann.search(filter, &model, &q, want).await?,
                None => None,
            };
            let path = if approximate.is_some() {
                "ann"
            } else {
                "exact"
            };
            metrics::counter!("jafari_search_vector_queries_total", "path" => path).increment(1);
            let mut scored: Vec<SearchHit> = match approximate {
                Some(hits) => hits,
                None => {
                    // Exact: every candidate of the filter (the most recent
                    // ones when there are more than the limit).
                    let max = settings.config.max_vector_candidates.max(
                        settings.ann.as_ref().map_or(0, |a| {
                            u32::try_from(a.config().threshold).unwrap_or(u32::MAX)
                        }),
                    );
                    self.meta
                        .vector_candidates(filter, &model, max)
                        .await?
                        .into_iter()
                        .map(|c| {
                            let mut hit = c.hit;
                            hit.score = f64::from(cosine(&q, &c.vector));
                            hit
                        })
                        .collect()
                }
            };
            scored.retain(|h| h.score > 0.05);
            scored.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| identity(a, b)));
            scored.truncate(want);
            lists.push(scored);
        }
        let ranked = if lists.len() == 1 {
            lists.pop().unwrap_or_default()
        } else {
            fuse(lists, depth as usize)
        };
        Ok(paginate(ranked, offset, end))
    }
}

/// Results `offset..end` of a ranking, and whether any follow (`end` is
/// already capped at [`SEARCH_MAX_RESULTS`]).
fn paginate(ranked: Vec<SearchHit>, offset: u32, end: u32) -> SearchPage {
    let more = end < SEARCH_MAX_RESULTS && ranked.len() > end as usize;
    SearchPage {
        hits: ranked
            .into_iter()
            .skip(offset as usize)
            .take((end - offset) as usize)
            .collect(),
        more,
    }
}

/// Keeps the search index current (outbox subscriber).
pub struct SearchIndexer {
    pub core: Arc<StorageCore>,
}

#[async_trait]
impl EventSubscriber for SearchIndexer {
    fn name(&self) -> &'static str {
        "search-indexer"
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<()> {
        let (bucket, key) = match &event.event {
            StorageEvent::ObjectCreated { bucket, key, .. }
            | StorageEvent::ObjectDeleted { bucket, key, .. }
            | StorageEvent::DeleteMarkerCreated { bucket, key, .. } => (bucket, key),
            _ => return Ok(()),
        };
        if self.core.search.get().is_none() {
            return Ok(());
        }
        let Some(found) = self.core.meta.get_bucket(bucket).await? else {
            return Ok(());
        };
        self.core.index_key(&found, key).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashing_embeddings_capture_overlap_and_typos() {
        let e = HashingEmbedder { dims: 384 };
        let a = e.embed_one("quarterly budget report for marketing");
        let b = e.embed_one("marketing budget: quarterly reprot");
        let c = e.embed_one("holiday photos from the mountains");
        assert!(
            cosine(&a, &b) > cosine(&a, &c) + 0.3,
            "{} vs {}",
            cosine(&a, &b),
            cosine(&a, &c)
        );
        assert!((cosine(&a, &a) - 1.0).abs() < 1e-5);
        assert_eq!(
            a,
            e.embed_one("quarterly budget report for marketing"),
            "deterministic"
        );
    }

    #[test]
    fn text_helpers() {
        assert_eq!(
            key_words("reports/2026/Q3-budget.xlsx"),
            "reports 2026 q3 budget xlsx"
        );
        assert_eq!(
            terms("Привет, мир! hello_world", 10),
            vec!["привет", "мир", "hello", "world"]
        );
        let html = "<html><head><style>p{}</style></head><body><p>Hi &amp; <b>bye</b></p><script>x()</script></body></html>";
        let text = strip_markup(html);
        assert!(
            text.contains("Hi & ")
                && text.contains("bye")
                && !text.contains("x()")
                && !text.contains("p{}")
        );
        assert!(textual("text/markdown; charset=utf-8") && textual("application/ld+json"));
        assert!(!textual("image/png") && !textual("application/pdf"));
    }

    #[test]
    fn fusion_rewards_agreement() {
        let hit = |key: &str| SearchHit {
            bucket_id: crate::types::BucketId::from_raw("b"),
            key: key.into(),
            version_id: "v".into(),
            content_type: None,
            intent: None,
            size: 0,
            last_modified: chrono::Utc::now(),
            score: 0.0,
            snippet: None,
        };
        let fused = fuse(vec![vec![hit("a"), hit("b")], vec![hit("b"), hit("c")]], 10);
        assert_eq!(fused[0].key, "b");
        assert_eq!(fused.len(), 3);
        // `a` and `c` tie: identity decides, the same way every time.
        for _ in 0..20 {
            let again = fuse(vec![vec![hit("c"), hit("b")], vec![hit("a"), hit("b")]], 10);
            assert_eq!(
                again.iter().map(|h| h.key.as_str()).collect::<Vec<_>>(),
                vec!["b", "a", "c"]
            );
        }
    }

    #[test]
    fn pages_cover_the_ranking_once() {
        let ranked = |n: usize| {
            (0..n)
                .map(|i| SearchHit {
                    bucket_id: crate::types::BucketId::from_raw("b"),
                    key: format!("k{i:03}"),
                    version_id: "v".into(),
                    content_type: None,
                    intent: None,
                    size: 0,
                    last_modified: chrono::Utc::now(),
                    score: 0.0,
                    snippet: None,
                })
                .collect::<Vec<_>>()
        };
        let first = paginate(ranked(11), 0, 5);
        assert_eq!((first.hits.len(), first.more), (5, true));
        assert_eq!(first.hits[0].key, "k000");
        let last = paginate(ranked(11), 10, 15);
        assert_eq!((last.hits.len(), last.more), (1, false));
        assert_eq!(last.hits[0].key, "k010");
        let exact = paginate(ranked(10), 5, 10);
        assert_eq!(
            (exact.hits.len(), exact.more),
            (5, false),
            "depth is end + 1"
        );
        let past = paginate(ranked(3), 5, 10);
        assert!(past.hits.is_empty() && !past.more);
        // The deepest page never promises more.
        let deepest = paginate(
            ranked(SEARCH_MAX_RESULTS as usize + 1),
            SEARCH_MAX_RESULTS - 10,
            SEARCH_MAX_RESULTS,
        );
        assert_eq!((deepest.hits.len(), deepest.more), (10, false));
    }

    #[test]
    fn keyword_is_text() {
        assert_eq!(SearchMode::parse("keyword"), Some(SearchMode::Text));
        assert_eq!(SearchMode::parse("vector"), None);
    }
}
