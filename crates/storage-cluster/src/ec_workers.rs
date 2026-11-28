//! Background passes for erasure-coded blobs (re-exported from
//! [`crate::workers`]): repair and rebalancing of shards, verification of
//! local shards with self-healing, and the shard part of the orphan sweep.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use chrono::Utc;
use serde::Serialize;
use storage_core::errors::Result;
use storage_core::ports::{ErasureBlob, Location, LocationState, NodeInfo};
use storage_core::types::{BlobHealthState, BlobId, BlobState};
use storage_engine::shards::ShardHealth;

use crate::ec::Holder;
use crate::erasure;
use crate::placement::{self, Candidate};
use crate::residency::ResidencyIndex;
use crate::tiered::TieredBlobStore;

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErasureReport {
    pub checked: u64,
    /// Blobs this node coordinates.
    pub coordinated: u64,
    /// Shards rebuilt from the others (lost with a node, or damaged).
    pub rebuilt: u64,
    /// Healthy shards copied as they are (draining, residency).
    pub moved: u64,
    /// Shard bytes written by rebuilds and moves.
    pub bytes: u64,
    pub trimmed: u64,
    /// Blobs with a shard that has no healthy holder on an eligible node
    /// after the pass (still readable while `K` shards are).
    pub degraded: u64,
    /// Blobs with fewer than `K` readable shards.
    pub unavailable: u64,
    /// Blobs that also have full copies (a transcoding step in progress):
    /// incomplete shards are the transcoder's to finish, not repairs.
    pub transcoding: u64,
    pub errors: u64,
    /// Where the next pass continues (`None`: the pass reached the end).
    pub next: Option<BlobId>,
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

/// The blob also has a healthy full copy on a node: a transcoding step
/// is between its two halves and the copies serve reads.
async fn has_copies(store: &TieredBlobStore, blob: &BlobId) -> Result<bool> {
    Ok(store
        .meta()
        .blob_locations(blob)
        .await?
        .iter()
        .any(|l| l.location.is_node() && l.state == LocationState::Ok))
}

fn holder(store: &TieredBlobStore, node: &NodeInfo) -> Holder {
    if node.id == store.config().node.id {
        Holder::Local
    } else {
        Holder::Node(node.clone())
    }
}

/// One repair/rebalancing pass over up to `limit` erasure-coded blobs
/// after `after`, writing at most `max_bytes` of shards. For every blob
/// the live node ranked first among the shard holders coordinates: a shard
/// without a healthy holder on an eligible node (lost with a dead node,
/// damaged, or on a draining or disallowed node) gets one, on a node that
/// holds no shard of the blob yet, in the least loaded zone. Healthy
/// shards are copied as they are; lost ones are rebuilt from any `K`
/// others. Once every shard has its holder, the other records are dropped.
pub async fn erasure_pass(
    store: &TieredBlobStore,
    residency: &ResidencyIndex,
    after: Option<&BlobId>,
    limit: u32,
    max_bytes: u64,
) -> Result<ErasureReport> {
    let meta = store.meta();
    let me = store.config().node.id.clone();
    let mut report = ErasureReport::default();
    let page = meta.erasure_blobs(after, limit).await?;
    report.next = if page.len() == limit as usize {
        page.last().map(|b| b.blob.id.clone())
    } else {
        None
    };
    let live = store.view().live();
    for ErasureBlob {
        blob,
        layout,
        shards,
    } in page
    {
        report.checked += 1;
        if erasure::check_layout(&blob.id, &layout).is_err() {
            report.errors += 1;
            continue;
        }
        let total = usize::from(layout.total_shards());
        // Healthy shards on live nodes: (shard, node).
        let healthy: Vec<(u16, &NodeInfo)> = shards
            .iter()
            .filter(|s| s.state == LocationState::Ok && s.shard < layout.total_shards())
            .filter_map(|s| match &s.location {
                Location::Node(id) => live.iter().find(|n| &n.id == id).map(|n| (s.shard, n)),
                Location::Backend(_) => None,
            })
            .collect();
        let holders: Vec<NodeInfo> = live
            .iter()
            .filter(|n| healthy.iter().any(|(_, h)| h.id == n.id))
            .cloned()
            .collect();
        let Some(coordinator) = placement::rank(&blob.id, &candidates(&holders))
            .first()
            .map(|c| c.id.to_owned())
        else {
            if has_copies(store, &blob.id).await? {
                report.transcoding += 1;
            } else {
                report.unavailable += 1;
            }
            continue;
        };
        if coordinator != me {
            continue;
        }
        report.coordinated += 1;
        let readable: HashSet<u16> = healthy.iter().map(|(s, _)| *s).collect();
        if readable.len() < usize::from(layout.data_shards) && has_copies(store, &blob.id).await? {
            report.transcoding += 1;
            continue;
        }
        if readable.len() < usize::from(layout.data_shards) {
            tracing::error!(blob = %blob.id, readable = readable.len(),
                "erasure-coded blob has too few healthy shards to rebuild");
            report.unavailable += 1;
            continue;
        }
        let allowed = residency.for_blob(meta, &blob.id).await?;
        let eligible = store.eligible_nodes(allowed.as_deref());
        // The holder each shard keeps: healthy, on an eligible node, one
        // shard per node.
        let mut kept: Vec<Option<String>> = vec![None; total];
        let mut busy: Vec<String> = Vec::new();
        for (shard, node) in &healthy {
            let slot = &mut kept[usize::from(*shard)];
            if slot.is_none()
                && eligible.iter().any(|e| e.id == node.id)
                && !busy.contains(&node.id)
            {
                *slot = Some(node.id.clone());
                busy.push(node.id.clone());
            }
        }
        if kept.iter().any(Option::is_none) && has_copies(store, &blob.id).await? {
            report.transcoding += 1;
            continue;
        }
        let mut zone_load: HashMap<String, usize> = HashMap::new();
        for id in kept.iter().flatten() {
            if let Some(n) = eligible.iter().find(|n| &n.id == id) {
                *zone_load.entry(n.zone.clone()).or_default() += 1;
            }
        }
        let suspect: Vec<String> = shards
            .iter()
            .filter(|s| s.state == LocationState::Damaged)
            .filter_map(|s| match &s.location {
                Location::Node(id) => Some(id.clone()),
                Location::Backend(_) => None,
            })
            .collect();
        let shard_bytes = erasure::geometry(&layout).file_len();
        let pool = candidates(&eligible);
        let mut moves = Vec::new();
        let mut rebuilds = Vec::new();
        for shard in 0..layout.total_shards() {
            if kept[usize::from(shard)].is_some() {
                continue;
            }
            if report.bytes + shard_bytes * (moves.len() + rebuilds.len()) as u64 >= max_bytes {
                break;
            }
            // Prefer nodes whose disk did not just damage a shard.
            let avoid: Vec<String> = busy.iter().chain(&suspect).cloned().collect();
            let Some(target) = erasure::repair_target(&blob.id, &pool, &avoid, &zone_load)
                .or_else(|| erasure::repair_target(&blob.id, &pool, &busy, &zone_load))
            else {
                break; // no node left that holds no shard of this blob
            };
            let node = eligible
                .iter()
                .find(|n| n.id == target.id)
                .expect("target from eligible");
            busy.push(node.id.clone());
            *zone_load.entry(node.zone.clone()).or_default() += 1;
            let to = holder(store, node);
            match healthy.iter().find(|(s, _)| *s == shard) {
                Some((_, from)) => moves.push((shard, holder(store, from), to, node.id.clone())),
                None => rebuilds.push((shard, to, node.id.clone())),
            }
        }
        for (shard, from, to, target) in moves {
            match store.copy_shard(&blob.id, &layout, shard, &from, &to).await {
                Ok(bytes) => {
                    report.moved += 1;
                    report.bytes += bytes;
                    kept[usize::from(shard)] = Some(target);
                }
                Err(err) => {
                    report.errors += 1;
                    tracing::warn!(blob = %blob.id, shard, node = %target, error = %err,
                        "shard move failed");
                }
            }
        }
        if !rebuilds.is_empty() {
            let targets = rebuilds
                .iter()
                .map(|(shard, to, _)| (*shard, to.clone()))
                .collect();
            match store.rebuild_shards(&blob.id, &layout, targets).await {
                Ok(results) => {
                    for ((shard, _, result), (_, _, target)) in results.into_iter().zip(rebuilds) {
                        match result {
                            Ok(()) => {
                                report.rebuilt += 1;
                                report.bytes += shard_bytes;
                                kept[usize::from(shard)] = Some(target);
                            }
                            Err(err) => {
                                report.errors += 1;
                                tracing::warn!(blob = %blob.id, shard, node = %target,
                                    error = %err, "shard rebuild failed");
                            }
                        }
                    }
                }
                Err(err) => {
                    report.errors += 1;
                    tracing::warn!(blob = %blob.id, error = %err, "shard rebuild failed");
                }
            }
        }
        if kept.iter().all(Option::is_some) {
            // Every shard has its holder: drop the other records (draining
            // and disallowed nodes, damaged shards, dead nodes, doubles).
            // The kept holder's row stays even if this snapshot saw it
            // damaged: the shard was just rebuilt there.
            for s in &shards {
                let keep = matches!(&s.location, Location::Node(id)
                    if kept.get(usize::from(s.shard)).and_then(Option::as_ref) == Some(id));
                if keep {
                    continue;
                }
                if store.drop_shard(&blob.id, s.shard, &s.location).await {
                    report.trimmed += 1;
                } else {
                    report.errors += 1;
                }
            }
        } else {
            report.degraded += 1;
        }
    }
    metrics::counter!("jafari_erasure_rebuilt_total").increment(report.rebuilt);
    metrics::counter!("jafari_erasure_moved_total").increment(report.moved);
    Ok(report)
}

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardVerifyReport {
    pub checked: u64,
    pub healthy: u64,
    /// Damaged or missing shards rebuilt from the others.
    pub healed: u64,
    pub damaged: u64,
}

/// Verify this node's shards last verified before `now - max_age`. A
/// damaged or missing shard is quarantined, marked damaged and rebuilt
/// here from `K` healthy shards on other nodes; only when fewer than `K`
/// healthy shards remain does the blob itself become damaged.
pub async fn verify_shards_pass(
    store: &TieredBlobStore,
    max_age: Duration,
    limit: u32,
) -> Result<ShardVerifyReport> {
    let meta = store.meta();
    let me = store.me().clone();
    let shards = store.local().shards();
    let before = Utc::now() - chrono::Duration::from_std(max_age).unwrap_or_default();
    let mut report = ShardVerifyReport::default();
    for c in meta.shard_verify_candidates(&me, before, limit).await? {
        report.checked += 1;
        if erasure::check_layout(&c.blob.id, &c.layout).is_err() {
            report.damaged += 1;
            continue;
        }
        let health = shards
            .verify(&c.blob.id, c.shard, erasure::geometry(&c.layout))
            .await?;
        if health == ShardHealth::Healthy {
            meta.mark_shard_verified(&c.blob.id, c.shard, &me, LocationState::Ok, Utc::now())
                .await?;
            report.healthy += 1;
            continue;
        }
        tracing::error!(blob = %c.blob.id, shard = c.shard, verdict = ?health,
            "local shard failed verification");
        shards.quarantine(&c.blob.id, c.shard).await?;
        meta.mark_shard_verified(&c.blob.id, c.shard, &me, LocationState::Damaged, Utc::now())
            .await?;
        let rebuilt = store
            .rebuild_shards(&c.blob.id, &c.layout, vec![(c.shard, Holder::Local)])
            .await;
        match rebuilt {
            Ok(results) if results.iter().all(|(_, _, r)| r.is_ok()) => {
                metrics::counter!("jafari_heals_total").increment(1);
                tracing::warn!(blob = %c.blob.id, shard = c.shard,
                    "rebuilt the local shard from the others");
                report.healed += 1;
            }
            outcome => {
                if let Err(err) = outcome {
                    tracing::error!(blob = %c.blob.id, shard = c.shard, error = %err,
                        "shard self-healing failed");
                }
                report.damaged += 1;
                let healthy: HashSet<u16> = meta
                    .blob_shards(&c.blob.id)
                    .await?
                    .iter()
                    .filter(|s| s.state == LocationState::Ok)
                    .map(|s| s.shard)
                    .collect();
                // Full copies (a transcoding step in progress) keep the
                // blob healthy.
                if healthy.len() < usize::from(c.layout.data_shards)
                    && !has_copies(store, &c.blob.id).await?
                {
                    let state = if health == ShardHealth::Missing {
                        BlobHealthState::Missing
                    } else {
                        BlobHealthState::Corrupted
                    };
                    meta.set_blob_health(&c.blob.id, state, Utc::now()).await?;
                }
            }
        }
    }
    metrics::counter!("jafari_cluster_verified_total").increment(report.checked);
    Ok(report)
}

/// Local shard files no record accounts for, older than `grace`: shards
/// of blobs that are gone (or not erasure-coded) are removed; a shard
/// without a record is adopted when no other node holds that shard and
/// it verifies, removed otherwise. Returns (files, removed, adopted).
pub async fn shard_orphan_pass(
    store: &TieredBlobStore,
    grace: Duration,
) -> Result<(u64, u64, u64)> {
    let meta = store.meta();
    let me = store.me().clone();
    let shards = store.local().shards();
    let cutoff = SystemTime::now() - grace;
    let (mut files, mut removed, mut adopted) = (0, 0, 0);
    for (id, shard, modified) in shards.list().await? {
        files += 1;
        if modified > cutoff {
            continue;
        }
        let Some(blob) = meta.get_blob(&id).await? else {
            shards.delete(&id, shard).await?;
            removed += 1;
            continue;
        };
        if blob.state != BlobState::Active {
            continue; // in flight, or being collected by GC
        }
        let Some(layout) = meta.erasure_layout(&id).await? else {
            shards.delete(&id, shard).await?;
            removed += 1;
            continue;
        };
        let records = meta.blob_shards(&id).await?;
        if records.iter().any(|s| s.shard == shard && s.location == me) {
            continue;
        }
        let held_elsewhere = records
            .iter()
            .any(|s| s.shard == shard && s.state == LocationState::Ok);
        if held_elsewhere || shard >= layout.total_shards() {
            shards.delete(&id, shard).await?;
            removed += 1;
        } else if shards
            .verify(&id, shard, erasure::geometry(&layout))
            .await?
            == ShardHealth::Healthy
        {
            meta.put_shard(&id, shard, &me, LocationState::Ok).await?;
            adopted += 1;
        }
    }
    Ok((files, removed, adopted))
}
