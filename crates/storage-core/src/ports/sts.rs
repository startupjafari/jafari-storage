//! STS port: temporary credentials (migration 0016).
//!
//! Every mutation is one transaction. Listings are cursor-paginated and
//! indexed; expired sessions are removed in bounded batches.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::errors::Result;
use crate::sts::{StsInsert, StsSession, StsSessionFilter};

/// Most sessions one listing returns.
pub const MAX_STS_SESSIONS_PER_PAGE: u32 = 1000;

#[async_trait]
pub trait StsStore: Send + Sync {
    /// Store a new session, unless its subject (with the same issuer)
    /// already holds `max_active_per_subject` sessions that are active at
    /// `session.created_at`. Atomic: concurrent issues cannot exceed the
    /// limit.
    async fn insert_sts_session(
        &self,
        session: &StsSession,
        max_active_per_subject: u32,
    ) -> Result<StsInsert>;
    /// A session by access key id, whatever its state.
    async fn get_sts_session(&self, access_key_id: &str) -> Result<Option<StsSession>>;
    /// Sessions in id order (at most [`MAX_STS_SESSIONS_PER_PAGE`]).
    async fn list_sts_sessions(&self, filter: &StsSessionFilter) -> Result<Vec<StsSession>>;
    /// Revoke one session. Returns the session when it was not revoked yet.
    async fn revoke_sts_session(
        &self,
        access_key_id: &str,
        at: DateTime<Utc>,
    ) -> Result<Option<StsSession>>;
    /// Revoke every unexpired session of a subject (any issuer). Returns
    /// how many were revoked.
    async fn revoke_sts_sessions_of(&self, subject: &str, at: DateTime<Utc>) -> Result<u64>;
    /// Delete up to `limit` sessions that expired before `before`.
    async fn delete_expired_sts_sessions(&self, before: DateTime<Utc>, limit: u32) -> Result<u64>;
}
