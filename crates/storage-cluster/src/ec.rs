//! Erasure-coded blobs on the wire and on disk: writing shards, reading
//! stripes back (reconstructing what is missing or corrupt), rebuilding
//! and moving shards. The layout and codec are in [`crate::erasure`].
//!
//! * **Write**: the staged blob is read one stripe at a time; each stripe
//!   is encoded and its cells are streamed to the shard holders at once
//!   (one bounded channel per shard), so memory stays at a few stripes
//!   whatever the blob size.
//! * **Read**: [`EcSource`] gives the engine random access to the stored
//!   bytes. A stripe is fetched when the read reaches it: data shards
//!   first (no decoding), parity shards only for cells that are missing or
//!   fail their tag. Ranges fetch only the stripes they cover.
//! * **Repair**: the same stripe reader feeds the encoder, which streams
//!   the cells of lost shards to their new holders.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use storage_core::errors::{Result, StorageError};
use storage_core::ports::{
    BlobStore, ErasureLayout, Location, LocationState, MetadataStore, NodeInfo, ReadRange,
    ShardLocation,
};
use storage_core::types::{BlobFormat, BlobId, BlobState, ByteStream, Segment};
use storage_engine::shards::{ShardGeometry, ShardStore, check_record};
use tokio::io::AsyncReadExt;

use crate::client::PeerClient;
use crate::erasure::{self, Codec};
use crate::placement::{self, Candidate};
use crate::tiered::TieredBlobStore;

/// Who holds (or should receive) a shard.
#[derive(Debug, Clone)]
pub enum Holder {
    Local,
    Node(NodeInfo),
}

impl Holder {
    fn key(&self, me: &str) -> String {
        match self {
            Self::Local => me.to_owned(),
            Self::Node(n) => n.id.clone(),
        }
    }
}

fn integrity(blob: &BlobId, detail: impl Into<String>) -> StorageError {
    StorageError::Integrity {
        blob_id: blob.to_string(),
        detail: detail.into(),
    }
}

/// Fetches verified stripes of one erasure-coded blob from its shards.
pub struct StripeFetcher {
    blob: BlobId,
    layout: ErasureLayout,
    geometry: ShardGeometry,
    /// Healthy holders per shard index (this node first).
    holders: Vec<Vec<Holder>>,
    local: ShardStore,
    peers: Option<PeerClient>,
    meta: Arc<dyn MetadataStore>,
    me: String,
    /// Holders that failed during this read; not asked again.
    failed: Mutex<HashSet<(u16, String)>>,
    codec: Codec,
}

impl StripeFetcher {
    pub fn layout(&self) -> &ErasureLayout {
        &self.layout
    }

    /// Shard indices with at least one healthy holder.
    pub fn available(&self) -> usize {
        self.holders.iter().filter(|h| !h.is_empty()).count()
    }

    async fn fetch_from(&self, shard: u16, holder: &Holder, stripe: u64) -> Result<Bytes> {
        match holder {
            Holder::Local => {
                let read = self
                    .local
                    .read_cells(&self.blob, shard, self.geometry, stripe, 1)
                    .await;
                match read {
                    Ok(mut cells) => cells
                        .pop()
                        .ok_or_else(|| integrity(&self.blob, "empty shard read")),
                    Err(err @ StorageError::Integrity { .. }) => {
                        // Keep the evidence; the shard is rebuilt by repair.
                        tracing::error!(blob = %self.blob, shard, error = %err,
                            "local shard failed verification");
                        let _ = self.local.quarantine(&self.blob, shard).await;
                        let _ = self
                            .meta
                            .mark_shard_verified(
                                &self.blob,
                                shard,
                                &Location::Node(self.me.clone()),
                                LocationState::Damaged,
                                chrono::Utc::now(),
                            )
                            .await;
                        Err(err)
                    }
                    Err(err) => Err(err),
                }
            }
            Holder::Node(node) => {
                let peers = self
                    .peers
                    .as_ref()
                    .ok_or_else(|| StorageError::internal("not in a cluster"))?;
                let records = peers
                    .get_shard_records(&node.id, &node.url, &self.blob, shard, stripe, 1)
                    .await?;
                // Checked again here: the holder checked its disk, this
                // checks the transfer.
                check_record(&self.blob, shard, stripe, &records, self.geometry.cell_size)
            }
        }
    }

