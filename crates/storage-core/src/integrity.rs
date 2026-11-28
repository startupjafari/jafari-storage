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
//!
//! Clients see the result per object as a [`HealthPassport`] (JTP
//! `/health/{bucket}/{key}`): verdicts, last verification and where the
//! copies live, described by kind, zone and jurisdiction only.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::StorageCore;
use crate::audit::{Actor, AuditEvent, AuditLog, actions};
use crate::errors::Result;
use crate::governor::{Priority, TransferGovernor};
use crate::ports::{BlobHealth, Location, VersionHealthFacts};
use crate::types::{BlobHealthState, BlobRecord, BlobReference, ObjectVersion, Segment};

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
        let verdict = match self.blobs.verify(&blob.segment()).await {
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

// ---- object health passports ------------------------------------------------

/// Overall verdict of an object's health passport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PassportStatus {
    /// Every segment verified (on write or by the scrubber); no damaged copy.
    Healthy,
    /// Readable, but some segment predates health tracking and has not
    /// been verified end to end yet.
    Unverified,
    /// Readable, but a copy failed verification; self-healing replaces it.
    Degraded,
    /// Some segment failed verification or is missing: the object is not
    /// served until it is repaired.
    Damaged,
}

/// Segments of a version by health (identical segments count once).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentCounts {
    pub total: u64,
    pub healthy: u64,
    pub unverified: u64,
    pub corrupted: u64,
    pub missing: u64,
}

/// Content checksum verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChecksumHealth {
    /// Digest every segment is verified against.
    pub algorithm: &'static str,
    /// `ok`, `unverified`, `mismatch` (bytes differ from the digest) or
    /// `missing` (bytes gone).
    pub status: &'static str,
}

/// Copies of the object's segments at one location, without revealing the
/// location itself (no node ids, URLs, backend endpoints or paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementHealth {
    /// `node` (a storage node of this cluster) or `backend` (an external
    /// object store).
    pub kind: &'static str,
    /// Failure domain of a node.
    pub zone: Option<String>,
    /// Residency label of where the copy is stored.
    pub jurisdiction: Option<String>,
    /// Distinct segments with a copy here.
    pub segments: u64,
    /// Of those, copies that failed verification.
    pub damaged: u64,
    /// Oldest in-place verification; `None` while some copy here was never
    /// verified in place.
    pub last_verified: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopiesHealth {
    /// Fewest good copies any segment has.
    pub minimum: u64,
    /// Most copies any segment has.
    pub maximum: u64,
    /// Copies that failed verification.
    pub damaged: u64,
    pub placements: Vec<PlacementHealth>,
}

/// The health passport of one object version (§21): integrity verdicts of
/// its segments and where their copies live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthPassport {
    pub status: PassportStatus,
    /// The object can be read in full.
    pub readable: bool,
    /// Some bytes failed verification and were moved to quarantine.
    pub quarantined: bool,
    /// Oldest end-to-end verification of any segment (on write or by the
    /// scrubber); `None` while some segment was never verified, or when
    /// the object has no bytes.
    pub last_verified: Option<DateTime<Utc>>,
    pub checksum: ChecksumHealth,
    pub segments: SegmentCounts,
    pub copies: CopiesHealth,
}

/// What a location is, as far as a client may know.
#[derive(Debug, Clone, Default)]
pub struct LocationLabels {
    /// Node id → (zone, jurisdiction).
    pub nodes: std::collections::HashMap<String, (String, String)>,
    /// Backend id → jurisdiction.
    pub backends: std::collections::HashMap<String, String>,
}

impl HealthPassport {
    /// Combine the segment verdicts of a version with the store's facts.
    pub fn build(
        segments: &[Segment],
        facts: &VersionHealthFacts,
        labels: &LocationLabels,
    ) -> Self {
        let mut seen = HashSet::new();
        let mut counts = SegmentCounts::default();
        for segment in segments {
            if !seen.insert(&segment.blob_id) {
                continue;
            }
            counts.total += 1;
            match segment.health {
                BlobHealthState::Healthy => counts.healthy += 1,
                BlobHealthState::Unverified => counts.unverified += 1,
                BlobHealthState::Corrupted => counts.corrupted += 1,
                BlobHealthState::Missing => counts.missing += 1,
            }
        }
        let placements: Vec<PlacementHealth> = facts
            .locations
            .iter()
            .map(|l| {
                let (kind, zone, jurisdiction) = match &l.location {
                    Location::Node(id) => {
                        let labels = labels.nodes.get(id);
                        (
                            "node",
                            labels.map(|(z, _)| z.clone()),
                            labels.map(|(_, j)| j.clone()),
                        )
                    }
                    Location::Backend(id) => ("backend", None, labels.backends.get(id).cloned()),
                };
                PlacementHealth {
                    kind,
                    zone: zone.filter(|z| !z.is_empty()),
                    jurisdiction: jurisdiction.filter(|j| !j.is_empty()),
                    segments: l.blobs,
                    damaged: l.damaged,
                    last_verified: if l.never_verified > 0 {
                        None
                    } else {
                        l.oldest_verified
                    },
                }
            })
            .collect();
        let damaged_copies: u64 = placements.iter().map(|p| p.damaged).sum();
        let damaged = counts.corrupted + counts.missing > 0;
        let status = if damaged {
            PassportStatus::Damaged
        } else if damaged_copies > 0 {
            PassportStatus::Degraded
        } else if counts.unverified > 0 {
            PassportStatus::Unverified
        } else {
            PassportStatus::Healthy
        };
        let checksum = if counts.corrupted > 0 {
            "mismatch"
        } else if counts.missing > 0 {
            "missing"
        } else if counts.unverified > 0 {
            "unverified"
        } else {
            "ok"
        };
        Self {
            status,
            readable: !damaged,
            quarantined: counts.corrupted > 0,
            last_verified: if counts.total == 0 || facts.never_verified > 0 {
                None
            } else {
                facts.oldest_verified
            },
            checksum: ChecksumHealth {
                algorithm: "blake3",
                status: checksum,
            },
            segments: counts,
            copies: CopiesHealth {
                minimum: facts.min_ok_copies,
                maximum: facts.max_copies,
                damaged: damaged_copies,
                placements,
            },
        }
    }
}

