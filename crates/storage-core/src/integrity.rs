//! Integrity scrubbing: re-read blobs end to end, keep each blob's health
//! passport up to date, and quarantine damaged bytes.
//!
//! A scrub pass visits active blobs that were never verified or whose last
//! verification is older than `max_age`, oldest first. It is a background
//! job: it reads at most `bytes_per_sec`, and it pauses while client
//! transfers keep the [`TransferGovernor`] above `yield_load`, so scrubbing
//! never competes with foreground traffic for the disk.
//!
//! Verdicts:
//!
//! | Found on disk | Health | Action |
//! |---|---|---|
//! | matching size and BLAKE3 | `healthy` | — (a damaged blob restored by an operator recovers) |
//! | wrong size or digest | `corrupted` | file moved to `quarantine/` |
//! | no file | `missing` (a quarantined blob stays `corrupted`) | — |
//!
//! Damaged blobs are never streamed or copied (see `open_version`), and each
//! newly damaged blob is reported once in the audit log with the objects it
//! affects.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::StorageCore;
use crate::audit::{Actor, AuditEvent, AuditLog, actions};
use crate::errors::Result;
use crate::governor::{Priority, TransferGovernor};
use crate::ports::BlobHealth;
use crate::types::{BlobHealthState, BlobRecord, BlobReference};

const BATCH: u32 = 100;
/// References listed per damaged blob in reports and audit entries.
const MAX_REFERENCES: u32 = 20;

#[derive(Debug, Clone)]
pub struct ScrubOptions {
    /// Blobs verified more recently than this are skipped. Zero verifies
    /// every active blob once.
    pub max_age: Duration,
    /// Read budget; 0 = unlimited.
    pub bytes_per_sec: u64,
    /// Pause while the governor's transfer load is at or above this
    /// fraction (0.0–1.0). Values above 1.0 never pause.
    pub yield_load: f64,
    /// Move corrupted files to `quarantine/`.
    pub quarantine: bool,
    /// Record verdicts in the metadata store. Off = read-only report.
    pub record: bool,
    /// Stop after this many blobs (the rest follows next pass).
    pub max_blobs: Option<u64>,
}