    /// Cell `stripe` of `shard` from the first holder that delivers it.
    async fn fetch_any(&self, shard: u16, stripe: u64) -> Option<Bytes> {
        for holder in &self.holders[usize::from(shard)] {
            let key = (shard, holder.key(&self.me));
            if self
                .failed
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&key)
            {
                continue;
            }
            match self.fetch_from(shard, holder, stripe).await {
                Ok(cell) => return Some(cell),
                Err(err) => {
                    tracing::warn!(blob = %self.blob, shard, holder = %key.1, error = %err,
                        "shard unavailable; trying others");
                    metrics::counter!("jafari_erasure_shard_failures_total").increment(1);
                    self.failed
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(key);
                }
            }
        }
        None
    }

    /// The verified data cells of `stripe`: data shards first; parity
    /// shards only for what is missing, then decoded.
    pub async fn data_cells(&mut self, stripe: u64) -> Result<Vec<Bytes>> {
        let data = usize::from(self.layout.data_shards);
        let total = usize::from(self.layout.total_shards());
        let mut cells: Vec<Option<Bytes>> = vec![None; total];
        let mut wanted: Vec<u16> = (0..self.layout.data_shards).collect();
        let mut next = data;
        loop {
            let fetched =
                futures::future::join_all(wanted.iter().map(|&i| self.fetch_any(i, stripe))).await;
            for (&i, cell) in wanted.iter().zip(fetched) {
                cells[usize::from(i)] = cell;
            }
            let have = cells.iter().filter(|c| c.is_some()).count();
            if have >= data {
                break;
            }
            let short = data - have;
            wanted = (next..total)
                .filter(|&i| !self.holders[i].is_empty())
                .take(short)
                .map(|i| i as u16)
                .collect();
            if wanted.is_empty() {
                return Err(integrity(
                    &self.blob,
                    format!(
                        "stripe {stripe}: only {have} of the {data} shards needed are readable"
                    ),
                ));
            }
            next = usize::from(*wanted.last().expect("not empty")) + 1;
        }
        if cells[..data].iter().any(Option::is_none) {
            metrics::counter!("jafari_erasure_reconstructions_total").increment(1);
        }
        self.codec.reconstruct(&cells)
    }
}

/// Random access to the stored bytes of an erasure-coded blob, for the
/// engine's blocking readers: each stripe is fetched (on the runtime) when
/// the read reaches it; one stripe is kept.
pub struct EcSource {
    fetcher: StripeFetcher,
    runtime: tokio::runtime::Handle,
    len: u64,
    pos: u64,
    stripe: Option<(u64, Vec<Bytes>)>,
}

impl EcSource {
    pub fn new(fetcher: StripeFetcher) -> Self {
        Self {
            len: fetcher.layout.stored_size,
            fetcher,
            runtime: tokio::runtime::Handle::current(),
            pos: 0,
            stripe: None,
        }
    }
}

impl std::io::Read for EcSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let stripe_bytes = self.fetcher.layout.stripe_bytes();
        let cell = u64::from(self.fetcher.layout.cell_size);
        let stripe = self.pos / stripe_bytes;
        if self.stripe.as_ref().is_none_or(|(s, _)| *s != stripe) {
            let fetcher = &mut self.fetcher;
            let cells = self
                .runtime
                .block_on(fetcher.data_cells(stripe))
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
            self.stripe = Some((stripe, cells));
        }
        let (_, cells) = self.stripe.as_ref().expect("just fetched");
        let within = self.pos - stripe * stripe_bytes;
        let index = (within / cell) as usize;
        let offset = (within % cell) as usize;
        let n = buf
            .len()
            .min(cells[index].len() - offset)
            .min((self.len - self.pos) as usize);
        buf[..n].copy_from_slice(&cells[index][offset..offset + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl std::io::Seek for EcSource {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        let target = match pos {
            std::io::SeekFrom::Start(p) => Some(p),
            std::io::SeekFrom::End(d) => self.len.checked_add_signed(d),
            std::io::SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        let target = target.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start")
        })?;
        self.pos = target;
        Ok(target)
    }
}

