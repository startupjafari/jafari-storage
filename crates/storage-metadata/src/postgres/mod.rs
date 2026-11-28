//! PostgreSQL implementation of the metadata store.
//!
//! A port of the SQLite store (`../sqlite/mod.rs`) with the same
//! `MetadataStore` contract; the code is kept recognisable side by side.
//!
//! Differences that matter:
//!
//! * Several server nodes may share one database, so every write runs in a
//!   `SERIALIZABLE` transaction and is retried (jittered exponential backoff)
//!   on serialization failures (`40001`) and deadlocks (`40P01`). Domain
//!   errors (preconditions, missing buckets, …) are never retried.
//! * Reads use the pool directly (`READ COMMITTED`); reads that need one
//!   consistent snapshot use a `REPEATABLE READ READ ONLY` transaction.
//! * Usage and store counters are sharded (see migration 0005) so that
//!   writers do not all update the same counter row.
//! * There is no write-journal batcher: each `pending` insert is its own
//!   (retried) transaction.

mod rows;

use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgRow};
use sqlx::{AssertSqlSafe, Postgres, Row, Transaction};
use storage_core::audit::{Actor, ActorKind, AuditEvent, AuditOutcome, AuditQuery, AuditRecord};
use storage_core::errors::{Result, StorageError};
use storage_core::events::{OutboxEvent, StorageEvent};
use storage_core::ports::{
    AttachPart, BlobHealthSummary, BucketConfigKind, CommitVersion, CommittedVersion,
    DeleteObjectOutcome, DeleteObjectRequest, DeletePrecondition, EdgeDirection, JobFilter,
    JobOutcome, JobRecord, JobState, KeyStart, MediaRecord, MetadataStore, NewBlob, NewJob,
    NodeRef, Quota, QuotaScope, QuotaState, RelationRecord, ScopeUsage, SegmentSource, StoreStats,
    StoredPolicy, Usage, VariantRecord, VersionStart,
};
use storage_core::types::ids::{NULL_VERSION_ID, new_version_id};
use storage_core::types::{
    AccessKey, BlobHealthState, BlobId, BlobRecord, BlobReference, Bucket, BucketId, KeyStatus,
    MultipartPart, MultipartUpload, ObjectId, ObjectSummary, ObjectVersion, Segment, Tag, TenantId,
    UserId, VersionSummary, VersioningState, WrappedKey,
};

use rows::*;

pub(crate) type PgTx = Transaction<'static, Postgres>;

#[derive(Clone)]
pub struct PgConfig {
    /// `postgres://user:password@host:port/database` (a secret: never logged).
    pub url: String,
    pub max_connections: u32,
    pub acquire_timeout: Duration,
    /// Attempts of a write transaction before a serialization conflict is
    /// reported as an error.
    pub max_attempts: u32,
}

impl PgConfig {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            max_connections: 16,
            acquire_timeout: Duration::from_secs(30),
            max_attempts: 10,
        }
    }
}

impl std::fmt::Debug for PgConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgConfig")
            .field("url", &"<redacted>")
            .field("max_connections", &self.max_connections)
            .field("acquire_timeout", &self.acquire_timeout)
            .field("max_attempts", &self.max_attempts)
            .finish()
    }
}

/// Metadata store for deployments where several nodes share one database.
pub struct PgMetadataStore {
    pub(crate) pool: PgPool,
    max_attempts: u32,
}

/// Error inside a write transaction: database errors keep their SQLSTATE so
/// that conflicts can be retried; domain errors end the transaction.
pub(crate) enum PgError {
    Sql(sqlx::Error),
    Domain(StorageError),
}

impl From<sqlx::Error> for PgError {
    fn from(err: sqlx::Error) -> Self {
        Self::Sql(err)
    }
}

impl From<StorageError> for PgError {
    fn from(err: StorageError) -> Self {
        Self::Domain(err)
    }
}

impl From<PgError> for StorageError {
    fn from(err: PgError) -> Self {
        match err {
            PgError::Sql(err) => db(err),
            PgError::Domain(err) => err,
        }
    }
}

type PgResult<T> = std::result::Result<T, PgError>;

fn db(err: sqlx::Error) -> StorageError {
    StorageError::Metadata(err.to_string())
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Serialization failure or deadlock: the transaction can simply run again.
fn retryable(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(e) if matches!(e.code().as_deref(), Some("40001" | "40P01")))
}

/// Exponential backoff with full jitter (10 ms, 20 ms, … up to 1 s): spreads
/// writers that keep colliding on the same rows.
fn backoff(attempt: u32) -> Duration {
    use std::hash::{BuildHasher, Hasher};
    let window_us = (5_000u64 << attempt.min(8)).min(1_000_000);
    // A fresh `RandomState` is randomly keyed: good enough for jitter.
    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    Duration::from_micros(1_000 + random % window_us)
}

/// Run `$body` (which uses the transaction `$tx` and evaluates to a
/// `PgResult<T>`) in a `SERIALIZABLE` transaction, retrying it as a whole on
/// serialization failures and deadlocks. Evaluates to `Result<T>`.
///
/// A macro rather than an `AsyncFnMut` helper: the futures of async
/// closures that borrow their argument cannot yet be proven `Send` for
/// `async_trait`.
macro_rules! write_tx {
    ($store:expr, |$tx:ident| $body:block) => {{
        let store: &PgMetadataStore = $store;
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            #[allow(unused_mut)]
            let mut $tx = store.begin_write().await?;
            let outcome: PgResult<_> = async { $body }.await;
            if let Some(result) = store.finish_write($tx, outcome, attempt).await {
                break result;
            }
        }
    }};
}

mod admin_users;
mod erasure;
mod placement;
mod rbac;
mod restore;
mod search;
mod sts;

