//! PostgreSQL: layouts and shard locations of erasure-coded blobs
//! (migration 0014; mirrors `sqlite/erasure.rs`), and the layout switches
//! of the transcoder. The `PlacementStore` methods in `placement.rs`
//! delegate here.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    ErasureBlob, ErasureLayout, LayoutCandidate, Location, LocationState, ShardCandidate,
    ShardLocation,
};
use storage_core::types::{BlobId, BlobRecord};

use super::rows::{BLOB_COLUMNS, blob_from_row, ts};
use super::{PgError, PgMetadataStore, PgResult, db, now_ms};

fn corrupt(what: &str) -> StorageError {
    StorageError::Metadata(format!("corrupt {what} row"))
}

fn col<'r, T>(row: &'r PgRow, name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.try_get(name).map_err(db)
}

/// `BLOB_COLUMNS` qualified with the `b.` alias (for joins).
fn blob_columns() -> String {
    BLOB_COLUMNS
        .split(',')
        .map(|c| format!("b.{}", c.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

const LAYOUT_COLUMNS: &str = "e.data_shards, e.parity_shards, e.cell_size, e.stored_size";

fn layout_from_row(row: &PgRow) -> Result<ErasureLayout> {
    let small = |name: &str| -> Result<u16> {
        u16::try_from(col::<i32>(row, name)?).map_err(|_| corrupt("erasure layout"))
    };
    Ok(ErasureLayout {
        data_shards: small("data_shards")?,
        parity_shards: small("parity_shards")?,
        cell_size: u32::try_from(col::<i64>(row, "cell_size")?)
            .map_err(|_| corrupt("erasure layout"))?,
        stored_size: col::<i64>(row, "stored_size")? as u64,
    })
}

fn shard_from_row(row: &PgRow) -> Result<ShardLocation> {
    Ok(ShardLocation {
        blob_id: BlobId::parse(&col::<String>(row, "blob_id")?).ok_or_else(|| corrupt("shard"))?,
        shard: u16::try_from(col::<i32>(row, "shard")?).map_err(|_| corrupt("shard"))?,
        location: Location::parse(&col::<String>(row, "location")?)
            .ok_or_else(|| corrupt("shard location"))?,
        state: LocationState::parse(&col::<String>(row, "state")?)
            .ok_or_else(|| corrupt("shard state"))?,
        verified_at: col::<Option<i64>>(row, "verified_at")?.map(ts),
        created_at: ts(col(row, "created_at")?),
    })
}

fn missing_blob(blob_id: &BlobId) -> impl FnOnce(sqlx::Error) -> PgError + '_ {
    move |e| match &e {
        sqlx::Error::Database(d) if d.is_foreign_key_violation() => {
            PgError::Domain(StorageError::BlobUnavailable {
                blob_id: blob_id.to_string(),
            })
        }
        _ => PgError::Sql(e),
    }
}

impl PgMetadataStore {
    pub(super) async fn ec_put_layout(
        &self,
        blob_id: &BlobId,
        layout: &ErasureLayout,
    ) -> Result<()> {
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO blob_erasure (blob_id, data_shards, parity_shards, cell_size,
                                           stored_size, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (blob_id) DO NOTHING",
            )
            .bind(blob_id.as_str())
            .bind(i32::from(layout.data_shards))
            .bind(i32::from(layout.parity_shards))
            .bind(i64::from(layout.cell_size))
            .bind(layout.stored_size as i64)
            .bind(now_ms())
            .execute(&mut *tx)
            .await
            .map_err(missing_blob(blob_id))?;
            let row = sqlx::query(AssertSqlSafe(format!(
                "SELECT {LAYOUT_COLUMNS} FROM blob_erasure e WHERE e.blob_id = $1"
            )))
            .bind(blob_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            match row.as_ref().map(layout_from_row).transpose()? {
                Some(existing) if existing == *layout => Ok(()),
                Some(_) => Err(PgError::Domain(StorageError::invalid_argument(format!(
                    "blob {blob_id} already has a different erasure layout"
                )))),
                None => Err(PgError::Domain(StorageError::BlobUnavailable {
                    blob_id: blob_id.to_string(),
                })),
            }
        })
    }

    pub(super) async fn ec_layout(&self, blob_id: &BlobId) -> Result<Option<ErasureLayout>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {LAYOUT_COLUMNS} FROM blob_erasure e WHERE e.blob_id = $1"
        )))
        .bind(blob_id.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .as_ref()
        .map(layout_from_row)
        .transpose()
    }

    pub(super) async fn ec_put_shard(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
        state: LocationState,
    ) -> Result<()> {
        let location = location.to_string();
        write_tx!(self, |tx| {
            sqlx::query(
                "INSERT INTO blob_shards (blob_id, shard, location, state, verified_at, created_at)
                 VALUES ($1, $2, $3, $4, NULL, $5)
                 ON CONFLICT (blob_id, shard, location) DO UPDATE SET state = EXCLUDED.state",
            )
            .bind(blob_id.as_str())
            .bind(i32::from(shard))
            .bind(&location)
            .bind(state.as_str())
            .bind(now_ms())
            .execute(&mut *tx)
            .await
            .map_err(missing_blob(blob_id))?;
            Ok(())
        })
    }

    pub(super) async fn ec_remove_shard(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
    ) -> Result<bool> {
        let location = location.to_string();
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "DELETE FROM blob_shards WHERE blob_id = $1 AND shard = $2 AND location = $3",
            )
            .bind(blob_id.as_str())
            .bind(i32::from(shard))
            .bind(&location)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    pub(super) async fn ec_mark_shard_verified(
        &self,
        blob_id: &BlobId,
        shard: u16,
        location: &Location,
        state: LocationState,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let location = location.to_string();
        write_tx!(self, |tx| {
            sqlx::query(
                "UPDATE blob_shards SET state = $1, verified_at = $2
                 WHERE blob_id = $3 AND shard = $4 AND location = $5",
            )
            .bind(state.as_str())
            .bind(at.timestamp_millis())
            .bind(blob_id.as_str())
            .bind(i32::from(shard))
            .bind(&location)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    pub(super) async fn ec_shards(&self, blob_id: &BlobId) -> Result<Vec<ShardLocation>> {
        sqlx::query(
            "SELECT blob_id, shard, location, state, verified_at, created_at FROM blob_shards
             WHERE blob_id = $1 ORDER BY shard, location",
        )
        .bind(blob_id.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(shard_from_row)
        .collect()
    }

    pub(super) async fn ec_blobs(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<ErasureBlob>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {}, {LAYOUT_COLUMNS} FROM blobs b JOIN blob_erasure e ON e.blob_id = b.id
             WHERE b.state = 'active' AND b.id > $1 ORDER BY b.id LIMIT $2",
            blob_columns()
        )))
        .bind(after.map_or("", |a| a.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let blobs: Vec<(BlobRecord, ErasureLayout)> = rows
            .iter()
            .map(|row| Ok((blob_from_row(row)?, layout_from_row(row)?)))
            .collect::<Result<_>>()?;
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = blobs.iter().map(|(b, _)| b.id.to_string()).collect();
        let shard_rows = sqlx::query(
            "SELECT blob_id, shard, location, state, verified_at, created_at FROM blob_shards
             WHERE blob_id = ANY($1) ORDER BY blob_id, shard, location",
        )
        .bind(&ids)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let mut by_blob: HashMap<BlobId, Vec<ShardLocation>> = HashMap::new();
        for row in shard_rows {
            let s = shard_from_row(&row)?;
            by_blob.entry(s.blob_id.clone()).or_default().push(s);
        }
        Ok(blobs
            .into_iter()
            .map(|(blob, layout)| ErasureBlob {
                shards: by_blob.remove(&blob.id).unwrap_or_default(),
                blob,
                layout,
            })
            .collect())
    }

    pub(super) async fn ec_verify_candidates(
        &self,
        location: &Location,
        verified_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<ShardCandidate>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {}, {LAYOUT_COLUMNS}, s.shard FROM blob_shards s
               JOIN blobs b ON b.id = s.blob_id
               JOIN blob_erasure e ON e.blob_id = s.blob_id
             WHERE s.location = $1 AND (s.verified_at IS NULL OR s.verified_at < $2)
               AND b.state = 'active'
             ORDER BY s.verified_at NULLS FIRST LIMIT $3",
            blob_columns()
        )))
        .bind(location.to_string())
        .bind(verified_before.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter()
            .map(|row| {
                Ok(ShardCandidate {
                    blob: blob_from_row(row)?,
                    layout: layout_from_row(row)?,
                    shard: u16::try_from(col::<i32>(row, "shard")?)
                        .map_err(|_| corrupt("shard"))?,
                })
            })
            .collect()
    }
}

