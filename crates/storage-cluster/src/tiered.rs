//! The tiered blob store: one [`BlobStore`] over every place a blob can be.
//!
//! * **L1** (memory) for small hot blobs;
//! * the **local** file-system store;
//! * other **nodes** of the cluster (plaintext streamed from the holder, or
//!   a stored copy fetched into L2 for small blobs);
//! * external **backends** (stored copies fetched into L2 and decoded here,
//!   or ranged reads straight through for large unframed blobs).
//!
//! Writes always land locally; with a write quorum above one, `place`
//! also hands copies to other nodes before the write is acknowledged.
//! Every copy is recorded in the placement registry.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use storage_cache::{L1Cache, L2Cache, L2Entry};
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    BlobHealth, BlobLocation, BlobStore, CapacityReport, ErasureLayout, Location, LocationState,
    MetadataStore, NodeInfo, NodeState, ReadRange, StagedBlob, WriteOptions,
};
use storage_core::types::{BlobFormat, BlobHealthState, BlobId, ByteStream, Segment};
use storage_engine::FsBlobStore;

use crate::backends::BackendRegistry;
use crate::client::PeerClient;
use crate::erasure::{ErasureSettings, Policy};
use crate::placement::{self, Candidate};
use crate::view::{ClusterView, NodeIdentity};

#[derive(Debug, Clone)]
pub struct TieredConfig {
    pub node: NodeIdentity,
    /// Several nodes share the metadata store.
    pub cluster: bool,
    /// Copies per blob across nodes.
    pub replicas: usize,
    /// Copies (including the local one) that must exist before a write is
    /// acknowledged.
    pub write_quorum: usize,
    /// Remote blobs up to this size are read through L2 (larger ones are
    /// streamed from a node, or ranged from a backend when unframed).
    pub l2_max_item_bytes: u64,
    /// Durability policies: full replicas or erasure coding, per storage
    /// class (cluster mode only).
    pub erasure: ErasureSettings,
}

/// A place to read a copy from.
#[derive(Debug, Clone)]
enum Source {
    Node(NodeInfo),
    Backend(String),
}

pub struct TieredBlobStore {
    local: Arc<FsBlobStore>,
    meta: Arc<dyn MetadataStore>,
    me: Location,
    config: TieredConfig,
    view: ClusterView,
    peers: Option<PeerClient>,
    backends: Arc<BackendRegistry>,
    l1: Arc<L1Cache>,
    l2: L2Cache,
    transcoding: Arc<crate::transcode::TranscodeStatus>,
}

fn missing(blob: &BlobId, detail: &str) -> StorageError {
    StorageError::Integrity {
        blob_id: blob.to_string(),
        detail: detail.to_owned(),
    }
}

/// A stream that keeps `guard` alive until it is dropped.
fn hold<G: Send + 'static>(stream: ByteStream, guard: G) -> ByteStream {
    Box::pin(stream.map(move |item| {
        let _ = &guard;
        item
    }))
}

fn slice(bytes: Bytes, range: Option<ReadRange>) -> ByteStream {
    let part = match range {
        Some(r) => bytes.slice(r.offset as usize..(r.offset + r.length) as usize),
        None => bytes,
    };
    Box::pin(futures::stream::once(async move { Ok(part) }))
}

pub fn segment_of(blob: &storage_core::types::BlobRecord) -> Segment {
    blob.segment()
}