/// The data cells of every stripe of a staged (stored-form) file.
fn file_stripes(
    path: std::path::PathBuf,
    layout: ErasureLayout,
) -> BoxStream<'static, Result<Vec<Bytes>>> {
    let stripes = layout.stripes();
    let stripe_bytes = layout.stripe_bytes() as usize;
    let data = usize::from(layout.data_shards);
    let cell = layout.cell_size as usize;
    futures::stream::try_unfold((None::<tokio::fs::File>, 0u64), move |(file, stripe)| {
        let path = path.clone();
        async move {
            if stripe == stripes {
                return Ok(None);
            }
            let mut file = match file {
                Some(f) => f,
                None => tokio::fs::File::open(&path)
                    .await
                    .map_err(storage_core::errors::map_io)?,
            };
            let mut buf = Vec::with_capacity(stripe_bytes);
            (&mut file)
                .take(stripe_bytes as u64)
                .read_to_end(&mut buf)
                .await
                .map_err(storage_core::errors::map_io)?;
            Ok(Some((
                erasure::cells_of(&buf, data, cell),
                (Some(file), stripe + 1),
            )))
        }
    })
    .boxed()
}

/// The data cells of every stripe of stored bytes arriving as a stream
/// (a full copy being transcoded). The stream must hold exactly
/// `layout.stored_size` bytes; memory stays at one stripe.
pub(crate) fn stream_stripes(
    blob: BlobId,
    body: ByteStream,
    layout: ErasureLayout,
) -> BoxStream<'static, Result<Vec<Bytes>>> {
    let stripes = layout.stripes();
    let stripe_bytes = layout.stripe_bytes() as usize;
    let data = usize::from(layout.data_shards);
    let cell = layout.cell_size as usize;
    let total = layout.stored_size;
    let state = (body, bytes::BytesMut::new(), 0u64, 0u64);
    futures::stream::try_unfold(state, move |(mut body, mut pending, stripe, mut seen)| {
        let blob = blob.clone();
        async move {
            while pending.len() < stripe_bytes {
                match body.next().await {
                    Some(chunk) => {
                        let chunk = chunk?;
                        seen += chunk.len() as u64;
                        pending.extend_from_slice(&chunk);
                    }
                    None => break,
                }
            }
            if seen > total {
                return Err(integrity(&blob, "the copy is longer than its layout"));
            }
            if stripe == stripes {
                return if pending.is_empty() {
                    Ok(None)
                } else {
                    Err(integrity(&blob, "the copy is longer than its layout"))
                };
            }
            let last = stripe + 1 == stripes;
            if pending.len() < stripe_bytes && !(last && seen == total) {
                return Err(integrity(&blob, "the copy is shorter than its layout"));
            }
            let buf = pending.split_to(pending.len().min(stripe_bytes));
            Ok(Some((
                erasure::cells_of(&buf, data, cell),
                (body, pending, stripe + 1, seen),
            )))
        }
    })
    .boxed()
}

/// The data cells of every stripe, read back from the shards.
fn shard_stripes(fetcher: StripeFetcher) -> BoxStream<'static, Result<Vec<Bytes>>> {
    let stripes = fetcher.layout.stripes();
    futures::stream::try_unfold((fetcher, 0u64), move |(mut fetcher, stripe)| async move {
        if stripe == stripes {
            return Ok(None);
        }
        let cells = fetcher.data_cells(stripe).await?;
        Ok(Some((cells, (fetcher, stripe + 1))))
    })
    .boxed()
}

/// Store a shard received on this node (from a writer, a repair or a
/// move): verified end to end, then recorded. The blob must still exist
/// and be erasure-coded.
pub async fn accept_shard(
    store: &TieredBlobStore,
    blob_id: &BlobId,
    shard: u16,
    body: ByteStream,
) -> Result<u64> {
    let meta = store.meta();
    match meta.get_blob(blob_id).await? {
        Some(blob) if blob.state != BlobState::Deleting => {}
        _ => {
            return Err(integrity(blob_id, "blob is unknown or being deleted"));
        }
    }
    let layout = meta
        .erasure_layout(blob_id)
        .await?
        .ok_or_else(|| integrity(blob_id, "blob is not erasure-coded"))?;
    erasure::check_layout(blob_id, &layout)?;
    if shard >= layout.total_shards() {
        return Err(StorageError::invalid_argument("no such shard"));
    }
    let shards = store.local().shards();
    let stored = shards
        .import(blob_id, shard, erasure::geometry(&layout), body)
        .await?;
    let me = store.me().clone();
    if let Err(err) = meta.put_shard(blob_id, shard, &me, LocationState::Ok).await {
        // The blob went away meanwhile: do not keep an orphan.
        let _ = shards.delete(blob_id, shard).await;
        return Err(err);
    }
    let _ = meta
        .mark_shard_verified(blob_id, shard, &me, LocationState::Ok, chrono::Utc::now())
        .await;
    Ok(stored)
}

