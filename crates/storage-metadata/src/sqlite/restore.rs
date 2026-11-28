//! SQLite implementation of the restore state (migration 0018).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::sqlite::SqliteRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    MAX_RESTORE_LOOKUP, NewRestore, RestoreJob, RestoreRequestOutcome, RestoreStore,
};
use storage_core::restore::{RestoreState, RestoreTier};
use storage_core::types::BucketId;

use super::rows::ts;
use super::{SqliteMetadataStore, db};

const STATE_COLUMNS: &str = "r.version_seq, r.days, r.priority, r.requested_at, r.ongoing, \
                             r.completed_at, r.expires_at";
const JOB_COLUMNS: &str = "r.version_seq, r.days, r.priority, r.attempts, r.last_error, \
                           r.not_before, r.expires_at, v.bucket_id, v.object_key, v.version_id, \
                           v.storage_class";

fn col<'r, T>(row: &'r SqliteRow, name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    row.try_get(name).map_err(db)
}

fn tier(row: &SqliteRow) -> Result<RestoreTier> {
    RestoreTier::from_priority(col(row, "priority")?)
        .ok_or_else(|| StorageError::Metadata("corrupt restore priority".into()))
}

fn state_from_row(row: &SqliteRow) -> Result<RestoreState> {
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

fn job_from_row(row: &SqliteRow) -> Result<RestoreJob> {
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

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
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
impl RestoreStore for SqliteMetadataStore {
    async fn request_restore(
        &self,
        version_seq: i64,
        request: &NewRestore,
    ) -> Result<RestoreRequestOutcome> {
        let now = request.now.timestamp_millis();
        let expires = request.expires_at.timestamp_millis();
        let mut tx = self.begin().await?;
        let current: Option<(bool, Option<i64>)> =
            sqlx::query_as("SELECT ongoing, expires_at FROM object_restores WHERE version_seq = ?")
                .bind(version_seq)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        let outcome = match current {
            Some((true, _)) => RestoreRequestOutcome::InProgress,
            Some((false, Some(expires_at))) if expires_at > now => {
                sqlx::query(
                    "UPDATE object_restores SET days = ?, requested_at = ?, expires_at = ?
                     WHERE version_seq = ?",
                )
                .bind(i64::from(request.days))
                .bind(now)
                .bind(expires)
                .bind(version_seq)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                RestoreRequestOutcome::Extended
            }
            _ => {
                let done = request.complete_now;
                sqlx::query(
                    "INSERT INTO object_restores (version_seq, days, priority, requested_at,
                         ongoing, completed_at, expires_at, attempts, not_before, last_error)
                     VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?, NULL)
                     ON CONFLICT (version_seq) DO UPDATE SET days = excluded.days,
                         priority = excluded.priority, requested_at = excluded.requested_at,
                         ongoing = excluded.ongoing, completed_at = excluded.completed_at,
                         expires_at = excluded.expires_at, attempts = 0,
                         not_before = excluded.not_before, last_error = NULL",
                )
                .bind(version_seq)
                .bind(i64::from(request.days))
                .bind(request.tier.priority())
                .bind(now)
                .bind(!done)
                .bind(done.then_some(now))
                .bind(done.then_some(expires))
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
                RestoreRequestOutcome::Started
            }
        };
        tx.commit().await.map_err(db)?;
        Ok(outcome)
    }

    async fn get_restore(&self, version_seq: i64) -> Result<Option<RestoreState>> {
        let row = sqlx::query(AssertSqlSafe(format!(
            "SELECT {STATE_COLUMNS} FROM object_restores r WHERE r.version_seq = ?"
        )))
        .bind(version_seq)
        .fetch_optional(&self.reader)
        .await
        .map_err(db)?;
        row.as_ref().map(state_from_row).transpose()
    }

    async fn restores_of_versions(&self, version_seqs: &[i64]) -> Result<Vec<RestoreState>> {
        check_lookup(version_seqs.len())?;
        if version_seqs.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {STATE_COLUMNS} FROM object_restores r WHERE r.version_seq IN ({})
             ORDER BY r.version_seq",
            placeholders(version_seqs.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for seq in version_seqs {
            query = query.bind(seq);
        }
        let rows = query.fetch_all(&self.reader).await.map_err(db)?;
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
        let sql = format!(
            "SELECT v.object_key, {STATE_COLUMNS}
             FROM object_versions v JOIN object_restores r ON r.version_seq = v.seq
             WHERE v.bucket_id = ? AND v.is_latest = 1 AND v.object_key IN ({})
             ORDER BY v.object_key",
            placeholders(keys.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql)).bind(bucket_id.as_str());
        for key in keys {
            query = query.bind(key);
        }
        let rows = query.fetch_all(&self.reader).await.map_err(db)?;
        rows.iter()
            .map(|row| Ok((col(row, "object_key")?, state_from_row(row)?)))
            .collect()
    }

    async fn due_restores(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<RestoreJob>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {JOB_COLUMNS}
             FROM object_restores r JOIN object_versions v ON v.seq = r.version_seq
             WHERE r.ongoing = 1 AND r.not_before <= ?
             ORDER BY r.priority, r.not_before, r.version_seq LIMIT ?"
        )))
        .bind(now.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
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
        let done = sqlx::query(
            "UPDATE object_restores SET ongoing = 0, completed_at = ?, expires_at = ?,
                 last_error = NULL
             WHERE version_seq = ? AND ongoing = 1",
        )
        .bind(completed_at.timestamp_millis())
        .bind(expires_at.timestamp_millis())
        .bind(version_seq)
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(done.rows_affected() > 0)
    }

    async fn retry_restore(
        &self,
        version_seq: i64,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE object_restores SET attempts = attempts + 1, last_error = ?, not_before = ?
             WHERE version_seq = ? AND ongoing = 1",
        )
        .bind(truncate_error(error))
        .bind(retry_at.timestamp_millis())
        .bind(version_seq)
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn expired_restores(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<RestoreJob>> {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT {JOB_COLUMNS}
             FROM object_restores r JOIN object_versions v ON v.seq = r.version_seq
             WHERE r.ongoing = 0 AND r.expires_at <= ?
             ORDER BY r.expires_at, r.version_seq LIMIT ?"
        )))
        .bind(now.timestamp_millis())
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
        .await
        .map_err(db)?;
        rows.iter().map(job_from_row).collect()
    }

    async fn remove_restore(&self, version_seq: i64, expires_at: DateTime<Utc>) -> Result<bool> {
        let removed = sqlx::query(
            "DELETE FROM object_restores
             WHERE version_seq = ? AND ongoing = 0 AND expires_at = ?",
        )
        .bind(version_seq)
        .bind(expires_at.timestamp_millis())
        .execute(&self.writer)
        .await
        .map_err(db)?;
        Ok(removed.rows_affected() > 0)
    }

    async fn restore_backlog(&self) -> Result<u64> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM object_restores WHERE ongoing = 1")
                .fetch_one(&self.reader)
                .await
                .map_err(db)?;
        Ok(count as u64)
    }
}
