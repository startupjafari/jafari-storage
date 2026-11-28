//! PostgreSQL implementation of the placement registry (mirrors
//! `sqlite/placement.rs`). Writes go through the SERIALIZABLE + retry
//! helper, so concurrent nodes see one consistent registry.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    BackendRecord, BlobLocation, BlobTierRefs, ErasureBlob, ErasureLayout, LayoutCandidate,
    LocatedBlob, Location, LocationHealth, LocationState, LocationUsage, MAX_HEALTH_LOCATIONS,
    MigrationMode, MigrationProgress, MigrationRecord, MigrationState, NodeInfo, NodeState,
    PlacementStore, ShardCandidate, ShardLocation, TierMove, TransitionVersion, VersionBlobs,
    VersionHealthFacts,
};
use storage_core::types::{BlobId, BlobRecord, BucketId, TenantId};

use super::rows::{BLOB_COLUMNS, blob_from_row, ts};
use super::{PgError, PgMetadataStore, PgResult, db, now_ms};

/// The database's clock in milliseconds: leases compare against one clock
/// for every node.
const DB_NOW_MS: &str = "(EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::BIGINT";

fn corrupt(what: &str) -> StorageError {
    StorageError::Metadata(format!("corrupt {what} row"))
}

fn col<'r, T>(row: &'r PgRow, name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.try_get(name).map_err(db)
}

fn node_from_row(row: &PgRow) -> Result<NodeInfo> {
    Ok(NodeInfo {
        id: col(row, "id")?,
        url: col(row, "url")?,
        zone: col(row, "zone")?,
        jurisdiction: col(row, "jurisdiction")?,
        weight: col::<i64>(row, "weight")? as u32,
        state: NodeState::parse(&col::<String>(row, "state")?).ok_or_else(|| corrupt("node"))?,
        capacity_total: col::<Option<i64>>(row, "capacity_total")?.map(|v| v as u64),
        capacity_available: col::<Option<i64>>(row, "capacity_available")?.map(|v| v as u64),
        version: col(row, "version")?,
        started_at: ts(col(row, "started_at")?),
        heartbeat_at: ts(col(row, "heartbeat_at")?),
    })
}

fn location_from_row(row: &PgRow) -> Result<BlobLocation> {
    Ok(BlobLocation {
        blob_id: BlobId::parse(&col::<String>(row, "blob_id")?)
            .ok_or_else(|| corrupt("location"))?,
        location: Location::parse(&col::<String>(row, "location")?)
            .ok_or_else(|| corrupt("location"))?,
        state: LocationState::parse(&col::<String>(row, "state")?)
            .ok_or_else(|| corrupt("location state"))?,
        verified_at: col::<Option<i64>>(row, "verified_at")?.map(ts),
        created_at: ts(col(row, "created_at")?),
    })
}

const BACKEND_COLUMNS: &str = "id, name, kind, endpoint, region, bucket, prefix, path_style, \
     access_key, sealed_secret, jurisdiction, enabled, created_at";

fn backend_from_row(row: &PgRow) -> Result<BackendRecord> {
    Ok(BackendRecord {
        id: col(row, "id")?,
        name: col(row, "name")?,
        kind: col(row, "kind")?,
        endpoint: col(row, "endpoint")?,
        region: col(row, "region")?,
        bucket: col(row, "bucket")?,
        prefix: col(row, "prefix")?,
        path_style: col::<i64>(row, "path_style")? != 0,
        access_key: col(row, "access_key")?,
        sealed_secret: col(row, "sealed_secret")?,
        jurisdiction: col(row, "jurisdiction")?,
        enabled: col::<i64>(row, "enabled")? != 0,
        created_at: ts(col(row, "created_at")?),
    })
}

const MIGRATION_COLUMNS: &str = "id, tenant_id, bucket_id, bucket, prefix, backend_id, mode, \
     state, cursor, objects, blobs, bytes, skipped, error, created_by, created_at, updated_at";