/// Outcome per target of [`TieredBlobStore::distribute`].
pub type Delivery = (u16, Holder, Result<()>);

impl TieredBlobStore {
    /// Healthy holders per shard index: this node first, then live nodes
    /// by rendezvous rank.
    pub fn shard_holders(
        &self,
        blob: &BlobId,
        layout: &ErasureLayout,
        shards: &[ShardLocation],
    ) -> Vec<Vec<Holder>> {
        let live = self.view().live();
        let mut holders = vec![Vec::new(); usize::from(layout.total_shards())];
        for s in shards {
            if s.state != LocationState::Ok || s.shard >= layout.total_shards() {
                continue;
            }
            let list: &mut Vec<Holder> = &mut holders[usize::from(s.shard)];
            match &s.location {
                loc if loc == self.me() => list.insert(0, Holder::Local),
                Location::Node(id) => {
                    if let Some(node) = live.iter().find(|n| &n.id == id) {
                        list.push(Holder::Node(node.clone()));
                    }
                }
                Location::Backend(_) => {}
            }
        }
        for list in &mut holders {
            let local = matches!(list.first(), Some(Holder::Local));
            let start = usize::from(local);
            let mut nodes: Vec<NodeInfo> = list[start..]
                .iter()
                .filter_map(|h| match h {
                    Holder::Node(n) => Some(n.clone()),
                    Holder::Local => None,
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
            let order: Vec<String> = placement::rank(blob, &candidates)
                .iter()
                .map(|c| c.id.to_owned())
                .collect();
            nodes.sort_by_key(|n| order.iter().position(|id| id == &n.id));
            list.truncate(start);
            list.extend(nodes.into_iter().map(Holder::Node));
        }
        holders
    }

    /// A stripe reader over the blob's healthy shards.
    pub async fn stripe_fetcher(
        &self,
        blob: &BlobId,
        layout: &ErasureLayout,
    ) -> Result<StripeFetcher> {
        erasure::check_layout(blob, layout)?;
        let shards = self.meta().blob_shards(blob).await?;
        Ok(StripeFetcher {
            blob: blob.clone(),
            layout: *layout,
            geometry: erasure::geometry(layout),
            holders: self.shard_holders(blob, layout, &shards),
            local: self.local().shards(),
            peers: self.peers().cloned(),
            meta: self.meta().clone(),
            me: self.config().node.id.clone(),
            failed: Mutex::new(HashSet::new()),
            codec: Codec::new(layout)?,
        })
    }

    /// A fetcher that can deliver the blob: at least `K` shards with a
    /// reachable healthy holder.
    async fn readable_fetcher(
        &self,
        blob: &BlobId,
        layout: &ErasureLayout,
    ) -> Result<StripeFetcher> {
        let fetcher = self.stripe_fetcher(blob, layout).await?;
        if fetcher.available() < usize::from(layout.data_shards) {
            return Err(StorageError::Unavailable(format!(
                "blob {blob}: {} of the {} shards needed are reachable",
                fetcher.available(),
                layout.data_shards
            )));
        }
        Ok(fetcher)
    }

    /// Stream (a range of) an erasure-coded blob.
    pub async fn open_erasure(
        &self,
        segment: &Segment,
        layout: &ErasureLayout,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream> {
        let fetcher = self.readable_fetcher(&segment.blob_id, layout).await?;
        metrics::counter!("jafari_erasure_reads_total").increment(1);
        self.local()
            .open_source(
                EcSource::new(fetcher),
                layout.stored_size,
                segment,
                range,
                verify,
            )
            .await
    }

    /// The stored bytes of an erasure-coded blob, reassembled (for copies
    /// to backends). Every cell is verified by its tag on the way.
    pub async fn erasure_stored(
        &self,
        segment: &Segment,
        layout: &ErasureLayout,
    ) -> Result<(u64, ByteStream)> {
        let fetcher = self.readable_fetcher(&segment.blob_id, layout).await?;
        // Read the stored bytes as they are: a raw view of the right size.
        let raw = Segment {
            blob_id: segment.blob_id.clone(),
            size: layout.stored_size,
            blake3: String::new(),
            health: segment.health,
            format: BlobFormat::Raw,
            key: None,
        };
        let stream = self
            .local()
            .open_source(
                EcSource::new(fetcher),
                layout.stored_size,
                &raw,
                None,
                false,
            )
            .await?;
        Ok((layout.stored_size, stream))
    }

    /// Stream the cells of `targets` (shard index → new holder) from the
    /// data cells of each stripe, encoding parity as needed. Every target
    /// receives its shard concurrently through a bounded channel; a target
    /// that fails stops receiving, the others go on.
    pub async fn distribute(
        &self,
        blob: &BlobId,
        layout: &ErasureLayout,
        stripes: BoxStream<'_, Result<Vec<Bytes>>>,
        targets: Vec<(u16, Holder)>,
    ) -> Vec<Delivery> {
        let geometry = erasure::geometry(layout);
        let mut senders = Vec::with_capacity(targets.len());
        let mut uploads = Vec::with_capacity(targets.len());
        for (shard, holder) in &targets {
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes>>(2);
            senders.push(Some(tx));
            let body: ByteStream = Box::pin(futures::stream::poll_fn({
                let mut rx = rx;
                move |cx| rx.poll_recv(cx)
            }));
            let (shard, holder) = (*shard, holder.clone());
            uploads.push(async move {
                match &holder {
                    Holder::Local => accept_shard(self, blob, shard, body).await.map(|_| ()),
                    Holder::Node(node) => match self.peers() {
                        Some(peers) => {
                            peers
                                .put_shard(
                                    &node.id,
                                    &node.url,
                                    blob,
                                    shard,
                                    body,
                                    geometry.file_len(),
                                )
                                .await
                        }
                        None => Err(StorageError::internal("not in a cluster")),
                    },
                }
            });
        }
        let shards: Vec<u16> = targets.iter().map(|(s, _)| *s).collect();
        let produce = produce(blob, layout, stripes, shards, senders);
        let (outcome, results) = futures::join!(produce, futures::future::join_all(uploads));
        targets
            .into_iter()
            .zip(results)
            .map(|((shard, holder), result)| {
                let result = match (&outcome, result) {
                    (Err(err), _) => Err(StorageError::Unavailable(format!(
                        "shard source failed: {err}"
                    ))),
                    (Ok(()), r) => r,
                };
                (shard, holder, result)
            })
            .collect()
    }

    /// Write a staged blob as `K + M` shards on distinct nodes (spread over
    /// zones), acknowledged once the write quorum holds verified shards.
    pub(crate) async fn place_erasure(
        &self,
        staged: &storage_core::ports::StagedBlob,
        data: u16,
        parity: u16,
    ) -> Result<()> {
        let settings = &self.config().erasure;
        let layout = ErasureLayout {
            data_shards: data,
            parity_shards: parity,
            cell_size: settings.cell_size,
            stored_size: staged.stored_size,
        };
        let total = usize::from(layout.total_shards());
        let quorum = usize::from(settings.write_quorum(data, parity));
        let mine = [self.config().node.jurisdiction.clone()];
        let mut nodes = self.eligible_nodes(Some(&mine));
        if nodes.len() < total {
            nodes = self.eligible_nodes(None);
        }
        let candidates: Vec<Candidate> = nodes
            .iter()
            .map(|n| Candidate {
                id: &n.id,
                zone: &n.zone,
                weight: n.weight,
            })
            .collect();
        let chosen = erasure::shard_nodes(&staged.blob_id, &candidates, total);
        if chosen.len() < quorum {
            return Err(StorageError::Unavailable(format!(
                "erasure write ec:{data}+{parity} needs {quorum} live nodes, {} available",
                chosen.len()
            )));
        }
        self.meta()
            .put_erasure_layout(&staged.blob_id, &layout)
            .await?;
        let targets: Vec<(u16, Holder)> = chosen
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let holder = if *id == self.config().node.id {
                    Holder::Local
                } else {
                    Holder::Node(
                        nodes
                            .iter()
                            .find(|n| &n.id == id)
                            .expect("chosen from nodes")
                            .clone(),
                    )
                };
                (i as u16, holder)
            })
            .collect();
        let path = self.local().layout().staging_path(&staged.blob_id);
        let results = self
            .distribute(
                &staged.blob_id,
                &layout,
                file_stripes(path, layout),
                targets,
            )
            .await;
        let stored = results.iter().filter(|(_, _, r)| r.is_ok()).count();
        for (shard, holder, result) in &results {
            if let Err(err) = result {
                tracing::warn!(blob = %staged.blob_id, shard, holder = ?holder_id(holder),
                    error = %err, "shard not written");
            }
        }
        if stored < quorum {
            self.delete_shards(&staged.blob_id).await;
            return Err(StorageError::Unavailable(format!(
                "erasure write quorum of {quorum} shards not reached ({stored} written)"
            )));
        }
        if stored < total {
            tracing::warn!(blob = %staged.blob_id, stored, total,
                "erasure-coded blob written degraded; repair adds the missing shards");
        }
        metrics::counter!("jafari_erasure_writes_total").increment(1);
        metrics::counter!("jafari_erasure_shard_bytes_total")
            .increment(stored as u64 * erasure::geometry(&layout).file_len());
        // The shards hold the blob now; the staged file is not placed.
        self.local().discard_staged(&staged.blob_id).await
    }

    /// Rebuild shards from the healthy ones and stream them to new holders.
    pub async fn rebuild_shards(
        &self,
        blob: &BlobId,
        layout: &ErasureLayout,
        targets: Vec<(u16, Holder)>,
    ) -> Result<Vec<Delivery>> {
        let mut fetcher = self.readable_fetcher(blob, layout).await?;
        // Never read a shard from the node it is being rebuilt on.
        let me = self.config().node.id.clone();
        for (shard, holder) in &targets {
            let key = holder.key(&me);
            fetcher.holders[usize::from(*shard)].retain(|h| h.key(&me) != key);
        }
        if fetcher.available() < usize::from(layout.data_shards) {
            return Err(StorageError::Unavailable(format!(
                "blob {blob}: too few healthy shards to rebuild from"
            )));
        }
        let results = self
            .distribute(blob, layout, shard_stripes(fetcher), targets)
            .await;
        metrics::counter!("jafari_erasure_rebuilt_shards_total")
            .increment(results.iter().filter(|(_, _, r)| r.is_ok()).count() as u64);
        Ok(results)
    }

    /// Copy a healthy shard from `from` to `to` as it is (moves while
    /// draining or rebalancing; cheaper than rebuilding).
    pub async fn copy_shard(
        &self,
        blob: &BlobId,
        layout: &ErasureLayout,
        shard: u16,
        from: &Holder,
        to: &Holder,
    ) -> Result<u64> {
        let geometry = erasure::geometry(layout);
        let body: ByteStream = match from {
            Holder::Local => match self.local().shards().stream(blob, shard).await? {
                Some((_, stream)) => stream,
                None => return Err(integrity(blob, format!("shard {shard} is missing here"))),
            },
            Holder::Node(node) => {
                let peers = self
                    .peers()
                    .ok_or_else(|| StorageError::internal("not in a cluster"))?;
                peers.get_shard(&node.id, &node.url, blob, shard).await?
            }
        };
        match to {
            Holder::Local => accept_shard(self, blob, shard, body).await?,
            Holder::Node(node) => {
                let peers = self
                    .peers()
                    .ok_or_else(|| StorageError::internal("not in a cluster"))?;
                peers
                    .put_shard(&node.id, &node.url, blob, shard, body, geometry.file_len())
                    .await?;
                geometry.file_len()
            }
        };
        Ok(geometry.file_len())
    }

    /// Remove one recorded shard: first the record, then the file. A dead
    /// node only loses the record; its file is swept when it returns.
    pub async fn drop_shard(&self, blob: &BlobId, shard: u16, location: &Location) -> bool {
        let Location::Node(node) = location else {
            return self
                .meta()
                .remove_shard(blob, shard, location)
                .await
                .is_ok();
        };
        if location == self.me() {
            let removed = self.meta().remove_shard(blob, shard, location).await;
            return removed.is_ok() && self.local().shards().delete(blob, shard).await.is_ok();
        }
        match (self.peers(), self.view().get(node)) {
            (Some(peers), Some(info)) if self.view().is_live(&info) => peers
                .delete_shard(node, &info.url, blob, shard)
                .await
                .is_ok(),
            _ => self
                .meta()
                .remove_shard(blob, shard, location)
                .await
                .is_ok(),
        }
    }

    /// Delete every shard of a blob (GC, failed writes). Leftovers on
    /// unreachable nodes are found by their orphan sweeps.
    pub async fn delete_shards(&self, blob: &BlobId) {
        let shards = match self.meta().blob_shards(blob).await {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(blob = %blob, error = %err, "cannot list shards to delete");
                return;
            }
        };
        let local = self.local().shards();
        for s in shards {
            let result = match &s.location {
                loc if loc == self.me() => local.delete(blob, s.shard).await,
                Location::Node(id) => match (self.peers(), self.view().get(id)) {
                    (Some(peers), Some(node)) => {
                        peers.delete_shard(id, &node.url, blob, s.shard).await
                    }
                    _ => Ok(()),
                },
                Location::Backend(_) => Ok(()),
            };
            if let Err(err) = result {
                tracing::warn!(blob = %blob, shard = s.shard, location = %s.location, error = %err,
                    "cannot delete a shard now; the orphan sweep will");
            }
        }
    }
}