impl TieredBlobStore {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local: Arc<FsBlobStore>,
        meta: Arc<dyn MetadataStore>,
        config: TieredConfig,
        view: ClusterView,
        peers: Option<PeerClient>,
        backends: Arc<BackendRegistry>,
        l1: Arc<L1Cache>,
        l2: L2Cache,
    ) -> Self {
        Self {
            me: Location::Node(config.node.id.clone()),
            local,
            meta,
            config,
            view,
            peers,
            backends,
            l1,
            l2,
            transcoding: Arc::default(),
        }
    }

    pub fn me(&self) -> &Location {
        &self.me
    }
    pub fn local(&self) -> &Arc<FsBlobStore> {
        &self.local
    }
    pub fn view(&self) -> &ClusterView {
        &self.view
    }
    pub fn config(&self) -> &TieredConfig {
        &self.config
    }
    pub fn l1(&self) -> &L1Cache {
        &self.l1
    }
    pub fn l2(&self) -> &L2Cache {
        &self.l2
    }
    pub fn backends(&self) -> &Arc<BackendRegistry> {
        &self.backends
    }
    pub fn peers(&self) -> Option<&PeerClient> {
        self.peers.as_ref()
    }
    pub fn meta(&self) -> &Arc<dyn MetadataStore> {
        &self.meta
    }
    /// Progress of this node's transcoding passes.
    pub fn transcoding(&self) -> &Arc<crate::transcode::TranscodeStatus> {
        &self.transcoding
    }

    /// Copies other than this node's, healthy ones only, in read order:
    /// live nodes by rendezvous rank, then backends.
    fn sources(&self, blob: &BlobId, locations: &[BlobLocation]) -> Vec<Source> {
        let live = self.view.live();
        let nodes: Vec<&NodeInfo> = locations
            .iter()
            .filter(|l| l.state == LocationState::Ok && l.location != self.me)
            .filter_map(|l| match &l.location {
                Location::Node(id) => live.iter().find(|n| &n.id == id),
                Location::Backend(_) => None,
            })
            .collect();
        let candidates: Vec<Candidate> = nodes
            .iter()
            .map(|n| Candidate {
                id: &n.id,
                zone: &n.zone,
                weight: n.weight,
            })
            .collect();
        let mut out: Vec<Source> = placement::rank(blob, &candidates)
            .into_iter()
            .filter_map(|c| {
                nodes
                    .iter()
                    .find(|n| n.id == c.id)
                    .map(|n| Source::Node((*n).clone()))
            })
            .collect();
        out.extend(
            locations
                .iter()
                .filter(|l| l.state == LocationState::Ok)
                .filter_map(|l| match &l.location {
                    Location::Backend(id) => Some(Source::Backend(id.clone())),
                    Location::Node(_) => None,
                }),
        );
        out
    }

    /// Stored bytes of the blob from `source`.
    async fn fetch_from(&self, source: &Source, blob: &BlobId) -> Result<ByteStream> {
        match source {
            Source::Node(node) => {
                let peers = self
                    .peers
                    .as_ref()
                    .ok_or_else(|| StorageError::internal("not in a cluster"))?;
                peers.get_stored(&node.id, &node.url, blob).await
            }
            Source::Backend(id) => {
                let (client, _) = self.backends.get(id).await?;
                client.get(&client.blob_key(blob), None).await
            }
        }
    }

    /// A verified stored copy in L2, from the first source that works.
    async fn l2_copy(&self, segment: &Segment, sources: &[Source]) -> Result<L2Entry> {
        let mut last = missing(&segment.blob_id, "no copy of the blob is reachable");
        for source in sources {
            let fetched = self
                .l2
                .get_or_fetch(&segment.blob_id, || {
                    self.fetch_from(source, &segment.blob_id)
                })
                .await;
            match fetched {
                Ok(entry) if !entry.fresh => return Ok(entry),
                Ok(entry) => match self.local.verify_file(entry.path.clone(), segment).await {
                    Ok(BlobHealth::Healthy) => {
                        metrics::counter!("jafari_remote_fetches_total", "source" => source_kind(source))
                            .increment(1);
                        return Ok(entry);
                    }
                    other => {
                        tracing::error!(blob = %segment.blob_id, source = ?source, verdict = ?other,
                            "remote copy failed verification");
                        drop(entry);
                        self.l2.remove(&segment.blob_id);
                        last = missing(&segment.blob_id, "remote copy failed verification");
                    }
                },
                Err(err) => {
                    tracing::warn!(blob = %segment.blob_id, source = ?source, error = %err,
                        "cannot fetch remote copy");
                    last = err;
                }
            }
        }
        Err(last)
    }

    async fn open_remote(
        &self,
        segment: &Segment,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream> {
        let locations = self.meta.blob_locations(&segment.blob_id).await?;
        if let Some(layout) = self.coded_layout(&segment.blob_id, &locations).await? {
            return self.open_erasure(segment, &layout, range, verify).await;
        }
        let sources = self.sources(&segment.blob_id, &locations);
        if sources.is_empty() {
            return Err(if locations.iter().any(|l| l.location != self.me) {
                StorageError::Unavailable(format!(
                    "no live copy of blob {} is reachable",
                    segment.blob_id
                ))
            } else {
                missing(&segment.blob_id, "blob file is missing")
            });
        }
        let small = segment.size <= self.config.l2_max_item_bytes;
        if small {
            let entry = self.l2_copy(segment, &sources).await?;
            let path = entry.path.clone();
            let stream = self.local.open_file(path, segment, range, verify).await?;
            return Ok(hold(stream, entry));
        }
        // Large blobs: stream from a node, or straight from a backend when
        // the stored bytes are the content; else through L2.
        let mut last = missing(&segment.blob_id, "no copy of the blob is reachable");
        for source in &sources {
            let attempt = match source {
                Source::Node(node) => match &self.peers {
                    Some(peers) => {
                        peers
                            .read(&node.id, &node.url, &segment.blob_id, range, verify)
                            .await
                    }
                    None => continue,
                },
                Source::Backend(id) if segment.format == BlobFormat::Raw => {
                    match self.backends.get(id).await {
                        Ok((client, _)) => {
                            client
                                .get(
                                    &client.blob_key(&segment.blob_id),
                                    range.map(|r| (r.offset, r.length)),
                                )
                                .await
                        }
                        Err(e) => Err(e),
                    }
                }
                Source::Backend(_) => {
                    match self.l2_copy(segment, std::slice::from_ref(source)).await {
                        Ok(entry) => {
                            let path = entry.path.clone();
                            self.local
                                .open_file(path, segment, range, verify)
                                .await
                                .map(|s| hold(s, entry))
                        }
                        Err(e) => Err(e),
                    }
                }
            };
            match attempt {
                Ok(stream) => {
                    metrics::counter!("jafari_remote_reads_total", "source" => source_kind(source))
                        .increment(1);
                    return Ok(stream);
                }
                Err(err) => last = err,
            }
        }
        Err(last)
    }

    async fn open_uncached(
        &self,
        segment: &Segment,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream> {
        if self.local.exists(&segment.blob_id).await? {
            return self.local.open(segment, range, verify).await;
        }
        self.open_remote(segment, range, verify).await
    }

    /// Stored bytes and their length from wherever a healthy copy is
    /// (locally first). Remote copies go through L2 so the length is known
    /// and the copy is verified.
    pub async fn stored_copy(&self, segment: &Segment) -> Result<(u64, ByteStream)> {
        if let Some(found) = self.local.stored(&segment.blob_id).await? {
            return Ok(found);
        }
        let locations = self.meta.blob_locations(&segment.blob_id).await?;
        if let Some(layout) = self.coded_layout(&segment.blob_id, &locations).await? {
            return self.erasure_stored(segment, &layout).await;
        }
        let sources = self.sources(&segment.blob_id, &locations);
        let entry = self.l2_copy(segment, &sources).await?;
        let file = tokio::fs::File::open(&entry.path)
            .await
            .map_err(storage_core::errors::map_io)?;
        let size = entry.size;
        let stream: ByteStream =
            Box::pin(tokio_util::io::ReaderStream::new(file).map_err(storage_core::errors::map_io));
        Ok((size, hold(stream, entry)))
    }

    /// Give `node` a copy (it verifies and records it).
    pub async fn push_to(&self, node: &NodeInfo, segment: &Segment) -> Result<u64> {
        let peers = self
            .peers
            .as_ref()
            .ok_or_else(|| StorageError::internal("not in a cluster"))?;
        let (len, stream) = self.stored_copy(segment).await?;
        peers
            .put_stored(&node.id, &node.url, &segment.blob_id, stream, len)
            .await?;
        metrics::counter!("jafari_replication_bytes_total").increment(len);
        Ok(len)
    }

    /// Put a copy on a backend and record it. Returns the stored bytes sent.
    pub async fn copy_to_backend(&self, backend_id: &str, segment: &Segment) -> Result<u64> {
        let (client, _) = self.backends.get(backend_id).await?;
        let key = client.blob_key(&segment.blob_id);
        let (len, stream) = self.stored_copy(segment).await?;
        if client.head(&key).await? != Some(len) {
            client.put(&key, stream, len).await?;
            if client.head(&key).await? != Some(len) {
                return Err(StorageError::Unavailable(format!(
                    "backend {backend_id} did not keep blob {}",
                    segment.blob_id
                )));
            }
        }
        self.meta
            .put_location(
                &segment.blob_id,
                &Location::Backend(backend_id.to_owned()),
                LocationState::Ok,
            )
            .await?;
        Ok(len)
    }

    /// The layout of an erasure-coded blob that has no healthy full copy
    /// on a node (shards are read before backend copies).
    pub async fn coded_layout(
        &self,
        blob: &BlobId,
        locations: &[BlobLocation],
    ) -> Result<Option<ErasureLayout>> {
        if locations
            .iter()
            .any(|l| l.location.is_node() && l.state == LocationState::Ok)
        {
            return Ok(None);
        }
        self.meta.erasure_layout(blob).await
    }

    /// Replace a missing or damaged local copy from another copy. True when
    /// the local copy is healthy afterwards.
    pub async fn heal_local(&self, segment: &Segment) -> Result<bool> {
        let locations = self.meta.blob_locations(&segment.blob_id).await?;
        let sources = self.sources(&segment.blob_id, &locations);
        if sources.is_empty() {
            return Ok(false);
        }
        let entry = self.l2_copy(segment, &sources).await?;
        let file = tokio::fs::File::open(&entry.path)
            .await
            .map_err(storage_core::errors::map_io)?;
        let stream: ByteStream =
            Box::pin(tokio_util::io::ReaderStream::new(file).map_err(storage_core::errors::map_io));
        self.local.import(segment, stream).await?;
        drop(entry);
        self.meta
            .put_location(&segment.blob_id, &self.me, LocationState::Ok)
            .await?;
        self.meta
            .mark_location_verified(
                &segment.blob_id,
                &self.me,
                LocationState::Ok,
                chrono::Utc::now(),
            )
            .await?;
        metrics::counter!("jafari_heals_total").increment(1);
        tracing::warn!(blob = %segment.blob_id, "healed the local copy from another copy");
        Ok(true)
    }

    /// Nodes eligible for new copies (live, active), optionally limited to
    /// jurisdictions.
    pub fn eligible_nodes(&self, allowed: Option<&[String]>) -> Vec<NodeInfo> {
        self.view
            .live()
            .into_iter()
            .filter(|n| n.state == NodeState::Active)
            .filter(|n| allowed.is_none_or(|a| a.iter().any(|j| j == &n.jurisdiction)))
            .collect()
    }

    /// Before acknowledging a write: copies on other nodes until the write
    /// quorum is met (nodes in this node's jurisdiction first).
    async fn replicate_sync(&self, segment: &Segment) -> Result<()> {
        let need = self.config.write_quorum.saturating_sub(1);
        if need == 0 {
            return Ok(());
        }
        let mine = [self.config.node.jurisdiction.clone()];
        let mut nodes = self.eligible_nodes(Some(&mine));
        if nodes.len() <= need {
            nodes = self.eligible_nodes(None);
        }
        let candidates: Vec<Candidate> = nodes
            .iter()
            .filter(|n| n.id != self.config.node.id)
            .map(|n| Candidate {
                id: &n.id,
                zone: &n.zone,
                weight: n.weight,
            })
            .collect();
        let mut done = 0;
        for c in placement::rank(&segment.blob_id, &candidates) {
            if done == need {
                break;
            }
            let node = nodes
                .iter()
                .find(|n| n.id == c.id)
                .expect("ranked from nodes");
            match self.push_to(node, segment).await {
                Ok(_) => done += 1,
                Err(err) => {
                    tracing::warn!(blob = %segment.blob_id, node = %node.id, error = %err,
                        "synchronous replica failed; trying another node");
                }
            }
        }
        if done < need {
            return Err(StorageError::Unavailable(format!(
                "write quorum of {} copies not reached ({} made)",
                self.config.write_quorum,
                done + 1
            )));
        }
        Ok(())
    }
}

fn source_kind(source: &Source) -> &'static str {
    match source {
        Source::Node(_) => "node",
        Source::Backend(_) => "backend",
    }
}

