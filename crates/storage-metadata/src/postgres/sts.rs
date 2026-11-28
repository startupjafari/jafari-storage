//! PostgreSQL implementation of the STS session table (mirrors
//! `sqlite/sts.rs`). Writes go through the SERIALIZABLE + retry helper, so
//! the per-subject limit holds under concurrent issues.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Row};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{MAX_STS_SESSIONS_PER_PAGE, StsStore};
use storage_core::sts::{StsInsert, StsSession, StsSessionFilter};
use storage_core::types::{TenantId, UserId};

use super::rows::ts;
use super::{PgMetadataStore, PgResult, db};

const COLUMNS: &str = "id, access_key_id, sealed_secret, token_hash, tenant_id, user_id, role, \
                       issuer, subject, user_name, groups, session_name, created_at, expires_at, \
                       revoked_at";

fn corrupt(what: &str) -> StorageError {
    StorageError::Metadata(format!("corrupt metadata: invalid STS session {what}"))
}

fn session_from_row(row: &PgRow) -> Result<StsSession> {
    let token_hash: Vec<u8> = row.try_get("token_hash").map_err(db)?;
    let groups: String = row.try_get("groups").map_err(db)?;
    Ok(StsSession {
        id: row.try_get("id").map_err(db)?,
        access_key_id: row.try_get("access_key_id").map_err(db)?,
        sealed_secret: row.try_get("sealed_secret").map_err(db)?,
        token_hash: token_hash.try_into().map_err(|_| corrupt("token hash"))?,
        tenant_id: TenantId::from_raw(row.try_get::<String, _>("tenant_id").map_err(db)?),
        user_id: UserId::from_raw(row.try_get::<String, _>("user_id").map_err(db)?),
        role: row.try_get("role").map_err(db)?,
        issuer: row.try_get("issuer").map_err(db)?,
        subject: row.try_get("subject").map_err(db)?,
        user: row.try_get("user_name").map_err(db)?,
        groups: serde_json::from_str(&groups).map_err(|_| corrupt("groups"))?,
        session_name: row.try_get("session_name").map_err(db)?,
        created_at: ts(row.try_get("created_at").map_err(db)?),
        expires_at: ts(row.try_get("expires_at").map_err(db)?),
        revoked_at: row
            .try_get::<Option<i64>, _>("revoked_at")
            .map_err(db)?
            .map(ts),
    })
}

#[async_trait]
impl StsStore for PgMetadataStore {
    async fn insert_sts_session(
        &self,
        session: &StsSession,
        max_active_per_subject: u32,
    ) -> Result<StsInsert> {
        let groups = serde_json::to_string(&session.groups)
            .map_err(|e| StorageError::internal(format!("cannot encode groups: {e}")))?;
        let now = session.created_at.timestamp_millis();
        write_tx!(self, |tx| {
            let active: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sts_sessions
                 WHERE subject = $1 AND issuer = $2 AND expires_at > $3 AND revoked_at IS NULL",
            )
            .bind(&session.subject)
            .bind(&session.issuer)
            .bind(now)
            .fetch_one(&mut *tx)
            .await?;
            if active >= i64::from(max_active_per_subject) {
                return Ok(StsInsert::TooManySessions);
            }
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO sts_sessions (access_key_id, sealed_secret, token_hash, tenant_id,
                     user_id, role, issuer, subject, user_name, groups, session_name, created_at,
                     expires_at, revoked_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, NULL)
                 RETURNING id",
            )
            .bind(&session.access_key_id)
            .bind(&session.sealed_secret)
            .bind(session.token_hash.as_slice())
            .bind(session.tenant_id.as_str())
            .bind(session.user_id.as_str())
            .bind(&session.role)
            .bind(&session.issuer)
            .bind(&session.subject)
            .bind(&session.user)
            .bind(&groups)
            .bind(&session.session_name)
            .bind(now)
            .bind(session.expires_at.timestamp_millis())
            .fetch_one(&mut *tx)
            .await?;
            Ok(StsInsert::Inserted(id))
        })
    }

    async fn get_sts_session(&self, access_key_id: &str) -> Result<Option<StsSession>> {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM sts_sessions WHERE access_key_id = $1"
        )))
        .bind(access_key_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(|row| session_from_row(&row))
        .transpose()
    }

    async fn list_sts_sessions(&self, filter: &StsSessionFilter) -> Result<Vec<StsSession>> {
        let active_at = filter.active_at.map(|t| t.timestamp_millis());
        sqlx::query(AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM sts_sessions
             WHERE id > $1
               AND ($2::TEXT IS NULL OR subject = $2)
               AND ($3::TEXT IS NULL OR role = $3)
               AND ($4::BIGINT IS NULL OR (expires_at > $4 AND revoked_at IS NULL))
             ORDER BY id LIMIT $5"
        )))
        .bind(filter.after_id)
        .bind(&filter.subject)
        .bind(&filter.role)
        .bind(active_at)
        .bind(i64::from(filter.limit.clamp(1, MAX_STS_SESSIONS_PER_PAGE)))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .iter()
        .map(session_from_row)
        .collect()
    }

    async fn revoke_sts_session(
        &self,
        access_key_id: &str,
        at: DateTime<Utc>,
    ) -> Result<Option<StsSession>> {
        let row = write_tx!(self, |tx| {
            Ok(sqlx::query(AssertSqlSafe(format!(
                "UPDATE sts_sessions SET revoked_at = $1
                 WHERE access_key_id = $2 AND revoked_at IS NULL
                 RETURNING {COLUMNS}"
            )))
            .bind(at.timestamp_millis())
            .bind(access_key_id)
            .fetch_optional(&mut *tx)
            .await?)
        })?;
        row.map(|row| session_from_row(&row)).transpose()
    }

    async fn revoke_sts_sessions_of(&self, subject: &str, at: DateTime<Utc>) -> Result<u64> {
        let at = at.timestamp_millis();
        write_tx!(self, |tx| {
            Ok(sqlx::query(
                "UPDATE sts_sessions SET revoked_at = $1
                 WHERE subject = $2 AND expires_at > $1 AND revoked_at IS NULL",
            )
            .bind(at)
            .bind(subject)
            .execute(&mut *tx)
            .await?
            .rows_affected())
        })
    }

    async fn delete_expired_sts_sessions(&self, before: DateTime<Utc>, limit: u32) -> Result<u64> {
        write_tx!(self, |tx| {
            Ok(sqlx::query(
                "DELETE FROM sts_sessions WHERE id IN (
                     SELECT id FROM sts_sessions WHERE expires_at < $1 LIMIT $2)",
            )
            .bind(before.timestamp_millis())
            .bind(i64::from(limit.max(1)))
            .execute(&mut *tx)
            .await?
            .rows_affected())
        })
    }
}
