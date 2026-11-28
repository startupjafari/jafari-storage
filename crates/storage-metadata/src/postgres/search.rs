//! PostgreSQL implementation of the search index (mirrors
//! `sqlite/search.rs`): a generated `tsvector` (title weight A, body
//! weight B) with a GIN index instead of FTS5.

use async_trait::async_trait;
use sqlx::postgres::{PgArguments, PgRow};
use sqlx::{AssertSqlSafe, Postgres, Row};
use storage_core::errors::Result;
use storage_core::ports::{
    SearchDocument, SearchFilter, SearchHit, SearchIndexStats, SearchStore, VectorCandidate,
    VectorChange,
};
use storage_core::types::{BucketId, TenantId};

use super::rows::ts;
use super::{PgMetadataStore, PgResult, db, now_ms};

fn encode_vector(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

/// `to_tsquery` text for the terms: every term a prefix match, all required.
/// Terms are reduced to their alphanumeric characters, so no tsquery
/// operator from the input survives; the text is bound as a parameter.
fn tsquery_text(terms: &[String]) -> Option<String> {
    let parts: Vec<String> = terms
        .iter()
        .map(|t| {
            t.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .filter(|t| !t.is_empty())
        .map(|t| format!("{t}:*"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" & "))
}

fn hit_from_row(row: &PgRow, score: f64) -> Result<SearchHit> {
    Ok(SearchHit {
        bucket_id: BucketId::from_raw(row.try_get::<String, _>("bucket_id").map_err(db)?),
        key: row.try_get("object_key").map_err(db)?,
        version_id: row.try_get("version_id").map_err(db)?,
        content_type: row.try_get("content_type").map_err(db)?,
        intent: row.try_get("intent").map_err(db)?,
        size: row.try_get::<i64, _>("size").map_err(db)? as u64,
        last_modified: ts(row.try_get("last_modified").map_err(db)?),
        score,
        snippet: row.try_get("snip").map_err(db)?,
    })
}

/// Advisory lock key serializing `vector_seq` assignment ("JSVECSEQ").
const VECTOR_SEQ_LOCK: i64 = 0x4A53_5645_4353_4551;

/// Columns of a [`VectorCandidate`] (`d` = `search_documents`).
const VECTOR_COLUMNS: &str = "d.id, d.bucket_id, d.object_key, d.version_id, d.content_type,
    d.intent, d.size, d.last_modified, NULLIF(substr(d.body, 1, 160), '') AS snip, d.embedding";

fn candidate_from_row(row: &PgRow) -> Result<VectorCandidate> {
    let bytes: Vec<u8> = row.try_get("embedding").map_err(db)?;
    Ok(VectorCandidate {
        doc_id: row.try_get("id").map_err(db)?,
        hit: hit_from_row(row, 0.0)?,
        vector: decode_vector(&bytes),
    })
}

/// `AND …` clauses for a filter, numbering parameters from `first`
/// (bound in the same order by [`bind_filter`]). Returns the next number.
fn filter_sql(filter: &SearchFilter, first: usize) -> (String, usize) {
    let mut n = first;
    let mut next = || {
        let p = format!("${n}");
        n += 1;
        p
    };
    let mut sql = format!(
        " AND d.tenant_id = {} AND d.bucket_id = ANY({})",
        next(),
        next()
    );
    if filter.prefix.is_some() {
        let p = next();
        sql.push_str(&format!(" AND substr(d.object_key, 1, length({p})) = {p}"));
    }
    if filter.content_type.is_some() {
        let p = next();
        sql.push_str(&format!(
            " AND substr(COALESCE(d.content_type, ''), 1, length({p})) = {p}"
        ));
    }
    if filter.intent.is_some() {
        sql.push_str(&format!(" AND d.intent = {}", next()));
    }
    (sql, n)
}

fn bind_filter<'q>(
    mut q: sqlx::query::Query<'q, Postgres, PgArguments>,
    filter: &'q SearchFilter,
) -> sqlx::query::Query<'q, Postgres, PgArguments> {
    q = q.bind(filter.tenant_id.as_str()).bind(
        filter
            .buckets
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>(),
    );
    if let Some(p) = &filter.prefix {
        q = q.bind(p.as_str());
    }
    if let Some(c) = &filter.content_type {
        q = q.bind(c.as_str());
    }
    if let Some(i) = &filter.intent {
        q = q.bind(i.as_str());
    }
    q
}

#[async_trait]
impl SearchStore for PgMetadataStore {
    async fn upsert_search_document(
        &self,
        doc: &SearchDocument,
        embedding: Option<(&str, &[f32])>,
    ) -> Result<()> {
        let vector = embedding.map(|(_, v)| encode_vector(v));
        write_tx!(self, |tx| {
            // Sequences must become visible in order: hold the lock from
            // `nextval` until commit.
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(VECTOR_SEQ_LOCK)
                .execute(&mut *tx)
                .await?;
            // Older versions never replace newer ones.
            sqlx::query(
                "INSERT INTO search_documents (tenant_id, bucket_id, object_key, version_id,
                     version_seq, content_type, intent, size, last_modified, title, body, model,
                     embedding, indexed_at, vector_seq)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                         nextval('search_vector_seq'))
                 ON CONFLICT (bucket_id, object_key) DO UPDATE SET
                     version_id = EXCLUDED.version_id, version_seq = EXCLUDED.version_seq,
                     content_type = EXCLUDED.content_type, intent = EXCLUDED.intent,
                     size = EXCLUDED.size, last_modified = EXCLUDED.last_modified,
                     title = EXCLUDED.title, body = EXCLUDED.body, model = EXCLUDED.model,
                     embedding = EXCLUDED.embedding, indexed_at = EXCLUDED.indexed_at,
                     vector_seq = EXCLUDED.vector_seq
                 WHERE EXCLUDED.version_seq >= search_documents.version_seq",
            )
            .bind(doc.tenant_id.as_str())
            .bind(doc.bucket_id.as_str())
            .bind(&doc.key)
            .bind(&doc.version_id)
            .bind(doc.version_seq)
            .bind(&doc.content_type)
            .bind(&doc.intent)
            .bind(doc.size as i64)
            .bind(doc.last_modified.timestamp_millis())
            .bind(&doc.title)
            .bind(&doc.body)
            .bind(embedding.map(|(m, _)| m))
            .bind(vector.as_deref())
            .bind(now_ms())
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn delete_search_document(&self, bucket_id: &BucketId, key: &str) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query("DELETE FROM search_documents WHERE bucket_id = $1 AND object_key = $2")
                .bind(bucket_id.as_str())
                .bind(key)
                .execute(&mut *tx)
                .await?;
            Ok(())
        })
    }

    async fn search_document_state(
        &self,
        bucket_id: &BucketId,
        key: &str,
    ) -> Result<Option<(i64, Option<String>)>> {
        sqlx::query_as(
            "SELECT version_seq, model FROM search_documents
             WHERE bucket_id = $1 AND object_key = $2",
        )
        .bind(bucket_id.as_str())
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)
    }

    async fn search_text(
        &self,
        filter: &SearchFilter,
        terms: &[String],
        limit: u32,
    ) -> Result<Vec<SearchHit>> {
        let Some(query_text) = tsquery_text(terms) else {
            return Ok(Vec::new());
        };
        let (filter_clause, next) = filter_sql(filter, 2);
        // ts_rank_cd weights A (title) above B (body); higher is better.
        let sql = format!(
            "SELECT d.bucket_id, d.object_key, d.version_id, d.content_type, d.intent, d.size,
                    d.last_modified, ts_rank_cd(d.search, q.query)::FLOAT8 AS rank,
                    ts_headline('simple'::regconfig, d.body, q.query,
                                'StartSel=[,StopSel=],MaxWords=16,MinWords=5') AS snip
             FROM search_documents d,
                  (SELECT to_tsquery('simple'::regconfig, search_fold($1)) AS query) q
             WHERE d.search @@ q.query{filter_clause}
             ORDER BY rank DESC, d.id LIMIT ${next}"
        );
        let q = sqlx::query(AssertSqlSafe(sql)).bind(query_text);
        let rows = bind_filter(q, filter)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.iter()
            .map(|row| {
                let rank: f64 = row.try_get("rank").map_err(db)?;
                let mut hit = hit_from_row(row, rank)?;
                if hit.snippet.as_deref().is_some_and(|s| s.trim().is_empty()) {
                    hit.snippet = None;
                }
                Ok(hit)
            })
            .collect()
    }

    async fn vector_candidates(
        &self,
        filter: &SearchFilter,
        model: &str,
        limit: u32,
    ) -> Result<Vec<VectorCandidate>> {
        let (filter_clause, next) = filter_sql(filter, 2);
        let sql = format!(
            "SELECT {VECTOR_COLUMNS}
             FROM search_documents d
             WHERE d.model = $1 AND d.embedding IS NOT NULL{filter_clause}
             ORDER BY d.last_modified DESC LIMIT ${next}"
        );
        let q = sqlx::query(AssertSqlSafe(sql)).bind(model);
        let rows = bind_filter(q, filter)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.iter().map(candidate_from_row).collect()
    }

    async fn search_index_stats(&self, tenant_id: Option<&TenantId>) -> Result<SearchIndexStats> {
        let rows: Vec<(Option<String>, i64)> = sqlx::query_as(
            "SELECT model, COUNT(*) FROM search_documents
             WHERE ($1::TEXT IS NULL OR tenant_id = $1) GROUP BY model",
        )
        .bind(tenant_id.map(|t| t.as_str()))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut stats = SearchIndexStats::default();
        for (model, n) in rows {
            stats.documents += n as u64;
            if let Some(m) = model {
                stats.embedded += n as u64;
                stats.models.push((m, n as u64));
            }
        }
        Ok(stats)
    }

    async fn vector_changes(
        &self,
        tenant_id: &TenantId,
        model: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<VectorChange>> {
        let rows: Vec<(i64, i64, String, Vec<u8>)> = sqlx::query_as(
            "SELECT id, vector_seq, bucket_id, embedding FROM search_documents
             WHERE tenant_id = $1 AND model = $2 AND vector_seq > $3 AND embedding IS NOT NULL
             ORDER BY vector_seq LIMIT $4",
        )
        .bind(tenant_id.as_str())
        .bind(model)
        .bind(after_seq)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|(doc_id, seq, bucket, bytes)| VectorChange {
                doc_id,
                seq,
                bucket_id: BucketId::from_raw(bucket),
                vector: decode_vector(&bytes),
            })
            .collect())
    }

    async fn vector_count(&self, tenant_id: &TenantId, model: &str) -> Result<u64> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM search_documents WHERE tenant_id = $1 AND model = $2",
        )
        .bind(tenant_id.as_str())
        .bind(model)
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(n as u64)
    }

    async fn vectors_by_id(
        &self,
        tenant_id: &TenantId,
        model: &str,
        ids: &[i64],
    ) -> Result<Vec<VectorCandidate>> {
        let ids = &ids[..ids.len().min(1000)];
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {VECTOR_COLUMNS} FROM search_documents d
             WHERE d.tenant_id = $1 AND d.model = $2 AND d.embedding IS NOT NULL
               AND d.id = ANY($3)"
        );
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(tenant_id.as_str())
            .bind(model)
            .bind(ids)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.iter().map(candidate_from_row).collect()
    }

    async fn vector_tenants(&self, model: &str) -> Result<Vec<(TenantId, u64)>> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT tenant_id, COUNT(*) FROM search_documents WHERE model = $1
             GROUP BY tenant_id ORDER BY tenant_id",
        )
        .bind(model)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|(t, n)| (TenantId::from_raw(t), n as u64))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::tsquery_text;

    #[test]
    fn tsquery_text_strips_operators() {
        let terms = ["budg", "a&b|!c", "(x):*", "", "отчет"].map(String::from);
        assert_eq!(
            tsquery_text(&terms).as_deref(),
            Some("budg:* & abc:* & x:* & отчет:*")
        );
        assert_eq!(tsquery_text(&[String::from("&|!")]), None);
    }
}