#[async_trait]
impl BlobStore for TieredBlobStore {
    fn backend_name(&self) -> &'static str {
        self.local.backend_name()
    }

    async fn stage(&self, body: ByteStream, options: WriteOptions) -> Result<StagedBlob> {
        self.local.stage(body, options).await
    }

    async fn place(&self, staged: &StagedBlob) -> Result<()> {
        if self.config.cluster
            && let Policy::Erasure { data, parity } =
                self.config.erasure.policy(staged.storage_class.as_deref())
            && staged.stored_size >= self.config.erasure.min_bytes
        {
            return self.place_erasure(staged, data, parity).await;
        }
        self.local.place(staged).await?;
        self.meta
            .put_location(&staged.blob_id, &self.me, LocationState::Ok)
            .await?;
        if self.config.cluster && self.config.write_quorum > 1 {
            let segment = Segment {
                blob_id: staged.blob_id.clone(),
                size: staged.size,
                blake3: staged.blake3.clone(),
                health: BlobHealthState::Unverified,
                format: staged.format,
                key: staged.key.clone(),
            };
            self.replicate_sync(&segment).await?;
        }
        Ok(())
    }

    async fn discard_staged(&self, blob_id: &BlobId) -> Result<()> {
        self.local.discard_staged(blob_id).await
    }

    async fn open(
        &self,
        segment: &Segment,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream> {
        if self.l1.fits(segment.size) {
            if let Some(bytes) = self.l1.get(&segment.blob_id) {
                return Ok(slice(bytes, range));
            }
            if self.l1.should_admit(&segment.blob_id, segment.size) {
                let whole: Vec<Bytes> = self
                    .open_uncached(segment, None, true)
                    .await?
                    .try_collect()
                    .await?;
                let bytes = Bytes::from(whole.concat());
                self.l1.insert(segment.blob_id.clone(), bytes.clone());
                return Ok(slice(bytes, range));
            }
        }
        self.open_uncached(segment, range, verify).await
    }

    async fn delete(&self, blob_id: &BlobId) -> Result<()> {
        self.l1.remove(blob_id);
        self.l2.remove(blob_id);
        self.local.delete(blob_id).await?;
        self.delete_shards(blob_id).await;
        let locations = match self.meta.blob_locations(blob_id).await {
            Ok(l) => l,
            Err(err) => {
                tracing::warn!(blob = %blob_id, error = %err, "cannot list copies to delete");
                return Ok(());
            }
        };
        for l in locations {
            let result = match &l.location {
                loc if loc == &self.me => Ok(()),
                Location::Node(id) => match (&self.peers, self.view.get(id)) {
                    (Some(peers), Some(node)) => peers.delete(id, &node.url, blob_id).await,
                    _ => Ok(()),
                },
                Location::Backend(id) => match self.backends.get(id).await {
                    Ok((client, _)) => client.delete(&client.blob_key(blob_id)).await,
                    Err(e) => Err(e),
                },
            };
            // Leftovers are found by the orphan sweeps.
            if let Err(err) = result {
                tracing::warn!(blob = %blob_id, location = %l.location, error = %err,
                    "cannot delete a remote copy now; the orphan sweep will");
            }
        }
        Ok(())
    }

    async fn exists(&self, blob_id: &BlobId) -> Result<bool> {
        self.local.exists(blob_id).await
    }

    async fn verify(&self, segment: &Segment) -> Result<BlobHealth> {
        let locations = self.meta.blob_locations(&segment.blob_id).await?;
        if let Some(layout) = self.coded_layout(&segment.blob_id, &locations).await? {
            // Each node verifies its own shards; the blob is readable while
            // enough shards are healthy.
            let healthy: HashSet<u16> = self
                .meta
                .blob_shards(&segment.blob_id)
                .await?
                .iter()
                .filter(|s| s.state == LocationState::Ok)
                .map(|s| s.shard)
                .collect();
            return Ok(if healthy.len() >= usize::from(layout.data_shards) {
                BlobHealth::Healthy
            } else {
                BlobHealth::Missing
            });
        }
        let local_expected =
            locations.is_empty() || locations.iter().any(|l| l.location == self.me);
        if !local_expected {
            // Other nodes verify their copies; backend copies are verified
            // whenever they are fetched.
            return Ok(if locations.iter().any(|l| l.state == LocationState::Ok) {
                BlobHealth::Healthy
            } else {
                BlobHealth::Missing
            });
        }
        let health = self.local.verify(segment).await?;
        if health == BlobHealth::Healthy {
            return Ok(health);
        }
        let others = locations
            .iter()
            .any(|l| l.location != self.me && l.state == LocationState::Ok);
        if others {
            // Keep the evidence, then replace the copy.
            let _ = self.local.quarantine(&segment.blob_id).await;
            let _ = self
                .meta
                .mark_location_verified(
                    &segment.blob_id,
                    &self.me,
                    LocationState::Damaged,
                    chrono::Utc::now(),
                )
                .await;
            match self.heal_local(segment).await {
                Ok(true) => return Ok(BlobHealth::Healthy),
                Ok(false) => {}
                Err(err) => {
                    tracing::error!(blob = %segment.blob_id, error = %err, "self-healing failed");
                }
            }
        }
        Ok(health)
    }

    async fn quarantine(&self, blob_id: &BlobId) -> Result<bool> {
        self.l1.remove(blob_id);
        let moved = self.local.quarantine(blob_id).await?;
        if moved {
            let _ = self
                .meta
                .mark_location_verified(
                    blob_id,
                    &self.me,
                    LocationState::Damaged,
                    chrono::Utc::now(),
                )
                .await;
        }
        Ok(moved)
    }

    async fn recover_staging(&self) -> Result<u64> {
        self.local.recover_staging().await
    }

    async fn capacity(&self) -> Result<CapacityReport> {
        self.local.capacity().await
    }
}