impl PgMetadataStore {
    pub async fn open(config: PgConfig) -> Result<Self> {
        let options = PgConnectOptions::from_str(&config.url)
            .map_err(|e| StorageError::Metadata(format!("invalid PostgreSQL URL: {e}")))?
            .application_name("jafari-storage");
        let pool = PgPoolOptions::new()
            .max_connections(config.max_connections.max(1))
            .acquire_timeout(config.acquire_timeout)
            .connect_with(options)
            .await
            .map_err(db)?;
        // sqlx serializes concurrent migrators with an advisory lock, so
        // several nodes may start at once.
        sqlx::migrate!("./migrations/postgres")
            .run(&pool)
            .await
            .map_err(|err| StorageError::Metadata(format!("migration failed: {err}")))?;
        Ok(Self {
            pool,
            max_attempts: config.max_attempts.max(1),
        })
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Online backups of PostgreSQL are the database's job.
    pub async fn backup_to(&self, _target: &std::path::Path) -> Result<()> {
        Err(StorageError::invalid_argument(
            "metadata backup is not supported for the PostgreSQL backend; \
             use pg_dump (or your PostgreSQL backup tooling) instead",
        ))
    }

    async fn begin_write(&self) -> Result<PgTx> {
        self.pool
            .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
            .await
            .map_err(db)
    }

    /// One consistent snapshot for multi-statement reads.
    async fn begin_snapshot(&self) -> Result<PgTx> {
        self.pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(db)
    }

    /// Commit or roll back; `None` = run the transaction again.
    async fn finish_write<T>(
        &self,
        tx: PgTx,
        outcome: PgResult<T>,
        attempt: u32,
    ) -> Option<Result<T>> {
        let error = match outcome {
            Ok(value) => match tx.commit().await {
                Ok(()) => return Some(Ok(value)),
                Err(err) => err,
            },
            Err(PgError::Domain(err)) => {
                let _ = tx.rollback().await;
                return Some(Err(err));
            }
            Err(PgError::Sql(err)) => {
                let _ = tx.rollback().await;
                err
            }
        };
        if !retryable(&error) {
            return Some(Err(db(error)));
        }
        if attempt >= self.max_attempts {
            metrics::counter!("jafari_metadata_tx_conflicts_exhausted_total").increment(1);
            return Some(Err(StorageError::Metadata(format!(
                "transaction still conflicting after {attempt} attempts: {error}"
            ))));
        }
        metrics::counter!("jafari_metadata_tx_retries_total").increment(1);
        tracing::debug!(attempt, error = %error, "metadata transaction conflicted; retrying");
        tokio::time::sleep(backoff(attempt)).await;
        None
    }
}

// ---------------------------------------------------------------------------
// Transaction helpers
// ---------------------------------------------------------------------------

async fn push_event(tx: &mut PgTx, event: &StorageEvent) -> PgResult<()> {
    let payload = serde_json::to_string(event)
        .map_err(|e| StorageError::internal(format!("cannot encode event: {e}")))?;
    sqlx::query("INSERT INTO outbox_events (event_type, payload, created_at) VALUES ($1, $2, $3)")
        .bind(event.kind())
        .bind(payload)
        .bind(now_ms())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn bucket_versioning(
    tx: &mut PgTx,
    bucket_id: &BucketId,
    bucket_name: &str,
) -> PgResult<VersioningState> {
    let raw: Option<String> = sqlx::query_scalar("SELECT versioning FROM buckets WHERE id = $1")
        .bind(bucket_id.as_str())
        .fetch_optional(&mut **tx)
        .await?;
    let raw = raw.ok_or_else(|| StorageError::NoSuchBucket {
        bucket: bucket_name.to_owned(),
    })?;
    Ok(VersioningState::parse(&raw)
        .ok_or_else(|| StorageError::internal("invalid versioning state"))?)
}

/// Quota and current usage of the scopes a write in `bucket_id` counts
/// against. Empty when neither has a quota. The usage shards are only read
/// for scopes that have a quota, so writes without quotas do not conflict
/// on the counters' rows.
async fn quota_states<'c, E>(
    executor: E,
    tenant_id: &TenantId,
    bucket_id: &BucketId,
) -> PgResult<Vec<QuotaState>>
where
    E: sqlx::Executor<'c, Database = Postgres>,
{
    let rows = sqlx::query(
        "SELECT q.scope, q.max_bytes, q.max_objects,
                COALESCE(CASE WHEN q.scope = 'bucket'
                    THEN (SELECT SUM(objects) FROM bucket_usage WHERE bucket_id = q.scope_id)
                    ELSE (SELECT SUM(objects) FROM tenant_usage WHERE tenant_id = q.scope_id)
                END, 0)::BIGINT,
                COALESCE(CASE WHEN q.scope = 'bucket'
                    THEN (SELECT SUM(bytes) FROM bucket_usage WHERE bucket_id = q.scope_id)
                    ELSE (SELECT SUM(bytes) FROM tenant_usage WHERE tenant_id = q.scope_id)
                END, 0)::BIGINT
         FROM quotas q
         WHERE (q.scope = 'bucket' AND q.scope_id = $1) OR (q.scope = 'tenant' AND q.scope_id = $2)
         ORDER BY q.scope",
    )
    .bind(bucket_id.as_str())
    .bind(tenant_id.as_str())
    .fetch_all(executor)
    .await?;
    let states = rows
        .iter()
        .map(|row| -> Result<QuotaState> {
            let scope = match row.try_get::<String, _>(0).map_err(db)?.as_str() {
                "bucket" => "bucket",
                _ => "tenant",
            };
            let quota = Quota {
                max_bytes: row
                    .try_get::<Option<i64>, _>(1)
                    .map_err(db)?
                    .map(|v| v as u64),
                max_objects: row
                    .try_get::<Option<i64>, _>(2)
                    .map_err(db)?
                    .map(|v| v as u64),
            };
            let usage = Usage {
                objects: row.try_get::<i64, _>(3).map_err(db)?.max(0) as u64,
                bytes: row.try_get::<i64, _>(4).map_err(db)?.max(0) as u64,
                delete_markers: 0,
            };
            Ok(QuotaState {
                scope,
                quota,
                usage,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(states)
}

/// A dimension may end above its limit only if the write did not grow it
/// (e.g. a smaller overwrite while a lowered quota is still exceeded).
fn enforce_quotas(before: &[QuotaState], after: &[QuotaState]) -> Result<()> {
    for QuotaState {
        scope,
        quota,
        usage: now,
    } in after
    {
        let scope = *scope;
        let was = before
            .iter()
            .find(|b| b.scope == scope)
            .map(|b| b.usage)
            .unwrap_or_default();
        if let Some(max) = quota.max_bytes
            && now.bytes > max
            && now.bytes > was.bytes
        {
            return Err(StorageError::QuotaExceeded {
                scope,
                detail: format!("{} of {max} bytes", now.bytes),
            });
        }
        if let Some(max) = quota.max_objects
            && now.objects > max
            && now.objects > was.objects
        {
            return Err(StorageError::QuotaExceeded {
                scope,
                detail: format!("{} of {max} objects", now.objects),
            });
        }
    }
    Ok(())
}

fn usage_from(row: &PgRow, first: usize) -> Result<Usage> {
    let get = |i: usize| -> Result<u64> { Ok(row.try_get::<i64, _>(i).map_err(db)?.max(0) as u64) };
    Ok(Usage {
        objects: get(first)?,
        bytes: get(first + 1)?,
        delete_markers: get(first + 2)?,
    })
}

fn quota_from(row: &PgRow, first: usize) -> Result<Option<Quota>> {
    let present: Option<i64> = row.try_get(first).map_err(db)?;
    if present.is_none() {
        return Ok(None);
    }
    Ok(Some(Quota {
        max_bytes: row
            .try_get::<Option<i64>, _>(first + 1)
            .map_err(db)?
            .map(|v| v as u64),
        max_objects: row
            .try_get::<Option<i64>, _>(first + 2)
            .map_err(db)?
            .map(|v| v as u64),
    }))
}

// Usage rows are sharded: sum the shards of each scope.
const TENANT_USAGE_SQL: &str = "SELECT t.id, u.objects, u.bytes, u.delete_markers,
            q.updated_at, q.max_bytes, q.max_objects
     FROM tenants t
     LEFT JOIN (SELECT tenant_id, SUM(objects)::BIGINT AS objects, SUM(bytes)::BIGINT AS bytes,
                       SUM(delete_markers)::BIGINT AS delete_markers
                FROM tenant_usage GROUP BY tenant_id) u ON u.tenant_id = t.id
     LEFT JOIN quotas q ON q.scope = 'tenant' AND q.scope_id = t.id";
const BUCKET_USAGE_SQL: &str =
    "SELECT b.id, b.name, b.tenant_id, u.objects, u.bytes, u.delete_markers,
            q.updated_at, q.max_bytes, q.max_objects
     FROM buckets b
     LEFT JOIN (SELECT bucket_id, SUM(objects)::BIGINT AS objects, SUM(bytes)::BIGINT AS bytes,
                       SUM(delete_markers)::BIGINT AS delete_markers
                FROM bucket_usage GROUP BY bucket_id) u ON u.bucket_id = b.id
     LEFT JOIN quotas q ON q.scope = 'bucket' AND q.scope_id = b.id";

fn tenant_usage_from(row: &PgRow) -> Result<ScopeUsage> {
    Ok(ScopeUsage {
        scope: QuotaScope::Tenant(TenantId::from_raw(row.try_get::<String, _>(0).map_err(db)?)),
        name: None,
        tenant_id: None,
        usage: nullable_usage(row, 1)?,
        quota: quota_from(row, 4)?,
    })
}

fn bucket_usage_from(row: &PgRow) -> Result<ScopeUsage> {
    Ok(ScopeUsage {
        scope: QuotaScope::Bucket(BucketId::from_raw(row.try_get::<String, _>(0).map_err(db)?)),
        name: Some(row.try_get(1).map_err(db)?),
        tenant_id: Some(TenantId::from_raw(row.try_get::<String, _>(2).map_err(db)?)),
        usage: nullable_usage(row, 3)?,
        quota: quota_from(row, 6)?,
    })
}

/// Usage columns from a LEFT JOIN (NULL = nothing stored yet).
fn nullable_usage(row: &PgRow, first: usize) -> Result<Usage> {
    if row.try_get::<Option<i64>, _>(first).map_err(db)?.is_none() {
        return Ok(Usage::default());
    }
    usage_from(row, first)
}

/// Delete one version row, releasing its blob references.
async fn remove_version(tx: &mut PgTx, seq: i64, now: i64) -> PgResult<()> {
    // Renditions and media facts go with the version.
    sqlx::query(
        "UPDATE blobs SET ref_count = ref_count - 1, updated_at = $1
         WHERE id IN (SELECT blob_id FROM object_variants WHERE version_seq = $2)",
    )
    .bind(now)
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM object_variants WHERE version_seq = $1")
        .bind(seq)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM object_media WHERE version_seq = $1")
        .bind(seq)
        .execute(&mut **tx)
        .await?;
    // One reference per segment: a version may use the same blob twice
    // (repeated chunks, a source copied into several parts).
    sqlx::query(
        "UPDATE blobs SET updated_at = $1, ref_count = ref_count
             - (SELECT COUNT(*) FROM version_segments s
                WHERE s.version_seq = $2 AND s.blob_id = blobs.id)
         WHERE id IN (SELECT blob_id FROM version_segments WHERE version_seq = $2)",
    )
    .bind(now)
    .bind(seq)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM version_segments WHERE version_seq = $1")
        .bind(seq)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM object_versions WHERE seq = $1")
        .bind(seq)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Release all parts of an upload and forget it.
async fn release_upload(tx: &mut PgTx, upload_id: &str, now: i64) -> PgResult<bool> {
    // One reference per part: parts copied from the same source share a blob.
    sqlx::query(
        "UPDATE blobs SET updated_at = $1, ref_count = ref_count
             - (SELECT COUNT(*) FROM multipart_parts p
                WHERE p.upload_id = $2 AND p.blob_id = blobs.id)
         WHERE id IN (SELECT blob_id FROM multipart_parts
                      WHERE upload_id = $2 AND blob_id IS NOT NULL)",
    )
    .bind(now)
    .bind(upload_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM multipart_parts WHERE upload_id = $1")
        .bind(upload_id)
        .execute(&mut **tx)
        .await?;
    let removed = sqlx::query("DELETE FROM multipart_uploads WHERE upload_id = $1")
        .bind(upload_id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    Ok(removed > 0)
}

async fn object_id_for(
    tx: &mut PgTx,
    tenant_id: &TenantId,
    bucket_id: &BucketId,
    key: &str,
    now: i64,
) -> PgResult<ObjectId> {
    let existing: Option<String> =
        sqlx::query_scalar("SELECT id FROM objects WHERE bucket_id = $1 AND object_key = $2")
            .bind(bucket_id.as_str())
            .bind(key)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(id) = existing {
        return Ok(ObjectId::from_raw(id));
    }
    let id = ObjectId::generate();
    sqlx::query(
        "INSERT INTO objects (id, tenant_id, bucket_id, object_key, created_at)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id.as_str())
    .bind(tenant_id.as_str())
    .bind(bucket_id.as_str())
    .bind(key)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// Forget the logical object once its last version is gone.
async fn drop_object_if_empty(tx: &mut PgTx, bucket_id: &BucketId, key: &str) -> PgResult<()> {
    sqlx::query(
        "DELETE FROM objects WHERE bucket_id = $1 AND object_key = $2
         AND NOT EXISTS (SELECT 1 FROM object_versions WHERE bucket_id = $1 AND object_key = $2)",
    )
    .bind(bucket_id.as_str())
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn clear_latest(tx: &mut PgTx, bucket_id: &BucketId, key: &str) -> PgResult<()> {
    sqlx::query(
        "UPDATE object_versions SET is_latest = 0
         WHERE bucket_id = $1 AND object_key = $2 AND is_latest = 1",
    )
    .bind(bucket_id.as_str())
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn null_version_seq(tx: &mut PgTx, bucket_id: &BucketId, key: &str) -> PgResult<Option<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT seq FROM object_versions
         WHERE bucket_id = $1 AND object_key = $2 AND version_id = $3",
    )
    .bind(bucket_id.as_str())
    .bind(key)
    .bind(NULL_VERSION_ID)
    .fetch_optional(&mut **tx)
    .await?)
}

struct NewVersionRow<'a> {
    object_id: &'a ObjectId,
    tenant_id: &'a TenantId,
    bucket_id: &'a BucketId,
    key: &'a str,
    version_id: &'a str,
    is_delete_marker: bool,
    size: u64,
    etag: &'a str,
    content_hash: Option<&'a str>,
    checksum: Option<(&'a str, &'a str)>,
    attributes: String,
    tags: Option<String>,
    parts_count: Option<u32>,
    storage_class: &'a str,
    intent: Option<&'a str>,
    last_modified: i64,
}

async fn insert_version(tx: &mut PgTx, row: NewVersionRow<'_>) -> PgResult<i64> {
    Ok(sqlx::query_scalar(
        "INSERT INTO object_versions (
             object_id, tenant_id, bucket_id, object_key, version_id, is_latest,
             is_delete_marker, size, etag, content_hash, checksum_algorithm, checksum_value,
             attributes, tags, parts_count, storage_class, intent, last_modified)
         VALUES ($1, $2, $3, $4, $5, 1, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
         RETURNING seq",
    )
    .bind(row.object_id.as_str())
    .bind(row.tenant_id.as_str())
    .bind(row.bucket_id.as_str())
    .bind(row.key)
    .bind(row.version_id)
    .bind(i64::from(row.is_delete_marker))
    .bind(row.size as i64)
    .bind(row.etag)
    .bind(row.content_hash)
    .bind(row.checksum.map(|c| c.0))
    .bind(row.checksum.map(|c| c.1))
    .bind(row.attributes)
    .bind(row.tags)
    .bind(row.parts_count.map(i64::from))
    .bind(row.storage_class)
    .bind(row.intent)
    .bind(row.last_modified)
    .fetch_one(&mut **tx)
    .await?)
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| StorageError::internal(format!("json encode: {e}")))
}

fn tags_json(tags: &[Tag]) -> Result<Option<String>> {
    if tags.is_empty() {
        Ok(None)
    } else {
        to_json(&tags).map(Some)
    }
}

fn side_of(direction: EdgeDirection) -> &'static str {
    match direction {
        EdgeDirection::Outgoing => "source",
        EdgeDirection::Incoming => "target",
    }
}

// ---------------------------------------------------------------------------
// MetadataStore
// ---------------------------------------------------------------------------

#[async_trait]
impl MetadataStore for PgMetadataStore {
    fn backend_name(&self) -> &'static str {
        "postgres"
    }

    async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(())
    }

    async fn stats(&self) -> Result<StoreStats> {
        let row = sqlx::query(
            "SELECT
                (SELECT COUNT(*) FROM buckets),
                (SELECT COALESCE(SUM(objects + delete_markers), 0)::BIGINT FROM bucket_usage),
                (SELECT COALESCE(SUM(value), 0)::BIGINT FROM store_counters WHERE name = 'blobs'),
                (SELECT COALESCE(SUM(value), 0)::BIGINT FROM store_counters WHERE name = 'blob_bytes'),
                (SELECT COALESCE(SUM(value), 0)::BIGINT FROM store_counters WHERE name = 'stored_bytes'),
                (SELECT COUNT(*) FROM blobs WHERE state = 'pending'),
                (SELECT COUNT(*) FROM blobs WHERE state != 'pending' AND ref_count = 0),
                (SELECT COUNT(*) FROM multipart_uploads),
                (SELECT COUNT(*) FROM outbox_events WHERE processed_at IS NULL)",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        let get =
            |i: usize| -> Result<u64> { Ok(row.try_get::<i64, _>(i).map_err(db)?.max(0) as u64) };
        Ok(StoreStats {
            buckets: get(0)?,
            object_versions: get(1)?,
            blobs: get(2)?,
            blob_bytes: get(3)?,
            stored_bytes: get(4)?,
            pending_blobs: get(5)?,
            garbage_blobs: get(6)?,
            multipart_uploads: get(7)?,
            outbox_backlog: get(8)?,
        })
    }

    // ---- identity ---------------------------------------------------------

    async fn ensure_tenant(&self, id: &TenantId, name: &str) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO tenants (id, name, created_at) VALUES ($1, $2, $3)
                 ON CONFLICT DO NOTHING",
            )
            .bind(id.as_str())
            .bind(name)
            .bind(now_ms())
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn ensure_user(&self, id: &UserId, tenant_id: &TenantId, name: &str) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO users (id, tenant_id, name, created_at) VALUES ($1, $2, $3, $4)
                 ON CONFLICT DO NOTHING",
            )
            .bind(id.as_str())
            .bind(tenant_id.as_str())
            .bind(name)
            .bind(now_ms())
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn insert_access_key(&self, key: &AccessKey) -> Result<()> {
        let scope = key.bucket_scope.as_ref().map(to_json).transpose()?;
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO access_keys (access_key_id, tenant_id, user_id, sealed_secret, role,
                                          status, bucket_scope, description, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(&key.access_key_id)
            .bind(key.tenant_id.as_str())
            .bind(key.user_id.as_str())
            .bind(&key.sealed_secret)
            .bind(key.role.as_str())
            .bind(key.status.as_str())
            .bind(&scope)
            .bind(&key.description)
            .bind(key.created_at.timestamp_millis())
            .execute(&mut *tx)
            .await
            .map_err(|err| match &err {
                sqlx::Error::Database(e) if e.is_unique_violation() => PgError::Domain(
                    StorageError::invalid_argument("access key id already exists"),
                ),
                _ => PgError::Sql(err),
            })?;
            Ok(())
        })
    }

    async fn get_access_key(&self, access_key_id: &str) -> Result<Option<AccessKey>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {ACCESS_KEY_COLUMNS} FROM access_keys WHERE access_key_id = $1"
        )))
        .bind(access_key_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(|row| access_key_from_row(&row))
        .transpose()
    }

    async fn list_access_keys(&self) -> Result<Vec<AccessKey>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {ACCESS_KEY_COLUMNS} FROM access_keys ORDER BY created_at"
        )))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(access_key_from_row)
        .collect()
    }

    async fn set_access_key_status(&self, access_key_id: &str, status: KeyStatus) -> Result<bool> {
        write_tx!(self, |tx| {
            let n = sqlx::query("UPDATE access_keys SET status = $1 WHERE access_key_id = $2")
                .bind(status.as_str())
                .bind(access_key_id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            Ok(n > 0)
        })
    }

    async fn delete_access_key(&self, access_key_id: &str) -> Result<bool> {
        write_tx!(self, |tx| {
            let n = sqlx::query("DELETE FROM access_keys WHERE access_key_id = $1")
                .bind(access_key_id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            // The key's role bindings go with it (a later key with the same
            // id must not inherit them).
            sqlx::query(
                "DELETE FROM rbac_bindings WHERE principal_kind = 'access-key' AND principal_id = $1",
            )
            .bind(access_key_id)
            .execute(&mut *tx)
            .await?;
            Ok(n > 0)
        })
    }

    // ---- buckets ----------------------------------------------------------

    async fn insert_bucket(&self, bucket: &Bucket) -> Result<()> {
        write_tx!(self, |tx| {
            let owner: Option<String> =
                sqlx::query_scalar("SELECT tenant_id FROM buckets WHERE name = $1")
                    .bind(&bucket.name)
                    .fetch_optional(&mut *tx)
                    .await?;
            match owner {
                Some(tenant) if tenant == bucket.tenant_id.as_str() => {
                    return Err(StorageError::BucketAlreadyOwnedByYou {
                        bucket: bucket.name.clone(),
                    }
                    .into());
                }
                Some(_) => {
                    return Err(StorageError::BucketAlreadyExists {
                        bucket: bucket.name.clone(),
                    }
                    .into());
                }
                None => {}
            }
            sqlx::query(
                "INSERT INTO buckets (id, tenant_id, owner_id, name, region, versioning, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(bucket.id.as_str())
            .bind(bucket.tenant_id.as_str())
            .bind(bucket.owner_id.as_str())
            .bind(&bucket.name)
            .bind(&bucket.region)
            .bind(bucket.versioning.as_str())
            .bind(bucket.created_at.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            push_event(
                &mut tx,
                &StorageEvent::BucketCreated {
                    tenant_id: bucket.tenant_id.to_string(),
                    bucket: bucket.name.clone(),
                },
            )
            .await?;
            Ok(())
        })
    }

    async fn get_bucket(&self, name: &str) -> Result<Option<Bucket>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BUCKET_COLUMNS} FROM buckets WHERE name = $1"
        )))
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(|row| bucket_from_row(&row))
        .transpose()
    }

    async fn list_buckets(&self, tenant_id: Option<&TenantId>) -> Result<Vec<Bucket>> {
        let rows = match tenant_id {
            Some(tenant) => {
                sqlx::query(AssertSqlSafe(format!(
                    "SELECT {BUCKET_COLUMNS} FROM buckets WHERE tenant_id = $1 ORDER BY name"
                )))
                .bind(tenant.as_str())
                .fetch_all(&self.pool)
                .await
            }
            None => {
                sqlx::query(AssertSqlSafe(format!(
                    "SELECT {BUCKET_COLUMNS} FROM buckets ORDER BY name"
                )))
                .fetch_all(&self.pool)
                .await
            }
        }
        .map_err(db)?;
        rows.iter().map(bucket_from_row).collect()
    }

    async fn delete_bucket(&self, bucket: &Bucket) -> Result<()> {
        write_tx!(self, |tx| {
            let non_empty: Option<i32> =
                sqlx::query_scalar("SELECT 1 FROM object_versions WHERE bucket_id = $1 LIMIT 1")
                    .bind(bucket.id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
            if non_empty.is_some() {
                return Err(StorageError::BucketNotEmpty {
                    bucket: bucket.name.clone(),
                }
                .into());
            }
            let uploads: Vec<String> =
                sqlx::query_scalar("SELECT upload_id FROM multipart_uploads WHERE bucket_id = $1")
                    .bind(bucket.id.as_str())
                    .fetch_all(&mut *tx)
                    .await?;
            let now = now_ms();
            for upload_id in uploads {
                release_upload(&mut tx, &upload_id, now).await?;
            }
            sqlx::query("DELETE FROM objects WHERE bucket_id = $1")
                .bind(bucket.id.as_str())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM bucket_configs WHERE bucket_id = $1")
                .bind(bucket.id.as_str())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM buckets WHERE id = $1")
                .bind(bucket.id.as_str())
                .execute(&mut *tx)
                .await?;
            push_event(
                &mut tx,
                &StorageEvent::BucketDeleted {
                    tenant_id: bucket.tenant_id.to_string(),
                    bucket: bucket.name.clone(),
                },
            )
            .await?;
            Ok(())
        })
    }

    async fn set_bucket_versioning(
        &self,
        bucket_id: &BucketId,
        state: VersioningState,
    ) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query("UPDATE buckets SET versioning = $1 WHERE id = $2")
                .bind(state.as_str())
                .bind(bucket_id.as_str())
                .execute(&mut *tx)
                .await?;
            Ok(())
        })
    }

    // ---- bucket configuration ---------------------------------------------

    async fn get_bucket_config(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
    ) -> Result<Option<String>> {
        sqlx::query_scalar("SELECT document FROM bucket_configs WHERE bucket_id = $1 AND kind = $2")
            .bind(bucket_id.as_str())
            .bind(kind.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(db)
    }

    async fn put_bucket_config(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
        document: &str,
    ) -> Result<()> {
        write_tx!(self, |tx| {
            // Inserting through SELECT turns a concurrently deleted bucket
            // into a no-op instead of a foreign-key failure.
            let n = sqlx::query(
                "INSERT INTO bucket_configs (bucket_id, kind, document, updated_at)
                 SELECT id, $1, $2, $3 FROM buckets WHERE id = $4
                 ON CONFLICT (bucket_id, kind)
                 DO UPDATE SET document = EXCLUDED.document, updated_at = EXCLUDED.updated_at",
            )
            .bind(kind.as_str())
            .bind(document)
            .bind(now_ms())
            .bind(bucket_id.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n == 0 {
                return Err(StorageError::internal(format!(
                    "bucket {bucket_id} disappeared while storing its configuration"
                ))
                .into());
            }
            Ok(())
        })
    }

    async fn delete_bucket_config(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
    ) -> Result<bool> {
        write_tx!(self, |tx| {
            let n = sqlx::query("DELETE FROM bucket_configs WHERE bucket_id = $1 AND kind = $2")
                .bind(bucket_id.as_str())
                .bind(kind.as_str())
                .execute(&mut *tx)
                .await?
                .rows_affected();
            Ok(n > 0)
        })
    }

    // ---- blobs ------------------------------------------------------------

    async fn insert_pending_blob(&self, blob: &NewBlob) -> Result<()> {
        let now = now_ms();
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO blobs (id, tenant_id, size, blake3, state, ref_count, created_at,
                                    updated_at, health, verified_at, format, key_id, wrapped_key,
                                    stored_size)
                 VALUES ($1, $2, $3, $4, 'pending', 0, $5, $6, 'healthy', $7, $8, $9, $10, $11)",
            )
            .bind(blob.id.as_str())
            .bind(blob.tenant_id.as_str())
            .bind(blob.size as i64)
            .bind(&blob.blake3)
            .bind(now)
            .bind(now)
            .bind(now)
            .bind(blob.format.as_str())
            .bind(blob.key.as_ref().map(|k| k.key_id.as_str()))
            .bind(blob.key.as_ref().map(|k| k.wrapped.as_slice()))
            .bind((blob.stored_size != blob.size).then_some(blob.stored_size as i64))
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn blobs_with_other_key(
        &self,
        current: &str,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs
             WHERE key_id IS NOT NULL AND key_id != $1 AND state = 'active' AND id > $2
             ORDER BY id LIMIT $3"
        )))
        .bind(current)
        .bind(after.map_or("", |b| b.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(blob_from_row)
        .collect()
    }

    async fn set_blob_key(&self, id: &BlobId, old_key_id: &str, key: &WrappedKey) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "UPDATE blobs SET key_id = $1, wrapped_key = $2 WHERE id = $3 AND key_id = $4",
            )
            .bind(&key.key_id)
            .bind(key.wrapped.as_slice())
            .bind(id.as_str())
            .bind(old_key_id)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn key_usage(&self) -> Result<Vec<(Option<String>, u64, u64)>> {
        let rows: Vec<(Option<String>, i64, i64)> = sqlx::query_as(
            "SELECT key_id, COUNT(*), COALESCE(SUM(COALESCE(stored_size, size)), 0)::BIGINT
             FROM blobs WHERE state = 'active' GROUP BY key_id ORDER BY key_id NULLS FIRST",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|(k, n, b)| (k, n.max(0) as u64, b.max(0) as u64))
            .collect())
    }

    async fn activate_blob(&self, id: &BlobId) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "UPDATE blobs SET state = 'active', ref_count = 0, updated_at = $1
                 WHERE id = $2 AND state = 'pending'",
            )
            .bind(now_ms())
            .bind(id.as_str())
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn blob_references_count(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<(BlobId, i64, i64)>> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT b.id, b.ref_count,
                    (SELECT COUNT(*) FROM version_segments s WHERE s.blob_id = b.id)
                  + (SELECT COUNT(*) FROM multipart_parts p WHERE p.blob_id = b.id)
                  + (SELECT COUNT(*) FROM object_variants v WHERE v.blob_id = b.id)
             FROM blobs b WHERE b.state = 'active' AND b.id > $1 ORDER BY b.id LIMIT $2",
        )
        .bind(after.map_or("", |b| b.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|(id, stored, actual)| {
                Ok((
                    BlobId::parse(&id).ok_or_else(|| StorageError::internal("invalid blob id"))?,
                    stored,
                    actual,
                ))
            })
            .collect()
    }

    async fn fix_ref_count(&self, id: &BlobId, expected: i64, actual: i64) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "UPDATE blobs SET ref_count = $1, updated_at = $2
                 WHERE id = $3 AND ref_count = $4 AND state = 'active'",
            )
            .bind(actual)
            .bind(now_ms())
            .bind(id.as_str())
            .bind(expected)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn duplicate_blobs(&self, limit: u32) -> Result<Vec<Vec<BlobRecord>>> {
        let groups: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT tenant_id, blake3, size FROM blobs
             WHERE state = 'active' AND health IN ('healthy', 'unverified')
             GROUP BY tenant_id, blake3, size HAVING COUNT(*) > 1 LIMIT $1",
        )
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut out = Vec::with_capacity(groups.len());
        for (tenant, blake3, size) in groups {
            let members = sqlx::query(AssertSqlSafe(format!(
                "SELECT {BLOB_COLUMNS} FROM blobs
                 WHERE tenant_id = $1 AND blake3 = $2 AND size = $3 AND state = 'active'
                   AND health IN ('healthy', 'unverified')
                 ORDER BY ref_count DESC, created_at"
            )))
            .bind(tenant)
            .bind(blake3)
            .bind(size)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .iter()
            .map(blob_from_row)
            .collect::<Result<Vec<_>>>()?;
            out.push(members);
        }
        Ok(out)
    }

    async fn merge_blob(&self, keep: &BlobId, duplicate: &BlobId) -> Result<u64> {
        let now = now_ms();
        write_tx!(self, |tx| {
            let same: Option<i32> = sqlx::query_scalar(
                "SELECT 1 FROM blobs k JOIN blobs d
                   ON d.tenant_id = k.tenant_id AND d.blake3 = k.blake3 AND d.size = k.size
                 WHERE k.id = $1 AND d.id = $2 AND k.state = 'active' AND d.state = 'active'",
            )
            .bind(keep.as_str())
            .bind(duplicate.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            if same.is_none() {
                return Ok(0);
            }
            let mut moved = 0;
            for table in ["version_segments", "multipart_parts", "object_variants"] {
                moved += sqlx::query(AssertSqlSafe(format!(
                    "UPDATE {table} SET blob_id = $1 WHERE blob_id = $2"
                )))
                .bind(keep.as_str())
                .bind(duplicate.as_str())
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            sqlx::query(
                "UPDATE blobs SET ref_count = ref_count + $1, updated_at = $2 WHERE id = $3",
            )
            .bind(moved as i64)
            .bind(now)
            .bind(keep.as_str())
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE blobs SET ref_count = 0, updated_at = $1 WHERE id = $2")
                .bind(now)
                .bind(duplicate.as_str())
                .execute(&mut *tx)
                .await?;
            Ok(moved)
        })
    }

    async fn find_blob(
        &self,
        tenant_id: &TenantId,
        blake3: &str,
        size: u64,
    ) -> Result<Option<BlobRecord>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs
             WHERE tenant_id = $1 AND blake3 = $2 AND size = $3 AND state = 'active'
               AND health IN ('healthy', 'unverified')
             ORDER BY ref_count DESC LIMIT 1"
        )))
        .bind(tenant_id.as_str())
        .bind(blake3)
        .bind(size as i64)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        row.as_ref().map(blob_from_row).transpose()
    }

    async fn delete_pending_blob(&self, id: &BlobId) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query("DELETE FROM blobs WHERE id = $1 AND state = 'pending'")
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
            Ok(())
        })
    }

    async fn list_pending_blobs(
        &self,
        created_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs
             WHERE state = 'pending' AND created_at < $1 ORDER BY created_at LIMIT $2"
        )))
        .bind(created_before.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(blob_from_row)
        .collect()
    }

    async fn claim_garbage_blobs(
        &self,
        idle_since: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>> {
        let rows = write_tx!(self, |tx| {
            Ok(sqlx::query(AssertSqlSafe(format!(
                "UPDATE blobs SET state = 'deleting', updated_at = $1
                 WHERE id IN (SELECT id FROM blobs
                              WHERE state = 'active' AND ref_count = 0 AND updated_at < $2
                              LIMIT $3)
                 RETURNING {BLOB_COLUMNS}"
            )))
            .bind(now_ms())
            .bind(idle_since.timestamp_millis())
            .bind(i64::from(limit))
            .fetch_all(&mut *tx)
            .await?)
        })?;
        rows.iter().map(blob_from_row).collect()
    }

    async fn list_deleting_blobs(&self, limit: u32) -> Result<Vec<BlobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE state = 'deleting' LIMIT $1"
        )))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(blob_from_row)
        .collect()
    }

    async fn purge_blobs(&self, ids: &[BlobId]) -> Result<()> {
        write_tx!(self, |tx| {
            for id in ids {
                // Only unreferenced rows can be forgotten; the foreign keys
                // from segments/parts make this fail loudly if an invariant
                // was broken.
                sqlx::query(
                    "DELETE FROM blobs
                     WHERE id = $1 AND ref_count = 0 AND state IN ('deleting', 'pending')",
                )
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
            }
            Ok(())
        })
    }

    async fn scan_blobs(&self, after: Option<&BlobId>, limit: u32) -> Result<Vec<BlobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE id > $1 ORDER BY id LIMIT $2"
        )))
        .bind(after.map_or("", |b| b.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(blob_from_row)
        .collect()
    }

    // ---- integrity --------------------------------------------------------

    async fn scrub_candidates(
        &self,
        verified_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>> {
        // NULLS FIRST: never-verified blobs first, as SQLite sorts NULL.
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs
             WHERE state = 'active' AND (verified_at IS NULL OR verified_at < $1)
             ORDER BY verified_at NULLS FIRST LIMIT $2"
        )))
        .bind(verified_before.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(blob_from_row)
        .collect()
    }

    async fn set_blob_health(
        &self,
        id: &BlobId,
        health: BlobHealthState,
        verified_at: DateTime<Utc>,
    ) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query("UPDATE blobs SET health = $1, verified_at = $2 WHERE id = $3")
                .bind(health.as_str())
                .bind(verified_at.timestamp_millis())
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
            Ok(())
        })
    }

    async fn list_damaged_blobs(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs
             WHERE health IN ('corrupted', 'missing') AND state = 'active' AND id > $1
             ORDER BY id LIMIT $2"
        )))
        .bind(after.map_or("", |b| b.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(blob_from_row)
        .collect()
    }

    async fn blob_references(&self, id: &BlobId, limit: u32) -> Result<Vec<BlobReference>> {
        let versions = sqlx::query(
            "SELECT b.name, v.object_key, v.version_id, v.is_latest
             FROM version_segments s
             JOIN object_versions v ON v.seq = s.version_seq
             JOIN buckets b ON b.id = v.bucket_id
             WHERE s.blob_id = $1 ORDER BY v.seq LIMIT $2",
        )
        .bind(id.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let parts = sqlx::query(
            "SELECT b.name, u.object_key, u.upload_id, p.part_number
             FROM multipart_parts p
             JOIN multipart_uploads u ON u.upload_id = p.upload_id
             JOIN buckets b ON b.id = u.bucket_id
             WHERE p.blob_id = $1 ORDER BY u.upload_id, p.part_number LIMIT $2",
        )
        .bind(id.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let variants = sqlx::query(
            "SELECT b.name, v.object_key, v.version_id, r.name
             FROM object_variants r
             JOIN object_versions v ON v.seq = r.version_seq
             JOIN buckets b ON b.id = v.bucket_id
             WHERE r.blob_id = $1 LIMIT $2",
        )
        .bind(id.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut references = Vec::with_capacity(versions.len() + parts.len() + variants.len());
        for row in &variants {
            references.push(BlobReference::Variant {
                bucket: row.try_get(0).map_err(db)?,
                key: row.try_get(1).map_err(db)?,
                version_id: row.try_get(2).map_err(db)?,
                name: row.try_get(3).map_err(db)?,
            });
        }
        for row in &versions {
            references.push(BlobReference::Version {
                bucket: row.try_get(0).map_err(db)?,
                key: row.try_get(1).map_err(db)?,
                version_id: row.try_get(2).map_err(db)?,
                is_latest: row.try_get::<i64, _>(3).map_err(db)? == 1,
            });
        }
        for row in &parts {
            references.push(BlobReference::Part {
                bucket: row.try_get(0).map_err(db)?,
                key: row.try_get(1).map_err(db)?,
                upload_id: row.try_get(2).map_err(db)?,
                part_number: row.try_get::<i64, _>(3).map_err(db)? as u32,
            });
        }
        references.truncate(limit as usize);
        Ok(references)
    }

    async fn blob_health_summary(&self) -> Result<BlobHealthSummary> {
        let rows = sqlx::query(
            "SELECT health, COUNT(*), MIN(verified_at) FROM blobs
             WHERE state = 'active' GROUP BY health",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut summary = BlobHealthSummary::default();
        for row in &rows {
            let health: String = row.try_get(0).map_err(db)?;
            let count = row.try_get::<i64, _>(1).map_err(db)? as u64;
            let oldest: Option<i64> = row.try_get(2).map_err(db)?;
            match BlobHealthState::parse(&health) {
                Some(BlobHealthState::Unverified) => summary.unverified = count,
                Some(BlobHealthState::Healthy) => summary.healthy = count,
                Some(BlobHealthState::Corrupted) => summary.corrupted = count,
                Some(BlobHealthState::Missing) => summary.missing = count,
                None => return Err(StorageError::internal("invalid blob health in metadata")),
            }
            if let Some(oldest) = oldest.map(ts) {
                summary.oldest_verification = Some(
                    summary
                        .oldest_verification
                        .map_or(oldest, |current| current.min(oldest)),
                );
            }
        }
        Ok(summary)
    }

    // ---- object graph -----------------------------------------------------

    async fn insert_relation(&self, relation: &RelationRecord) -> Result<Option<i64>> {
        let metadata = relation
            .metadata
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| StorageError::internal(e.to_string()))?;
        write_tx!(self, |tx| {
            let id: Option<i64> = sqlx::query_scalar(
                "INSERT INTO object_relations (tenant_id, source_bucket_id, source_key, relation,
                     target_bucket_id, target_key, metadata, created_at, created_by)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                 ON CONFLICT (source_bucket_id, source_key, relation, target_bucket_id, target_key)
                 DO NOTHING
                 RETURNING id",
            )
            .bind(relation.tenant_id.as_str())
            .bind(relation.source.bucket_id.as_str())
            .bind(&relation.source.key)
            .bind(&relation.relation)
            .bind(relation.target.bucket_id.as_str())
            .bind(&relation.target.key)
            .bind(&metadata)
            .bind(relation.created_at.timestamp_millis())
            .bind(&relation.created_by)
            .fetch_optional(&mut *tx)
            .await?;
            Ok(id)
        })
    }

    async fn delete_relation(
        &self,
        source: &NodeRef,
        relation: &str,
        target: &NodeRef,
    ) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "DELETE FROM object_relations
                 WHERE source_bucket_id = $1 AND source_key = $2 AND relation = $3
                   AND target_bucket_id = $4 AND target_key = $5",
            )
            .bind(source.bucket_id.as_str())
            .bind(&source.key)
            .bind(relation)
            .bind(target.bucket_id.as_str())
            .bind(&target.key)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn list_relations(
        &self,
        node: &NodeRef,
        direction: EdgeDirection,
        relation: Option<&str>,
        after_id: i64,
        limit: u32,
    ) -> Result<Vec<RelationRecord>> {
        let side = side_of(direction);
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {RELATION_COLUMNS} FROM object_relations
             WHERE {side}_bucket_id = $1 AND {side}_key = $2
               AND ($3::TEXT IS NULL OR relation = $3)
               AND id > $4
             ORDER BY id LIMIT $5"
        )))
        .bind(node.bucket_id.as_str())
        .bind(&node.key)
        .bind(relation)
        .bind(after_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(relation_from_row)
        .collect()
    }

    async fn count_relations(&self, node: &NodeRef, direction: EdgeDirection) -> Result<u64> {
        let side = side_of(direction);
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM object_relations WHERE {side}_bucket_id = $1 AND {side}_key = $2"
        )))
        .bind(node.bucket_id.as_str())
        .bind(&node.key)
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(count.max(0) as u64)
    }

    async fn delete_relations_of(&self, node: &NodeRef) -> Result<u64> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "DELETE FROM object_relations
                 WHERE (source_bucket_id = $1 AND source_key = $2)
                    OR (target_bucket_id = $1 AND target_key = $2)",
            )
            .bind(node.bucket_id.as_str())
            .bind(&node.key)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected())
        })
    }

    async fn scan_relations(&self, after_id: i64, limit: u32) -> Result<Vec<RelationRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {RELATION_COLUMNS} FROM object_relations WHERE id > $1 ORDER BY id LIMIT $2"
        )))
        .bind(after_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(relation_from_row)
        .collect()
    }

    // ---- intents, jobs, media ---------------------------------------------

    async fn put_intent_policy(
        &self,
        tenant_id: &TenantId,
        intent: &str,
        document: &str,
        created_by: Option<&str>,
    ) -> Result<u32> {
        write_tx!(self, |tx| {
            let latest: Option<i64> = sqlx::query_scalar(
                "SELECT MAX(version) FROM intent_policies WHERE tenant_id = $1 AND intent = $2",
            )
            .bind(tenant_id.as_str())
            .bind(intent)
            .fetch_one(&mut *tx)
            .await?;
            let version = latest.unwrap_or(0) + 1;
            sqlx::query(
                "INSERT INTO intent_policies (tenant_id, intent, version, document, created_at,
                                              created_by)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(tenant_id.as_str())
            .bind(intent)
            .bind(version)
            .bind(document)
            .bind(now_ms())
            .bind(created_by)
            .execute(&mut *tx)
            .await?;
            Ok(version as u32)
        })
    }

    async fn intent_policy(
        &self,
        tenant_id: &TenantId,
        intent: &str,
        version: Option<u32>,
    ) -> Result<Option<StoredPolicy>> {
        let row = sqlx::query(
            "SELECT intent, version, document, created_at, created_by FROM intent_policies
             WHERE tenant_id = $1 AND intent = $2 AND ($3::BIGINT IS NULL OR version = $3)
             ORDER BY version DESC LIMIT 1",
        )
        .bind(tenant_id.as_str())
        .bind(intent)
        .bind(version.map(i64::from))
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        row.as_ref().map(policy_from_row).transpose()
    }

    async fn intent_policy_versions(
        &self,
        tenant_id: &TenantId,
        intent: &str,
    ) -> Result<Vec<StoredPolicy>> {
        sqlx::query(
            "SELECT intent, version, document, created_at, created_by FROM intent_policies
             WHERE tenant_id = $1 AND intent = $2 ORDER BY version DESC LIMIT 1000",
        )
        .bind(tenant_id.as_str())
        .bind(intent)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(policy_from_row)
        .collect()
    }

    async fn list_intent_policies(&self, tenant_id: &TenantId) -> Result<Vec<StoredPolicy>> {
        sqlx::query(
            "SELECT p.intent, p.version, p.document, p.created_at, p.created_by
             FROM intent_policies p
             WHERE p.tenant_id = $1 AND p.version = (
                 SELECT MAX(version) FROM intent_policies q
                 WHERE q.tenant_id = p.tenant_id AND q.intent = p.intent)
             ORDER BY p.intent",
        )
        .bind(tenant_id.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(policy_from_row)
        .collect()
    }

    async fn enqueue_jobs(&self, jobs: &[NewJob]) -> Result<u64> {
        if jobs.is_empty() {
            return Ok(0);
        }
        let now = now_ms();
        write_tx!(self, |tx| {
            let mut inserted = 0;
            for job in jobs {
                inserted += sqlx::query(
                    "INSERT INTO jobs (tenant_id, bucket_id, object_key, version_id, version_seq,
                         intent, policy_version, action, spec, state, not_before, created_at,
                         updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'pending', $10, $11, $12)
                     ON CONFLICT (version_seq, action, policy_version) DO NOTHING",
                )
                .bind(job.tenant_id.as_str())
                .bind(job.bucket_id.as_str())
                .bind(&job.key)
                .bind(&job.version_id)
                .bind(job.version_seq)
                .bind(&job.intent)
                .bind(i64::from(job.policy_version))
                .bind(&job.action)
                .bind(&job.spec)
                .bind(job.not_before.timestamp_millis())
                .bind(now)
                .bind(now)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            Ok(inserted)
        })
    }

    async fn claim_jobs(
        &self,
        now: DateTime<Utc>,
        lease_until: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<JobRecord>> {
        let now = now.timestamp_millis();
        let rows = write_tx!(self, |tx| {
            Ok(sqlx::query(AssertSqlSafe(format!(
                "UPDATE jobs SET state = 'running', lease_until = $1, attempts = attempts + 1,
                     updated_at = $2
                 WHERE id IN (SELECT id FROM jobs
                              WHERE (state = 'pending' AND not_before <= $2)
                                 OR (state = 'running' AND lease_until < $2)
                              ORDER BY not_before, id LIMIT $3)
                 RETURNING {JOB_COLUMNS}"
            )))
            .bind(lease_until.timestamp_millis())
            .bind(now)
            .bind(i64::from(limit))
            .fetch_all(&mut *tx)
            .await?)
        })?;
        rows.iter().map(job_from_row).collect()
    }

    async fn claim_job(&self, id: i64, lease_until: DateTime<Utc>) -> Result<Option<JobRecord>> {
        let row = write_tx!(self, |tx| {
            Ok(sqlx::query(AssertSqlSafe(format!(
                "UPDATE jobs SET state = 'running', lease_until = $1, attempts = attempts + 1,
                     updated_at = $2
                 WHERE id = $3 AND (state = 'pending' OR (state = 'running' AND lease_until < $2))
                 RETURNING {JOB_COLUMNS}"
            )))
            .bind(lease_until.timestamp_millis())
            .bind(now_ms())
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?)
        })?;
        row.as_ref().map(job_from_row).transpose()
    }

    async fn finish_job(&self, id: i64, outcome: &JobOutcome) -> Result<()> {
        let (state, error, not_before): (&str, Option<&str>, Option<i64>) = match outcome {
            JobOutcome::Done => ("done", None, None),
            JobOutcome::Skipped(why) => ("skipped", Some(why), None),
            JobOutcome::Failed(error) => ("failed", Some(error), None),
            JobOutcome::Retry { error, at } => {
                ("pending", Some(error), Some(at.timestamp_millis()))
            }
        };
        write_tx!(self, |tx| {
            sqlx::query(
                "UPDATE jobs SET state = $1, last_error = $2, lease_until = NULL,
                     not_before = COALESCE($3, not_before), updated_at = $4
                 WHERE id = $5",
            )
            .bind(state)
            .bind(error)
            .bind(not_before)
            .bind(now_ms())
            .bind(id)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn list_jobs(&self, filter: &JobFilter) -> Result<Vec<JobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE id > $1 AND ($2::TEXT IS NULL OR state = $2)
               AND ($3::BIGINT IS NULL OR version_seq = $3)
             ORDER BY id LIMIT $4"
        )))
        .bind(filter.after_id)
        .bind(filter.state.map(JobState::as_str))
        .bind(filter.version_seq)
        .bind(i64::from(filter.limit.clamp(1, 1000)))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(job_from_row)
        .collect()
    }

    async fn job_counts(&self) -> Result<Vec<(JobState, u64)>> {
        let rows: Vec<(String, i64)> =
            sqlx::query_as("SELECT state, COUNT(*) FROM jobs GROUP BY state")
                .fetch_all(&self.pool)
                .await
                .map_err(db)?;
        Ok(rows
            .into_iter()
            .filter_map(|(state, n)| JobState::parse(&state).map(|s| (s, n.max(0) as u64)))
            .collect())
    }

    async fn retry_job(&self, id: i64) -> Result<bool> {
        write_tx!(self, |tx| {
            let now = now_ms();
            let done = sqlx::query(
                "UPDATE jobs SET state = 'pending', attempts = 0, not_before = $1,
                     lease_until = NULL, last_error = NULL, updated_at = $1
                 WHERE id = $2 AND state IN ('failed', 'skipped')",
            )
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn prune_jobs(&self, before: DateTime<Utc>) -> Result<u64> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "DELETE FROM jobs WHERE state IN ('done', 'skipped', 'failed') AND updated_at < $1",
            )
            .bind(before.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected())
        })
    }

    async fn put_object_media(&self, media: &MediaRecord) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "INSERT INTO object_media (version_seq, kind, width, height, duration_ms, pages,
                     format, blurhash, thumbhash, probed_at)
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10
                 WHERE EXISTS (SELECT 1 FROM object_versions WHERE seq = $1)
                 ON CONFLICT (version_seq) DO UPDATE SET kind = EXCLUDED.kind,
                     width = EXCLUDED.width, height = EXCLUDED.height,
                     duration_ms = EXCLUDED.duration_ms, pages = EXCLUDED.pages,
                     format = EXCLUDED.format, blurhash = EXCLUDED.blurhash,
                     thumbhash = EXCLUDED.thumbhash, probed_at = EXCLUDED.probed_at",
            )
            .bind(media.version_seq)
            .bind(&media.kind)
            .bind(media.width.map(i64::from))
            .bind(media.height.map(i64::from))
            .bind(media.duration_ms.map(|v| v as i64))
            .bind(media.pages.map(i64::from))
            .bind(&media.format)
            .bind(&media.blurhash)
            .bind(&media.thumbhash)
            .bind(media.probed_at.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn object_media(&self, version_seq: i64) -> Result<Option<MediaRecord>> {
        let row = sqlx::query(
            "SELECT version_seq, kind, width, height, duration_ms, pages, format, blurhash,
                 thumbhash, probed_at FROM object_media WHERE version_seq = $1",
        )
        .bind(version_seq)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        row.as_ref().map(media_from_row).transpose()
    }

    async fn commit_variant(&self, variant: &VariantRecord) -> Result<bool> {
        let now = now_ms();
        write_tx!(self, |tx| {
            let exists: Option<i32> =
                sqlx::query_scalar("SELECT 1 FROM object_versions WHERE seq = $1")
                    .bind(variant.version_seq)
                    .fetch_optional(&mut *tx)
                    .await?;
            if exists.is_none() {
                return Ok(false);
            }
            // Release the blob of a variant this one replaces.
            sqlx::query(
                "UPDATE blobs SET ref_count = ref_count - 1, updated_at = $1
                 WHERE id = (SELECT blob_id FROM object_variants
                             WHERE version_seq = $2 AND name = $3)",
            )
            .bind(now)
            .bind(variant.version_seq)
            .bind(&variant.name)
            .execute(&mut *tx)
            .await?;
            let activated = sqlx::query(
                "UPDATE blobs SET state = 'active', ref_count = 1, updated_at = $1
                 WHERE id = $2 AND state = 'pending'",
            )
            .bind(now)
            .bind(variant.segment.blob_id.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if activated != 1 {
                return Err(StorageError::internal("variant blob is not pending").into());
            }
            sqlx::query(
                "INSERT INTO object_variants (version_seq, name, blob_id, content_type, format,
                     width, height, size, etag, policy_version, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                 ON CONFLICT (version_seq, name) DO UPDATE SET
                     blob_id = EXCLUDED.blob_id, content_type = EXCLUDED.content_type,
                     format = EXCLUDED.format, width = EXCLUDED.width, height = EXCLUDED.height,
                     size = EXCLUDED.size, etag = EXCLUDED.etag,
                     policy_version = EXCLUDED.policy_version, created_at = EXCLUDED.created_at",
            )
            .bind(variant.version_seq)
            .bind(&variant.name)
            .bind(variant.segment.blob_id.as_str())
            .bind(&variant.content_type)
            .bind(&variant.format)
            .bind(variant.width.map(i64::from))
            .bind(variant.height.map(i64::from))
            .bind(variant.segment.size as i64)
            .bind(&variant.etag)
            .bind(i64::from(variant.policy_version))
            .bind(now)
            .execute(&mut *tx)
            .await?;
            Ok(true)
        })
    }

    async fn list_variants(&self, version_seq: i64) -> Result<Vec<VariantRecord>> {
        sqlx::query(
            "SELECT v.version_seq, v.name, v.blob_id, v.content_type, v.format, v.width, v.height,
                 v.size, v.etag, v.policy_version, v.created_at, b.blake3, b.health,
                 b.format AS blob_format, b.key_id, b.wrapped_key
             FROM object_variants v JOIN blobs b ON b.id = v.blob_id
             WHERE v.version_seq = $1 ORDER BY v.name",
        )
        .bind(version_seq)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(variant_from_row)
        .collect()
    }

    // ---- usage & quotas ---------------------------------------------------

    async fn scope_usage(&self, scope: &QuotaScope) -> Result<ScopeUsage> {
        let (sql, convert): (String, fn(&PgRow) -> Result<ScopeUsage>) = match scope {
            QuotaScope::Tenant(_) => (
                format!("{TENANT_USAGE_SQL} WHERE t.id = $1"),
                tenant_usage_from,
            ),
            QuotaScope::Bucket(_) => (
                format!("{BUCKET_USAGE_SQL} WHERE b.id = $1"),
                bucket_usage_from,
            ),
        };
        let row = sqlx::query(AssertSqlSafe(sql))
            .bind(scope.id())
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;
        match row {
            Some(row) => convert(&row),
            None => Ok(ScopeUsage {
                scope: scope.clone(),
                name: None,
                tenant_id: None,
                usage: Usage::default(),
                quota: None,
            }),
        }
    }

    async fn list_usage(&self) -> Result<Vec<ScopeUsage>> {
        let mut tx = self.begin_snapshot().await?;
        let mut all = Vec::new();
        for row in sqlx::query(AssertSqlSafe(format!("{TENANT_USAGE_SQL} ORDER BY t.id")))
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?
        {
            all.push(tenant_usage_from(&row)?);
        }
        for row in sqlx::query(AssertSqlSafe(format!("{BUCKET_USAGE_SQL} ORDER BY b.name")))
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?
        {
            all.push(bucket_usage_from(&row)?);
        }
        tx.commit().await.map_err(db)?;
        Ok(all)
    }

    async fn quotas_for_write(
        &self,
        tenant_id: &TenantId,
        bucket_id: &BucketId,
    ) -> Result<Vec<QuotaState>> {
        Ok(quota_states(&self.pool, tenant_id, bucket_id).await?)
    }

    async fn set_quota(&self, scope: &QuotaScope, quota: Option<Quota>) -> Result<()> {
        let quota = quota.filter(|q| !q.is_unlimited());
        write_tx!(self, |tx| {
            match quota {
                Some(quota) => {
                    let as_i64 = |v: Option<u64>| v.map(|v| v.min(i64::MAX as u64) as i64);
                    sqlx::query(
                        "INSERT INTO quotas (scope, scope_id, max_bytes, max_objects, updated_at)
                         VALUES ($1, $2, $3, $4, $5)
                         ON CONFLICT (scope, scope_id) DO UPDATE SET
                             max_bytes = EXCLUDED.max_bytes,
                             max_objects = EXCLUDED.max_objects,
                             updated_at = EXCLUDED.updated_at",
                    )
                    .bind(scope.kind())
                    .bind(scope.id())
                    .bind(as_i64(quota.max_bytes))
                    .bind(as_i64(quota.max_objects))
                    .bind(now_ms())
                    .execute(&mut *tx)
                    .await?;
                }
                None => {
                    sqlx::query("DELETE FROM quotas WHERE scope = $1 AND scope_id = $2")
                        .bind(scope.kind())
                        .bind(scope.id())
                        .execute(&mut *tx)
                        .await?;
                }
            }
            Ok(())
        })
    }

    // ---- objects ----------------------------------------------------------

    async fn commit_version(&self, commit: CommitVersion) -> Result<CommittedVersion> {
        let now = now_ms();
        write_tx!(self, |tx| {
            let versioning =
                bucket_versioning(&mut tx, &commit.bucket_id, &commit.bucket_name).await?;
            // Read inside the transaction: SSI detects a concurrent write that
            // would push a scope over its quota.
            let quotas_before =
                quota_states(&mut *tx, &commit.tenant_id, &commit.bucket_id).await?;

            if let Some(upload_id) = &commit.completes_upload {
                let found: Option<i32> = sqlx::query_scalar(
                    "SELECT 1 FROM multipart_uploads
                     WHERE upload_id = $1 AND bucket_id = $2 AND object_key = $3",
                )
                .bind(upload_id)
                .bind(commit.bucket_id.as_str())
                .bind(&commit.key)
                .fetch_optional(&mut *tx)
                .await?;
                if found.is_none() {
                    return Err(StorageError::NoSuchUpload {
                        upload_id: upload_id.clone(),
                    }
                    .into());
                }
            }

            // Preconditions are evaluated inside the transaction, so they are
            // atomic with respect to concurrent writers of the same key.
            let latest: Option<(String, i64)> = sqlx::query_as(
                "SELECT etag, is_delete_marker FROM object_versions
                 WHERE bucket_id = $1 AND object_key = $2 AND is_latest = 1",
            )
            .bind(commit.bucket_id.as_str())
            .bind(&commit.key)
            .fetch_optional(&mut *tx)
            .await?;
            let live_etag = latest.and_then(|(etag, marker)| (marker == 0).then_some(etag));
            if commit.precondition.if_none_match_any && live_etag.is_some() {
                return Err(StorageError::PreconditionFailed.into());
            }
            if let (Some(candidates), Some(etag)) = (&commit.precondition.if_none_match, &live_etag)
                && storage_core::object::etag_matches(candidates, etag)
            {
                return Err(StorageError::PreconditionFailed.into());
            }
            if let Some(candidates) = &commit.precondition.if_match {
                match &live_etag {
                    None => {
                        return Err(StorageError::NoSuchKey {
                            bucket: commit.bucket_name.clone(),
                            key: commit.key.clone(),
                            delete_marker_version: None,
                        }
                        .into());
                    }
                    Some(etag) if !storage_core::object::etag_matches(candidates, etag) => {
                        return Err(StorageError::PreconditionFailed.into());
                    }
                    Some(_) => {}
                }
            }

            let object_id = object_id_for(
                &mut tx,
                &commit.tenant_id,
                &commit.bucket_id,
                &commit.key,
                now,
            )
            .await?;
            let version_id = match versioning {
                VersioningState::Enabled => new_version_id(),
                VersioningState::Unversioned | VersioningState::Suspended => {
                    // At most one "null" version per key: the new write replaces it.
                    if let Some(seq) =
                        null_version_seq(&mut tx, &commit.bucket_id, &commit.key).await?
                    {
                        remove_version(&mut tx, seq, now).await?;
                    }
                    NULL_VERSION_ID.to_owned()
                }
            };
            clear_latest(&mut tx, &commit.bucket_id, &commit.key).await?;

            let seq = insert_version(
                &mut tx,
                NewVersionRow {
                    object_id: &object_id,
                    tenant_id: &commit.tenant_id,
                    bucket_id: &commit.bucket_id,
                    key: &commit.key,
                    version_id: &version_id,
                    is_delete_marker: false,
                    size: commit.size,
                    etag: &commit.etag,
                    content_hash: commit.content_hash.as_deref(),
                    checksum: commit
                        .checksum
                        .as_ref()
                        .map(|c| (c.algorithm.as_str(), c.value.as_str())),
                    attributes: to_json(&commit.attributes)?,
                    tags: tags_json(&commit.tags)?,
                    parts_count: commit.parts_count,
                    storage_class: commit.attributes.storage_class(),
                    intent: commit.attributes.intent.as_deref(),
                    last_modified: now,
                },
            )
            .await?;
            if commit.tier_move {
                placement::queue_tier_move(&mut tx, seq, commit.attributes.storage_class(), now)
                    .await?;
            }

            for (ordinal, source) in commit.segments.iter().enumerate() {
                let (blob_id, sql) = match source {
                    SegmentSource::Pending(id) => (
                        id,
                        "UPDATE blobs SET state = 'active', ref_count = 1, updated_at = $1
                         WHERE id = $2 AND state = 'pending'",
                    ),
                    SegmentSource::Existing(id) => (
                        id,
                        "UPDATE blobs SET ref_count = ref_count + 1, updated_at = $1
                         WHERE id = $2 AND state = 'active'",
                    ),
                };
                let updated = sqlx::query(sql)
                    .bind(now)
                    .bind(blob_id.as_str())
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if updated != 1 {
                    return Err(StorageError::BlobUnavailable {
                        blob_id: blob_id.to_string(),
                    }
                    .into());
                }
                sqlx::query(
                    "INSERT INTO version_segments (version_seq, ordinal, blob_id)
                     VALUES ($1, $2, $3)",
                )
                .bind(seq)
                .bind(ordinal as i64)
                .bind(blob_id.as_str())
                .execute(&mut *tx)
                .await?;
            }

            if let Some(upload_id) = &commit.completes_upload {
                release_upload(&mut tx, upload_id, now).await?;
            }

            // Counters were updated by triggers; a write that leaves a scope
            // over its quota (and grew it) rolls back.
            if !quotas_before.is_empty() {
                let after = quota_states(&mut *tx, &commit.tenant_id, &commit.bucket_id).await?;
                enforce_quotas(&quotas_before, &after)?;
            }

            push_event(
                &mut tx,
                &StorageEvent::ObjectCreated {
                    tenant_id: commit.tenant_id.to_string(),
                    bucket: commit.bucket_name.clone(),
                    key: commit.key.clone(),
                    object_id: object_id.to_string(),
                    version_id: version_id.clone(),
                    size: commit.size,
                    etag: commit.etag.clone(),
                    intent: commit.attributes.intent.clone(),
                },
            )
            .await?;

            Ok(CommittedVersion {
                object_id,
                version_id,
                last_modified: ts(now),
                versioning,
            })
        })
    }

    async fn get_version(
        &self,
        bucket_id: &BucketId,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<Option<ObjectVersion>> {
        // One read transaction = one consistent snapshot for row + segments.
        let mut tx = self.begin_snapshot().await?;
        let row = match version_id {
            None => {
                sqlx::query(AssertSqlSafe(format!(
                    "SELECT {VERSION_COLUMNS} FROM object_versions
                 WHERE bucket_id = $1 AND object_key = $2 AND is_latest = 1"
                )))
                .bind(bucket_id.as_str())
                .bind(key)
                .fetch_optional(&mut *tx)
                .await
            }
            Some(version_id) => {
                sqlx::query(AssertSqlSafe(format!(
                    "SELECT {VERSION_COLUMNS} FROM object_versions
                 WHERE bucket_id = $1 AND object_key = $2 AND version_id = $3"
                )))
                .bind(bucket_id.as_str())
                .bind(key)
                .bind(version_id)
                .fetch_optional(&mut *tx)
                .await
            }
        }
        .map_err(db)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut version = version_from_row(&row)?;
        let segments = sqlx::query(
            "SELECT s.blob_id, b.size, b.blake3, b.health, b.format AS blob_format, b.key_id, b.wrapped_key
             FROM version_segments s
             JOIN blobs b ON b.id = s.blob_id
             WHERE s.version_seq = $1 ORDER BY s.ordinal",
        )
        .bind(version.seq)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        version.segments = segments
            .iter()
            .map(|r| -> Result<Segment> {
                let id: String = r.try_get(0).map_err(db)?;
                Ok(Segment {
                    blob_id: BlobId::parse(&id)
                        .ok_or_else(|| StorageError::internal("invalid blob id in metadata"))?,
                    size: r.try_get::<i64, _>(1).map_err(db)? as u64,
                    blake3: r.try_get(2).map_err(db)?,
                    health: BlobHealthState::parse(&r.try_get::<String, _>(3).map_err(db)?)
                        .ok_or_else(|| StorageError::internal("invalid blob health in metadata"))?,
                    format: blob_format(r, "blob_format")?,
                    key: wrapped_key(r, "key_id", "wrapped_key")?,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Some(version))
    }

    async fn delete_object(&self, request: DeleteObjectRequest) -> Result<DeleteObjectOutcome> {
        let now = now_ms();
        let DeleteObjectRequest {
            tenant_id,
            bucket_id,
            bucket_name,
            key,
            version_id,
            precondition,
        } = request;
        write_tx!(self, |tx| {
            let versioning = bucket_versioning(&mut tx, &bucket_id, &bucket_name).await?;
            if let DeletePrecondition::LatestSeq(expected) = precondition {
                let latest: Option<i64> = sqlx::query_scalar(
                    "SELECT seq FROM object_versions
                     WHERE bucket_id = $1 AND object_key = $2 AND is_latest = 1",
                )
                .bind(bucket_id.as_str())
                .bind(&key)
                .fetch_optional(&mut *tx)
                .await?;
                if latest != Some(expected) {
                    return Err(StorageError::PreconditionFailed.into());
                }
            }

            let outcome = if let Some(version_id) = &version_id {
                // Permanent deletion of one specific version.
                let found: Option<(i64, i64, i64)> = sqlx::query_as(
                    "SELECT seq, is_latest, is_delete_marker FROM object_versions
                     WHERE bucket_id = $1 AND object_key = $2 AND version_id = $3",
                )
                .bind(bucket_id.as_str())
                .bind(&key)
                .bind(version_id)
                .fetch_optional(&mut *tx)
                .await?;
                match found.map(|(seq, latest, marker)| (seq, latest != 0, marker != 0)) {
                    None => DeleteObjectOutcome {
                        version_id: Some(version_id.clone()),
                        delete_marker: false,
                    },
                    Some((_, true, _)) if precondition == DeletePrecondition::NotLatest => {
                        return Err(StorageError::PreconditionFailed.into());
                    }
                    Some((seq, was_latest, was_marker)) => {
                        remove_version(&mut tx, seq, now).await?;
                        if was_latest {
                            sqlx::query(
                                "UPDATE object_versions SET is_latest = 1 WHERE seq =
                                   (SELECT MAX(seq) FROM object_versions
                                    WHERE bucket_id = $1 AND object_key = $2)",
                            )
                            .bind(bucket_id.as_str())
                            .bind(&key)
                            .execute(&mut *tx)
                            .await?;
                        }
                        drop_object_if_empty(&mut tx, &bucket_id, &key).await?;
                        push_event(
                            &mut tx,
                            &StorageEvent::ObjectDeleted {
                                tenant_id: tenant_id.to_string(),
                                bucket: bucket_name.clone(),
                                key: key.clone(),
                                version_id: version_id.clone(),
                            },
                        )
                        .await?;
                        DeleteObjectOutcome {
                            version_id: Some(version_id.clone()),
                            delete_marker: was_marker,
                        }
                    }
                }
            } else if versioning == VersioningState::Unversioned {
                if let Some(seq) = null_version_seq(&mut tx, &bucket_id, &key).await? {
                    remove_version(&mut tx, seq, now).await?;
                    drop_object_if_empty(&mut tx, &bucket_id, &key).await?;
                    push_event(
                        &mut tx,
                        &StorageEvent::ObjectDeleted {
                            tenant_id: tenant_id.to_string(),
                            bucket: bucket_name.clone(),
                            key: key.clone(),
                            version_id: NULL_VERSION_ID.to_owned(),
                        },
                    )
                    .await?;
                }
                DeleteObjectOutcome::default()
            } else {
                // Versioned delete: place a delete marker on top.
                let marker_id = if versioning == VersioningState::Enabled {
                    new_version_id()
                } else {
                    if let Some(seq) = null_version_seq(&mut tx, &bucket_id, &key).await? {
                        remove_version(&mut tx, seq, now).await?;
                    }
                    NULL_VERSION_ID.to_owned()
                };
                let object_id = object_id_for(&mut tx, &tenant_id, &bucket_id, &key, now).await?;
                clear_latest(&mut tx, &bucket_id, &key).await?;
                insert_version(
                    &mut tx,
                    NewVersionRow {
                        object_id: &object_id,
                        tenant_id: &tenant_id,
                        bucket_id: &bucket_id,
                        key: &key,
                        version_id: &marker_id,
                        is_delete_marker: true,
                        size: 0,
                        etag: "",
                        content_hash: None,
                        checksum: None,
                        attributes: "{}".to_owned(),
                        tags: None,
                        parts_count: None,
                        storage_class: "STANDARD",
                        intent: None,
                        last_modified: now,
                    },
                )
                .await?;
                push_event(
                    &mut tx,
                    &StorageEvent::DeleteMarkerCreated {
                        tenant_id: tenant_id.to_string(),
                        bucket: bucket_name.clone(),
                        key: key.clone(),
                        version_id: marker_id.clone(),
                    },
                )
                .await?;
                DeleteObjectOutcome {
                    version_id: Some(marker_id),
                    delete_marker: true,
                }
            };
            Ok(outcome)
        })
    }

    async fn scan_objects(
        &self,
        bucket_id: &BucketId,
        start: &KeyStart,
        end: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ObjectSummary>> {
        let sql = format!(
            "SELECT object_key, size, etag, last_modified, storage_class FROM object_versions
             WHERE bucket_id = $1 AND is_latest = 1 AND is_delete_marker = 0
               AND object_key {} $2 {}
             ORDER BY object_key LIMIT $3",
            if start.inclusive { ">=" } else { ">" },
            if end.is_some() {
                "AND object_key < $4"
            } else {
                ""
            },
        );
        let mut query = sqlx::query(AssertSqlSafe(sql))
            .bind(bucket_id.as_str())
            .bind(&start.key)
            .bind(i64::from(limit));
        if let Some(end) = end {
            query = query.bind(end);
        }
        query
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .iter()
            .map(object_summary_from_row)
            .collect()
    }

    async fn scan_versions(
        &self,
        bucket_id: &BucketId,
        start: &VersionStart,
        end: Option<&str>,
        limit: u32,
    ) -> Result<Vec<VersionSummary>> {
        // Both pages from one snapshot (SQLite reads them from the pool).
        let mut tx = self.begin_snapshot().await?;
        let mut out = Vec::new();
        if let Some(after_seq) = start.after_seq {
            // Remaining (older) versions of the cursor key first.
            let rows = sqlx::query(AssertSqlSafe(format!(
                "SELECT {VERSION_SUMMARY_COLUMNS} FROM object_versions
                 WHERE bucket_id = $1 AND object_key = $2 AND seq < $3
                 ORDER BY seq DESC LIMIT $4"
            )))
            .bind(bucket_id.as_str())
            .bind(&start.key)
            .bind(after_seq)
            .bind(i64::from(limit))
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
            for row in &rows {
                out.push(version_summary_from_row(row)?);
            }
        }
        let remaining = limit as usize - out.len().min(limit as usize);
        if remaining > 0 {
            let inclusive = start.after_seq.is_none() && start.inclusive_key;
            let sql = format!(
                "SELECT {VERSION_SUMMARY_COLUMNS} FROM object_versions
                 WHERE bucket_id = $1 AND object_key {} $2 {}
                 ORDER BY object_key, seq DESC LIMIT $3",
                if inclusive { ">=" } else { ">" },
                if end.is_some() {
                    "AND object_key < $4"
                } else {
                    ""
                },
            );
            let mut query = sqlx::query(AssertSqlSafe(sql))
                .bind(bucket_id.as_str())
                .bind(&start.key)
                .bind(remaining as i64);
            if let Some(end) = end {
                query = query.bind(end);
            }
            let rows = query.fetch_all(&mut *tx).await.map_err(db)?;
            for row in &rows {
                out.push(version_summary_from_row(row)?);
            }
        }
        tx.commit().await.map_err(db)?;
        Ok(out)
    }

    async fn set_version_tags(
        &self,
        bucket_id: &BucketId,
        key: &str,
        version_id: &str,
        tags: &[Tag],
    ) -> Result<()> {
        let tags = tags_json(tags)?;
        write_tx!(self, |tx| {
            sqlx::query(
                "UPDATE object_versions SET tags = $1
                 WHERE bucket_id = $2 AND object_key = $3 AND version_id = $4
                   AND is_delete_marker = 0",
            )
            .bind(&tags)
            .bind(bucket_id.as_str())
            .bind(key)
            .bind(version_id)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    // ---- multipart --------------------------------------------------------

    async fn insert_upload(&self, upload: &MultipartUpload) -> Result<()> {
        let attributes = to_json(&upload.attributes)?;
        let tags = tags_json(&upload.tags)?;
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO multipart_uploads (upload_id, tenant_id, bucket_id, owner_id,
                     object_key, attributes, tags, checksum_algorithm, initiated)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(&upload.upload_id)
            .bind(upload.tenant_id.as_str())
            .bind(upload.bucket_id.as_str())
            .bind(upload.owner_id.as_str())
            .bind(&upload.key)
            .bind(&attributes)
            .bind(&tags)
            .bind(upload.checksum_algorithm.map(|a| a.as_str()))
            .bind(upload.initiated.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn get_upload(&self, upload_id: &str) -> Result<Option<MultipartUpload>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {UPLOAD_COLUMNS} FROM multipart_uploads WHERE upload_id = $1"
        )))
        .bind(upload_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(|row| upload_from_row(&row))
        .transpose()
    }

    async fn attach_part(&self, part: AttachPart) -> Result<()> {
        let now = now_ms();
        write_tx!(self, |tx| {
            let exists: Option<i32> =
                sqlx::query_scalar("SELECT 1 FROM multipart_uploads WHERE upload_id = $1")
                    .bind(&part.upload_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if exists.is_none() {
                return Err(StorageError::NoSuchUpload {
                    upload_id: part.upload_id.clone(),
                }
                .into());
            }
            let blob = match &part.blob {
                Some(SegmentSource::Pending(blob)) => {
                    let updated = sqlx::query(
                        "UPDATE blobs SET state = 'active', ref_count = 1, updated_at = $1
                         WHERE id = $2 AND state = 'pending'",
                    )
                    .bind(now)
                    .bind(blob.as_str())
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                    if updated != 1 {
                        return Err(StorageError::internal(format!(
                            "part blob {blob} is not pending"
                        ))
                        .into());
                    }
                    Some(blob)
                }
                Some(SegmentSource::Existing(blob)) => {
                    // Shared with the copy source; GC never resurrects a
                    // blob that is already being deleted.
                    let updated = sqlx::query(
                        "UPDATE blobs SET ref_count = ref_count + 1, updated_at = $1
                         WHERE id = $2 AND state = 'active'",
                    )
                    .bind(now)
                    .bind(blob.as_str())
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                    if updated != 1 {
                        return Err(StorageError::BlobUnavailable {
                            blob_id: blob.to_string(),
                        }
                        .into());
                    }
                    Some(blob)
                }
                None => None,
            };
            // Release the blob of a previous upload of the same part number.
            sqlx::query(
                "UPDATE blobs SET ref_count = ref_count - 1, updated_at = $1
                 WHERE id = (SELECT blob_id FROM multipart_parts
                             WHERE upload_id = $2 AND part_number = $3)",
            )
            .bind(now)
            .bind(&part.upload_id)
            .bind(i64::from(part.part_number))
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO multipart_parts (upload_id, part_number, blob_id, size, etag, blake3,
                                              checksum_algorithm, checksum_value, last_modified)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                 ON CONFLICT (upload_id, part_number) DO UPDATE SET
                    blob_id = EXCLUDED.blob_id, size = EXCLUDED.size, etag = EXCLUDED.etag,
                    blake3 = EXCLUDED.blake3, checksum_algorithm = EXCLUDED.checksum_algorithm,
                    checksum_value = EXCLUDED.checksum_value,
                    last_modified = EXCLUDED.last_modified",
            )
            .bind(&part.upload_id)
            .bind(i64::from(part.part_number))
            .bind(blob.map(|b| b.as_str()))
            .bind(part.size as i64)
            .bind(&part.etag)
            .bind(&part.blake3)
            .bind(part.checksum.as_ref().map(|c| c.algorithm.as_str()))
            .bind(part.checksum.as_ref().map(|c| c.value.as_str()))
            .bind(now)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn list_parts(
        &self,
        upload_id: &str,
        after_part: u32,
        limit: u32,
    ) -> Result<Vec<MultipartPart>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {PART_COLUMNS} FROM multipart_parts
             WHERE upload_id = $1 AND part_number > $2 ORDER BY part_number LIMIT $3"
        )))
        .bind(upload_id)
        .bind(i64::from(after_part))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(part_from_row)
        .collect()
    }

    async fn abort_upload(&self, upload_id: &str) -> Result<bool> {
        write_tx!(self, |tx| {
            release_upload(&mut tx, upload_id, now_ms()).await
        })
    }

    async fn list_uploads(
        &self,
        bucket_id: &BucketId,
        prefix: &str,
        after_key: Option<&str>,
        after_upload_id: Option<&str>,
        limit: u32,
    ) -> Result<Vec<MultipartUpload>> {
        let end = storage_core::object::prefix_successor(prefix);
        let (cursor_sql, key) = match (after_key, after_upload_id) {
            (Some(key), Some(_)) => (
                "AND (object_key > $2 OR (object_key = $2 AND upload_id > $3))",
                key,
            ),
            (Some(key), None) => ("AND object_key > $2 AND $3::TEXT IS NOT NULL", key),
            (None, _) => ("AND object_key >= $2 AND $3::TEXT IS NOT NULL", prefix),
        };
        let sql = format!(
            "SELECT {UPLOAD_COLUMNS} FROM multipart_uploads
             WHERE bucket_id = $1 {cursor_sql} AND object_key >= $4 {}
             ORDER BY object_key, upload_id LIMIT $5",
            if end.is_some() {
                "AND object_key < $6"
            } else {
                ""
            },
        );
        let mut query = sqlx::query(AssertSqlSafe(sql))
            .bind(bucket_id.as_str())
            .bind(key)
            .bind(after_upload_id.unwrap_or(""))
            .bind(prefix)
            .bind(i64::from(limit));
        if let Some(end) = &end {
            query = query.bind(end);
        }
        query
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .iter()
            .map(upload_from_row)
            .collect()
    }

    async fn list_stale_uploads(
        &self,
        initiated_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT upload_id FROM multipart_uploads WHERE initiated < $1
             ORDER BY initiated LIMIT $2",
        )
        .bind(initiated_before.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)
    }

    // ---- audit ------------------------------------------------------------

    async fn insert_audit_events(&self, events: &[AuditEvent]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        write_tx!(self, |tx| {
            for event in events {
                sqlx::query(
                    "INSERT INTO audit_events (occurred_at, actor_kind, actor_id, source_ip,
                         tenant_id, action, resource, outcome, detail, request_id)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                )
                .bind(event.occurred_at.timestamp_millis())
                .bind(event.actor.kind.as_str())
                .bind(event.actor.id.as_deref())
                .bind(event.actor.source_ip.as_deref())
                .bind(event.tenant_id.as_ref().map(|t| t.as_str()))
                .bind(&event.action)
                .bind(event.resource.as_deref())
                .bind(event.outcome.as_str())
                .bind(event.detail.as_ref().map(|d| d.to_string()))
                .bind(event.request_id.as_deref())
                .execute(&mut *tx)
                .await?;
            }
            Ok(())
        })
    }

    async fn list_audit_events(&self, query: &AuditQuery) -> Result<Vec<AuditRecord>> {
        let mut sql = String::from(
            "SELECT id, occurred_at, actor_kind, actor_id, source_ip, tenant_id, action, resource,
                    outcome, detail, request_id
             FROM audit_events WHERE 1 = 1",
        );
        let mut n = 0;
        let mut next = || {
            n += 1;
            format!("${n}")
        };
        if query.before_id.is_some() {
            sql.push_str(&format!(" AND id < {}", next()));
        }
        if query.since.is_some() {
            sql.push_str(&format!(" AND occurred_at >= {}", next()));
        }
        // `access-key.` / `access-key.*` select a whole area; anything else
        // must match exactly. The prefix is matched with substr, not LIKE, so
        // `%` and `_` in user input have no special meaning.
        let action_prefix = query.action.as_deref().and_then(|a| {
            a.strip_suffix('*')
                .or_else(|| a.ends_with('.').then_some(a))
        });
        match (&query.action, action_prefix) {
            (Some(_), Some(_)) => {
                let p = next();
                sql.push_str(&format!(" AND substr(action, 1, length({p})) = {p}"));
            }
            (Some(_), None) => sql.push_str(&format!(" AND action = {}", next())),
            _ => {}
        }
        if query.actor_id.is_some() {
            sql.push_str(&format!(" AND actor_id = {}", next()));
        }
        if query.outcome.is_some() {
            sql.push_str(&format!(" AND outcome = {}", next()));
        }
        sql.push_str(&format!(" ORDER BY id DESC LIMIT {}", next()));

        let mut q = sqlx::query(AssertSqlSafe(sql));
        if let Some(before) = query.before_id {
            q = q.bind(before);
        }
        if let Some(since) = query.since {
            q = q.bind(since.timestamp_millis());
        }
        match (&query.action, action_prefix) {
            (Some(_), Some(prefix)) => q = q.bind(prefix.to_owned()),
            (Some(action), None) => q = q.bind(action.clone()),
            _ => {}
        }
        if let Some(actor) = &query.actor_id {
            q = q.bind(actor.clone());
        }
        if let Some(outcome) = query.outcome {
            q = q.bind(outcome.as_str());
        }
        q = q.bind(i64::from(query.limit.clamp(1, 1000)));
        q.fetch_all(&self.pool)
            .await
            .map_err(db)?
            .iter()
            .map(audit_from_row)
            .collect()
    }

    async fn prune_audit_events(&self, before: DateTime<Utc>) -> Result<u64> {
        write_tx!(self, |tx| {
            Ok(
                sqlx::query("DELETE FROM audit_events WHERE occurred_at < $1")
                    .bind(before.timestamp_millis())
                    .execute(&mut *tx)
                    .await?
                    .rows_affected(),
            )
        })
    }

    // ---- outbox -----------------------------------------------------------

    async fn fetch_outbox(&self, limit: u32) -> Result<Vec<OutboxEvent>> {
        sqlx::query(
            "SELECT id, payload, created_at, attempts FROM outbox_events
             WHERE processed_at IS NULL AND attempts < $1 ORDER BY id LIMIT $2",
        )
        .bind(i64::from(OUTBOX_MAX_ATTEMPTS))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(outbox_from_row)
        .collect()
    }

    async fn complete_outbox(&self, ids: &[i64]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let now = now_ms();
        write_tx!(self, |tx| {
            sqlx::query("UPDATE outbox_events SET processed_at = $1 WHERE id = ANY($2)")
                .bind(now)
                .bind(ids)
                .execute(&mut *tx)
                .await?;
            Ok(())
        })
    }

    async fn fail_outbox(&self, id: i64, error: &str) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query(
                "UPDATE outbox_events SET attempts = attempts + 1, last_error = $1 WHERE id = $2",
            )
            .bind(error)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn prune_outbox(&self, processed_before: DateTime<Utc>) -> Result<u64> {
        write_tx!(self, |tx| {
            Ok(sqlx::query(
                "DELETE FROM outbox_events WHERE processed_at IS NOT NULL AND processed_at < $1",
            )
            .bind(processed_before.timestamp_millis())
            .execute(&mut *tx)
            .await?
            .rows_affected())
        })
    }
}

fn audit_from_row(row: &PgRow) -> Result<AuditRecord> {
    let get = |name: &str| -> Result<Option<String>> { row.try_get(name).map_err(db) };
    let kind: String = row.try_get("actor_kind").map_err(db)?;
    let outcome: String = row.try_get("outcome").map_err(db)?;
    let occurred_at: i64 = row.try_get("occurred_at").map_err(db)?;
    let detail = get("detail")?
        .map(|d| serde_json::from_str(&d))
        .transpose()
        .map_err(|e| StorageError::Metadata(format!("corrupt audit detail: {e}")))?;
    Ok(AuditRecord {
        id: row.try_get("id").map_err(db)?,
        event: AuditEvent {
            occurred_at: DateTime::from_timestamp_millis(occurred_at)
                .ok_or_else(|| StorageError::Metadata("corrupt audit timestamp".into()))?,
            actor: Actor {
                kind: ActorKind::parse(&kind)
                    .ok_or_else(|| StorageError::Metadata(format!("unknown actor kind {kind}")))?,
                id: get("actor_id")?,
                source_ip: get("source_ip")?,
            },
            tenant_id: get("tenant_id")?.map(TenantId::from_raw),
            action: row.try_get("action").map_err(db)?,
            resource: get("resource")?,
            outcome: AuditOutcome::parse(&outcome)
                .ok_or_else(|| StorageError::Metadata(format!("unknown outcome {outcome}")))?,
            detail,
            request_id: get("request_id")?,
        },
    })
}

/// Same dead-letter threshold as the SQLite store.
use crate::sqlite::OUTBOX_MAX_ATTEMPTS;
