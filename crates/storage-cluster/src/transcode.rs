//! Transcoding: giving existing blobs the layout their storage classes now
//! ask for, when a durability policy changes (`replicas` ⇄ `ec:K+M`,
//! `ec:K+M` → `ec:K'+M'`).
//!
//! **Which layout.** A blob is one set of bytes however many versions use
//! it (deduplication), so it has one layout: the most durable policy among
//! the storage classes of the versions and uploads using it
//! ([`ErasureSettings::target`]). Blobs below `erasure_min_bytes` stay
//! replicated; blobs nothing uses, and blobs that live only on backends,
//! are left alone.
//!
//! **One step at a time, old layout first.** A step adds the new layout
//! next to the old one, checks it, and only then switches in one metadata
//! transaction that drops the old layout's records; the old files are
//! deleted after the switch.
//!
//! * copies → shards: stream the coordinator's own copy through the
//!   encoder to `K + M` distinct nodes (every shard is recorded as it
//!   lands), read the blob back from the shards with its BLAKE3 checked,
//!   then [`switch_to_shards`](storage_core::ports::PlacementStore::switch_to_shards)
//!   — refused unless every shard has a healthy record.
//! * shards → copies: rebuild the stored bytes from any `K` shards (every
//!   cell checked by its tag) and give `cluster.replicas` nodes a copy,
//!   each verified end to end by its receiver, then
//!   [`switch_to_copies`](storage_core::ports::PlacementStore::switch_to_copies)
//!   — refused unless that many healthy copies are recorded.
//! * `ec:K+M` → `ec:K'+M'` goes through copies: shards → copies, then
//!   copies → new shards in a later step (shard files are named by index,
//!   so two coded layouts of one blob cannot coexist).
//!
//! Between the two halves of a step a blob has **both** layouts. That state
//! is readable (full copies are preferred), repaired by the ordinary
//! passes, kept by the orphan sweeps (everything is recorded), and resumed
//! by the next pass, which looks only at what is recorded — so a crash or
//! a failed node at any point leaves a readable blob and nothing to clean
//! up by hand. Steps are idempotent; two coordinators racing are kept
//! apart by a per-blob lease, and even without it the two switches are
//! conditional transactions that cannot both drop a layout.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::StreamExt;
use serde::Serialize;
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    BlobLocation, ErasureLayout, LayoutCandidate, Location, LocationState, NodeInfo, ShardLocation,
};
use storage_core::types::{BlobId, Segment};

use crate::ec::{Holder, stream_stripes};
use crate::erasure::{self, Policy};
use crate::placement::{self, Candidate};
use crate::residency::ResidencyIndex;
use crate::tiered::TieredBlobStore;

/// The layout a blob has now, as recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Current {
    /// Full copies on nodes.
    Copies,
    /// Shards only.
    Shards(ErasureLayout),
    /// Both: a step was interrupted (or is running).
    Both(ErasureLayout),
}

impl Current {
    fn of(c: &LayoutCandidate) -> Option<Self> {
        match (c.layout, c.node_copies) {
            // Only on backends (or not placed yet): not the cluster's.
            (None, 0) => None,
            (None, _) => Some(Self::Copies),
            (Some(l), 0) => Some(Self::Shards(l)),
            (Some(l), _) => Some(Self::Both(l)),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Copies => "replicas".to_owned(),
            Self::Shards(l) => ec_label(l),
            Self::Both(l) => format!("replicas+{}", ec_label(l)),
        }
    }
}

fn ec_label(l: &ErasureLayout) -> String {
    format!("ec:{}+{}", l.data_shards, l.parity_shards)
}

fn same_code(l: &ErasureLayout, policy: Policy) -> bool {
    policy
        == Policy::Erasure {
            data: l.data_shards,
            parity: l.parity_shards,
        }
}