impl StorageCore {
    /// The health passport of a version the caller may read.
    pub async fn health_passport(&self, version: &ObjectVersion) -> Result<HealthPassport> {
        let facts = self.meta.version_health(version.seq).await?;
        let mut labels = LocationLabels::default();
        if facts.locations.iter().any(|l| l.location.is_node()) {
            for node in self.meta.list_nodes().await? {
                labels.nodes.insert(node.id, (node.zone, node.jurisdiction));
            }
        }
        if facts.locations.iter().any(|l| !l.location.is_node()) {
            for backend in self.meta.list_backends().await? {
                labels.backends.insert(backend.id, backend.jurisdiction);
            }
        }
        Ok(HealthPassport::build(&version.segments, &facts, &labels))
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

    fn segment(id: &crate::types::BlobId, health: BlobHealthState) -> Segment {
        Segment {
            blob_id: id.clone(),
            size: 10,
            blake3: "00".into(),
            health,
            format: Default::default(),
            key: None,
        }
    }

    fn location(raw: &str, blobs: u64, damaged: u64) -> crate::ports::LocationHealth {
        crate::ports::LocationHealth {
            location: Location::parse(raw).unwrap(),
            blobs,
            damaged,
            never_verified: 0,
            oldest_verified: Some(Utc::now()),
        }
    }

    #[test]
    fn passport_verdicts() {
        use crate::types::BlobId;
        let (a, b) = (BlobId::generate(), BlobId::generate());
        let verified = Utc::now() - chrono::Duration::days(3);
        let facts = VersionHealthFacts {
            blobs: 2,
            never_verified: 0,
            oldest_verified: Some(verified),
            min_ok_copies: 2,
            max_copies: 2,
            locations: vec![
                location("node:internal-node", 2, 0),
                location("backend:internal-backend", 2, 0),
            ],
        };
        let mut labels = LocationLabels::default();
        labels
            .nodes
            .insert("internal-node".into(), ("zone-a".into(), "eu".into()));
        labels
            .backends
            .insert("internal-backend".into(), "kz".into());

        // Identical segments count once.
        let healthy = HealthPassport::build(
            &[
                segment(&a, BlobHealthState::Healthy),
                segment(&b, BlobHealthState::Healthy),
                segment(&a, BlobHealthState::Healthy),
            ],
            &facts,
            &labels,
        );
        assert_eq!(healthy.status, PassportStatus::Healthy);
        assert!(healthy.readable && !healthy.quarantined);
        assert_eq!(healthy.segments.total, 2);
        assert_eq!(healthy.checksum.status, "ok");
        assert_eq!(healthy.last_verified, Some(verified));
        assert_eq!(healthy.copies.placements[0].kind, "node");
        assert_eq!(healthy.copies.placements[0].zone.as_deref(), Some("zone-a"));
        assert_eq!(healthy.copies.placements[1].kind, "backend");
        assert_eq!(
            healthy.copies.placements[1].jurisdiction.as_deref(),
            Some("kz")
        );
        // Nothing internal leaks into the client-facing document.
        let json = serde_json::to_string(&healthy).unwrap();
        assert!(!json.contains("internal") && !json.contains(a.as_str()));

        let legacy = HealthPassport::build(
            &[
                segment(&a, BlobHealthState::Unverified),
                segment(&b, BlobHealthState::Healthy),
            ],
            &VersionHealthFacts {
                never_verified: 1,
                ..facts.clone()
            },
            &labels,
        );
        assert_eq!(legacy.status, PassportStatus::Unverified);
        assert_eq!(legacy.checksum.status, "unverified");
        assert_eq!(legacy.last_verified, None);

        let degraded = HealthPassport::build(
            &[
                segment(&a, BlobHealthState::Healthy),
                segment(&b, BlobHealthState::Healthy),
            ],
            &VersionHealthFacts {
                min_ok_copies: 1,
                locations: vec![
                    location("node:internal-node", 2, 1),
                    location("node:other", 2, 0),
                ],
                ..facts.clone()
            },
            &labels,
        );
        assert_eq!(degraded.status, PassportStatus::Degraded);
        assert!(degraded.readable);
        assert_eq!(degraded.copies.damaged, 1);
        assert_eq!(degraded.copies.placements[1].zone, None, "unknown node");

        let corrupted = HealthPassport::build(
            &[
                segment(&a, BlobHealthState::Corrupted),
                segment(&b, BlobHealthState::Missing),
            ],
            &facts,
            &labels,
        );
        assert_eq!(corrupted.status, PassportStatus::Damaged);
        assert!(!corrupted.readable && corrupted.quarantined);
        assert_eq!(corrupted.checksum.status, "mismatch");
        assert_eq!(
            (corrupted.segments.corrupted, corrupted.segments.missing),
            (1, 1)
        );

        let missing =
            HealthPassport::build(&[segment(&a, BlobHealthState::Missing)], &facts, &labels);
        assert_eq!(missing.checksum.status, "missing");
        assert!(!missing.quarantined);

        let empty = HealthPassport::build(&[], &VersionHealthFacts::default(), &labels);
        assert_eq!(empty.status, PassportStatus::Healthy);
        assert_eq!(empty.last_verified, None);
    }
}
