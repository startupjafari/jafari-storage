//! SQLite implementation of the placement registry.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::sqlite::SqliteRow;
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
use super::{SqliteMetadataStore, db, now_ms};

fn corrupt(what: &str) -> StorageError {
    StorageError::Metadata(format!("corrupt {what} row"))
}

fn col<'r, T>(row: &'r SqliteRow, name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    row.try_get(name).map_err(db)
}

fn node_from_row(row: &SqliteRow) -> Result<NodeInfo> {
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

fn location_from_row(row: &SqliteRow) -> Result<BlobLocation> {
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

fn backend_from_row(row: &SqliteRow) -> Result<BackendRecord> {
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

fn migration_from_row(row: &SqliteRow) -> Result<MigrationRecord> {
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

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

impl SqliteMetadataStore {
    /// Attach the copies of each blob.
    async fn with_locations(&self, blobs: Vec<BlobRecord>) -> Result<Vec<LocatedBlob>> {
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT blob_id, location, state, verified_at, created_at FROM blob_locations
             WHERE blob_id IN ({}) ORDER BY blob_id, location",
            placeholders(blobs.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for b in &blobs {
            query = query.bind(b.id.as_str());
        }
        let mut by_blob: HashMap<BlobId, Vec<BlobLocation>> = HashMap::new();
        for row in query.fetch_all(&self.reader).await.map_err(db)? {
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
impl PlacementStore for SqliteMetadataStore {
    async fn heartbeat_node(&self, node: &NodeInfo) -> Result<()> {
        sqlx::query(
            "INSERT INTO nodes (id, url, zone, jurisdiction, weight, state, capacity_total,
                                capacity_available, version, started_at, heartbeat_at)
             VALUES (?, ?, ?, ?, ?, 'active', ?, ?, ?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET
                url = excluded.url, zone = excluded.zone, jurisdiction = excluded.jurisdiction,
                weight = excluded.weight,
                state = CASE WHEN nodes.state = 'removed' THEN 'active' ELSE nodes.state END,
                capacity_total = excluded.capacity_total,
                capacity_available = excluded.capacity_available,
                version = excluded.version, started_at = excluded.started_at,
                heartbeat_at = excluded.heartbeat_at",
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
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn list_nodes(&self) -> Result<Vec<NodeInfo>> {
        sqlx::query("SELECT * FROM nodes ORDER BY id")
            .fetch_all(&self.reader)
            .await
            .map_err(db)?
            .iter()
            .map(node_from_row)
            .collect()
    }

    async fn set_node_state(&self, id: &str, state: NodeState) -> Result<bool> {
        let done = sqlx::query("UPDATE nodes SET state = ? WHERE id = ?")
            .bind(state.as_str())
            .bind(id)
            .execute(&self.writer)
            .await
            .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn get_blob(&self, id: &BlobId) -> Result<Option<BlobRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE id = ?"
        )))
        .bind(id.as_str())
        .fetch_optional(&self.reader)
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
        sqlx::query(
            "INSERT INTO blob_locations (blob_id, location, state, verified_at, created_at)
             VALUES (?, ?, ?, NULL, ?)
             ON CONFLICT (blob_id, location) DO UPDATE SET state = excluded.state",
        )
        .bind(blob_id.as_str())
        .bind(location.to_string())
        .bind(state.as_str())
        .bind(now_ms())
        .execute(&self.writer)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_foreign_key_violation() => {
                StorageError::BlobUnavailable {
                    blob_id: blob_id.to_string(),
                }
            }
            _ => db(e),
        })?;
        Ok(())
    }

    async fn remove_location(&self, blob_id: &BlobId, location: &Location) -> Result<bool> {
        let done = sqlx::query("DELETE FROM blob_locations WHERE blob_id = ? AND location = ?")
            .bind(blob_id.as_str())
            .bind(location.to_string())
            .execute(&self.writer)
            .await
            .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn mark_location_verified(
        &self,
        blob_id: &BlobId,
        location: &Location,
        state: LocationState,
        at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE blob_locations SET state = ?, verified_at = ? WHERE blob_id = ? AND location = ?",
        )
        .bind(state.as_str())
        .bind(at.timestamp_millis())
        .bind(blob_id.as_str())
        .bind(location.to_string())
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn blob_locations(&self, blob_id: &BlobId) -> Result<Vec<BlobLocation>> {
        sqlx::query(
            "SELECT blob_id, location, state, verified_at, created_at FROM blob_locations
             WHERE blob_id = ? ORDER BY location",
        )
        .bind(blob_id.as_str())
        .fetch_all(&self.reader)
        .await
        .map_err(db)?
        .iter()
        .map(location_from_row)
        .collect()
    }

    async fn adopt_unlocated_blobs(&self, location: &Location) -> Result<u64> {
        let done = sqlx::query(
            "INSERT INTO blob_locations (blob_id, location, state, verified_at, created_at)
             SELECT b.id, ?, 'ok', b.verified_at, ? FROM blobs b
             WHERE b.state IN ('pending', 'active')
               AND NOT EXISTS (SELECT 1 FROM blob_locations l WHERE l.blob_id = b.id)
               AND NOT EXISTS (SELECT 1 FROM blob_erasure e WHERE e.blob_id = b.id)",
        )
        .bind(location.to_string())
        .bind(now_ms())
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(done.rows_affected())
    }

    async fn located_blobs(&self, after: Option<&BlobId>, limit: u32) -> Result<Vec<LocatedBlob>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE state = 'active' AND id > ? ORDER BY id LIMIT ?"
        )))
        .bind(after.map_or("", |a| a.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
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
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {BLOB_COLUMNS} FROM blobs WHERE id IN (
                 SELECT l.blob_id FROM blob_locations l
                 WHERE l.location = ? AND (l.verified_at IS NULL OR l.verified_at < ?)
                 ORDER BY l.verified_at IS NOT NULL, l.verified_at LIMIT ?)
             AND state = 'active'"
        )))
        .bind(location.to_string())
        .bind(verified_before.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
        .await
        .map_err(db)?;
        let blobs = rows.iter().map(blob_from_row).collect::<Result<Vec<_>>>()?;
        self.with_locations(blobs).await
    }

    async fn location_usage(&self) -> Result<Vec<LocationUsage>> {
        let rows = sqlx::query(
            "SELECT l.location, COUNT(*) AS blobs, COALESCE(SUM(b.size), 0) AS bytes,
                    COALESCE(SUM(CASE WHEN l.state = 'damaged' THEN 1 ELSE 0 END), 0) AS damaged
             FROM blob_locations l JOIN blobs b ON b.id = l.blob_id
             GROUP BY l.location ORDER BY l.location",
        )
        .fetch_all(&self.reader)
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
        // One read transaction: the three aggregates see one snapshot.
        let mut tx = self.reader.begin().await.map_err(db)?;
        let blobs = sqlx::query(
            "SELECT COUNT(*) AS blobs,
                    COALESCE(SUM(CASE WHEN verified_at IS NULL THEN 1 ELSE 0 END), 0) AS never,
                    MIN(verified_at) AS oldest
             FROM blobs
             WHERE id IN (SELECT blob_id FROM version_segments WHERE version_seq = ?)",
        )
        .bind(version_seq)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let copies = sqlx::query(
            "SELECT COALESCE(MIN(ok), 0) AS min_ok, COALESCE(MAX(total), 0) AS max_total
             FROM (SELECT d.blob_id,
                          COALESCE(SUM(CASE WHEN l.state = 'ok' THEN 1 ELSE 0 END), 0) AS ok,
                          COUNT(l.location) AS total
                   FROM (SELECT DISTINCT blob_id FROM version_segments WHERE version_seq = ?) d
                   LEFT JOIN blob_locations l ON l.blob_id = d.blob_id
                   GROUP BY d.blob_id) per_blob",
        )
        .bind(version_seq)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let locations = sqlx::query(
            "SELECT location, COUNT(*) AS blobs,
                    COALESCE(SUM(CASE WHEN state = 'damaged' THEN 1 ELSE 0 END), 0) AS damaged,
                    COALESCE(SUM(CASE WHEN verified_at IS NULL THEN 1 ELSE 0 END), 0) AS never,
                    MIN(verified_at) AS oldest
             FROM blob_locations
             WHERE blob_id IN (SELECT blob_id FROM version_segments WHERE version_seq = ?)
             GROUP BY location ORDER BY location LIMIT ?",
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
                   JOIN object_versions v ON v.seq = s.version_seq WHERE s.blob_id = ?
                 UNION
                 SELECT v.bucket_id FROM object_variants o
                   JOIN object_versions v ON v.seq = o.version_seq WHERE o.blob_id = ?
                 UNION
                 SELECT u.bucket_id FROM multipart_parts p
                   JOIN multipart_uploads u ON u.upload_id = p.upload_id WHERE p.blob_id = ?)
             ORDER BY bucket_id",
        )
        .bind(blob_id.as_str())
        .bind(blob_id.as_str())
        .bind(blob_id.as_str())
        .fetch_all(&self.reader)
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

    async fn try_lease(&self, name: &str, holder: &str, ttl: std::time::Duration) -> Result<bool> {
        let now = now_ms();
        let expires = now + ttl.as_millis() as i64;
        let done = sqlx::query(
            "INSERT INTO leases (name, holder, expires_at) VALUES (?, ?, ?)
             ON CONFLICT (name) DO UPDATE SET holder = excluded.holder, expires_at = excluded.expires_at
             WHERE leases.holder = excluded.holder OR leases.expires_at < ?",
        )
        .bind(name)
        .bind(holder)
        .bind(expires)
        .bind(now)
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn release_lease(&self, name: &str, holder: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM leases WHERE name = ? AND holder = ?")
            .bind(name)
            .bind(holder)
            .execute(&self.writer)
            .await
            .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn insert_backend(&self, b: &BackendRecord) -> Result<()> {
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO backends ({BACKEND_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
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
        .execute(&self.writer)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                StorageError::invalid_argument(format!("a backend named {} exists", b.name))
            }
            _ => db(e),
        })?;
        Ok(())
    }

    async fn list_backends(&self) -> Result<Vec<BackendRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BACKEND_COLUMNS} FROM backends ORDER BY name"
        )))
        .fetch_all(&self.reader)
        .await
        .map_err(db)?
        .iter()
        .map(backend_from_row)
        .collect()
    }

    async fn get_backend(&self, id_or_name: &str) -> Result<Option<BackendRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {BACKEND_COLUMNS} FROM backends WHERE id = ? OR name = ?"
        )))
        .bind(id_or_name)
        .bind(id_or_name)
        .fetch_optional(&self.reader)
        .await
        .map_err(db)?
        .as_ref()
        .map(backend_from_row)
        .transpose()
    }

    async fn set_backend_enabled(&self, id: &str, enabled: bool) -> Result<bool> {
        let done = sqlx::query("UPDATE backends SET enabled = ? WHERE id = ?")
            .bind(i64::from(enabled))
            .bind(id)
            .execute(&self.writer)
            .await
            .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn delete_backend(&self, id: &str) -> Result<bool> {
        let mut tx = self.writer.begin().await.map_err(db)?;
        let busy: Option<i64> = sqlx::query_scalar(
            "SELECT 1 WHERE EXISTS (SELECT 1 FROM blob_locations WHERE location = 'backend:' || ?)
                OR EXISTS (SELECT 1 FROM migrations WHERE backend_id = ?
                           AND state IN ('running', 'paused', 'rolling-back'))",
        )
        .bind(id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        if busy.is_some() {
            return Ok(false);
        }
        // Finished migrations only referenced it for history.
        sqlx::query("DELETE FROM migrations WHERE backend_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let done = sqlx::query("DELETE FROM backends WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn insert_migration(&self, m: &MigrationRecord) -> Result<()> {
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO migrations ({MIGRATION_COLUMNS})
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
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
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn get_migration(&self, id: &str) -> Result<Option<MigrationRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {MIGRATION_COLUMNS} FROM migrations WHERE id = ?"
        )))
        .bind(id)
        .fetch_optional(&self.reader)
        .await
        .map_err(db)?
        .as_ref()
        .map(migration_from_row)
        .transpose()
    }

    async fn list_migrations(&self, limit: u32) -> Result<Vec<MigrationRecord>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {MIGRATION_COLUMNS} FROM migrations ORDER BY created_at DESC, id LIMIT ?"
        )))
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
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
        let sql = format!(
            "UPDATE migrations SET state = ?, error = ?, updated_at = ?
             WHERE id = ? AND state IN ({})",
            placeholders(from.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql))
            .bind(to.as_str())
            .bind(error)
            .bind(now_ms())
            .bind(id);
        for s in from {
            query = query.bind(s.as_str());
        }
        let done = query.execute(&self.writer).await.map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn advance_migration(
        &self,
        id: &str,
        expected: MigrationState,
        p: &MigrationProgress,
    ) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE migrations SET cursor = ?, objects = objects + ?, blobs = blobs + ?,
                    bytes = bytes + ?, skipped = skipped + ?, updated_at = ?
             WHERE id = ? AND state = ?",
        )
        .bind(p.cursor)
        .bind(p.objects as i64)
        .bind(p.blobs as i64)
        .bind(p.bytes as i64)
        .bind(p.skipped as i64)
        .bind(now_ms())
        .bind(id)
        .bind(expected.as_str())
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn reset_migration_cursor(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE migrations SET cursor = 0, updated_at = ? WHERE id = ?")
            .bind(now_ms())
            .bind(id)
            .execute(&self.writer)
            .await
            .map_err(db)?;
        Ok(())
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
             WHERE bucket_id = ? AND seq > ? AND is_delete_marker = 0
               AND substr(object_key, 1, length(?)) = ?
             ORDER BY seq LIMIT ?",
        )
        .bind(bucket_id.as_str())
        .bind(after_seq)
        .bind(prefix)
        .bind(prefix)
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
        .await
        .map_err(db)?;
        let mut out = Vec::with_capacity(versions.len());
        for (seq, key) in versions {
            let rows = sqlx::query(AssertSqlSafe(format!(
                "SELECT {BLOB_COLUMNS} FROM blobs WHERE id IN (
                     SELECT blob_id FROM version_segments WHERE version_seq = ?
                     UNION SELECT blob_id FROM object_variants WHERE version_seq = ?)
                 ORDER BY id"
            )))
            .bind(seq)
            .bind(seq)
            .fetch_all(&self.reader)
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
        let mut tx = self.begin().await?;
        let seq: Option<i64> = sqlx::query_scalar(
            "UPDATE object_versions SET storage_class = ?
             WHERE bucket_id = ? AND object_key = ? AND version_id = ?
               AND is_delete_marker = 0 AND storage_class = ?
             RETURNING seq",
        )
        .bind(&t.to_class)
        .bind(t.bucket_id.as_str())
        .bind(&t.key)
        .bind(&t.version_id)
        .bind(&t.from_class)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        let Some(seq) = seq else {
            return Ok(false);
        };
        if t.tier_move {
            queue_tier_move(&mut tx, seq, &t.to_class, now_ms()).await?;
        } else {
            // A move towards the previous class is obsolete.
            sqlx::query("DELETE FROM tier_moves WHERE version_seq = ?")
                .bind(seq)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        tx.commit().await.map_err(db)?;
        Ok(true)
    }

    async fn due_tier_moves(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<TierMove>> {
        let rows = sqlx::query(
            "SELECT m.version_seq, m.storage_class, m.attempts, m.not_before, m.last_error,
                    v.bucket_id, v.object_key, v.version_id
             FROM tier_moves m JOIN object_versions v ON v.seq = m.version_seq
             WHERE m.not_before <= ?
             ORDER BY m.not_before, m.version_seq LIMIT ?",
        )
        .bind(now.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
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
        let done =
            sqlx::query("DELETE FROM tier_moves WHERE version_seq = ? AND storage_class = ?")
                .bind(version_seq)
                .bind(storage_class)
                .execute(&self.writer)
                .await
                .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn retry_tier_move(
        &self,
        version_seq: i64,
        storage_class: &str,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE tier_moves SET attempts = attempts + 1, last_error = ?, not_before = ?
             WHERE version_seq = ? AND storage_class = ?",
        )
        .bind(truncate_error(error))
        .bind(retry_at.timestamp_millis())
        .bind(version_seq)
        .bind(storage_class)
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn tier_backlog(&self) -> Result<u64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tier_moves")
            .fetch_one(&self.reader)
            .await
            .map_err(db)?;
        Ok(count as u64)
    }

    async fn blob_tier_refs(&self, blob_id: &BlobId) -> Result<BlobTierRefs> {
        let classes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT v.storage_class FROM version_segments s
               JOIN object_versions v ON v.seq = s.version_seq
             WHERE s.blob_id = ? ORDER BY v.storage_class",
        )
        .bind(blob_id.as_str())
        .fetch_all(&self.reader)
        .await
        .map_err(db)?;
        let other: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM object_variants WHERE blob_id = ?)
                 OR EXISTS (SELECT 1 FROM multipart_parts WHERE blob_id = ?)",
        )
        .bind(blob_id.as_str())
        .bind(blob_id.as_str())
        .fetch_one(&self.reader)
        .await
        .map_err(db)?;
        let restored: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM version_segments s
                              JOIN object_restores r ON r.version_seq = s.version_seq
                            WHERE s.blob_id = ?)",
        )
        .bind(blob_id.as_str())
        .fetch_one(&self.reader)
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
    tx: &mut super::Tx,
    version_seq: i64,
    storage_class: &str,
    now: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO tier_moves (version_seq, storage_class, attempts, not_before, last_error,
                                 created_at)
         VALUES (?, ?, 0, ?, NULL, ?)
         ON CONFLICT (version_seq) DO UPDATE SET storage_class = excluded.storage_class,
             attempts = 0, not_before = excluded.not_before, last_error = NULL",
    )
    .bind(version_seq)
    .bind(storage_class)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(db)?;
    Ok(())
}
