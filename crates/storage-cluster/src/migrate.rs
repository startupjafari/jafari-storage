//! Portable Objects: moving a bucket's data (or a prefix of it) between
//! this cluster's nodes and an external backend.
//!
//! * `copy` — every blob gets a copy on the backend; node copies stay.
//! * `move` — like copy, then the node copies are dropped (blobs shared
//!   with buckets outside the migration keep their node copies).
//! * `recall` — blobs on the backend get a node copy back, then the
//!   backend copy is dropped.
//!
//! Work is done in batches of object versions; the cursor (last version
//! sequence) is saved after every batch, so a migration resumes after a
//! restart and can be paused. **Rollback** walks the selection again and
//! undoes the placement: after a copy or move every blob gets a node copy
//! back and its copy on the backend is dropped; after a recall the blobs
//! go back to the backend. Residency rules are checked for every blob:
//! a blob is never placed where a bucket referencing it does not allow.

use std::time::{Duration, Instant};

use storage_core::errors::Result;
use storage_core::ports::{
    BlobStore, LocatedBlob, Location, LocationState, MigrationMode, MigrationProgress,
    MigrationRecord, MigrationState,
};

use crate::residency::ResidencyIndex;
use crate::tiered::TieredBlobStore;

const BATCH: u32 = 50;

/// What to do with each blob in this phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Ensure a backend copy; optionally drop node copies.
    ToBackend { drop_nodes: bool },
    /// Ensure a node copy, then drop the backend copy.
    ToNodes,
}

fn action(m: &MigrationRecord) -> Action {
    match (m.state, m.mode) {
        (MigrationState::RollingBack, MigrationMode::Recall) => {
            Action::ToBackend { drop_nodes: true }
        }
        (MigrationState::RollingBack, _) => Action::ToNodes,
        (_, MigrationMode::Copy) => Action::ToBackend { drop_nodes: false },
        (_, MigrationMode::Move) => Action::ToBackend { drop_nodes: true },
        (_, MigrationMode::Recall) => Action::ToNodes,
    }
}

#[derive(Debug, Default)]
pub struct PassReport {
    pub batches: u64,
    pub finished: Vec<String>,
}

/// Work on every active migration for up to `budget` of wall time.
pub async fn migration_pass(store: &TieredBlobStore, budget: Duration) -> Result<PassReport> {
    let started = Instant::now();
    let meta = store.meta();
    let mut report = PassReport::default();
    let residency = ResidencyIndex::load(meta).await?;
    for m in meta.list_migrations(100).await? {
        if !m.state.is_active() {
            continue;
        }
        let mut current = m;
        while started.elapsed() < budget {
            let done = batch(store, &residency, &current).await?;
            report.batches += 1;
            if done {
                let to = if current.state == MigrationState::RollingBack {
                    MigrationState::RolledBack
                } else {
                    MigrationState::Completed
                };
                if meta
                    .set_migration_state(&current.id, &[current.state], to, None)
                    .await?
                {
                    tracing::info!(migration = %current.id, state = to.as_str(), "migration finished");
                    report.finished.push(current.id.clone());
                }
                break;
            }
            match meta.get_migration(&current.id).await? {
                Some(next) if next.state == current.state => current = next,
                _ => break, // paused, cancelled or rolled back meanwhile
            }
        }
    }
    Ok(report)
}

/// One batch. True when the selection is exhausted.
async fn batch(
    store: &TieredBlobStore,
    residency: &ResidencyIndex,
    m: &MigrationRecord,
) -> Result<bool> {
    let meta = store.meta();
    let versions = meta
        .migration_batch(&m.bucket_id, &m.prefix, m.cursor, BATCH)
        .await?;
    let Some(last) = versions.last() else {
        return Ok(true);
    };
    let (_, backend) = store.backends().get(&m.backend_id).await?;
    let mut progress = MigrationProgress {
        cursor: last.seq,
        ..Default::default()
    };
    let act = action(m);
    for version in &versions {
        progress.objects += 1;
        for located in &version.blobs {
            match place_blob(store, residency, m, &backend.jurisdiction, act, located).await {
                Ok(Some(bytes)) => {
                    progress.blobs += 1;
                    progress.bytes += bytes;
                }
                Ok(None) => progress.skipped += 1,
                Err(err) => {
                    // Stop here; the batch is retried on the next pass.
                    tracing::warn!(migration = %m.id, blob = %located.blob.id, error = %err,
                        "migration step failed; will retry");
                    return Err(err);
                }
            }
        }
    }
    meta.advance_migration(&m.id, m.state, &progress).await?;
    metrics::counter!("jafari_migration_bytes_total").increment(progress.bytes);
    Ok(false)
}

