//! SQLite implementation of the placement registry.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    BackendRecord, BlobLocation, LocatedBlob, Location, LocationState, LocationUsage,
    MigrationMode, MigrationProgress, MigrationRecord, MigrationState, NodeInfo, NodeState,
    PlacementStore, VersionBlobs,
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
               AND NOT EXISTS (SELECT 1 FROM blob_locations l WHERE l.blob_id = b.id)",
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
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use storage_core::ports::{MetadataStore, NewBlob};
    use storage_core::types::BlobFormat;

    use super::*;
    use crate::SqliteConfig;

    async fn blob(store: &SqliteMetadataStore, size: u64) -> BlobId {
        let id = BlobId::generate();
        store
            .insert_pending_blob(&NewBlob {
                id: id.clone(),
                tenant_id: TenantId::from_raw("ten_p"),
                size,
                blake3: format!("{:064x}", size),
                format: BlobFormat::Raw,
                key: None,
                stored_size: size,
            })
            .await
            .unwrap();
        assert!(store.activate_blob(&id).await.unwrap());
        id
    }

    #[tokio::test]
    async fn placement_registry() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteMetadataStore::open(SqliteConfig::new(dir.path().join("m.db")))
            .await
            .unwrap();
        let a = blob(&store, 10).await;
        let _b = blob(&store, 20).await;
        let here = Location::Node("n1".into());
        let there = Location::Node("n2".into());
        let archive = Location::Backend("bk1".into());

        // Legacy blobs are adopted by the node that holds them.
        assert_eq!(store.adopt_unlocated_blobs(&here).await.unwrap(), 2);
        assert_eq!(store.adopt_unlocated_blobs(&here).await.unwrap(), 0);
        store
            .put_location(&a, &there, LocationState::Ok)
            .await
            .unwrap();
        store
            .put_location(&a, &archive, LocationState::Ok)
            .await
            .unwrap();
        let located = store.located_blobs(None, 10).await.unwrap();
        assert_eq!(located.len(), 2);
        let la = located.iter().find(|l| l.blob.id == a).unwrap();
        assert_eq!(la.locations.len(), 3);

        // Verification order: oldest verification first; recent ones wait.
        store
            .mark_location_verified(
                &a,
                &here,
                LocationState::Ok,
                Utc::now() - chrono::Duration::days(10),
            )
            .await
            .unwrap();
        let due = store
            .verify_candidates(&here, Utc::now() + chrono::Duration::seconds(1), 10)
            .await
            .unwrap();
        assert_eq!(due.len(), 2);
        let due = store
            .verify_candidates(&here, Utc::now() - chrono::Duration::days(1), 10)
            .await
            .unwrap();
        assert_eq!(due.iter().map(|l| &l.blob.id).collect::<Vec<_>>(), vec![&a]);

        let usage = store.location_usage().await.unwrap();
        assert_eq!(usage.len(), 3);
        assert!(store.remove_location(&a, &there).await.unwrap());
        assert_eq!(store.blob_locations(&a).await.unwrap().len(), 2);

        // A copy of an unknown blob is refused.
        let err = store
            .put_location(&BlobId::generate(), &here, LocationState::Ok)
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::BlobUnavailable { .. }));

        // Leases.
        assert!(
            store
                .try_lease("gc", "n1", Duration::from_secs(30))
                .await
                .unwrap()
        );
        assert!(
            !store
                .try_lease("gc", "n2", Duration::from_secs(30))
                .await
                .unwrap()
        );
        assert!(
            store
                .try_lease("gc", "n1", Duration::from_secs(30))
                .await
                .unwrap()
        );
        assert!(store.try_lease("gc2", "n2", Duration::ZERO).await.unwrap());
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(
            store
                .try_lease("gc2", "n1", Duration::from_secs(1))
                .await
                .unwrap(),
            "expired"
        );

        // Nodes keep their administrative state across heartbeats.
        let mut node = NodeInfo {
            id: "n1".into(),
            url: "http://n1".into(),
            zone: "z1".into(),
            jurisdiction: "kz".into(),
            weight: 100,
            state: NodeState::Active,
            capacity_total: Some(100),
            capacity_available: Some(50),
            version: "0.1.0".into(),
            started_at: Utc::now(),
            heartbeat_at: Utc::now(),
        };
        store.heartbeat_node(&node).await.unwrap();
        assert!(
            store
                .set_node_state("n1", NodeState::Draining)
                .await
                .unwrap()
        );
        node.capacity_available = Some(40);
        store.heartbeat_node(&node).await.unwrap();
        let nodes = store.list_nodes().await.unwrap();
        assert_eq!(nodes[0].state, NodeState::Draining);
        assert_eq!(nodes[0].capacity_available, Some(40));

        // Backends cannot be deleted while they hold copies.
        let backend = BackendRecord {
            id: "bk1".into(),
            name: "archive".into(),
            kind: "s3".into(),
            endpoint: "https://s3".into(),
            region: "us-east-1".into(),
            bucket: "b".into(),
            prefix: String::new(),
            path_style: true,
            access_key: "AK".into(),
            sealed_secret: vec![1, 2],
            jurisdiction: "eu".into(),
            enabled: true,
            created_at: Utc::now(),
        };
        store.insert_backend(&backend).await.unwrap();
        assert!(store.insert_backend(&backend).await.is_err());
        assert_eq!(
            store.get_backend("archive").await.unwrap().unwrap().id,
            "bk1"
        );
        assert!(!store.delete_backend("bk1").await.unwrap());
        store.remove_location(&a, &archive).await.unwrap();

        // Migrations: CAS state changes and progress.
        let m = MigrationRecord {
            id: "mig1".into(),
            tenant_id: TenantId::from_raw("ten_p"),
            bucket_id: BucketId::from_raw("bkt_x"),
            bucket: "x".into(),
            prefix: String::new(),
            backend_id: "bk1".into(),
            mode: MigrationMode::Move,
            state: MigrationState::Running,
            cursor: 0,
            objects: 0,
            blobs: 0,
            bytes: 0,
            skipped: 0,
            error: None,
            created_by: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        store.insert_migration(&m).await.unwrap();
        let p = MigrationProgress {
            cursor: 7,
            objects: 2,
            blobs: 3,
            bytes: 30,
            skipped: 1,
        };
        assert!(
            store
                .advance_migration("mig1", MigrationState::Running, &p)
                .await
                .unwrap()
        );
        assert!(
            !store
                .advance_migration("mig1", MigrationState::Paused, &p)
                .await
                .unwrap()
        );
        assert!(
            store
                .set_migration_state(
                    "mig1",
                    &[MigrationState::Running],
                    MigrationState::Paused,
                    None
                )
                .await
                .unwrap()
        );
        assert!(
            !store.delete_backend("bk1").await.unwrap(),
            "a paused migration uses it"
        );
        let got = store.get_migration("mig1").await.unwrap().unwrap();
        assert_eq!(
            (got.cursor, got.blobs, got.state),
            (7, 3, MigrationState::Paused)
        );
        store
            .set_migration_state(
                "mig1",
                &[MigrationState::Paused],
                MigrationState::Cancelled,
                None,
            )
            .await
            .unwrap();
        assert!(store.delete_backend("bk1").await.unwrap());

        // Copies go with their blob.
        store.delete_pending_blob(&a).await.unwrap(); // active: no-op
        sqlx::query("UPDATE blobs SET state = 'deleting' WHERE id = ?")
            .bind(a.as_str())
            .execute(&store.writer)
            .await
            .unwrap();
        store.purge_blobs(std::slice::from_ref(&a)).await.unwrap();
        assert!(store.blob_locations(&a).await.unwrap().is_empty());
    }
}