fn migration_from_row(row: &PgRow) -> Result<MigrationRecord> {
    Ok(MigrationRecord {
        id: col(row, "id")?,
        tenant_id: TenantId::from_raw(col::<String>(row, "tenant_id")?),
        bucket_id: BucketId::from_raw(col::<String>(row, "bucket_id")?),
        bucket: col(row, "bucket")?,
        prefix: col(row, "prefix")?,
        backend_id: col(row, "backend_id")?,
        mode: MigrationMode::parse(&col::<String>(row, "mode")?)
            .ok_or_else(|| corrupt("migration mode"))?,
        state: MigrationState::parse(&col::<String>(row, "state")?)
            .ok_or_else(|| corrupt("migration state"))?,
        cursor: col(row, "cursor")?,
        objects: col::<i64>(row, "objects")? as u64,
        blobs: col::<i64>(row, "blobs")? as u64,
        bytes: col::<i64>(row, "bytes")? as u64,
        skipped: col::<i64>(row, "skipped")? as u64,
        error: col(row, "error")?,
        created_by: col(row, "created_by")?,
        created_at: ts(col(row, "created_at")?),
        updated_at: ts(col(row, "updated_at")?),
    })
}

impl PgMetadataStore {
    /// Attach the copies of each blob.
    async fn with_locations(&self, blobs: Vec<BlobRecord>) -> Result<Vec<LocatedBlob>> {
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = blobs.iter().map(|b| b.id.to_string()).collect();
        let rows = sqlx::query(
            "SELECT blob_id, location, state, verified_at, created_at FROM blob_locations
             WHERE blob_id = ANY($1) ORDER BY blob_id, location",
        )
        .bind(&ids)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut by_blob: HashMap<BlobId, Vec<BlobLocation>> = HashMap::new();
        for row in rows {
            let l = location_from_row(&row)?;
            by_blob.entry(l.blob_id.clone()).or_default().push(l);
        }
        Ok(blobs
            .into_iter()
            .map(|blob| LocatedBlob {
                locations: by_blob.remove(&blob.id).unwrap_or_default(),
                blob,
            })
            .collect())
    }
}

