//! Restores of archived object versions (S3 `RestoreObject`) in storage
//! classes that require one (`storage_core::restore`).
//!
//! One pass of the worker
//!
//! 1. takes the running restores that are due, fastest tier first. For
//!    each, every blob of the version that has no copy on the nodes (data
//!    the tiering worker moved to the class's backend) is recalled with
//!    the same machinery as a Portable Objects `recall`: fetched from the
//!    backend through L2, verified and imported as a node copy, which is
//!    the restore's *temporary copy*. Data that is still on the nodes
//!    needs nothing. The restore is then marked done, expiring `Days`
//!    after completion (rounded up to midnight UTC). A failure leaves it
//!    running with an exponential back-off;
//! 2. forgets restores that expired, then drops their temporary copies:
//!    the node copies of blobs that are on the class's backend and that
//!    no other class, rendition, multipart part or restore needs (the
//!    rule of the tiering worker). The version is unreadable again from
//!    the moment its restore expires, whether or not the pass ran.
//!
//! While a restore is running or valid, tier moves keep its blobs' node
//! copies, and garbage collection never touches them (they are
//! referenced).

use chrono::{DateTime, Utc};
use serde::Serialize;
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{BlobStore, Location, LocationState, RestoreJob};
use storage_core::restore::restore_expiry;
use storage_core::storage_class::StorageClasses;

use crate::migrate::{drop_node_copy, shards_readable};
use crate::tiered::TieredBlobStore;
use crate::tiering::{backoff, exclusive_to_backend};

/// Limits of one pass.
#[derive(Debug, Clone, Copy)]
pub struct RestoreOptions {
    /// Running restores looked at, and expired ones cleaned up, per pass.
    pub max_restores: u32,
    /// Stop starting new restores once this many bytes were recalled.
    pub max_bytes: u64,
}

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReport {
    /// Restores completed.
    pub restored: u64,
    /// Blobs recalled from a backend and their bytes.
    pub blobs: u64,
    pub bytes: u64,
    /// Restores that failed and wait for a retry.
    pub retried: u64,
    /// Expired restores forgotten.
    pub expired: u64,
    /// Temporary node copies dropped after an expiry.
    pub dropped: u64,
    /// Restores still running after the pass.
    pub backlog: u64,
}

/// Work through the restores due at `now` and clean up expired ones.
pub async fn restore_pass(
    store: &TieredBlobStore,
    classes: &StorageClasses,
    options: RestoreOptions,
    now: DateTime<Utc>,
) -> Result<RestoreReport> {
    let meta = store.meta();
    let limit = options.max_restores.max(1);
    let mut report = RestoreReport::default();
    for job in meta.due_restores(now, limit).await? {
        if report.bytes >= options.max_bytes {
            break;
        }
        match recall_version(store, &job, &mut report).await {
            Ok(()) => {
                let expires = restore_expiry(now, job.days);
                if meta.complete_restore(job.version_seq, now, expires).await? {
                    report.restored += 1;
                }
            }
            Err(err) => {
                let retry_at =
                    now + chrono::Duration::from_std(backoff(job.attempts)).unwrap_or_default();
                tracing::warn!(bucket = %job.bucket_id, key = %job.key, version = %job.version_id,
                    storage_class = %job.storage_class, attempts = job.attempts + 1,
                    error = %err, "restore failed; will retry");
                meta.retry_restore(job.version_seq, &err.to_string(), retry_at)
                    .await?;
                report.retried += 1;
            }
        }
    }
    for job in meta.expired_restores(now, limit).await? {
        let Some(expires_at) = job.expires_at else {
            continue;
        };
        // A restore extended meanwhile stays.
        if !meta.remove_restore(job.version_seq, expires_at).await? {
            continue;
        }
        report.expired += 1;
        if let Err(err) = release_version(store, classes, &job, &mut report).await {
            // The copy stays (harmless: the version is unreadable anyway);
            // the next tier move or restore of the blob decides again.
            tracing::warn!(bucket = %job.bucket_id, key = %job.key, version = %job.version_id,
                error = %err, "cannot drop the copy of an expired restore");
        }
    }
    report.backlog = meta.restore_backlog().await?;
    metrics::counter!("jafari_restores_total", "outcome" => "restored").increment(report.restored);
    metrics::counter!("jafari_restores_total", "outcome" => "retried").increment(report.retried);
    metrics::counter!("jafari_restores_total", "outcome" => "expired").increment(report.expired);
    metrics::counter!("jafari_restore_bytes_total").increment(report.bytes);
    metrics::gauge!("jafari_restore_backlog").set(report.backlog as f64);
    if report.restored + report.retried + report.expired > 0 {
        tracing::info!(?report, "restore pass");
    }
    Ok(report)
}

/// Bring every blob of the version back to the nodes.
async fn recall_version(
    store: &TieredBlobStore,
    job: &RestoreJob,
    report: &mut RestoreReport,
) -> Result<()> {
    let meta = store.meta();
    // Gone meanwhile: its restore went with it.
    let Some(version) = meta
        .get_version(&job.bucket_id, &job.key, Some(&job.version_id))
        .await?
    else {
        return Ok(());
    };
    for segment in &version.segments {
        let blob = &segment.blob_id;
        if store.local().exists(blob).await? {
            continue;
        }
        let on_nodes = meta
            .blob_locations(blob)
            .await?
            .iter()
            .any(|l| l.location.is_node() && l.state == LocationState::Ok);
        if on_nodes || shards_readable(store, blob).await? {
            continue;
        }
        if !store.heal_local(segment).await? {
            return Err(StorageError::Unavailable(format!(
                "no copy of blob {blob} can be recalled"
            )));
        }
        report.blobs += 1;
        report.bytes += segment.size;
    }
    Ok(())
}

/// Drop the temporary node copies of an expired restore.
async fn release_version(
    store: &TieredBlobStore,
    classes: &StorageClasses,
    job: &RestoreJob,
    report: &mut RestoreReport,
) -> Result<()> {
    let meta = store.meta();
    let Some(version) = meta
        .get_version(&job.bucket_id, &job.key, Some(&job.version_id))
        .await?
    else {
        return Ok(());
    };
    // Classes kept locally have no temporary copy.
    let Some(backend) = classes.backend(version.attributes.storage_class()) else {
        return Ok(());
    };
    let (_, record) = store.backends().get(backend).await?;
    let target = Location::Backend(record.id.clone());
    for segment in &version.segments {
        let blob = &segment.blob_id;
        let locations = meta.blob_locations(blob).await?;
        // Never drop the last copy: only data that is on the backend.
        if !locations
            .iter()
            .any(|l| l.location == target && l.state == LocationState::Ok)
        {
            continue;
        }
        let node_copies: Vec<&Location> = locations
            .iter()
            .map(|l| &l.location)
            .filter(|l| l.is_node())
            .collect();
        if node_copies.is_empty() || !exclusive_to_backend(store, classes, blob, &record).await? {
            continue;
        }
        for node in node_copies {
            drop_node_copy(store, blob, node).await?;
        }
        report.dropped += 1;
    }
    Ok(())
}
