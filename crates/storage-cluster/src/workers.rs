//! Background passes each node runs: heartbeat, replication and
//! rebalancing, verification of local copies with self-healing, and orphan
//! sweeps. The loops (intervals, governor slots) live in the server; these
//! functions do one bounded pass each.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::Utc;
use serde::Serialize;
use storage_core::errors::Result;
use storage_core::ports::{
    BlobHealth, BlobStore, LocatedBlob, Location, LocationState, NodeInfo, NodeState,
};
use storage_core::types::{BlobHealthState, BlobId, BlobState};

use crate::placement::{self, Candidate};
use crate::residency::ResidencyIndex;
use crate::tiered::TieredBlobStore;

pub use crate::ec_workers::{
    ErasureReport, ShardVerifyReport, erasure_pass, shard_orphan_pass, verify_shards_pass,
};

/// Register this node (with its free space) and refresh the cluster view.
pub async fn heartbeat(
    store: &TieredBlobStore,
    version: &str,
    started_at: chrono::DateTime<Utc>,
) -> Result<()> {
    let id = &store.config().node;
    let capacity = store.local().capacity().await.ok();
    let meta = store.meta();
    meta.heartbeat_node(&NodeInfo {
        id: id.id.clone(),
        url: id.url.clone(),
        zone: id.zone.clone(),
        jurisdiction: id.jurisdiction.clone(),
        weight: id.weight,
        state: NodeState::Active,
        capacity_total: capacity.map(|c| c.total_bytes),
        capacity_available: capacity.map(|c| c.available_bytes),
        version: version.to_owned(),
        started_at,
        heartbeat_at: Utc::now(),
    })
    .await?;
    let nodes = meta.list_nodes().await?;
    let live = nodes.iter().filter(|n| store.view().is_live(n)).count();
    metrics::gauge!("jafari_cluster_nodes", "state" => "live").set(live as f64);
    metrics::gauge!("jafari_cluster_nodes", "state" => "registered").set(nodes.len() as f64);
    store.view().set(nodes);
    Ok(())
}

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicationReport {
    pub checked: u64,
    /// Blobs this node coordinates.
    pub coordinated: u64,
    pub copied: u64,
    pub copied_bytes: u64,
    pub trimmed: u64,
    /// Blobs with fewer healthy copies than wanted after the pass.
    pub under_replicated: u64,
    /// Blobs without any reachable healthy copy on a node.
    pub unavailable: u64,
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

/// One replication/rebalancing pass over up to `limit` blobs after
/// `after`, moving at most `max_bytes`. For every blob the healthy live
/// holder ranked first coordinates: it copies the blob to the desired nodes
/// that lack it, and once all of them hold it, drops copies on nodes that
/// are not desired (draining, over-replicated, or not allowed by residency).
pub async fn replication_pass(
    store: &TieredBlobStore,
    residency: &ResidencyIndex,
    after: Option<&BlobId>,
    limit: u32,
    max_bytes: u64,
) -> Result<ReplicationReport> {
    let meta = store.meta();
    let me = store.config().node.id.clone();
    let replicas = store.config().replicas.max(1);
    let mut report = ReplicationReport::default();
    let page = meta.located_blobs(after, limit).await?;
    report.next = if page.len() == limit as usize {
        page.last().map(|b| b.blob.id.clone())
    } else {
        None
    };
    let live = store.view().live();
    for LocatedBlob { blob, locations } in page {
        report.checked += 1;
        let node_copies: Vec<(&str, LocationState)> = locations
            .iter()
            .filter_map(|l| match &l.location {
                Location::Node(id) => Some((id.as_str(), l.state)),
                Location::Backend(_) => None,
            })
            .collect();
        if node_copies.is_empty() {
            continue; // archived on a backend only
        }
        let holders: Vec<NodeInfo> = live
            .iter()
            .filter(|n| {
                node_copies
                    .iter()
                    .any(|(id, s)| *id == n.id && *s == LocationState::Ok)
            })
            .cloned()
            .collect();
        let Some(coordinator) = placement::rank(&blob.id, &candidates(&holders))
            .first()
            .map(|c| c.id.to_owned())
        else {
            report.unavailable += 1;
            continue;
        };
        if coordinator != me {
            continue;
        }
        report.coordinated += 1;
        let allowed = residency.for_blob(meta, &blob.id).await?;
        let eligible = store.eligible_nodes(allowed.as_deref());
        let desired = placement::desired(&blob.id, &candidates(&eligible), replicas);
        let segment = blob.segment();
        let mut have: HashSet<String> = holders.iter().map(|n| n.id.clone()).collect();
        for target in &desired {
            if have.contains(target) {
                continue;
            }
            if report.copied_bytes >= max_bytes {
                break;
            }
            let node = eligible
                .iter()
                .find(|n| &n.id == target)
                .expect("desired from eligible");
            match store.push_to(node, &segment).await {
                Ok(bytes) => {
                    report.copied += 1;
                    report.copied_bytes += bytes;
                    have.insert(target.clone());
                }
                Err(err) => {
                    report.errors += 1;
                    tracing::warn!(blob = %blob.id, node = %target, error = %err, "replication failed");
                }
            }
        }
        let complete = desired.iter().all(|d| have.contains(d)) && !desired.is_empty();
        if complete {
            // Extra copies: healthy ones on live nodes not desired, and
            // damaged records anywhere outside the desired set.
            let extras: Vec<String> = node_copies
                .iter()
                .map(|(id, _)| (*id).to_owned())
                .filter(|id| !desired.contains(id))
                .collect();
            for extra in extras {
                if trim_copy(store, &blob.id, &extra).await {
                    report.trimmed += 1;
                } else {
                    report.errors += 1;
                }
            }
        }
        let healthy = desired.iter().filter(|d| have.contains(*d)).count();
        if healthy < replicas.min(eligible.len().max(1)) {
            report.under_replicated += 1;
        }
    }
    metrics::counter!("jafari_replication_copies_total").increment(report.copied);
    metrics::counter!("jafari_replication_trims_total").increment(report.trimmed);
    Ok(report)
}

/// Remove one node's copy: first the record (so nobody reads it any
/// more), then the file. Unreachable nodes keep an orphan file that their
/// own sweep removes.
async fn trim_copy(store: &TieredBlobStore, blob: &BlobId, node: &str) -> bool {
    let location = Location::Node(node.to_owned());
    if node == store.config().node.id {
        let removed = store.meta().remove_location(blob, &location).await;
        store.l1().remove(blob);
        return removed.is_ok() && store.local().delete(blob).await.is_ok();
    }
    match (store.peers(), store.view().get(node)) {
        (Some(peers), Some(info)) if store.view().is_live(&info) => {
            peers.delete(node, &info.url, blob).await.is_ok()
        }
        // A dead node's record goes; its file is swept when it returns.
        _ => store.meta().remove_location(blob, &location).await.is_ok(),
    }
}

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyReport {
    pub checked: u64,
    pub healthy: u64,
    pub healed: u64,
    pub damaged: u64,
}

/// Verify this node's copies that were last verified before
/// `now - max_age` (cluster mode replaces the standalone scrubber with
/// this). A damaged or missing copy is quarantined and replaced from
/// another copy; only when no healthy copy exists anywhere does the blob
/// itself become damaged.
pub async fn verify_pass(
    store: &TieredBlobStore,
    max_age: Duration,
    limit: u32,
) -> Result<VerifyReport> {
    let meta = store.meta();
    let me = store.me().clone();
    let before = Utc::now() - chrono::Duration::from_std(max_age).unwrap_or_default();
    let mut report = VerifyReport::default();
    for LocatedBlob { blob, .. } in meta.verify_candidates(&me, before, limit).await? {
        report.checked += 1;
        let segment = blob.segment();
        let health = store.local().verify(&segment).await?;
        if health == BlobHealth::Healthy {
            meta.mark_location_verified(&blob.id, &me, LocationState::Ok, Utc::now())
                .await?;
            report.healthy += 1;
            continue;
        }
        tracing::error!(blob = %blob.id, verdict = ?health, "local copy failed verification");
        store.local().quarantine(&blob.id).await?;
        store.l1().remove(&blob.id);
        meta.mark_location_verified(&blob.id, &me, LocationState::Damaged, Utc::now())
            .await?;
        match store.heal_local(&segment).await {
            Ok(true) => report.healed += 1,
            outcome => {
                if let Err(err) = outcome {
                    tracing::error!(blob = %blob.id, error = %err, "self-healing failed");
                }
                report.damaged += 1;
                let others = meta
                    .blob_locations(&blob.id)
                    .await?
                    .into_iter()
                    .any(|l| l.location != me && l.state == LocationState::Ok);
                if !others {
                    let state = if health == BlobHealth::Missing {
                        BlobHealthState::Missing
                    } else {
                        BlobHealthState::Corrupted
                    };
                    meta.set_blob_health(&blob.id, state, Utc::now()).await?;
                }
            }
        }
    }
    metrics::counter!("jafari_cluster_verified_total").increment(report.checked);
    Ok(report)
}

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrphanReport {
    pub files: u64,
    pub removed: u64,
    pub adopted: u64,
}

/// Local files the registry does not account for, older than `grace`:
/// copies of blobs that no longer exist are removed; copies of live blobs
/// without a record are adopted when the blob needs them, removed
/// otherwise.
pub async fn local_orphan_pass(store: &TieredBlobStore, grace: Duration) -> Result<OrphanReport> {
    let meta = store.meta();
    let me = store.me().clone();
    let replicas = store.config().replicas.max(1);
    let cutoff = SystemTime::now() - grace;
    let mut report = OrphanReport::default();
    for (id, modified) in store.local().local_blobs().await? {
        report.files += 1;
        if modified > cutoff {
            continue;
        }
        let Some(blob) = meta.get_blob(&id).await? else {
            store.local().delete(&id).await?;
            report.removed += 1;
            continue;
        };
        if blob.state != BlobState::Active {
            continue; // in flight, or being collected by GC
        }
        let locations = meta.blob_locations(&id).await?;
        if locations.iter().any(|l| l.location == me) {
            continue;
        }
        let healthy_nodes = locations
            .iter()
            .filter(|l| l.location.is_node() && l.state == LocationState::Ok)
            .count();
        // Erasure-coded blobs live in shards; a full file is never adopted.
        let coded = healthy_nodes == 0 && meta.erasure_layout(&id).await?.is_some();
        if healthy_nodes >= replicas || coded {
            store.local().delete(&id).await?;
            report.removed += 1;
        } else if BlobStore::verify(store.local().as_ref(), &blob.segment()).await?
            == BlobHealth::Healthy
        {
            meta.put_location(&id, &me, LocationState::Ok).await?;
            report.adopted += 1;
        }
    }
    let (files, removed, adopted) = shard_orphan_pass(store, grace).await?;
    report.files += files;
    report.removed += removed;
    report.adopted += adopted;
    Ok(report)
}

/// Backend objects no record accounts for, seen in two consecutive passes
/// (`previous` carries the candidates between passes).
pub async fn backend_orphan_pass(
    store: &TieredBlobStore,
    previous: &mut HashMap<String, HashSet<String>>,
) -> Result<OrphanReport> {
    let meta = store.meta();
    let mut report = OrphanReport::default();
    for backend in meta.list_backends().await? {
        if !backend.enabled {
            continue;
        }
        let (client, _) = store.backends().get(&backend.id).await?;
        let location = Location::Backend(backend.id.clone());
        let seen_before = previous.remove(&backend.id).unwrap_or_default();
        let mut candidates = HashSet::new();
        let mut after: Option<String> = None;
        loop {
            let (keys, next) = client.list_blobs(after.as_deref()).await?;
            for (key, _) in keys {
                report.files += 1;
                let Some(id) = key.rsplit('/').next().and_then(BlobId::parse) else {
                    continue;
                };
                let recorded = meta
                    .blob_locations(&id)
                    .await?
                    .iter()
                    .any(|l| l.location == location);
                if recorded {
                    continue;
                }
                if seen_before.contains(&key) {
                    client.delete(&key).await?;
                    report.removed += 1;
                } else {
                    candidates.insert(key);
                }
            }
            match next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        previous.insert(backend.id.clone(), candidates);
    }
    Ok(report)
}

/// Shared handle type used by the server's loops.
pub type Store = Arc<TieredBlobStore>;
