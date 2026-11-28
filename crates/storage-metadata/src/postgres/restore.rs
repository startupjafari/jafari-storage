//! PostgreSQL implementation of the restore state (mirrors
//! `sqlite/restore.rs`). Writes go through the SERIALIZABLE + retry helper.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    MAX_RESTORE_LOOKUP, NewRestore, RestoreJob, RestoreRequestOutcome, RestoreStore,
};
use storage_core::restore::{RestoreState, RestoreTier};
use storage_core::types::BucketId;

use super::rows::ts;
use super::{PgMetadataStore, PgResult, db};

const STATE_COLUMNS: &str = "r.version_seq, r.days, r.priority, r.requested_at, r.ongoing, \
                             r.completed_at, r.expires_at";
const JOB_COLUMNS: &str = "r.version_seq, r.days, r.priority, r.attempts, r.last_error, \
                           r.not_before, r.expires_at, v.bucket_id, v.object_key, v.version_id, \
                           v.storage_class";

fn col<'r, T>(row: &'r PgRow, name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.try_get(name).map_err(db)
}

fn tier(row: &PgRow) -> Result<RestoreTier> {
    RestoreTier::from_priority(col(row, "priority")?)
        .ok_or_else(|| StorageError::Metadata("corrupt restore priority".into()))
}

fn state_from_row(row: &PgRow) -> Result<RestoreState> {
    Ok(RestoreState {
        version_seq: col(row, "version_seq")?,
        days: col::<i64>(row, "days")? as u32,
        tier: tier(row)?,
        requested_at: ts(col(row, "requested_at")?),
        ongoing: col(row, "ongoing")?,
        completed_at: col::<Option<i64>>(row, "completed_at")?.map(ts),
        expires_at: col::<Option<i64>>(row, "expires_at")?.map(ts),
    })
}

fn job_from_row(row: &PgRow) -> Result<RestoreJob> {
    Ok(RestoreJob {
        version_seq: col(row, "version_seq")?,
        bucket_id: BucketId::from_raw(col::<String>(row, "bucket_id")?),
        key: col(row, "object_key")?,
        version_id: col(row, "version_id")?,
        storage_class: col(row, "storage_class")?,
        days: col::<i64>(row, "days")? as u32,
        tier: tier(row)?,
        attempts: col::<i64>(row, "attempts")? as u32,
        last_error: col(row, "last_error")?,
        not_before: ts(col(row, "not_before")?),
        expires_at: col::<Option<i64>>(row, "expires_at")?.map(ts),
    })
}

fn check_lookup(n: usize) -> Result<()> {
    if n > MAX_RESTORE_LOOKUP {
        return Err(StorageError::internal(format!(
            "at most {MAX_RESTORE_LOOKUP} restore states per lookup"
        )));
    }
    Ok(())
}

/// Last errors are kept short.
fn truncate_error(error: &str) -> &str {
    match error.char_indices().nth(500) {
        Some((at, _)) => &error[..at],
        None => error,
    }
}