type CellSender = tokio::sync::mpsc::Sender<Result<Bytes>>;

/// Encode each stripe and send shard `shards[i]`'s record to
/// `senders[i]`. A closed channel (failed upload) is skipped from then
/// on; on a source failure every upload is aborted.
async fn produce(
    blob: &BlobId,
    layout: &ErasureLayout,
    mut stripes: BoxStream<'_, Result<Vec<Bytes>>>,
    shards: Vec<u16>,
    mut senders: Vec<Option<CellSender>>,
) -> Result<()> {
    let need_parity = shards.iter().any(|s| *s >= layout.data_shards);
    let mut codec = Codec::new(layout)?;
    let mut stripe = 0u64;
    let outcome: Result<()> = async {
        while let Some(data) = stripes.next().await {
            let data = data?;
            let cells = if need_parity {
                codec.all_cells(data)?
            } else {
                data
            };
            for (shard, sender) in shards.iter().zip(senders.iter_mut()) {
                let Some(tx) = sender else { continue };
                let record = erasure::record(blob, *shard, stripe, &cells[usize::from(*shard)]);
                if tx.send(Ok(record)).await.is_err() {
                    *sender = None;
                }
            }
            stripe += 1;
        }
        Ok(())
    }
    .await;
    if let Err(err) = &outcome {
        for tx in senders.iter_mut().filter_map(Option::take) {
            let _ = tx
                .send(Err(StorageError::Unavailable(format!(
                    "shard source failed: {err}"
                ))))
                .await;
        }
    }
    outcome
}

