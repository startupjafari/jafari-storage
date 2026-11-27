//! Search index port: one document per object key (its latest version),
//! full-text indexed by the metadata store (SQLite FTS5, PostgreSQL
//! `tsvector`), optionally with an embedding vector.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::errors::Result;
use crate::types::{BucketId, TenantId};

#[derive(Debug, Clone)]
pub struct SearchDocument {
    pub tenant_id: TenantId,
    pub bucket_id: BucketId,
    pub key: String,
    pub version_id: String,
    pub version_seq: i64,
    pub content_type: Option<String>,
    pub intent: Option<String>,
    pub size: u64,
    pub last_modified: DateTime<Utc>,
    /// The key as words (weighted higher).
    pub title: String,
    /// Metadata, tags and extracted text content.
    pub body: String,
}

/// Restrictions every query applies (always within one tenant).
#[derive(Debug, Clone)]
pub struct SearchFilter {
    pub tenant_id: TenantId,
    /// Only these buckets (the caller's readable buckets). Never empty.
    pub buckets: Vec<BucketId>,
    pub prefix: Option<String>,
    /// Prefix of the content type (`image/`, `application/pdf`).
    pub content_type: Option<String>,
    pub intent: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    #[serde(skip)]
    pub bucket_id: BucketId,
    pub key: String,
    pub version_id: String,
    pub content_type: Option<String>,
    pub intent: Option<String>,
    pub size: u64,
    pub last_modified: DateTime<Utc>,
    pub score: f64,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VectorCandidate {
    pub hit: SearchHit,
    pub vector: Vec<f32>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchIndexStats {
    pub documents: u64,
    pub embedded: u64,
    pub models: Vec<(String, u64)>,
}

#[async_trait]
pub trait SearchStore: Send + Sync + 'static {
    /// Insert or replace the document of `(bucket, key)` unless the index
    /// already holds a newer version of it.
    async fn upsert_search_document(
        &self,
        doc: &SearchDocument,
        embedding: Option<(&str, &[f32])>,
    ) -> Result<()>;
    async fn delete_search_document(&self, bucket_id: &BucketId, key: &str) -> Result<()>;
    /// The indexed version sequence and embedding model of a key.
    async fn search_document_state(
        &self,
        bucket_id: &BucketId,
        key: &str,
    ) -> Result<Option<(i64, Option<String>)>>;
    /// Full-text matches of every term (prefix match), best first.
    async fn search_text(
        &self,
        filter: &SearchFilter,
        terms: &[String],
        limit: u32,
    ) -> Result<Vec<SearchHit>>;
    /// Documents embedded with `model`, most recently modified first.
    async fn vector_candidates(
        &self,
        filter: &SearchFilter,
        model: &str,
        limit: u32,
    ) -> Result<Vec<VectorCandidate>>;
    async fn search_index_stats(&self, tenant_id: Option<&TenantId>) -> Result<SearchIndexStats>;
}