// ---- transcoding --------------------------------------------------------------

type CandidateRow = (BlobRecord, u64, Option<ErasureLayout>, u32);

fn candidate_from_row(row: &PgRow) -> Result<CandidateRow> {
    let layout = match col::<Option<i32>>(row, "data_shards")? {
        Some(_) => Some(layout_from_row(row)?),
        None => None,
    };
    Ok((
        blob_from_row(row)?,
        col::<i64>(row, "blob_stored_size")?.max(0) as u64,
        layout,
        u32::try_from(col::<i64>(row, "node_copies")?).unwrap_or(u32::MAX),
    ))
}

/// Candidates from their rows and the (blob, class) rows of their users
/// (`''`: a rendition).
fn assemble_candidates(
    blobs: Vec<CandidateRow>,
    users: Vec<(String, String)>,
) -> Vec<LayoutCandidate> {
    let mut by_blob: HashMap<String, Vec<String>> = HashMap::new();
    for (blob, class) in users {
        by_blob.entry(blob).or_default().push(class);
    }
    blobs
        .into_iter()
        .map(|(blob, stored_size, layout, node_copies)| {
            let mut classes = by_blob.remove(blob.id.as_str()).unwrap_or_default();
            let renditions = classes.iter().any(String::is_empty);
            classes.retain(|c| !c.is_empty());
            classes.sort();
            classes.dedup();
            LayoutCandidate {
                blob,
                stored_size,
                layout,
                node_copies,
                classes,
                renditions,
            }
        })
        .collect()
}