#[async_trait]
impl RestoreStore for PgMetadataStore {
    async fn request_restore(
        &self,
        version_seq: i64,
        request: &NewRestore,
    ) -> Result<RestoreRequestOutcome> {
        let now = request.now.timestamp_millis();
        let expires = request.expires_at.timestamp_millis();
        let days = i64::from(request.days);
        let done = request.complete_now;
        write_tx!(self, |tx| {
            let current: Option<(bool, Option<i64>)> = sqlx::query_as(
                "SELECT ongoing, expires_at FROM object_restores WHERE version_seq = $1",
            )
            .bind(version_seq)
            .fetch_optional(&mut *tx)
            .await?;
            let outcome: PgResult<RestoreRequestOutcome> = match current {
                Some((true, _)) => Ok(RestoreRequestOutcome::InProgress),
                Some((false, Some(expires_at))) if expires_at > now => {
                    sqlx::query(
                        "UPDATE object_restores SET days = $1, requested_at = $2, expires_at = $3
                         WHERE version_seq = $4",
                    )
                    .bind(days)
                    .bind(now)
                    .bind(expires)
                    .bind(version_seq)
                    .execute(&mut *tx)
                    .await?;
                    Ok(RestoreRequestOutcome::Extended)
                }
                _ => {
                    sqlx::query(
                        "INSERT INTO object_restores (version_seq, days, priority, requested_at,
                             ongoing, completed_at, expires_at, attempts, not_before, last_error)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, 0, $4, NULL)
                         ON CONFLICT (version_seq) DO UPDATE SET days = excluded.days,
                             priority = excluded.priority, requested_at = excluded.requested_at,
                             ongoing = excluded.ongoing, completed_at = excluded.completed_at,
                             expires_at = excluded.expires_at, attempts = 0,
                             not_before = excluded.not_before, last_error = NULL",
                    )
                    .bind(version_seq)
                    .bind(days)
                    .bind(request.tier.priority())
                    .bind(now)
                    .bind(!done)
                    .bind(done.then_some(now))
                    .bind(done.then_some(expires))
                    .execute(&mut *tx)
                    .await?;
                    Ok(RestoreRequestOutcome::Started)
                }
            };
            outcome
        })
    }

    async fn get_restore(&self, version_seq: i64) -> Result<Option<RestoreState>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STATE_COLUMNS} FROM object_restores r WHERE r.version_seq = $1"
        )))
        .bind(version_seq)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        row.as_ref().map(state_from_row).transpose()
    }

    async fn restores_of_versions(&self, version_seqs: &[i64]) -> Result<Vec<RestoreState>> {
        check_lookup(version_seqs.len())?;
        if version_seqs.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STATE_COLUMNS} FROM object_restores r WHERE r.version_seq = ANY($1)
             ORDER BY r.version_seq"
        )))
        .bind(version_seqs)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter().map(state_from_row).collect()
    }

    async fn restores_of_latest(
        &self,
        bucket_id: &BucketId,
        keys: &[String],
    ) -> Result<Vec<(String, RestoreState)>> {
        check_lookup(keys.len())?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT v.object_key, {STATE_COLUMNS}
             FROM object_versions v JOIN object_restores r ON r.version_seq = v.seq
             WHERE v.bucket_id = $1 AND v.is_latest = 1 AND v.object_key = ANY($2)
             ORDER BY v.object_key"
        )))
        .bind(bucket_id.as_str())
        .bind(keys)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter()
            .map(|row| Ok((col(row, "object_key")?, state_from_row(row)?)))
            .collect()
    }

    async fn due_restores(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<RestoreJob>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {JOB_COLUMNS}
             FROM object_restores r JOIN object_versions v ON v.seq = r.version_seq
             WHERE r.ongoing AND r.not_before <= $1
             ORDER BY r.priority, r.not_before, r.version_seq LIMIT $2"
        )))
        .bind(now.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter().map(job_from_row).collect()
    }

    async fn complete_restore(
        &self,
        version_seq: i64,
        completed_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<bool> {
        write_tx!(self, |tx| {
            let done = sqlx::query(
                "UPDATE object_restores SET ongoing = FALSE, completed_at = $1, expires_at = $2,
                     last_error = NULL
                 WHERE version_seq = $3 AND ongoing",
            )
            .bind(completed_at.timestamp_millis())
            .bind(expires_at.timestamp_millis())
            .bind(version_seq)
            .execute(&mut *tx)
            .await?;
            Ok(done.rows_affected() > 0)
        })
    }

    async fn retry_restore(
        &self,
        version_seq: i64,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<()> {
        let error = truncate_error(error);
        write_tx!(self, |tx| {
            sqlx::query(
                "UPDATE object_restores SET attempts = attempts + 1, last_error = $1,
                     not_before = $2
                 WHERE version_seq = $3 AND ongoing",
            )
            .bind(error)
            .bind(retry_at.timestamp_millis())
            .bind(version_seq)
            .execute(&mut *tx)
            .await?;
            Ok(())
        })
    }

    async fn expired_restores(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<RestoreJob>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {JOB_COLUMNS}
             FROM object_restores r JOIN object_versions v ON v.seq = r.version_seq
             WHERE NOT r.ongoing AND r.expires_at <= $1
             ORDER BY r.expires_at, r.version_seq LIMIT $2"
        )))
        .bind(now.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter().map(job_from_row).collect()
    }

    async fn remove_restore(&self, version_seq: i64, expires_at: DateTime<Utc>) -> Result<bool> {
        write_tx!(self, |tx| {
            let removed = sqlx::query(
                "DELETE FROM object_restores
                 WHERE version_seq = $1 AND NOT ongoing AND expires_at = $2",
            )
            .bind(version_seq)
            .bind(expires_at.timestamp_millis())
            .execute(&mut *tx)
            .await?;
            Ok(removed.rows_affected() > 0)
        })
    }

    async fn restore_backlog(&self) -> Result<u64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM object_restores WHERE ongoing")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        Ok(count as u64)
    }
}