impl Default for ScrubOptions {
    fn default() -> Self {
        Self {
            max_age: Duration::from_secs(7 * 24 * 3600),
            bytes_per_sec: 64 * 1024 * 1024,
            yield_load: 0.5,
            quarantine: true,
            record: true,
            max_blobs: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScrubReport {
    pub checked: u64,
    pub healthy: u64,
    pub corrupted: u64,
    pub missing: u64,
    pub quarantined: u64,
    /// Previously damaged blobs that verified healthy again.
    pub recovered: u64,
    /// Blobs that could not be read (I/O errors); retried next pass.
    pub errors: u64,
    pub bytes_read: u64,
    /// Time spent waiting for foreground load to drop.
    pub yielded_ms: u64,
    /// The pass stopped early (shutdown or `max_blobs`).
    pub interrupted: bool,
}

/// One damaged blob with what it breaks.
#[derive(Debug, Clone)]
pub struct DamagedBlob {
    pub blob: BlobRecord,
    pub references: Vec<BlobReference>,
}

/// Paces reads to a byte budget.
struct Pacer {
    started: Instant,
    bytes: u64,
    bytes_per_sec: u64,
}

impl Pacer {
    fn delay_after(&mut self, bytes: u64) -> Option<Duration> {
        if self.bytes_per_sec == 0 {
            return None;
        }
        self.bytes += bytes;
        let due = Duration::from_secs_f64(self.bytes as f64 / self.bytes_per_sec as f64);
        due.checked_sub(self.started.elapsed())
            .filter(|d| !d.is_zero())
    }
}

/// Sleep unless shutdown is requested first. Returns false on shutdown.
async fn pause(duration: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        () = tokio::time::sleep(duration) => true,
        () = shutdown.cancelled() => false,
    }
}

impl StorageCore {
    /// Run one scrub pass. `on_problem` sees every blob that is not healthy.
    pub async fn scrub(
        &self,
        options: &ScrubOptions,
        governor: Option<&TransferGovernor>,
        audit: Option<&AuditLog>,
        shutdown: &CancellationToken,
        mut on_problem: impl FnMut(&BlobRecord, &BlobHealth),
    ) -> Result<ScrubReport> {
        let started_at = Utc::now();
        let verified_before = started_at
            - chrono::Duration::from_std(options.max_age).unwrap_or(chrono::Duration::MAX);
        let mut report = ScrubReport::default();
        let mut pacer = Pacer {
            started: Instant::now(),
            bytes: 0,
            bytes_per_sec: options.bytes_per_sec,
        };
        // Blobs attempted in this pass: a blob that keeps failing (or a
        // read-only pass, which records nothing) must not be picked again.
        let mut seen = HashSet::new();
        let mut cursor = None;

        'pass: loop {
            let batch = if options.record {
                self.meta.scrub_candidates(verified_before, BATCH).await?
            } else {
                // Nothing is recorded, so page by id instead.
                let page = self.meta.scan_blobs(cursor.as_ref(), BATCH).await?;
                cursor = page.last().map(|b| b.id.clone());
                page.into_iter()
                    .filter(|b| {
                        b.state == crate::types::BlobState::Active
                            && b.verified_at.is_none_or(|at| at < verified_before)
                    })
                    .collect::<Vec<_>>()
            };
            let fresh: Vec<_> = batch
                .into_iter()
                .filter(|b| !seen.contains(&b.id))
                .collect();
            if fresh.is_empty() {
                if options.record || cursor.is_none() {
                    break;
                }
                continue;
            }
            for blob in fresh {
                if shutdown.is_cancelled()
                    || options.max_blobs.is_some_and(|max| report.checked >= max)
                {
                    report.interrupted = true;
                    break 'pass;
                }
                // Background work: wait while clients keep the transfer
                // slots busy, and hold a maintenance slot of the adaptive
                // governor (none in protection/critical modes).
                let mut slot = None;
                if let Some(governor) = governor {
                    let waited = Instant::now();
                    loop {
                        if governor.load() < options.yield_load
                            && let Some(permit) =
                                governor.adaptive().try_background(Priority::Maintenance)
                        {
                            slot = Some(permit);
                            break;
                        }
                        if !pause(Duration::from_millis(250), shutdown).await {
                            report.interrupted = true;
                            break 'pass;
                        }
                    }
                    report.yielded_ms += waited.elapsed().as_millis() as u64;
                }
                seen.insert(blob.id.clone());
                self.scrub_one(&blob, options, audit, &mut report, &mut on_problem)
                    .await;
                drop(slot);
                if let Some(delay) = pacer.delay_after(blob.size)
                    && !pause(delay, shutdown).await
                {
                    report.interrupted = true;
                    break 'pass;
                }
            }
        }
        metrics::counter!("jafari_scrub_bytes_total").increment(report.bytes_read);
        if report.corrupted + report.missing + report.recovered + report.errors > 0 {
            tracing::warn!(?report, "scrub pass found problems");
        } else if report.checked > 0 {
            tracing::info!(?report, "scrub pass");
        }
        Ok(report)
    }

    async fn scrub_one(
        &self,
        blob: &BlobRecord,
        options: &ScrubOptions,
        audit: Option<&AuditLog>,
        report: &mut ScrubReport,
        on_problem: &mut impl FnMut(&BlobRecord, &BlobHealth),
    ) {
        let verdict = match self.blobs.verify(&blob.id, blob.size, &blob.blake3).await {
            Ok(verdict) => verdict,
            Err(err) => {
                tracing::error!(blob_id = %blob.id, error = %err, "scrub could not read blob");
                report.errors += 1;
                return;
            }
        };
        report.checked += 1;
        let previous = blob.health;
        let mut quarantined = false;
        let health = match &verdict {
            BlobHealth::Healthy => {
                report.healthy += 1;
                report.bytes_read += blob.size;
                if previous.is_damaged() {
                    report.recovered += 1;
                    tracing::warn!(blob_id = %blob.id, previous = previous.as_str(), "damaged blob verified healthy again");
                }
                BlobHealthState::Healthy
            }
            // The bytes of a quarantined blob are gone from the serving tree
            // by design; it stays "corrupted".
            BlobHealth::Missing if previous == BlobHealthState::Corrupted => {
                report.corrupted += 1;
                BlobHealthState::Corrupted
            }
            BlobHealth::Missing => {
                report.missing += 1;
                BlobHealthState::Missing
            }
            BlobHealth::SizeMismatch { .. } | BlobHealth::Corrupted { .. } => {
                report.corrupted += 1;
                report.bytes_read += blob.size;
                if options.quarantine && options.record {
                    match self.blobs.quarantine(&blob.id).await {
                        Ok(moved) => {
                            quarantined = moved;
                            report.quarantined += u64::from(moved);
                        }
                        Err(err) => {
                            tracing::error!(blob_id = %blob.id, error = %err, "cannot quarantine blob")
                        }
                    }
                }
                BlobHealthState::Corrupted
            }
        };
        if verdict != BlobHealth::Healthy {
            metrics::counter!("jafari_blob_integrity_failures_total").increment(1);
            on_problem(blob, &verdict);
        }
        metrics::counter!("jafari_scrub_blobs_total", "health" => health.as_str()).increment(1);
        if !options.record {
            return;
        }
        if let Err(err) = self
            .meta
            .set_blob_health(&blob.id, health, Utc::now())
            .await
        {
            tracing::error!(blob_id = %blob.id, error = %err, "cannot record blob health");
            report.errors += 1;
            return;
        }
        if health.is_damaged() && previous != health {
            tracing::error!(blob_id = %blob.id, health = health.as_str(), ?verdict, quarantined, "blob is damaged");
            if let Some(audit) = audit {
                let references = self
                    .meta
                    .blob_references(&blob.id, MAX_REFERENCES)
                    .await
                    .unwrap_or_default();
                audit
                    .record(
                        AuditEvent::success(
                            Actor::system(),
                            actions::INTEGRITY_DAMAGE,
                            blob.id.as_str(),
                        )
                        .tenant(&blob.tenant_id)
                        .detail(json!({
                            "health": health.as_str(),
                            "finding": finding(&verdict),
                            "quarantined": quarantined,
                            "size": blob.size,
                            "affects": references.iter().map(reference_json).collect::<Vec<_>>(),
                        })),
                    )
                    .await;
            }
        }
    }

    /// Damaged blobs (by id, after `after`) with the objects they affect.
    pub async fn damaged_blobs(
        &self,
        after: Option<&crate::types::BlobId>,
        limit: u32,
    ) -> Result<Vec<DamagedBlob>> {
        let mut damaged = Vec::new();
        for blob in self.meta.list_damaged_blobs(after, limit).await? {
            let references = self.meta.blob_references(&blob.id, MAX_REFERENCES).await?;
            damaged.push(DamagedBlob { blob, references });
        }
        Ok(damaged)
    }
}

fn finding(verdict: &BlobHealth) -> String {
    match verdict {
        BlobHealth::Healthy => "healthy".into(),
        BlobHealth::Missing => "file missing".into(),
        BlobHealth::SizeMismatch { actual } => format!("size mismatch ({actual} bytes on disk)"),
        BlobHealth::Corrupted { .. } => "BLAKE3 mismatch".into(),
    }
}

/// JSON form of a reference (audit entries and the admin API).
pub fn reference_json(reference: &BlobReference) -> serde_json::Value {
    match reference {
        BlobReference::Version {
            bucket,
            key,
            version_id,
            is_latest,
        } => json!({
            "type": "version",
            "bucket": bucket,
            "key": key,
            "versionId": version_id,
            "isLatest": is_latest,
        }),
        BlobReference::Part {
            bucket,
            key,
            upload_id,
            part_number,
        } => json!({
            "type": "part",
            "bucket": bucket,
            "key": key,
            "uploadId": upload_id,
            "partNumber": part_number,
        }),
        BlobReference::Variant {
            bucket,
            key,
            version_id,
            name,
        } => json!({
            "type": "variant",
            "bucket": bucket,
            "key": key,
            "versionId": version_id,
            "variant": name,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacer_enforces_the_budget() {
        let mut pacer = Pacer {
            started: Instant::now(),
            bytes: 0,
            bytes_per_sec: 1000,
        };
        let delay = pacer.delay_after(500).expect("must wait");
        assert!(delay > Duration::from_millis(400) && delay <= Duration::from_millis(500));
        let unlimited = &mut Pacer {
            started: Instant::now(),
            bytes: 0,
            bytes_per_sec: 0,
        };
        assert_eq!(unlimited.delay_after(u64::MAX), None);
    }
}