impl PgMetadataStore {
    pub(super) async fn ec_layout_candidates(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<LayoutCandidate>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {}, COALESCE(b.stored_size, b.size) AS blob_stored_size, {LAYOUT_COLUMNS},
                    (SELECT COUNT(*) FROM blob_locations l
                      WHERE l.blob_id = b.id AND l.location LIKE 'node:%') AS node_copies
             FROM blobs b LEFT JOIN blob_erasure e ON e.blob_id = b.id
             WHERE b.state = 'active' AND b.id > $1 ORDER BY b.id LIMIT $2",
            blob_columns()
        )))
        .bind(after.map_or("", |a| a.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        let blobs = rows
            .iter()
            .map(candidate_from_row)
            .collect::<Result<Vec<_>>>()?;
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        // Who uses each blob: versions (their class), multipart uploads
        // (the upload's class) and renditions ('': written classless).
        let ids: Vec<String> = blobs.iter().map(|(b, ..)| b.id.to_string()).collect();
        let users = sqlx::query(
            "SELECT s.blob_id AS blob_id, v.storage_class AS class
               FROM version_segments s JOIN object_versions v ON v.seq = s.version_seq
              WHERE s.blob_id = ANY($1)
             UNION
             SELECT p.blob_id, COALESCE(u.attributes::jsonb ->> 'storage_class', 'STANDARD')
               FROM multipart_parts p JOIN multipart_uploads u ON u.upload_id = p.upload_id
              WHERE p.blob_id = ANY($1)
             UNION
             SELECT r.blob_id, '' FROM object_variants r WHERE r.blob_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(|row| Ok((col::<String>(row, "blob_id")?, col::<String>(row, "class")?)))
        .collect::<Result<Vec<_>>>()?;
        Ok(assemble_candidates(blobs, users))
    }

    pub(super) async fn ec_switch_to_shards(
        &self,
        blob_id: &BlobId,
        layout: &ErasureLayout,
    ) -> Result<Option<Vec<Location>>> {
        let removed: Option<Vec<String>> = write_tx!(self, |tx| {
            let row = sqlx::query(AssertSqlSafe(format!(
                "SELECT {LAYOUT_COLUMNS} FROM blob_erasure e JOIN blobs b ON b.id = e.blob_id
                 WHERE e.blob_id = $1 AND b.state = 'active'"
            )))
            .bind(blob_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            if row.as_ref().map(layout_from_row).transpose()? != Some(*layout) {
                return Ok(None);
            }
            let complete: i64 = sqlx::query_scalar(
                "SELECT COUNT(DISTINCT shard) FROM blob_shards
                 WHERE blob_id = $1 AND state = 'ok' AND location LIKE 'node:%' AND shard < $2",
            )
            .bind(blob_id.as_str())
            .bind(i32::from(layout.total_shards()))
            .fetch_one(&mut *tx)
            .await?;
            if complete != i64::from(layout.total_shards()) {
                return Ok(None);
            }
            let removed: Vec<String> = sqlx::query_scalar(
                "DELETE FROM blob_locations WHERE blob_id = $1 AND location LIKE 'node:%'
                 RETURNING location",
            )
            .bind(blob_id.as_str())
            .fetch_all(&mut *tx)
            .await?;
            Ok(Some(removed))
        })?;
        removed
            .map(|list| {
                list.iter()
                    .map(|l| Location::parse(l).ok_or_else(|| corrupt("location")))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()
    }

    pub(super) async fn ec_switch_to_copies(
        &self,
        blob_id: &BlobId,
        layout: &ErasureLayout,
        min_copies: u32,
    ) -> Result<Option<Vec<ShardLocation>>> {
        write_tx!(self, |tx| {
            let row = sqlx::query(AssertSqlSafe(format!(
                "SELECT {LAYOUT_COLUMNS} FROM blob_erasure e WHERE e.blob_id = $1"
            )))
            .bind(blob_id.as_str())
            .fetch_optional(&mut *tx)
            .await?;
            if row.as_ref().map(layout_from_row).transpose()? != Some(*layout) {
                return Ok(None);
            }
            let copies: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM blob_locations
                 WHERE blob_id = $1 AND state = 'ok' AND location LIKE 'node:%'",
            )
            .bind(blob_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            if copies < i64::from(min_copies.max(1)) {
                return Ok(None);
            }
            let shards = sqlx::query(
                "DELETE FROM blob_shards WHERE blob_id = $1
                 RETURNING blob_id, shard, location, state, verified_at, created_at",
            )
            .bind(blob_id.as_str())
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(shard_from_row)
            .collect::<Result<Vec<_>>>()?;
            sqlx::query("DELETE FROM blob_erasure WHERE blob_id = $1")
                .bind(blob_id.as_str())
                .execute(&mut *tx)
                .await?;
            Ok(Some(shards))
        })
    }
}
