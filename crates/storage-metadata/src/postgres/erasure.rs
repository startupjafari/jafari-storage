//! PostgreSQL: layouts and shard locations of erasure-coded blobs
//! (migration 0014; mirrors `sqlite/erasure.rs`). The `PlacementStore`
//! methods in `placement.rs` delegate here.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    ErasureBlob, ErasureLayout, Location, LocationState, ShardCandidate, ShardLocation,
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
