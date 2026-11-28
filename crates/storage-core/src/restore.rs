//! S3 `RestoreObject` for the archive storage classes (`GLACIER`,
//! `DEEP_ARCHIVE`).
//!
//! Two behaviours, chosen per class by the operator:
//!
//! * **Instant** (default): archived objects read like any other. A restore
//!   request is accepted and completes at once (recorded with its expiry,
//!   reported in `x-amz-restore`), so clients written for Amazon S3 work
//!   unchanged.
//! * **Restore required** (`StorageClasses::with_restore_required`): the
//!   data of an archived version is readable (GET, CopyObject and
//!   UploadPartCopy sources, JTP chunk reads) only while a restore is
//!   valid. A request starts a restore job; the restore worker brings data
//!   kept on a backend back to the nodes as a temporary copy and marks the
//!   restore done, with an expiry of `Days` after completion rounded up to
//!   midnight UTC. After the expiry a maintenance pass forgets the restore
//!   and drops the temporary copy. The tier (`Expedited`, `Standard`,
//!   `Bulk`) only orders the queue.
//!
//! Restore state is kept per version and goes with it.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::StorageCore;
use crate::bucket::lifecycle::due_after;
use crate::errors::{Result, StorageError};
use crate::ports::{MAX_RESTORE_LOOKUP, NewRestore, RestoreRequestOutcome};
use crate::storage_class::is_archive;
use crate::types::{Bucket, ObjectSummary, ObjectVersion, RequestContext, VersionSummary};

/// Longest restore (`Days`), about a hundred years.
pub const MAX_RESTORE_DAYS: u32 = 36_500;

/// Retrieval tier of a restore; here it only orders the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum RestoreTier {
    Expedited,
    Standard,
    Bulk,
}

impl RestoreTier {
    pub const ALL: [RestoreTier; 3] = [Self::Expedited, Self::Standard, Self::Bulk];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Expedited => "Expedited",
            Self::Standard => "Standard",
            Self::Bulk => "Bulk",
        }
    }

    /// The S3 spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == raw)
    }

    /// Queue order: lower runs first.
    pub fn priority(self) -> i64 {
        match self {
            Self::Expedited => 0,
            Self::Standard => 1,
            Self::Bulk => 2,
        }
    }

    pub fn from_priority(priority: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.priority() == priority)
    }
}

/// A validated restore request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreRequest {
    pub days: u32,
    pub tier: RestoreTier,
}

impl RestoreRequest {
    /// `Days` (required, 1..=36500) and the tier (default `Standard`).
    pub fn new(days: Option<i64>, tier: Option<&str>) -> Result<Self> {
        let days = days.ok_or_else(|| {
            StorageError::MalformedXml("a restore of an archived object needs 'Days'".into())
        })?;
        let days = u32::try_from(days)
            .ok()
            .filter(|d| (1..=MAX_RESTORE_DAYS).contains(d))
            .ok_or_else(|| {
                StorageError::invalid_argument(format!(
                    "'Days' must be between 1 and {MAX_RESTORE_DAYS}"
                ))
            })?;
        let tier = match tier {
            None => RestoreTier::Standard,
            Some(raw) => RestoreTier::parse(raw.trim()).ok_or_else(|| {
                StorageError::MalformedXml(format!(
                    "unknown restore tier {raw:?} (Expedited, Standard or Bulk)"
                ))
            })?,
        };
        Ok(Self { days, tier })
    }
}

/// The restore of one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreState {
    pub version_seq: i64,
    pub days: u32,
    pub tier: RestoreTier,
    /// The latest request (a repeated request extends a completed restore).
    pub requested_at: DateTime<Utc>,
    /// The restore is still running.
    pub ongoing: bool,
    pub completed_at: Option<DateTime<Utc>>,
    /// When the restored copy goes (completed restores).
    pub expires_at: Option<DateTime<Utc>>,
}

impl RestoreState {
    /// The restored data may be read at `now`.
    pub fn readable_at(&self, now: DateTime<Utc>) -> bool {
        !self.ongoing && self.expires_at.is_some_and(|e| e > now)
    }

