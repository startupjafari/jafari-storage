//! Storage-class tiers: moving the data of object versions to the backend
//! their storage class is configured for (lifecycle transitions, and writes
//! or copies straight into such a class).
//!
//! The class change and a queued *tier move* are committed in one
//! transaction (see `storage_core::bucket::lifecycle`). For each due move
//! the worker
//!
//! 1. copies every blob of the version to the class's backend unless a
//!    copy is already there (idempotent; residency rules are checked per
//!    blob, and a blob that may not live there stays where it is);
//! 2. drops the node copies of each blob used only by versions whose
//!    classes live on that same backend — blobs shared (deduplication,
//!    copies) with versions of other classes, renditions or multipart
//!    parts keep their node copies, and so do blobs of restored versions
//!    (see [`crate::restore`]);
//! 3. removes the queue row. A failure leaves the row in place with an
//!    exponential back-off, so moves resume after restarts and outages.
//!
//! Reads of tiered data go through the [`TieredBlobStore`] as for any
//! remote copy; only classes configured to require a restore refuse reads
//! of versions that are not restored (`storage_core::restore`).

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{BackendRecord, Location, LocationState, TierMove};
use storage_core::storage_class::StorageClasses;

use crate::migrate::drop_node_copy;
use crate::residency::ResidencyIndex;
use crate::tiered::TieredBlobStore;

/// Limits of one pass.
#[derive(Debug, Clone, Copy)]
pub struct TierOptions {
    /// Queued moves looked at per pass.
    pub max_moves: u32,
    /// Stop starting new moves once this many bytes were copied.
    pub max_bytes: u64,
}

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierReport {
    /// Moves finished (data placed, or nothing left to do).
    pub moved: u64,
    /// Blobs copied to a backend and the stored bytes sent.
    pub blobs: u64,
    pub bytes: u64,
    /// Blobs whose node copies stay because something else uses them.
    pub kept_local: u64,
    /// Blobs a residency rule keeps off the class's backend.
    pub residency: u64,
    /// Moves with nothing to do: the version is gone, its class changed,
    /// or the class keeps its data locally now.
    pub obsolete: u64,
    /// Moves that failed and wait for a retry.
    pub retried: u64,
    /// Queued moves left after the pass.
    pub backlog: u64,
}

/// Back-off after `attempts` failed attempts: 1 minute doubling, at most
/// 6 hours.
pub fn backoff(attempts: u32) -> Duration {
    Duration::from_secs((60u64 << attempts.min(9)).min(6 * 3600))
}

fn backend_matches(name_or_id: &str, record: &BackendRecord) -> bool {
    name_or_id == record.id || name_or_id == record.name
}

/// Whether the node copies of `blob` may go once it is on `record`: only
/// versions whose classes keep their data on that backend use it, and
/// none of them is restored (a restore's temporary copy stays until the
/// restore expires).
pub(crate) async fn exclusive_to_backend(
    store: &TieredBlobStore,
    classes: &StorageClasses,
    blob: &storage_core::types::BlobId,
    record: &BackendRecord,
) -> Result<bool> {
    let refs = store.meta().blob_tier_refs(blob).await?;
    Ok(!refs.other
        && !refs.restored
        && refs.classes.iter().all(|class| {
            classes
                .backend(class)
                .is_some_and(|b| backend_matches(b, record))
        }))
}

/// Work through the tier moves due at `now`.
pub async fn tier_pass(
    store: &TieredBlobStore,
    classes: &StorageClasses,
    options: TierOptions,
    now: DateTime<Utc>,
) -> Result<TierReport> {
    let meta = store.meta();
    let mut report = TierReport::default();
    let due = meta.due_tier_moves(now, options.max_moves.max(1)).await?;
    if !due.is_empty() {
        let residency = ResidencyIndex::load(meta).await?;
        for mv in due {
            if report.bytes >= options.max_bytes {
                break;
            }
            match move_version(store, classes, &residency, &mv, &mut report).await {
                Ok(()) => {
                    meta.finish_tier_move(mv.version_seq, &mv.storage_class)
                        .await?;
                    report.moved += 1;
                }
                Err(err) => {
                    let retry_at =
                        now + chrono::Duration::from_std(backoff(mv.attempts)).unwrap_or_default();
                    tracing::warn!(bucket = %mv.bucket_id, key = %mv.key, version = %mv.version_id,
                        storage_class = %mv.storage_class, attempts = mv.attempts + 1,
                        error = %err, "tier move failed; will retry");
                    meta.retry_tier_move(
                        mv.version_seq,
                        &mv.storage_class,
                        &err.to_string(),
                        retry_at,
                    )
                    .await?;
                    report.retried += 1;
                }
            }
        }
    }
    report.backlog = meta.tier_backlog().await?;
    metrics::counter!("jafari_tier_moves_total", "outcome" => "moved").increment(report.moved);
    metrics::counter!("jafari_tier_moves_total", "outcome" => "retried").increment(report.retried);
    metrics::counter!("jafari_tier_bytes_total").increment(report.bytes);
    metrics::counter!("jafari_tier_residency_skips_total").increment(report.residency);
    metrics::gauge!("jafari_tier_backlog").set(report.backlog as f64);
    Ok(report)
}

/// Place the data of one version on its class's backend.
async fn move_version(
    store: &TieredBlobStore,
    classes: &StorageClasses,
    residency: &ResidencyIndex,
    mv: &TierMove,
    report: &mut TierReport,
) -> Result<()> {
    let meta = store.meta();
    let Some(backend) = classes.backend(&mv.storage_class) else {
        report.obsolete += 1;
        return Ok(());
    };
    let version = meta
        .get_version(&mv.bucket_id, &mv.key, Some(&mv.version_id))
        .await?;
    let Some(version) = version.filter(|v| v.attributes.storage_class() == mv.storage_class) else {
        report.obsolete += 1;
        return Ok(());
    };
    let (_, record) = store.backends().get(backend).await?;
    if !record.enabled {
        return Err(StorageError::Unavailable(format!(
            "backend {} is disabled",
            record.name
        )));
    }
    let target = Location::Backend(record.id.clone());
    for segment in &version.segments {
        let blob = &segment.blob_id;
        if let Some(allowed) = residency.for_blob(meta, blob).await?
            && !allowed.iter().any(|j| j == &record.jurisdiction)
        {
            tracing::info!(%blob, jurisdiction = %record.jurisdiction,
                "residency forbids the storage class's backend; the blob stays");
            report.residency += 1;
            continue;
        }
        let locations = meta.blob_locations(blob).await?;
        let on_backend = locations
            .iter()
            .any(|l| l.location == target && l.state == LocationState::Ok);
        if !on_backend {
            report.bytes += store.copy_to_backend(&record.id, segment).await?;
            report.blobs += 1;
        }
        let node_copies: Vec<&Location> = locations
            .iter()
            .map(|l| &l.location)
            .filter(|l| l.is_node())
            .collect();
        if node_copies.is_empty() {
            continue;
        }
        if !exclusive_to_backend(store, classes, blob, &record).await? {
            report.kept_local += 1;
            continue;
        }
        for node in node_copies {
            drop_node_copy(store, blob, node).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_is_capped() {
        assert_eq!(backoff(0), Duration::from_secs(60));
        assert_eq!(backoff(1), Duration::from_secs(120));
        assert_eq!(backoff(5), Duration::from_secs(60 * 32));
        assert_eq!(backoff(40), Duration::from_secs(6 * 3600));
    }
}