/// The next step towards `target`, if any.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// Add shards (keeping those of `existing`), then drop the copies.
    ToShards {
        data: u16,
        parity: u16,
        existing: Option<ErasureLayout>,
    },
    /// Add copies, then drop the shards of this layout.
    ToCopies(ErasureLayout),
}

fn plan(current: Current, target: Policy) -> Option<Step> {
    match (current, target) {
        (Current::Copies, Policy::Replicas) => None,
        (Current::Copies, Policy::Erasure { data, parity }) => Some(Step::ToShards {
            data,
            parity,
            existing: None,
        }),
        (Current::Shards(l), t) if same_code(&l, t) => None,
        (Current::Both(l), Policy::Erasure { data, parity }) if same_code(&l, target) => {
            Some(Step::ToShards {
                data,
                parity,
                existing: Some(l),
            })
        }
        (Current::Shards(l) | Current::Both(l), _) => Some(Step::ToCopies(l)),
    }
}

// ---- status -------------------------------------------------------------------

/// Blobs waiting to change layout, by current and wanted layout.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingLayouts {
    /// `replicas`, `ec:K+M`, or `replicas+ec:K+M` (a step in progress).
    pub from: String,
    pub to: String,
    pub blobs: u64,
    /// Stored bytes.
    pub bytes: u64,
}

/// One sweep over every blob.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sweep {
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Blobs looked at.
    pub scanned: u64,
    /// Blobs whose layout differs from their policy (cluster-wide: every
    /// node sweeps every blob, and works on those it coordinates).
    pub pending: Vec<PendingLayouts>,
    /// Steps this node could not start (too few eligible nodes).
    pub blocked: u64,
}

impl Sweep {
    fn add(&mut self, from: String, to: String, bytes: u64) {
        match self
            .pending
            .iter_mut()
            .find(|p| p.from == from && p.to == to)
        {
            Some(p) => {
                p.blobs += 1;
                p.bytes += bytes;
            }
            None => self.pending.push(PendingLayouts {
                from,
                to,
                blobs: 1,
                bytes,
            }),
        }
    }
}

/// Work done by this node since it started.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscodeTotals {
    /// Layout switches to shards.
    pub to_shards: u64,
    /// Layout switches to full copies.
    pub to_copies: u64,
    /// Shard and copy bytes written.
    pub bytes: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscodeSnapshot {
    /// This node runs transcoding passes (`cluster.transcode_interval_secs`).
    pub enabled: bool,
    /// Passes only count (dry run): `cluster.transcode_paused`.
    pub paused: bool,
    /// The sweep in progress.
    pub current: Option<Sweep>,
    /// The last complete sweep.
    pub last: Option<Sweep>,
    pub totals: TranscodeTotals,
    pub last_pass_at: Option<DateTime<Utc>>,
}

/// Progress of this node's transcoding passes (for the admin API).
#[derive(Debug, Default)]
pub struct TranscodeStatus {
    inner: Mutex<TranscodeSnapshot>,
}

impl TranscodeStatus {
    pub fn snapshot(&self) -> TranscodeSnapshot {
        self.lock().clone()
    }