#[async_trait]
impl PlacementStore for PgMetadataStore {
    async fn heartbeat_node(&self, node: &NodeInfo) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO nodes (id, url, zone, jurisdiction, weight, state, capacity_total,
                                    capacity_available, version, started_at, heartbeat_at)
                 VALUES ($1, $2, $3, $4, $5, 'active', $6, $7, $8, $9, $10)
                 ON CONFLICT (id) DO UPDATE SET
                    url = EXCLUDED.url, zone = EXCLUDED.zone,
                    jurisdiction = EXCLUDED.jurisdiction, weight = EXCLUDED.weight,
                    state = CASE WHEN nodes.state = 'removed' THEN 'active' ELSE nodes.state END,
                    capacity_total = EXCLUDED.capacity_total,
                    capacity_available = EXCLUDED.capacity_available,
                    version = EXCLUDED.version, started_at = EXCLUDED.started_at,
                    heartbeat_at = EXCLUDED.heartbeat_at",
            )
            .bind(&node.id)
            .bind(&node.url)
            .bind(&node.zone)
            .bind(&node.jurisdiction)
            .bind(i64::from(node.weight.max(1)))
            .bind(node.capacity_total.map(|v| v as i64))
            .bind(node.capacity_available.map(|v| v as i64))
            .bind(&node.version)
            .bind(node.started_at.timestamp_millis())
            .bind(node.heartbeat_at.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn list_nodes(&self) -> Result<Vec<NodeInfo>> {
        sqlx::query("SELECT * FROM nodes ORDER BY id")
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .iter()
            .map(node_from_row)
            .collect()
    }

    async fn set_node_state(&self, id: &str, state: NodeState) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query("UPDATE nodes SET state = $1 WHERE id = $2")
                .bind(state.as_str())
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn get_blob(&self, id: &BlobId) -> Result<Option<BlobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE id = $1"
        )))
        .bind(id.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .as_ref()
        .map(blob_from_row)
        .transpose()
    }

    async fn put_location(
        &self,
        blob_id: &BlobId,
        location: &Location,
        state: LocationState,
    ) -> Result<()> {
        let location = location.to_string();
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO blob_locations (blob_id, location, state, verified_at, created_at)
                 VALUES ($1, $2, $3, NULL, $4)
                 ON CONFLICT (blob_id, location) DO UPDATE SET state = EXCLUDED.state",
            )
            .bind(blob_id.as_str())
            .bind(&location)
            .bind(state.as_str())
            .bind(now_ms())
            .execute(&mut *tx)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(d) if d.is_foreign_key_violation() => {
                    PgError::Domain(StorageError::BlobUnavailable {
                        blob_id: blob_id.to_string(),
                    })
                }
                _ => PgError::Sql(e),
            })?;
            Ok(())
        })
    }

    async fn remove_location(&self, blob_id: &BlobId, location: &Location) -> Result<bool> {
        let location = location.to_string();
        write_tx!(self, |tx| {
            let done =
                sqlx::query("DELETE FROM blob_locations WHERE blob_id = $1 AND location = $2")
                    .bind(blob_id.as_str())
                    .bind(&location)
                    .execute(&mut *tx)
                    .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn mark_location_verified(
        &self,
        blob_id: &BlobId,
        location: &Location,
        state: LocationState,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let location = location.to_string();
        write_tx!(self, |tx| {
            sqlx::query(
                "UPDATE blob_locations SET state = $1, verified_at = $2
                 WHERE blob_id = $3 AND location = $4",
            )
            .bind(state.as_str())
            .bind(at.timestamp_millis())
            .bind(blob_id.as_str())
            .bind(&location)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn blob_locations(&self, blob_id: &BlobId) -> Result<Vec<BlobLocation>> {
        sqlx::query(
            "SELECT blob_id, location, state, verified_at, created_at FROM blob_locations
             WHERE blob_id = $1 ORDER BY location",
        )
        .bind(blob_id.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(location_from_row)
        .collect()
    }

    async fn adopt_unlocated_blobs(&self, location: &Location) -> Result<u64> {
        let location = location.to_string();
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "INSERT INTO blob_locations (blob_id, location, state, verified_at, created_at)
                 SELECT b.id, $1, 'ok', b.verified_at, $2 FROM blobs b
                 WHERE b.state IN ('pending', 'active')
                   AND NOT EXISTS (SELECT 1 FROM blob_locations l WHERE l.blob_id = b.id)
                   AND NOT EXISTS (SELECT 1 FROM blob_erasure e WHERE e.blob_id = b.id)
                 ON CONFLICT DO NOTHING",
            )
            .bind(&location)
            .bind(now_ms())
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected())
        })
    }

    async fn located_blobs(&self, after: Option<&BlobId>, limit: u32) -> Result<Vec<LocatedBlob>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE state = 'active' AND id > $1
             ORDER BY id LIMIT $2"
        )))
        .bind(after.map_or("", |a| a.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let blobs = rows.iter().map(blob_from_row).collect::<Result<Vec<_>>>()?;
        self.with_locations(blobs).await
    }

    async fn verify_candidates(
        &self,
        location: &Location,
        verified_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<LocatedBlob>> {
        // NULLS FIRST: never verified first (SQLite: `verified_at IS NOT NULL`).
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE id IN (
                 SELECT l.blob_id FROM blob_locations l
                 WHERE l.location = $1 AND (l.verified_at IS NULL OR l.verified_at < $2)
                 ORDER BY l.verified_at NULLS FIRST LIMIT $3)
             AND state = 'active'"
        )))
        .bind(location.to_string())
        .bind(verified_before.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let blobs = rows.iter().map(blob_from_row).collect::<Result<Vec<_>>>()?;
        self.with_locations(blobs).await
    }

    async fn location_usage(&self) -> Result<Vec<LocationUsage>> {
        let rows = sqlx::query(
            "SELECT l.location, COUNT(*) AS blobs, COALESCE(SUM(b.size), 0)::BIGINT AS bytes,
                    COALESCE(SUM(CASE WHEN l.state = 'damaged' THEN 1 ELSE 0 END), 0)::BIGINT
                        AS damaged
             FROM blob_locations l JOIN blobs b ON b.id = l.blob_id
             GROUP BY l.location ORDER BY l.location",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter()
            .map(|row| {
                Ok(LocationUsage {
                    location: col(row, "location")?,
                    blobs: col::<i64>(row, "blobs")? as u64,
                    bytes: col::<i64>(row, "bytes")? as u64,
                    damaged: col::<i64>(row, "damaged")? as u64,
                })
            })
            .collect()
    }

    async fn version_health(&self, version_seq: i64) -> Result<VersionHealthFacts> {
        // One snapshot for the three aggregates.
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let blobs = sqlx::query(
            "SELECT COUNT(*)::BIGINT AS blobs,
                    COALESCE(SUM(CASE WHEN verified_at IS NULL THEN 1 ELSE 0 END), 0)::BIGINT
                        AS never,
                    MIN(verified_at)::BIGINT AS oldest
             FROM blobs
             WHERE id IN (SELECT blob_id FROM version_segments WHERE version_seq = $1)",
        )
        .bind(version_seq)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let copies = sqlx::query(
            "SELECT COALESCE(MIN(ok), 0)::BIGINT AS min_ok,
                    COALESCE(MAX(total), 0)::BIGINT AS max_total
             FROM (SELECT d.blob_id,
                          COALESCE(SUM(CASE WHEN l.state = 'ok' THEN 1 ELSE 0 END), 0) AS ok,
                          COUNT(l.location) AS total
                   FROM (SELECT DISTINCT blob_id FROM version_segments WHERE version_seq = $1) d
                   LEFT JOIN blob_locations l ON l.blob_id = d.blob_id
                   GROUP BY d.blob_id) per_blob",
        )
        .bind(version_seq)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let locations = sqlx::query(
            "SELECT location, COUNT(*)::BIGINT AS blobs,
                    COALESCE(SUM(CASE WHEN state = 'damaged' THEN 1 ELSE 0 END), 0)::BIGINT
                        AS damaged,
                    COALESCE(SUM(CASE WHEN verified_at IS NULL THEN 1 ELSE 0 END), 0)::BIGINT
                        AS never,
                    MIN(verified_at)::BIGINT AS oldest
             FROM blob_locations
             WHERE blob_id IN (SELECT blob_id FROM version_segments WHERE version_seq = $1)
             GROUP BY location ORDER BY location LIMIT $2",
        )
        .bind(version_seq)
        .bind(i64::from(MAX_HEALTH_LOCATIONS))
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(VersionHealthFacts {
            blobs: col::<i64>(&blobs, "blobs")? as u64,
            never_verified: col::<i64>(&blobs, "never")? as u64,
            oldest_verified: col::<Option<i64>>(&blobs, "oldest")?.map(ts),
            min_ok_copies: col::<i64>(&copies, "min_ok")? as u64,
            max_copies: col::<i64>(&copies, "max_total")? as u64,
            locations: locations
                .iter()
                .map(|row| {
                    Ok(LocationHealth {
                        location: Location::parse(&col::<String>(row, "location")?)
                            .ok_or_else(|| corrupt("location"))?,
                        blobs: col::<i64>(row, "blobs")? as u64,
                        damaged: col::<i64>(row, "damaged")? as u64,
                        never_verified: col::<i64>(row, "never")? as u64,
                        oldest_verified: col::<Option<i64>>(row, "oldest")?.map(ts),
                    })
                })
                .collect::<Result<_>>()?,
        })
    }

    async fn blob_buckets(&self, blob_id: &BlobId) -> Result<Vec<BucketId>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT bucket_id FROM (
                 SELECT v.bucket_id FROM version_segments s
                   JOIN object_versions v ON v.seq = s.version_seq WHERE s.blob_id = $1
                 UNION
                 SELECT v.bucket_id FROM object_variants o
                   JOIN object_versions v ON v.seq = o.version_seq WHERE o.blob_id = $1
                 UNION
                 SELECT u.bucket_id FROM multipart_parts p
                   JOIN multipart_uploads u ON u.upload_id = p.upload_id WHERE p.blob_id = $1
             ) refs
             ORDER BY bucket_id",
        )
        .bind(blob_id.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows.into_iter().map(BucketId::from_raw).collect())
    }

    async fn put_erasure_layout(&self, blob_id: &BlobId, layout: &ErasureLayout) -> Result<()> {
        self.ec_put_layout(blob_id, layout).await
    }

    async fn erasure_layout(&self, blob_id: &BlobId) -> Result<Option<ErasureLayout>> {
        self.ec_layout(blob_id).await
    }

    async fn put_shard(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
        state: LocationState,
    ) -> Result<()> {
        self.ec_put_shard(blob_id, shard, location, state).await
    }

    async fn remove_shard(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
    ) -> Result<bool> {
        self.ec_remove_shard(blob_id, shard, location).await
    }

    async fn mark_shard_verified(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
        state: LocationState,
        at: DateTime<Utc>,
    ) -> Result<()> {
        self.ec_mark_shard_verified(blob_id, shard, location, state, at)
            .await
    }

    async fn blob_shards(&self, blob_id: &BlobId) -> Result<Vec<ShardLocation>> {
        self.ec_shards(blob_id).await
    }

    async fn erasure_blobs(&self, after: Option<&BlobId>, limit: u32) -> Result<Vec<ErasureBlob>> {
        self.ec_blobs(after, limit).await
    }

    async fn shard_verify_candidates(
        &self,
        location: &Location,
        verified_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<ShardCandidate>> {
        self.ec_verify_candidates(location, verified_before, limit)
            .await
    }

    async fn layout_candidates(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<LayoutCandidate>> {
        self.ec_layout_candidates(after, limit).await
    }

    async fn switch_to_shards(
        &self,
        blob_id: &BlobId,
        layout: &ErasureLayout,
    ) -> Result<Option<Vec<Location>>> {
        self.ec_switch_to_shards(blob_id, layout).await
    }

    async fn switch_to_copies(
        &self,
        blob_id: &BlobId,
        layout: &ErasureLayout,
        min_copies: u32,
    ) -> Result<Option<Vec<ShardLocation>>> {
        self.ec_switch_to_copies(blob_id, layout, min_copies).await
    }

    async fn release_lease(&self, name: &str, holder: &str) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query("DELETE FROM leases WHERE name = $1 AND holder = $2")
                .bind(name)
                .bind(holder)
                .execute(&mut *tx)
                .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn try_lease(&self, name: &str, holder: &str, ttl: std::time::Duration) -> Result<bool> {
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX / 2);
        // One atomic upsert, SERIALIZABLE: of nodes racing for a free or
        // expired lease exactly one commits as holder; the others are
        // retried and then see it held. Expiry uses the database clock, so
        // node clock skew cannot hand the lease to two holders.
        write_tx!(self, |tx| {
            let done = sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO leases AS l (name, holder, expires_at)
                 VALUES ($1, $2, {DB_NOW_MS} + $3)
                 ON CONFLICT (name) DO UPDATE SET holder = EXCLUDED.holder,
                     expires_at = EXCLUDED.expires_at
                 WHERE l.holder = EXCLUDED.holder OR l.expires_at < {DB_NOW_MS}"
            )))
            .bind(name)
            .bind(holder)
            .bind(ttl_ms)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn insert_backend(&self, b: &BackendRecord) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO backends ({BACKEND_COLUMNS})
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)"
            )))
            .bind(&b.id)
            .bind(&b.name)
            .bind(&b.kind)
            .bind(&b.endpoint)
            .bind(&b.region)
            .bind(&b.bucket)
            .bind(&b.prefix)
            .bind(i64::from(b.path_style))
            .bind(&b.access_key)
            .bind(&b.sealed_secret)
            .bind(&b.jurisdiction)
            .bind(i64::from(b.enabled))
            .bind(b.created_at.timestamp_millis())
            .execute(&mut *tx)
            .await
            .map_err(|e| match &e {
                sqlx::Error::Database(d) if d.is_unique_violation() => PgError::Domain(
                    StorageError::invalid_argument(format!("a backend named {} exists", b.name)),
                ),
                _ => PgError::Sql(e),
            })?;
            Ok(())
        })
    }

    async fn list_backends(&self) -> Result<Vec<BackendRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BACKEND_COLUMNS} FROM backends ORDER BY name"
        )))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(backend_from_row)
        .collect()
    }

    async fn get_backend(&self, id_or_name: &str) -> Result<Option<BackendRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BACKEND_COLUMNS} FROM backends WHERE id = $1 OR name = $1"
        )))
        .bind(id_or_name)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .as_ref()
        .map(backend_from_row)
        .transpose()
    }

    async fn set_backend_enabled(&self, id: &str, enabled: bool) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query("UPDATE backends SET enabled = $1 WHERE id = $2")
                .bind(i64::from(enabled))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn delete_backend(&self, id: &str) -> Result<bool> {
        write_tx!(self, |tx| {
            let busy: Option<i32> = sqlx::query_scalar(
                "SELECT 1 WHERE EXISTS (SELECT 1 FROM blob_locations
                                        WHERE location = 'backend:' || $1)
                    OR EXISTS (SELECT 1 FROM migrations WHERE backend_id = $1
                               AND state IN ('running', 'paused', 'rolling-back'))",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            if busy.is_some() {
                return Ok(false);
            }
            // Finished migrations only referenced it for history.
            sqlx::query("DELETE FROM migrations WHERE backend_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            let done = sqlx::query("DELETE FROM backends WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn insert_migration(&self, m: &MigrationRecord) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO migrations ({MIGRATION_COLUMNS})
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                         $17)"
            )))
            .bind(&m.id)
            .bind(m.tenant_id.as_str())
            .bind(m.bucket_id.as_str())
            .bind(&m.bucket)
            .bind(&m.prefix)
            .bind(&m.backend_id)
            .bind(m.mode.as_str())
            .bind(m.state.as_str())
            .bind(m.cursor)
            .bind(m.objects as i64)
            .bind(m.blobs as i64)
            .bind(m.bytes as i64)
            .bind(m.skipped as i64)
            .bind(&m.error)
            .bind(&m.created_by)
            .bind(m.created_at.timestamp_millis())
            .bind(m.updated_at.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn get_migration(&self, id: &str) -> Result<Option<MigrationRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {MIGRATION_COLUMNS} FROM migrations WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .as_ref()
        .map(migration_from_row)
        .transpose()
    }

    async fn list_migrations(&self, limit: u32) -> Result<Vec<MigrationRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {MIGRATION_COLUMNS} FROM migrations ORDER BY created_at DESC, id LIMIT $1"
        )))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(migration_from_row)
        .collect()
    }

    async fn set_migration_state(
        &self,
        id: &str,
        from: &[MigrationState],
        to: MigrationState,
        error: Option<&str>,
    ) -> Result<bool> {
        if from.is_empty() {
            return Ok(false);
        }
        let from: Vec<String> = from.iter().map(|s| s.as_str().to_owned()).collect();
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "UPDATE migrations SET state = $1, error = $2, updated_at = $3
                 WHERE id = $4 AND state = ANY($5)",
            )
            .bind(to.as_str())
            .bind(error)
            .bind(now_ms())
            .bind(id)
            .bind(&from)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn advance_migration(
        &self,
        id: &str,
        expected: MigrationState,
        p: &MigrationProgress,
    ) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "UPDATE migrations SET cursor = $1, objects = objects + $2, blobs = blobs + $3,
                        bytes = bytes + $4, skipped = skipped + $5, updated_at = $6
                 WHERE id = $7 AND state = $8",
            )
            .bind(p.cursor)
            .bind(p.objects as i64)
            .bind(p.blobs as i64)
            .bind(p.bytes as i64)
            .bind(p.skipped as i64)
            .bind(now_ms())
            .bind(id)
            .bind(expected.as_str())
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn reset_migration_cursor(&self, id: &str) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query("UPDATE migrations SET cursor = 0, updated_at = $1 WHERE id = $2")
                .bind(now_ms())
                .bind(id)
                .execute(&mut *tx)
                .await?;
            Ok(())
        })
    }

    async fn migration_batch(
        &self,
        bucket_id: &BucketId,
        prefix: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<VersionBlobs>> {
        let versions: Vec<(i64, String)> = sqlx::query_as(
            "SELECT seq, object_key FROM object_versions
             WHERE bucket_id = $1 AND seq > $2 AND is_delete_marker = 0
               AND substr(object_key, 1, length($3)) = $3
             ORDER BY seq LIMIT $4",
        )
        .bind(bucket_id.as_str())
        .bind(after_seq)
        .bind(prefix)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut out = Vec::with_capacity(versions.len());
        for (seq, key) in versions {
            let rows = sqlx::query(AssertSqlSafe(format!(
                "SELECT {BLOB_COLUMNS} FROM blobs WHERE id IN (
                     SELECT blob_id FROM version_segments WHERE version_seq = $1
                     UNION SELECT blob_id FROM object_variants WHERE version_seq = $1)
                 ORDER BY id"
            )))
            .bind(seq)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
            let blobs = rows.iter().map(blob_from_row).collect::<Result<Vec<_>>>()?;
            out.push(VersionBlobs {
                seq,
                key,
                blobs: self.with_locations(blobs).await?,
            });
        }
        Ok(out)
    }

    // ---- storage-class tiers ----------------------------------------------

    async fn transition_version(&self, t: &TransitionVersion) -> Result<bool> {
        write_tx!(self, |tx| {
            let seq: Option<i64> = sqlx::query_scalar(
                "UPDATE object_versions SET storage_class = $1
                 WHERE bucket_id = $2 AND object_key = $3 AND version_id = $4
                   AND is_delete_marker = 0 AND storage_class = $5
                 RETURNING seq",
            )
            .bind(&t.to_class)
            .bind(t.bucket_id.as_str())
            .bind(&t.key)
            .bind(&t.version_id)
            .bind(&t.from_class)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(seq) = seq else {
                return Ok(false);
            };
            if t.tier_move {
                queue_tier_move(&mut tx, seq, &t.to_class, now_ms()).await?;
            } else {
                // A move towards the previous class is obsolete.
                sqlx::query("DELETE FROM tier_moves WHERE version_seq = $1")
                    .bind(seq)
                    .execute(&mut *tx)
                    .await?;
            }
            Ok(true)
        })
    }

    async fn due_tier_moves(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<TierMove>> {
        let rows = sqlx::query(
            "SELECT m.version_seq, m.storage_class, m.attempts, m.not_before, m.last_error,
                    v.bucket_id, v.object_key, v.version_id
             FROM tier_moves m JOIN object_versions v ON v.seq = m.version_seq
             WHERE m.not_before <= $1
             ORDER BY m.not_before, m.version_seq LIMIT $2",
        )
        .bind(now.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter()
            .map(|row| {
                Ok(TierMove {
                    version_seq: col(row, "version_seq")?,
                    bucket_id: BucketId::from_raw(col::<String>(row, "bucket_id")?),
                    key: col(row, "object_key")?,
                    version_id: col(row, "version_id")?,
                    storage_class: col(row, "storage_class")?,
                    attempts: col::<i64>(row, "attempts")? as u32,
                    last_error: col(row, "last_error")?,
                    not_before: ts(col(row, "not_before")?),
                })
            })
            .collect()
    }

    async fn finish_tier_move(&self, version_seq: i64, storage_class: &str) -> Result<bool> {
        write_tx!(self, |tx| {
            let done =
                sqlx::query("DELETE FROM tier_moves WHERE version_seq = $1 AND storage_class = $2")
                    .bind(version_seq)
                    .bind(storage_class)
                    .execute(&mut *tx)
                    .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn retry_tier_move(
        &self,
        version_seq: i64,
        storage_class: &str,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<()> {
        let error = truncate_error(error);
        write_tx!(self, |tx| {
            sqlx::query(
                "UPDATE tier_moves SET attempts = attempts + 1, last_error = $1, not_before = $2
                 WHERE version_seq = $3 AND storage_class = $4",
            )
            .bind(error)
            .bind(retry_at.timestamp_millis())
            .bind(version_seq)
            .bind(storage_class)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn tier_backlog(&self) -> Result<u64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tier_moves")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        Ok(count as u64)
    }

    async fn blob_tier_refs(&self, blob_id: &BlobId) -> Result<BlobTierRefs> {
        let classes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT v.storage_class FROM version_segments s
               JOIN object_versions v ON v.seq = s.version_seq
             WHERE s.blob_id = $1 ORDER BY v.storage_class",
        )
        .bind(blob_id.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let other: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM object_variants WHERE blob_id = $1)
                 OR EXISTS (SELECT 1 FROM multipart_parts WHERE blob_id = $1)",
        )
        .bind(blob_id.as_str())
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        let restored: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM version_segments s
                              JOIN object_restores r ON r.version_seq = s.version_seq
                            WHERE s.blob_id = $1)",
        )
        .bind(blob_id.as_str())
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(BlobTierRefs {
            classes,
            other,
            restored,
        })
    }
}

/// Last errors are kept short.
fn truncate_error(error: &str) -> &str {
    match error.char_indices().nth(500) {
        Some((at, _)) => &error[..at],
        None => error,
    }
}

/// Queue (or re-target) the tier move of a version, inside the caller's
/// transaction.
pub(super) async fn queue_tier_move(
    tx: &mut super::PgTx,
    version_seq: i64,
    storage_class: &str,
    now: i64,
) -> PgResult<()> {
    sqlx::query(
        "INSERT INTO tier_moves (version_seq, storage_class, attempts, not_before, last_error,
                                 created_at)
         VALUES ($1, $2, 0, $3, NULL, $3)
         ON CONFLICT (version_seq) DO UPDATE SET storage_class = EXCLUDED.storage_class,
             attempts = 0, not_before = EXCLUDED.not_before, last_error = NULL",
    )
    .bind(version_seq)
    .bind(storage_class)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