    /// Worth reporting at `now` (`x-amz-restore`, `RestoreStatus`): running,
    /// or completed and not expired.
    pub fn visible_at(&self, now: DateTime<Utc>) -> bool {
        self.ongoing || self.readable_at(now)
    }
}

/// Expiry of a restore completed at `at`: `days` later, rounded up to the
/// next midnight UTC (as in S3).
pub fn restore_expiry(at: DateTime<Utc>, days: u32) -> DateTime<Utc> {
    due_after(at, days)
}

#[derive(Debug, Clone)]
pub struct RestoreObjectInput {
    pub bucket: String,
    pub key: String,
    pub version_id: Option<String>,
    pub request: RestoreRequest,
}

/// How a RestoreObject request was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// A new restore (`202 Accepted`).
    Accepted,
    /// Already restored; the expiry was extended (`200 OK`).
    AlreadyRestored,
}

fn not_archived(class: &str) -> StorageError {
    StorageError::InvalidObjectState {
        storage_class: class.to_owned(),
        reason: "Restore is not allowed for the object's current storage class",
    }
}

fn not_restored(class: &str) -> StorageError {
    StorageError::InvalidObjectState {
        storage_class: class.to_owned(),
        reason: "The operation is not valid for the object's storage class",
    }
}

impl StorageCore {
    /// `RestoreObject` (`POST /{bucket}/{key}?restore`).
    pub async fn restore_object(
        &self,
        ctx: &RequestContext,
        input: RestoreObjectInput,
    ) -> Result<RestoreOutcome> {
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        let version = self
            .resolve_version(&bucket, &input.key, input.version_id.as_deref())
            .await?;
        let class = version.attributes.storage_class();
        if !is_archive(class) {
            return Err(not_archived(class));
        }
        let now = Utc::now();
        let days = input.request.days;
        let outcome = self
            .meta
            .request_restore(
                version.seq,
                &NewRestore {
                    days,
                    tier: input.request.tier,
                    now,
                    complete_now: !self.limits.storage_classes.requires_restore(class),
                    expires_at: restore_expiry(now, days),
                },
            )
            .await?;
        match outcome {
            RestoreRequestOutcome::Started => {
                metrics::counter!("jafari_restores_requested_total",
                    "tier" => input.request.tier.as_str())
                .increment(1);
                Ok(RestoreOutcome::Accepted)
            }
            RestoreRequestOutcome::Extended => Ok(RestoreOutcome::AlreadyRestored),
            RestoreRequestOutcome::InProgress => Err(StorageError::RestoreAlreadyInProgress),
        }
    }

    /// The restore of an archived version, when it has one worth reporting.
    pub async fn restore_state(&self, version: &ObjectVersion) -> Result<Option<RestoreState>> {
        if version.is_delete_marker || !is_archive(version.attributes.storage_class()) {
            return Ok(None);
        }
        let now = Utc::now();
        Ok(self
            .meta
            .get_restore(version.seq)
            .await?
            .filter(|s| s.visible_at(now)))
    }

    /// Refuse to read the data of a version whose class requires a restore
    /// unless it is restored (`InvalidObjectState`).
    pub fn check_readable(
        &self,
        version: &ObjectVersion,
        restore: Option<&RestoreState>,
    ) -> Result<()> {
        let class = version.attributes.storage_class();
        if version.is_delete_marker || !self.limits.storage_classes.requires_restore(class) {
            return Ok(());
        }
        if restore.is_some_and(|s| s.readable_at(Utc::now())) {
            Ok(())
        } else {
            Err(not_restored(class))
        }
    }

    /// [`Self::check_readable`] with the version's restore state looked up.
    pub async fn ensure_readable(&self, version: &ObjectVersion) -> Result<()> {
        if !self
            .limits
            .storage_classes
            .requires_restore(version.attributes.storage_class())
        {
            return Ok(());
        }
        let restore = self.restore_state(version).await?;
        self.check_readable(version, restore.as_ref())
    }