fn holder_id(holder: &Holder) -> &str {
    match holder {
        Holder::Local => "local",
        Holder::Node(n) => &n.id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::TryStreamExt;

    fn body(bytes: &[u8], chunk: usize) -> ByteStream {
        let chunks: Vec<Result<Bytes>> = bytes
            .chunks(chunk)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        Box::pin(futures::stream::iter(chunks))
    }

    #[tokio::test]
    async fn stream_stripes_cut_any_chunking_and_check_the_length() {
        let layout = ErasureLayout {
            data_shards: 4,
            parity_shards: 2,
            cell_size: 16,
            stored_size: 150,
        };
        let bytes: Vec<u8> = (0..150u8).collect();
        let blob = BlobId::generate();
        for chunk in [1, 7, 64, 150] {
            let stripes: Vec<Vec<Bytes>> =
                stream_stripes(blob.clone(), body(&bytes, chunk), layout)
                    .try_collect()
                    .await
                    .unwrap();
            assert_eq!(stripes.len() as u64, layout.stripes());
            let joined: Vec<u8> = stripes.iter().flatten().flat_map(|c| c.to_vec()).collect();
            assert_eq!(&joined[..150], &bytes[..]);
            assert!(joined[150..].iter().all(|b| *b == 0), "zero padding");
        }
        for wrong in [149, 151, 64, 0] {
            let mut other = bytes.clone();
            other.resize(wrong, 1);
            let result: Result<Vec<Vec<Bytes>>> =
                stream_stripes(blob.clone(), body(&other, 10), layout)
                    .try_collect()
                    .await;
            assert!(result.is_err(), "{wrong} bytes accepted");
        }
    }
}