    /// Record how the passes are configured (before the first one runs).
    pub fn configure(&self, enabled: bool, paused: bool) {
        self.update(|s| {
            s.enabled = enabled;
            s.paused = paused;
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TranscodeSnapshot> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn update(&self, f: impl FnOnce(&mut TranscodeSnapshot)) {
        f(&mut self.lock());
    }
}

// ---- the pass -------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TranscodeOptions {
    /// Blobs examined per pass.
    pub limit: u32,
    /// Shard and copy bytes one pass may write (a step in flight finishes).
    pub max_bytes: u64,
    /// Count only (dry run): no blob is changed.
    pub paused: bool,
    /// Testing: end every step just before its switch, as a crash there
    /// would (the blob keeps both layouts).
    #[doc(hidden)]
    pub stop_before_switch: bool,
}

impl Default for TranscodeOptions {
    fn default() -> Self {
        Self {
            limit: 500,
            max_bytes: 1024 * 1024 * 1024,
            paused: false,
            stop_before_switch: false,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscodeReport {
    pub checked: u64,
    /// Blobs whose layout differs from their policy.
    pub pending: u64,
    /// Of those, blobs this node coordinates.
    pub coordinated: u64,
    /// Switches to shards (copies dropped).
    pub to_shards: u64,
    /// Switches to copies (shards dropped).
    pub to_copies: u64,
    /// Steps left with both layouts (`stop_before_switch`).
    pub interrupted: u64,
    /// Shard and copy bytes written.
    pub bytes: u64,
    /// Steps that cannot start (too few eligible nodes).
    pub blocked: u64,
    pub errors: u64,
    /// Where the next pass continues (`None`: the sweep reached the end).
    pub next: Option<BlobId>,
}

enum Outcome {
    Switched(u64),
    Interrupted(u64),
    Blocked(String),
}

fn candidates(nodes: &[NodeInfo]) -> Vec<Candidate<'_>> {
    nodes
        .iter()
        .map(|n| Candidate {
            id: &n.id,
            zone: &n.zone,
            weight: n.weight,
        })
        .collect()
}

/// The node that works on a blob: the best-ranked live node holding a
/// healthy full copy (it reads its own disk), else the best-ranked live
/// holder of a healthy shard. Every node computes the same answer.
fn coordinator(
    blob: &BlobId,
    live: &[NodeInfo],
    locations: &[BlobLocation],
    shards: &[ShardLocation],
) -> Option<String> {
    let holds = |records: &[(&Location, LocationState)], id: &str| {
        records
            .iter()
            .any(|(l, s)| *s == LocationState::Ok && matches!(l, Location::Node(n) if n == id))
    };
    let copies: Vec<(&Location, LocationState)> =
        locations.iter().map(|l| (&l.location, l.state)).collect();
    let mut holders: Vec<NodeInfo> = live
        .iter()
        .filter(|n| holds(&copies, &n.id))
        .cloned()
        .collect();
    if holders.is_empty() {
        let shards: Vec<(&Location, LocationState)> =
            shards.iter().map(|s| (&s.location, s.state)).collect();
        holders = live
            .iter()
            .filter(|n| holds(&shards, &n.id))
            .cloned()
            .collect();
    }
    placement::rank(blob, &candidates(&holders))
        .first()
        .map(|c| c.id.to_owned())
}

/// Long enough for one step of a blob this size (the lease only keeps
/// two nodes from doing the same work; the switches are safe without it).
fn lease_ttl(stored_size: u64) -> Duration {
    Duration::from_secs(900 + stored_size / (4 * 1024 * 1024))
}

fn integrity(blob: &BlobId, detail: impl Into<String>) -> StorageError {
    StorageError::Integrity {
        blob_id: blob.to_string(),
        detail: detail.into(),
    }
}

/// One transcoding pass over up to `options.limit` blobs after `after`.
/// Every blob is classified (the counts feed the status, also when
/// paused); the blobs this node coordinates get their next step, within
/// the byte budget.
pub async fn transcode_pass(
    store: &TieredBlobStore,
    residency: &ResidencyIndex,
    after: Option<&BlobId>,
    options: &TranscodeOptions,
) -> Result<TranscodeReport> {
    let meta = store.meta();
    let me = store.config().node.id.clone();
    let settings = &store.config().erasure;
    let replicas = store.config().replicas.max(1);
    let status = store.transcoding();
    let mut report = TranscodeReport::default();
    let page = meta.layout_candidates(after, options.limit).await?;
    report.next = if page.len() == options.limit as usize {
        page.last().map(|c| c.blob.id.clone())
    } else {
        None
    };
    status.update(|s| {
        s.enabled = true;
        s.paused = options.paused;
        if after.is_none() || s.current.is_none() {
            s.current = Some(Sweep {
                started_at: Some(Utc::now()),
                ..Sweep::default()
            });
        }
    });
    let live = store.view().live();
    let mut sweep = Sweep::default();
    for c in page {
        report.checked += 1;
        let Some(current) = Current::of(&c) else {
            continue;
        };
        let Some(target) = settings.target(&c.classes, c.renditions, c.stored_size, replicas)
        else {
            continue; // unused: garbage collection takes it
        };
        let Some(step) = plan(current, target) else {
            continue;
        };
        report.pending += 1;
        sweep.add(current.label(), target.to_string(), c.stored_size);
        if options.paused || report.bytes >= options.max_bytes {
            continue;
        }
        let blob = &c.blob.id;
        let locations = meta.blob_locations(blob).await?;
        let shards = meta.blob_shards(blob).await?;
        if coordinator(blob, &live, &locations, &shards).as_deref() != Some(me.as_str()) {
            continue;
        }
        report.coordinated += 1;
        let lease = format!("transcode:{blob}");
        if !meta
            .try_lease(&lease, &me, lease_ttl(c.stored_size))
            .await?
        {
            continue;
        }
        let outcome = match step {
            Step::ToShards {
                data,
                parity,
                existing,
            } => to_shards(store, residency, &c, data, parity, existing, options).await,
            Step::ToCopies(layout) => to_copies(store, residency, &c, layout, options).await,
        };
        if let Err(err) = meta.release_lease(&lease, &me).await {
            tracing::warn!(blob = %blob, error = %err, "cannot release the transcoding lease");
        }
        let to = target.to_string();
        match outcome {
            Ok(Outcome::Switched(bytes)) => {
                report.bytes += bytes;
                let (from, step_to) = match step {
                    Step::ToShards { .. } => {
                        report.to_shards += 1;
                        ("replicas".to_owned(), to.clone())
                    }
                    Step::ToCopies(l) => {
                        report.to_copies += 1;
                        (ec_label(&l), "replicas".to_owned())
                    }
                };
                tracing::info!(blob = %blob, from = %from, to = %step_to, target = %to, bytes,
                    "transcoded a blob");
                metrics::counter!("jafari_transcode_blobs_total", "from" => from, "to" => step_to)
                    .increment(1);
            }
            Ok(Outcome::Interrupted(bytes)) => {
                report.bytes += bytes;
                report.interrupted += 1;
            }
            Ok(Outcome::Blocked(reason)) => {
                report.blocked += 1;
                sweep.blocked += 1;
                tracing::debug!(blob = %blob, target = %to, reason = %reason,
                    "transcoding blocked");
            }
            Err(err) => {
                report.errors += 1;
                metrics::counter!("jafari_transcode_errors_total").increment(1);
                tracing::warn!(blob = %blob, target = %to, error = %err,
                    "transcoding step failed; the blob keeps its current layout");
            }
        }
    }
    metrics::counter!("jafari_transcode_bytes_total").increment(report.bytes);
    let finished = report.next.is_none();
    status.update(|s| {
        s.last_pass_at = Some(Utc::now());
        s.totals.to_shards += report.to_shards;
        s.totals.to_copies += report.to_copies;
        s.totals.bytes += report.bytes;
        s.totals.errors += report.errors;
        let current = s.current.get_or_insert_with(Sweep::default);
        current.scanned += report.checked;
        current.blocked += sweep.blocked;
        for p in sweep.pending {
            match current
                .pending
                .iter_mut()
                .find(|q| q.from == p.from && q.to == p.to)
            {
                Some(q) => {
                    q.blobs += p.blobs;
                    q.bytes += p.bytes;
                }
                None => current.pending.push(p),
            }
        }
        if finished {
            let mut done = s.current.take().unwrap_or_default();
            done.finished_at = Some(Utc::now());
            done.pending
                .sort_by(|a, b| (&a.from, &a.to).cmp(&(&b.from, &b.to)));
            publish_gauges(s.last.as_ref(), &done);
            s.last = Some(done);
        }
    });
    Ok(report)
}

/// Pending gauges from a finished sweep (series of layouts no longer
/// pending drop to zero).
fn publish_gauges(previous: Option<&Sweep>, done: &Sweep) {
    if let Some(previous) = previous {
        for p in &previous.pending {
            if !done
                .pending
                .iter()
                .any(|q| q.from == p.from && q.to == p.to)
            {
                metrics::gauge!("jafari_transcode_pending_blobs",
                    "from" => p.from.clone(), "to" => p.to.clone())
                .set(0.0);
                metrics::gauge!("jafari_transcode_pending_bytes",
                    "from" => p.from.clone(), "to" => p.to.clone())
                .set(0.0);
            }
        }
    }
    for p in &done.pending {
        metrics::gauge!("jafari_transcode_pending_blobs",
            "from" => p.from.clone(), "to" => p.to.clone())
        .set(p.blobs as f64);
        metrics::gauge!("jafari_transcode_pending_bytes",
            "from" => p.from.clone(), "to" => p.to.clone())
        .set(p.bytes as f64);
    }
    metrics::gauge!("jafari_transcode_blocked_blobs").set(done.blocked as f64);
}

fn holder(store: &TieredBlobStore, node: &NodeInfo) -> Holder {
    if node.id == store.config().node.id {
        Holder::Local
    } else {
        Holder::Node(node.clone())
    }
}

/// Read the blob back from its shards, end to end against its BLAKE3.
async fn verify_shards(
    store: &TieredBlobStore,
    segment: &Segment,
    layout: &ErasureLayout,
) -> Result<()> {
    let mut stream = store.open_erasure(segment, layout, None, true).await?;
    while let Some(chunk) = stream.next().await {
        chunk?;
    }
    Ok(())
}

/// Copies → shards (or finishing an interrupted one): encode this node's
/// copy, give every shard without a healthy holder one, read the blob
/// back from the shards, switch, delete the copies.
async fn to_shards(
    store: &TieredBlobStore,
    residency: &ResidencyIndex,
    c: &LayoutCandidate,
    data: u16,
    parity: u16,
    existing: Option<ErasureLayout>,
    options: &TranscodeOptions,
) -> Result<Outcome> {
    let meta = store.meta();
    let blob = &c.blob.id;
    let settings = &store.config().erasure;
    let total = usize::from(data + parity);
    let allowed = residency.for_blob(meta, blob).await?;
    let eligible = store.eligible_nodes(allowed.as_deref());
    if eligible.len() < total {
        return Ok(Outcome::Blocked(format!(
            "ec:{data}+{parity} needs {total} eligible nodes, {} available",
            eligible.len()
        )));
    }
    // The source: this node's copy (needed unless every shard is in place
    // already, as after an interrupted step).
    let mut source = store.local().stored(blob).await?;
    if let Some((len, _)) = &source
        && *len != c.stored_size
    {
        return Err(integrity(
            blob,
            format!("the local copy has {len} bytes, {} recorded", c.stored_size),
        ));
    }
    let layout = match existing {
        Some(layout) => layout,
        None => ErasureLayout {
            data_shards: data,
            parity_shards: parity,
            cell_size: settings.cell_size,
            stored_size: c.stored_size,
        },
    };
    erasure::check_layout(blob, &layout)?;
    if layout.stored_size != c.stored_size {
        return Err(integrity(blob, "the recorded layout has another size"));
    }
    if existing.is_none() && source.is_none() {
        // The verify pass heals the copy; the next pass retries.
        return Err(integrity(blob, "the coordinator's copy is missing"));
    }
    // From here on the blob has both layouts until the switch.
    meta.put_erasure_layout(blob, &layout).await?;

    // Shards already in place (an interrupted step) stay: one healthy
    // holder per shard, on an eligible node, one shard per node.
    let mut kept: Vec<Option<String>> = vec![None; total];
    for s in meta.blob_shards(blob).await? {
        let Location::Node(id) = &s.location else {
            continue;
        };
        let slot = usize::from(s.shard);
        if s.state == LocationState::Ok
            && slot < total
            && kept[slot].is_none()
            && eligible.iter().any(|n| &n.id == id)
            && !kept.iter().flatten().any(|k| k == id)
        {
            kept[slot] = Some(id.clone());
        }
    }
    let pool = candidates(&eligible);
    let mut targets: Vec<(u16, Holder)> = Vec::new();
    if kept.iter().all(Option::is_none) {
        // Fresh: the same spread over zones as a new write.
        for (i, id) in erasure::shard_nodes(blob, &pool, total).iter().enumerate() {
            let node = eligible
                .iter()
                .find(|n| &n.id == id)
                .expect("from eligible");
            targets.push((i as u16, holder(store, node)));
        }
    } else {
        let mut busy: Vec<String> = kept.iter().flatten().cloned().collect();
        let mut zone_load: HashMap<String, usize> = HashMap::new();
        for id in &busy {
            if let Some(n) = eligible.iter().find(|n| &n.id == id) {
                *zone_load.entry(n.zone.clone()).or_default() += 1;
            }
        }
        let lacking: Vec<usize> = (0..total).filter(|&i| kept[i].is_none()).collect();
        for shard in lacking {
            let Some(target) = erasure::repair_target(blob, &pool, &busy, &zone_load) else {
                break;
            };
            let node = eligible
                .iter()
                .find(|n| n.id == target.id)
                .expect("from eligible");
            busy.push(node.id.clone());
            *zone_load.entry(node.zone.clone()).or_default() += 1;
            targets.push((shard as u16, holder(store, node)));
        }
    }
    let missing = kept.iter().filter(|k| k.is_none()).count();
    if targets.len() < missing {
        return Ok(Outcome::Blocked(format!(
            "no node left for {} of the shards",
            missing - targets.len()
        )));
    }
    let mut written = 0;
    if !targets.is_empty() {
        let Some((_, body)) = source.take() else {
            return Err(integrity(blob, "the coordinator's copy is missing"));
        };
        let count = targets.len() as u64;
        let results = store
            .distribute(
                blob,
                &layout,
                stream_stripes(blob.clone(), body, layout),
                targets,
            )
            .await;
        let failed: Vec<String> = results
            .iter()
            .filter_map(|(shard, _, r)| r.as_ref().err().map(|e| format!("shard {shard}: {e}")))
            .collect();
        if !failed.is_empty() {
            // The shards that landed are kept for the next attempt.
            return Err(StorageError::Unavailable(format!(
                "{} shards not written ({}); the copies stay",
                failed.len(),
                failed.join("; ")
            )));
        }
        written = count * erasure::geometry(&layout).file_len();
    }
    // The new layout must give the blob back before the copies may go.
    verify_shards(store, &c.blob.segment(), &layout).await?;
    if options.stop_before_switch {
        return Ok(Outcome::Interrupted(written));
    }
    let Some(removed) = meta.switch_to_shards(blob, &layout).await? else {
        return Err(StorageError::Unavailable(
            "switch refused: a shard lost its healthy record; the copies stay".into(),
        ));
    };
    store.l1().remove(blob);
    for location in removed {
        if let Err(err) = crate::migrate::drop_node_copy(store, blob, &location).await {
            tracing::warn!(blob = %blob, location = %location, error = %err,
                "old copy not deleted now; the orphan sweep will");
        }
    }
    Ok(Outcome::Switched(written))
}

/// Shards → copies (also the first half of `ec:K+M` → `ec:K'+M'`): give
/// the desired nodes a copy rebuilt from the shards (each receiver
/// verifies it end to end), switch, delete the shards.
async fn to_copies(
    store: &TieredBlobStore,
    residency: &ResidencyIndex,
    c: &LayoutCandidate,
    layout: ErasureLayout,
    options: &TranscodeOptions,
) -> Result<Outcome> {
    let meta = store.meta();
    let blob = &c.blob.id;
    let me = store.config().node.id.clone();
    let replicas = store.config().replicas.max(1);
    let segment = c.blob.segment();
    let allowed = residency.for_blob(meta, blob).await?;
    let eligible = store.eligible_nodes(allowed.as_deref());
    let desired = placement::desired(blob, &candidates(&eligible), replicas);
    if desired.len() < replicas {
        return Ok(Outcome::Blocked(format!(
            "{replicas} copies need {replicas} eligible nodes, {} available",
            desired.len()
        )));
    }
    let live = store.view().live();
    let mut have: HashSet<String> = meta
        .blob_locations(blob)
        .await?
        .into_iter()
        .filter(|l| l.state == LocationState::Ok)
        .filter_map(|l| match l.location {
            Location::Node(id) if live.iter().any(|n| n.id == id) => Some(id),
            _ => None,
        })
        .collect();
    let mut written = 0;
    for target in &desired {
        if have.contains(target) {
            continue;
        }
        if *target == me {
            // From the shards (or a copy made meanwhile), verified on import.
            let (_, stream) = store.stored_copy(&segment).await?;
            written += store.local().import(&segment, stream).await?;
            meta.put_location(blob, store.me(), LocationState::Ok)
                .await?;
            meta.mark_location_verified(blob, store.me(), LocationState::Ok, Utc::now())
                .await?;
        } else {
            let node = eligible
                .iter()
                .find(|n| &n.id == target)
                .expect("desired from eligible");
            written += store.push_to(node, &segment).await?;
        }
        have.insert(target.clone());
    }
    if options.stop_before_switch {
        return Ok(Outcome::Interrupted(written));
    }
    let Some(removed) = meta
        .switch_to_copies(blob, &layout, replicas as u32)
        .await?
    else {
        return Err(StorageError::Unavailable(
            "switch refused: too few healthy copies recorded; the shards stay".into(),
        ));
    };
    for s in removed {
        if !store.drop_shard(blob, s.shard, &s.location).await {
            tracing::warn!(blob = %blob, shard = s.shard, location = %s.location,
                "old shard not deleted now; the orphan sweep will");
        }
    }
    Ok(Outcome::Switched(written))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(data: u16, parity: u16) -> ErasureLayout {
        ErasureLayout {
            data_shards: data,
            parity_shards: parity,
            cell_size: 1024,
            stored_size: 10_000,
        }
    }

    #[test]
    fn steps_lead_to_the_target() {
        let ec = |data, parity| Policy::Erasure { data, parity };
        let l = layout(4, 2);
        assert!(plan(Current::Copies, Policy::Replicas).is_none());
        assert!(matches!(
            plan(Current::Copies, ec(4, 2)),
            Some(Step::ToShards {
                data: 4,
                parity: 2,
                existing: None
            })
        ));
        assert!(plan(Current::Shards(l), ec(4, 2)).is_none());
        assert!(
            matches!(plan(Current::Shards(l), Policy::Replicas), Some(Step::ToCopies(x)) if x == l)
        );
        // Another code goes through copies first.
        assert!(matches!(plan(Current::Shards(l), ec(6, 3)), Some(Step::ToCopies(x)) if x == l));
        // An interrupted step is finished towards the target.
        assert!(matches!(
            plan(Current::Both(l), ec(4, 2)),
            Some(Step::ToShards {
                existing: Some(x),
                ..
            }) if x == l
        ));
        assert!(
            matches!(plan(Current::Both(l), Policy::Replicas), Some(Step::ToCopies(x)) if x == l)
        );
        assert!(matches!(plan(Current::Both(l), ec(6, 3)), Some(Step::ToCopies(x)) if x == l));
        assert_eq!(Current::Both(l).label(), "replicas+ec:4+2");
    }
}
