//! SQLite implementation of the search index (FTS5).

use async_trait::async_trait;
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::Result;
use storage_core::ports::{
    SearchDocument, SearchFilter, SearchHit, SearchIndexStats, SearchStore, VectorCandidate,
};
use storage_core::types::{BucketId, TenantId};

use super::rows::ts;
use super::{SqliteMetadataStore, db, now_ms};

pub(super) fn encode_vector(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub(super) fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

fn hit_from_row(row: &SqliteRow, score: f64) -> Result<SearchHit> {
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

/// `AND …` clauses for a filter (parameters bound by [`bind_filter`]).
fn filter_sql(filter: &SearchFilter) -> String {
    let mut sql = format!(
        " AND d.tenant_id = ? AND d.bucket_id IN ({})",
        vec!["?"; filter.buckets.len().max(1)].join(", ")
    );
    if filter.prefix.is_some() {
        sql.push_str(" AND substr(d.object_key, 1, length(?)) = ?");
    }
    if filter.content_type.is_some() {
        sql.push_str(" AND substr(COALESCE(d.content_type, ''), 1, length(?)) = ?");
    }
    if filter.intent.is_some() {
        sql.push_str(" AND d.intent = ?");
    }
    sql
}

fn bind_filter<'q>(
    mut q: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    filter: &'q SearchFilter,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
    q = q.bind(filter.tenant_id.as_str());
    if filter.buckets.is_empty() {
        q = q.bind("");
    }
    for b in &filter.buckets {
        q = q.bind(b.as_str());
    }
    if let Some(p) = &filter.prefix {
        q = q.bind(p.as_str()).bind(p.as_str());
    }
    if let Some(c) = &filter.content_type {
        q = q.bind(c.as_str()).bind(c.as_str());
    }
    if let Some(i) = &filter.intent {
        q = q.bind(i.as_str());
    }
    q
}

#[async_trait]
impl SearchStore for SqliteMetadataStore {
    async fn upsert_search_document(
        &self,
        doc: &SearchDocument,
        embedding: Option<(&str, &[f32])>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO search_documents (tenant_id, bucket_id, object_key, version_id,
                 version_seq, content_type, intent, size, last_modified, title, body, model,
                 embedding, indexed_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (bucket_id, object_key) DO UPDATE SET
                 version_id = excluded.version_id, version_seq = excluded.version_seq,
                 content_type = excluded.content_type, intent = excluded.intent,
                 size = excluded.size, last_modified = excluded.last_modified,
                 title = excluded.title, body = excluded.body, model = excluded.model,
                 embedding = excluded.embedding, indexed_at = excluded.indexed_at
             WHERE excluded.version_seq >= search_documents.version_seq",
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
        .bind(embedding.map(|(_, v)| encode_vector(v)))
        .bind(now_ms())
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn delete_search_document(&self, bucket_id: &BucketId, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM search_documents WHERE bucket_id = ? AND object_key = ?")
            .bind(bucket_id.as_str())
            .bind(key)
            .execute(&self.writer)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn search_document_state(
        &self,
        bucket_id: &BucketId,
        key: &str,
    ) -> Result<Option<(i64, Option<String>)>> {
        sqlx::query_as(
            "SELECT version_seq, model FROM search_documents WHERE bucket_id = ? AND object_key = ?",
        )
        .bind(bucket_id.as_str())
        .bind(key)
        .fetch_optional(&self.reader)
        .await
        .map_err(db)
    }

    async fn search_text(
        &self,
        filter: &SearchFilter,
        terms: &[String],
        limit: u32,
    ) -> Result<Vec<SearchHit>> {
        // Every term as a quoted prefix query (implicit AND).
        let expr: Vec<String> = terms
            .iter()
            .map(|t| t.replace('"', ""))
            .filter(|t| !t.is_empty())
            .map(|t| format!("\"{t}\"*"))
            .collect();
        if expr.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT d.bucket_id, d.object_key, d.version_id, d.content_type, d.intent, d.size,
                    d.last_modified, bm25(search_fts, 4.0, 1.0) AS rank,
                    snippet(search_fts, 1, '[', ']', '…', 16) AS snip
             FROM search_fts JOIN search_documents d ON d.id = search_fts.rowid
             WHERE search_fts MATCH ?{}
             ORDER BY rank LIMIT ?",
            filter_sql(filter)
        );
        let match_expr = expr.join(" ");
        let q = sqlx::query(AssertSqlSafe(sql)).bind(match_expr);
        let rows = bind_filter(q, filter)
            .bind(i64::from(limit))
            .fetch_all(&self.reader)
            .await
            .map_err(db)?;
        rows.iter()
            .map(|row| {
                let rank: f64 = row.try_get("rank").map_err(db)?;
                let mut hit = hit_from_row(row, -rank)?;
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
        let sql = format!(
            "SELECT d.bucket_id, d.object_key, d.version_id, d.content_type, d.intent, d.size,
                    d.last_modified, NULLIF(substr(d.body, 1, 160), '') AS snip, d.embedding
             FROM search_documents d
             WHERE d.model = ? AND d.embedding IS NOT NULL{}
             ORDER BY d.last_modified DESC LIMIT ?",
            filter_sql(filter)
        );
        let q = sqlx::query(AssertSqlSafe(sql)).bind(model);
        let rows = bind_filter(q, filter)
            .bind(i64::from(limit))
            .fetch_all(&self.reader)
            .await
            .map_err(db)?;
        rows.iter()
            .map(|row| {
                let bytes: Vec<u8> = row.try_get("embedding").map_err(db)?;
                Ok(VectorCandidate {
                    hit: hit_from_row(row, 0.0)?,
                    vector: decode_vector(&bytes),
                })
            })
            .collect()
    }

    async fn search_index_stats(&self, tenant_id: Option<&TenantId>) -> Result<SearchIndexStats> {
        let rows: Vec<(Option<String>, i64)> = sqlx::query_as(
            "SELECT model, COUNT(*) FROM search_documents
             WHERE (? IS NULL OR tenant_id = ?) GROUP BY model",
        )
        .bind(tenant_id.map(|t| t.as_str()))
        .bind(tenant_id.map(|t| t.as_str()))
        .fetch_all(&self.reader)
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
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::SqliteConfig;

    fn doc(bucket: &str, key: &str, seq: i64, body: &str) -> SearchDocument {
        SearchDocument {
            tenant_id: TenantId::from_raw("ten_s"),
            bucket_id: BucketId::from_raw(bucket),
            key: key.into(),
            version_id: format!("v{seq}"),
            version_seq: seq,
            content_type: Some("text/plain".into()),
            intent: None,
            size: body.len() as u64,
            last_modified: Utc::now(),
            title: storage_core::search::key_words(key),
            body: body.into(),
        }
    }

    fn filter(buckets: &[&str]) -> SearchFilter {
        SearchFilter {
            tenant_id: TenantId::from_raw("ten_s"),
            buckets: buckets.iter().map(|b| BucketId::from_raw(*b)).collect(),
            prefix: None,
            content_type: None,
            intent: None,
        }
    }

    fn words(q: &str) -> Vec<String> {
        storage_core::search::terms(q, 16)
    }

    #[tokio::test]
    async fn full_text_and_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteMetadataStore::open(SqliteConfig::new(dir.path().join("m.db")))
            .await
            .unwrap();
        store
            .upsert_search_document(
                &doc("b1", "reports/q3-budget.txt", 1, "Marketing budget for Q3"),
                Some(("m", &[1.0, 0.0])),
            )
            .await
            .unwrap();
        store
            .upsert_search_document(
                &doc("b1", "notes/отчёт.md", 2, "Квартальный отчёт о продажах"),
                Some(("m", &[0.0, 1.0])),
            )
            .await
            .unwrap();
        store
            .upsert_search_document(&doc("b2", "other/budget.txt", 3, "budget elsewhere"), None)
            .await
            .unwrap();

        let hits = store
            .search_text(&filter(&["b1"]), &words("budg"), 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "prefix match, bucket filter");
        assert_eq!(hits[0].key, "reports/q3-budget.txt");
        assert!(hits[0].snippet.as_deref().unwrap().contains("[budget]"));
        let hits = store
            .search_text(&filter(&["b1", "b2"]), &words("budget"), 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 2);
        // Title (key words) outweighs body.
        let hits = store
            .search_text(&filter(&["b1"]), &words("отчет"), 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "diacritics folded, cyrillic tokenised");
        assert!(
            store
                .search_text(&filter(&["b1"]), &words("budget продаж"), 10)
                .await
                .unwrap()
                .is_empty(),
            "AND"
        );
        let mut f = filter(&["b1", "b2"]);
        f.prefix = Some("other/".into());
        assert_eq!(
            store
                .search_text(&f, &words("budget"), 10)
                .await
                .unwrap()
                .len(),
            1
        );

        // Older versions never replace newer ones; updates re-index.
        store
            .upsert_search_document(&doc("b1", "reports/q3-budget.txt", 0, "stale words"), None)
            .await
            .unwrap();
        assert!(
            store
                .search_text(&filter(&["b1"]), &words("stale"), 10)
                .await
                .unwrap()
                .is_empty()
        );
        store
            .upsert_search_document(
                &doc("b1", "reports/q3-budget.txt", 5, "revised forecast"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .search_text(&filter(&["b1"]), &words("forecast"), 10)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            store
                .search_text(&filter(&["b1"]), &words("marketing"), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .search_document_state(&BucketId::from_raw("b1"), "reports/q3-budget.txt")
                .await
                .unwrap(),
            Some((5, None))
        );

        let vectors = store
            .vector_candidates(&filter(&["b1", "b2"]), "m", 10)
            .await
            .unwrap();
        assert_eq!(vectors.len(), 1);
        assert_eq!(vectors[0].vector, vec![0.0, 1.0]);

        store
            .delete_search_document(&BucketId::from_raw("b1"), "notes/отчёт.md")
            .await
            .unwrap();
        assert!(
            store
                .search_text(&filter(&["b1"]), &words("отчет"), 10)
                .await
                .unwrap()
                .is_empty()
        );
        let stats = store.search_index_stats(None).await.unwrap();
        assert_eq!((stats.documents, stats.embedded), (2, 0));
    }
}
