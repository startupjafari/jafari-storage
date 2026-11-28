//! Restore state of archived object versions (S3 `RestoreObject`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::errors::Result;
use crate::restore::{RestoreState, RestoreTier};
use crate::types::BucketId;

/// Most versions or keys per restore-state lookup (one listing page).
pub const MAX_RESTORE_LOOKUP: usize = 1000;

/// A RestoreObject request as the store records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRestore {
    pub days: u32,
    pub tier: RestoreTier,
    pub now: DateTime<Utc>,
    /// The data is readable at once (instant classes): the restore is
    /// recorded as completed at `now`, expiring at `expires_at`.
    pub complete_now: bool,
    /// Expiry of a restore completed (or extended) at `now`.
    pub expires_at: DateTime<Utc>,
}

/// What a RestoreObject request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreRequestOutcome {
    /// A new restore: running (`complete_now` false) or done.
    Started,
    /// The version was restored and still is: the expiry was moved to
    /// `expires_at`.
    Extended,
    /// A restore is running; nothing changed.
    InProgress,
}

/// A restore the worker has to finish (or, once expired, clean up).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreJob {
    pub version_seq: i64,
    pub bucket_id: BucketId,
    pub key: String,
    pub version_id: String,
    pub storage_class: String,
    pub days: u32,
    pub tier: RestoreTier,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub not_before: DateTime<Utc>,
    /// Set for completed restores.
    pub expires_at: Option<DateTime<Utc>>,
}

#[async_trait]
pub trait RestoreStore: Send + Sync + 'static {
    /// Record a RestoreObject request for a version, atomically:
    /// no restore (or an expired one) → `Started`; a valid completed one →
    /// `Extended`; a running one → `InProgress`. The state references the
    /// version and goes with it; for a version deleted meanwhile the
    /// request fails.
    async fn request_restore(
        &self,
        version_seq: i64,
        request: &NewRestore,
    ) -> Result<RestoreRequestOutcome>;
    async fn get_restore(&self, version_seq: i64) -> Result<Option<RestoreState>>;
    /// Restore states of these versions (at most [`MAX_RESTORE_LOOKUP`]);
    /// versions without one are left out.
    async fn restores_of_versions(&self, version_seqs: &[i64]) -> Result<Vec<RestoreState>>;
    /// Restore states of the current versions of these keys (at most
    /// [`MAX_RESTORE_LOOKUP`]), by key.
    async fn restores_of_latest(
        &self,
        bucket_id: &BucketId,
        keys: &[String],
    ) -> Result<Vec<(String, RestoreState)>>;
    /// Running restores due at `now`: fastest tier first, then oldest.
    async fn due_restores(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<RestoreJob>>;
    /// Mark a running restore done. False when it is not running (gone).
    async fn complete_restore(
        &self,
        version_seq: i64,
        completed_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<bool>;
    /// Record a failed attempt; the restore is due again at `retry_at`.
    async fn retry_restore(
        &self,
        version_seq: i64,
        error: &str,
        retry_at: DateTime<Utc>,
    ) -> Result<()>;
    /// Completed restores that expired at or before `now`, oldest first.
    async fn expired_restores(&self, now: DateTime<Utc>, limit: u32) -> Result<Vec<RestoreJob>>;
    /// Forget a completed restore if it still expires at `expires_at` (a
    /// restore extended meanwhile stays). True when it was removed.
    async fn remove_restore(&self, version_seq: i64, expires_at: DateTime<Utc>) -> Result<bool>;
    /// Restores still running.
    async fn restore_backlog(&self) -> Result<u64>;
}