/// Bring one blob to where the action wants it. `Some(bytes moved)`, or
/// `None` when the blob was skipped (residency, or nothing to do).
async fn place_blob(
    store: &TieredBlobStore,
    residency: &ResidencyIndex,
    m: &MigrationRecord,
    jurisdiction: &str,
    act: Action,
    located: &LocatedBlob,
) -> Result<Option<u64>> {
    let meta = store.meta();
    let blob = &located.blob;
    let segment = blob.segment();
    let backend_loc = Location::Backend(m.backend_id.clone());
    let on_backend = located
        .locations
        .iter()
        .any(|l| l.location == backend_loc && l.state == LocationState::Ok);
    let node_copies: Vec<Location> = located
        .locations
        .iter()
        .filter(|l| l.location.is_node() && l.state == LocationState::Ok)
        .map(|l| l.location.clone())
        .collect();
    match act {
        Action::ToBackend { drop_nodes } => {
            if let Some(allowed) = residency.for_blob(meta, &blob.id).await?
                && !allowed.iter().any(|j| j == jurisdiction)
            {
                tracing::info!(blob = %blob.id, jurisdiction, "residency forbids this backend; skipped");
                return Ok(None);
            }
            let mut moved = 0;
            if !on_backend {
                moved = store.copy_to_backend(&m.backend_id, &segment).await?;
            }
            if drop_nodes && !node_copies.is_empty() {
                // Shared with buckets outside the migration: keep it here.
                let buckets = meta.blob_buckets(&blob.id).await?;
                if buckets.iter().any(|b| b != &m.bucket_id) {
                    return Ok(if moved > 0 { Some(moved) } else { None });
                }
                for node in node_copies {
                    drop_node_copy(store, &blob.id, &node).await?;
                }
            }
            Ok(if moved > 0 || !on_backend || drop_nodes {
                Some(moved)
            } else {
                None
            })
        }
        Action::ToNodes => {
            if !on_backend {
                return Ok(None);
            }
            let mut moved = 0;
            // Erasure-coded blobs whose shards are readable are already
            // on the nodes.
            if node_copies.is_empty() && !shards_readable(store, &blob.id).await? {
                if !store.heal_local(&segment).await? {
                    return Err(storage_core::errors::StorageError::Unavailable(format!(
                        "blob {} cannot be fetched from backend {}",
                        blob.id, m.backend_id
                    )));
                }
                moved = blob.size;
            }
            meta.remove_location(&blob.id, &backend_loc).await?;
            let (client, _) = store.backends().get(&m.backend_id).await?;
            if let Err(err) = client.delete(&client.blob_key(&blob.id)).await {
                tracing::warn!(blob = %blob.id, error = %err,
                    "backend copy not deleted; the backend sweep will");
            }
            Ok(Some(moved))
        }
    }
}

/// The blob is erasure-coded and at least `K` of its shards are healthy.
/// (`move` keeps such shards: dropping them would strand the layout.)
pub(crate) async fn shards_readable(
    store: &TieredBlobStore,
    blob: &storage_core::types::BlobId,
) -> Result<bool> {
    let Some(layout) = store.meta().erasure_layout(blob).await? else {
        return Ok(false);
    };
    let healthy: std::collections::HashSet<u16> = store
        .meta()
        .blob_shards(blob)
        .await?
        .iter()
        .filter(|s| s.state == LocationState::Ok)
        .map(|s| s.shard)
        .collect();
    Ok(healthy.len() >= usize::from(layout.data_shards))
}

pub(crate) async fn drop_node_copy(
    store: &TieredBlobStore,
    blob: &storage_core::types::BlobId,
    node: &Location,
) -> Result<()> {
    let Location::Node(id) = node else {
        return Ok(());
    };
    if node == store.me() {
        store.meta().remove_location(blob, node).await?;
        store.l1().remove(blob);
        store.local().delete(blob).await?;
        return Ok(());
    }
    match (store.peers(), store.view().get(id)) {
        (Some(peers), Some(info)) if store.view().is_live(&info) => {
            peers.delete(id, &info.url, blob).await
        }
        _ => store.meta().remove_location(blob, node).await.map(|_| ()),
    }
}