    /// Restore states of the archived objects of a listing page, by key.
    pub async fn restore_states_of_objects(
        &self,
        bucket: &Bucket,
        objects: &[ObjectSummary],
    ) -> Result<HashMap<String, RestoreState>> {
        let keys: Vec<String> = objects
            .iter()
            .filter(|o| is_archive(&o.storage_class))
            .map(|o| o.key.clone())
            .collect();
        let now = Utc::now();
        let mut out = HashMap::new();
        for batch in keys.chunks(MAX_RESTORE_LOOKUP) {
            for (key, state) in self.meta.restores_of_latest(&bucket.id, batch).await? {
                if state.visible_at(now) {
                    out.insert(key, state);
                }
            }
        }
        Ok(out)
    }

    /// Restore states of the archived versions of a listing page, by
    /// version sequence number.
    pub async fn restore_states_of_versions(
        &self,
        versions: &[VersionSummary],
    ) -> Result<HashMap<i64, RestoreState>> {
        let seqs: Vec<i64> = versions
            .iter()
            .filter(|v| !v.is_delete_marker && is_archive(&v.storage_class))
            .map(|v| v.seq)
            .collect();
        let now = Utc::now();
        let mut out = HashMap::new();
        for batch in seqs.chunks(MAX_RESTORE_LOOKUP) {
            for state in self.meta.restores_of_versions(batch).await? {
                if state.visible_at(now) {
                    out.insert(state.version_seq, state);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn requests_are_validated() {
        assert_eq!(
            RestoreRequest::new(Some(7), None).unwrap(),
            RestoreRequest {
                days: 7,
                tier: RestoreTier::Standard
            }
        );
        assert_eq!(
            RestoreRequest::new(Some(36_500), Some("Bulk"))
                .unwrap()
                .tier,
            RestoreTier::Bulk
        );
        assert_eq!(
            RestoreRequest::new(Some(1), Some(" Expedited "))
                .unwrap()
                .tier,
            RestoreTier::Expedited
        );
        for days in [0, -1, 36_501, i64::MAX] {
            assert!(
                matches!(
                    RestoreRequest::new(Some(days), None),
                    Err(StorageError::InvalidArgument(_))
                ),
                "{days}"
            );
        }
        assert!(matches!(
            RestoreRequest::new(None, None),
            Err(StorageError::MalformedXml(_))
        ));
        assert!(matches!(
            RestoreRequest::new(Some(1), Some("standard")),
            Err(StorageError::MalformedXml(_))
        ));
    }

    #[test]
    fn tiers_order_the_queue() {
        for tier in RestoreTier::ALL {
            assert_eq!(RestoreTier::from_priority(tier.priority()), Some(tier));
            assert_eq!(RestoreTier::parse(tier.as_str()), Some(tier));
        }
        assert!(RestoreTier::Expedited.priority() < RestoreTier::Standard.priority());
        assert!(RestoreTier::Standard.priority() < RestoreTier::Bulk.priority());
        assert_eq!(RestoreTier::from_priority(7), None);
    }

    #[test]
    fn expiry_and_readability() {
        assert_eq!(
            restore_expiry(at("2026-11-28T10:00:00Z"), 1),
            at("2026-11-30T00:00:00Z")
        );
        let mut state = RestoreState {
            version_seq: 1,
            days: 1,
            tier: RestoreTier::Standard,
            requested_at: at("2026-11-28T10:00:00Z"),
            ongoing: true,
            completed_at: None,
            expires_at: None,
        };
        let now = at("2026-11-28T12:00:00Z");
        assert!(!state.readable_at(now));
        assert!(state.visible_at(now));
        state.ongoing = false;
        state.completed_at = Some(now);
        state.expires_at = Some(restore_expiry(now, 1));
        assert!(state.readable_at(now));
        assert!(!state.readable_at(at("2026-11-30T00:00:00Z")));
        assert!(!state.visible_at(at("2026-12-01T00:00:00Z")));
    }
}
