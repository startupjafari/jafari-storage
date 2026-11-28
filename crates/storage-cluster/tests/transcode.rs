//! Transcoding existing blobs when a storage class's durability policy
//! changes, across in-process nodes sharing one metadata store:
//! replicas → `ec:4+2` and back, `ec:4+2` → `ec:6+3`, reads (whole and
//! ranges) at every stage, a shard target failing mid-step, a crash
//! between writing the new layout and the switch (both layouts kept, the
//! orphan sweep and a restart leave them alone, the next pass finishes),
//! a node dying mid-transcode, blobs shared by two classes, small blobs
//! and the replicated default left untouched, and the paused dry run.
//!
//! Runs on SQLite, and again on PostgreSQL when `JAFARI_TEST_POSTGRES_URL`
//! is set (a fresh database per test).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use storage_auth::SecretSealer;
use storage_cache::{L1Cache, L1Config, L2Cache, L2Config};
use storage_cluster::erasure::{ErasureSettings, Policy};
use storage_cluster::residency::ResidencyIndex;
use storage_cluster::server::{InternalState, router};
use storage_cluster::transcode::{
    PendingLayouts, TranscodeOptions, TranscodeReport, transcode_pass,
};
use storage_cluster::{
    BackendRegistry, ClusterView, NodeIdentity, PeerClient, TieredBlobStore, TieredConfig, workers,
};
use storage_core::ports::{
    BlobStore, CommitVersion, DeleteObjectRequest, Location, LocationState, MetadataStore, NewBlob,
    ReadRange, SegmentSource, WriteOptions, WritePrecondition,
};
use storage_core::types::stream::once_stream;
use storage_core::types::{
    BlobId, Bucket, BucketId, ObjectAttributes, Segment, TenantId, UserId, VersioningState,
};
use storage_engine::{FsBlobStore, FsBlobStoreConfig};
use storage_metadata::{PgConfig, PgMetadataStore, SqliteConfig, SqliteMetadataStore};

const SECRET: &[u8] = b"cluster-secret-0123456789abcdefghijkl";
const CELL: u32 = 16 * 1024;
const CLASS: &str = "STANDARD_IA";
const COLD: &str = "GLACIER_IR";

struct Node {
    id: String,
    zone: String,
    store: Arc<TieredBlobStore>,
    server: tokio::task::JoinHandle<()>,
    data: tempfile::TempDir,
    cache: tempfile::TempDir,
}

fn tls() -> rustls::ClientConfig {
    let _ = rustls::crypto::ring::default_provider().install_default();
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth()
}

fn settings(classes: &[(&str, Policy)]) -> ErasureSettings {
    ErasureSettings {
        default: Policy::Replicas,
        classes: classes.iter().map(|(c, p)| ((*c).to_owned(), *p)).collect(),
        min_bytes: 64 * 1024,
        cell_size: CELL,
        write_extra: 1,
    }
}

fn ec(data: u16, parity: u16) -> Policy {
    Policy::Erasure { data, parity }
}

async fn start(
    meta: &Arc<dyn MetadataStore>,
    id: &str,
    zone: &str,
    (data, cache): (tempfile::TempDir, tempfile::TempDir),
    erasure: ErasureSettings,
) -> Node {
    let mut config = FsBlobStoreConfig::new(data.path());
    config.min_free_bytes = 0;
    config.block_size = 8 * 1024;
    config.compression = Some(storage_engine::framed::Compression {
        level: 3,
        min_ratio: 0.9,
    });
    let local = Arc::new(FsBlobStore::open(config).await.unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let store = Arc::new(TieredBlobStore::new(
        local,
        meta.clone(),
        TieredConfig {
            node: NodeIdentity {
                id: id.into(),
                url,
                zone: zone.into(),
                jurisdiction: "kz".into(),
                weight: 100,
            },
            cluster: true,
            replicas: 2,
            write_quorum: 1,
            l2_max_item_bytes: 64 * 1024,
            erasure,
        },
        ClusterView::new(Duration::from_secs(30)),
        Some(PeerClient::new(id, SECRET, tls(), Duration::from_secs(10)).unwrap()),
        Arc::new(BackendRegistry::new(
            meta.clone(),
            Arc::new(SecretSealer::new(&[7; 32])),
        )),
        Arc::new(L1Cache::new(L1Config {
            capacity_bytes: 0,
            ..L1Config::default()
        })),
        L2Cache::open(L2Config {
            dir: cache.path().to_path_buf(),
            capacity_bytes: 1 << 30,
        })
        .await
        .unwrap(),
    ));
    let app = router(InternalState {
        store: store.clone(),
        secret: Arc::new(SECRET.to_vec()),
    });
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Node {
        id: id.into(),
        zone: zone.into(),
        store,
        server,
        data,
        cache,
    }
}

async fn cluster(
    meta: &Arc<dyn MetadataStore>,
    zones: &[&str],
    erasure: &ErasureSettings,
) -> Vec<Node> {
    let mut nodes = Vec::new();
    for (i, zone) in zones.iter().enumerate() {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        nodes.push(start(meta, &format!("n{i}"), zone, dirs, erasure.clone()).await);
    }
    heartbeat_all(&nodes).await;
    nodes
}

async fn heartbeat_all(nodes: &[Node]) {
    for _ in 0..2 {
        for n in nodes {
            workers::heartbeat(&n.store, "test", chrono::Utc::now())
                .await
                .unwrap();
        }
    }
}

/// A configuration change: every node restarts (same disks, new
/// durability settings) and cleans its staging area like start-up does.
async fn restart(
    meta: &Arc<dyn MetadataStore>,
    nodes: Vec<Node>,
    erasure: &ErasureSettings,
) -> Vec<Node> {
    let mut out = Vec::new();
    for n in nodes {
        n.server.abort();
        let _ = n.server.await;
        let node = start(meta, &n.id, &n.zone, (n.data, n.cache), erasure.clone()).await;
        node.store.recover_staging().await.unwrap();
        out.push(node);
    }
    heartbeat_all(&out).await;
    out
}

/// Stop a node and make the others see it as down.
async fn kill(meta: &Arc<dyn MetadataStore>, dead: &Node, live: &[Node]) {
    dead.server.abort();
    let mut stale = meta
        .list_nodes()
        .await
        .unwrap()
        .into_iter()
        .find(|n| n.id == dead.id)
        .unwrap();
    stale.heartbeat_at = chrono::Utc::now() - chrono::Duration::hours(1);
    meta.heartbeat_node(&stale).await.unwrap();
    for n in live {
        n.store.view().set(meta.list_nodes().await.unwrap());
    }
}

async fn bucket(meta: &Arc<dyn MetadataStore>) -> Bucket {
    let tenant = TenantId::from_raw("ten_tc");
    let user = UserId::from_raw("usr_tc");
    meta.ensure_tenant(&tenant, "tc").await.unwrap();
    meta.ensure_user(&user, &tenant, "tc").await.unwrap();
    let bucket = Bucket {
        id: BucketId::generate(),
        tenant_id: tenant,
        owner_id: user,
        name: "tc".into(),
        region: "us-east-1".into(),
        versioning: VersioningState::Unversioned,
        created_at: chrono::Utc::now(),
    };
    meta.insert_bucket(&bucket).await.unwrap();
    bucket
}

fn commit(
    bucket: &Bucket,
    key: &str,
    class: Option<&str>,
    segment: SegmentSource,
) -> CommitVersion {
    CommitVersion {
        tenant_id: bucket.tenant_id.clone(),
        bucket_id: bucket.id.clone(),
        bucket_name: bucket.name.clone(),
        key: key.into(),
        size: 0,
        etag: "etag".into(),
        content_hash: None,
        checksum: None,
        attributes: ObjectAttributes {
            storage_class: class.map(str::to_owned),
            ..ObjectAttributes::default()
        },
        tags: Vec::new(),
        segments: vec![segment],
        parts_count: None,
        precondition: WritePrecondition::default(),
        completes_upload: None,
        tier_move: false,
    }
}

/// PutObject as the core does it: stage, record pending, place in the
/// class's layout, commit the version.
async fn put(
    meta: &Arc<dyn MetadataStore>,
    on: &Node,
    bucket: &Bucket,
    key: &str,
    body: &[u8],
    class: Option<&str>,
) -> Segment {
    let staged = on
        .store
        .stage(
            once_stream(Bytes::copy_from_slice(body)),
            WriteOptions {
                expected_size: None,
                max_size: u64::MAX,
                compute_md5: false,
                compute_sha256: false,
                checksum: None,
                compressible: false,
                storage_class: class.map(str::to_owned),
            },
        )
        .await
        .unwrap();
    meta.insert_pending_blob(&NewBlob {
        id: staged.blob_id.clone(),
        tenant_id: bucket.tenant_id.clone(),
        size: staged.size,
        blake3: staged.blake3.clone(),
        format: staged.format,
        key: staged.key.clone(),
        stored_size: staged.stored_size,
    })
    .await
    .unwrap();
    on.store.place(&staged).await.unwrap();
    meta.commit_version(commit(
        bucket,
        key,
        class,
        SegmentSource::Pending(staged.blob_id.clone()),
    ))
    .await
    .unwrap();
    meta.get_blob(&staged.blob_id)
        .await
        .unwrap()
        .unwrap()
        .segment()
}

/// Another version using the same blob (deduplication, CopyObject).
async fn share(
    meta: &Arc<dyn MetadataStore>,
    bucket: &Bucket,
    key: &str,
    blob: &BlobId,
    class: &str,
) {
    meta.commit_version(commit(
        bucket,
        key,
        Some(class),
        SegmentSource::Existing(blob.clone()),
    ))
    .await
    .unwrap();
}

async fn delete(meta: &Arc<dyn MetadataStore>, bucket: &Bucket, key: &str) {
    meta.delete_object(DeleteObjectRequest {
        tenant_id: bucket.tenant_id.clone(),
        bucket_id: bucket.id.clone(),
        bucket_name: bucket.name.clone(),
        key: key.into(),
        version_id: None,
        precondition: Default::default(),
    })
    .await
    .unwrap();
}

async fn read(n: &Node, segment: &Segment, range: Option<ReadRange>) -> Vec<u8> {
    let parts: Vec<Bytes> = n
        .store
        .open(segment, range, range.is_none())
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    parts.concat()
}

/// Whole (verified) reads on every node, and ranges across stripes.
async fn reads_ok(nodes: &[Node], segment: &Segment, body: &[u8]) {
    for n in nodes {
        assert_eq!(read(n, segment, None).await, body, "node {}", n.id);
    }
    let len = body.len() as u64;
    let mut ranges = vec![(0, 1), (100, 5000), (len / 3, len / 4), (len - 10, 10)];
    if len > 65_550 {
        ranges.push((65_530, 20)); // across a stripe boundary
    }
    for (offset, length) in ranges {
        let range = ReadRange { offset, length };
        let got = read(&nodes[nodes.len() - 1], segment, Some(range)).await;
        assert_eq!(got, &body[offset as usize..(offset + length) as usize]);
    }
}

fn sample(len: usize, seed: u64) -> Vec<u8> {
    // Deterministic, incompressible enough to stay raw.
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15 ^ seed;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// What is recorded for a blob: (K, M) of its layout, nodes with a
/// healthy copy, shard → nodes with a healthy shard.
async fn recorded(
    meta: &Arc<dyn MetadataStore>,
    blob: &BlobId,
) -> (Option<(u16, u16)>, Vec<String>, HashMap<u16, Vec<String>>) {
    let layout = meta
        .erasure_layout(blob)
        .await
        .unwrap()
        .map(|l| (l.data_shards, l.parity_shards));
    let mut copies: Vec<String> = meta
        .blob_locations(blob)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|l| match (l.state, l.location) {
            (LocationState::Ok, Location::Node(id)) => Some(id),
            _ => None,
        })
        .collect();
    copies.sort();
    let mut shards: HashMap<u16, Vec<String>> = HashMap::new();
    for s in meta.blob_shards(blob).await.unwrap() {
        if let (LocationState::Ok, Location::Node(id)) = (s.state, s.location) {
            shards.entry(s.shard).or_default().push(id);
        }
    }
    (layout, copies, shards)
}

/// Every shard once, on distinct nodes.
fn assert_complete(shards: &HashMap<u16, Vec<String>>, total: usize) {
    assert_eq!(shards.len(), total, "{shards:?}");
    assert!(shards.values().all(|h| h.len() == 1), "{shards:?}");
    let distinct: HashSet<&String> = shards.values().flatten().collect();
    assert_eq!(distinct.len(), total, "distinct nodes: {shards:?}");
}

/// Files on the nodes' disks: (nodes with a full copy, shard files).
async fn files(nodes: &[Node], blob: &BlobId) -> (usize, usize) {
    let mut copies = 0;
    let mut shards = 0;
    for n in nodes {
        if n.store.local().layout().blob_path(blob).exists() {
            copies += 1;
        }
        shards += n
            .store
            .local()
            .shards()
            .list()
            .await
            .unwrap()
            .iter()
            .filter(|(id, ..)| id == blob)
            .count();
    }
    (copies, shards)
}

fn options() -> TranscodeOptions {
    TranscodeOptions {
        limit: 1000,
        max_bytes: u64::MAX,
        paused: false,
        stop_before_switch: false,
    }
}

/// One pass on every node; the reports summed (`pending` is the first
/// node's count: every node counts every blob).
async fn run(nodes: &[Node], options: &TranscodeOptions) -> TranscodeReport {
    let mut sum = TranscodeReport::default();
    for (i, n) in nodes.iter().enumerate() {
        let r = transcode_pass(&n.store, &ResidencyIndex::default(), None, options)
            .await
            .unwrap();
        assert!(r.next.is_none());
        if i == 0 {
            sum.pending = r.pending;
        }
        sum.checked += r.checked;
        sum.coordinated += r.coordinated;
        sum.to_shards += r.to_shards;
        sum.to_copies += r.to_copies;
        sum.interrupted += r.interrupted;
        sum.bytes += r.bytes;
        sum.blocked += r.blocked;
        sum.errors += r.errors;
    }
    sum
}

/// Passes until no blob is pending.
async fn settle(nodes: &[Node]) {
    for _ in 0..6 {
        let r = run(nodes, &options()).await;
        assert_eq!(r.errors, 0, "{r:?}");
        if r.pending == 0 {
            return;
        }
    }
    panic!("transcoding did not settle");
}

async fn replicate(nodes: &[Node]) {
    for _ in 0..2 {
        for n in nodes {
            workers::replication_pass(&n.store, &ResidencyIndex::default(), None, 1000, u64::MAX)
                .await
                .unwrap();
        }
    }
}

async fn repair(nodes: &[Node]) {
    for n in nodes {
        workers::erasure_pass(&n.store, &ResidencyIndex::default(), None, 1000, u64::MAX)
            .await
            .unwrap();
    }
}

const ZONES8: [&str; 8] = ["z1", "z1", "z2", "z2", "z3", "z3", "z4", "z4"];

/// Replicas → ec:4+2 → replicas, through a failing shard target, a crash
/// before the switch and a restart.
async fn replicas_to_shards_and_back(meta: Arc<dyn MetadataStore>) {
    let replicated = settings(&[]);
    let coded = settings(&[(CLASS, ec(4, 2))]);
    let mut nodes = cluster(&meta, &ZONES8, &replicated).await;
    let b = bucket(&meta).await;
    let body = sample(300_000, 1);
    let big = put(&meta, &nodes[0], &b, "big", &body, Some(CLASS)).await;
    let small_body = sample(10_000, 2);
    let small = put(&meta, &nodes[0], &b, "small", &small_body, Some(CLASS)).await;
    let std_body = sample(200_000, 3);
    let std = put(&meta, &nodes[1], &b, "std", &std_body, None).await;
    replicate(&nodes).await;
    for seg in [&big, &small, &std] {
        let (layout, copies, _) = recorded(&meta, &seg.blob_id).await;
        assert_eq!((layout, copies.len()), (None, 2));
    }

    // The replicated default leaves everything as it is.
    let r = run(&nodes, &options()).await;
    assert_eq!((r.pending, r.bytes, r.errors), (0, 0, 0), "{r:?}");

    // STANDARD_IA becomes ec:4+2 (a restart with the new configuration).
    nodes = restart(&meta, nodes, &coded).await;

    // Paused: a dry run that only counts.
    let r = run(
        &nodes,
        &TranscodeOptions {
            paused: true,
            ..options()
        },
    )
    .await;
    assert_eq!((r.pending, r.bytes, r.to_shards), (1, 0, 0), "{r:?}");
    let status = nodes[0].store.transcoding().snapshot();
    assert!(status.paused);
    let last = status.last.unwrap();
    assert_eq!(last.scanned, 3);
    assert_eq!(
        last.pending,
        [PendingLayouts {
            from: "replicas".into(),
            to: "ec:4+2".into(),
            blobs: 1,
            bytes: 300_000,
        }]
    );
    assert_eq!(recorded(&meta, &big.blob_id).await.0, None);

    // A shard target dies unnoticed: the step fails, the copies stay and
    // the shards that landed are kept for the next attempt.
    let (_, copies, _) = recorded(&meta, &big.blob_id).await;
    let pool: Vec<storage_cluster::placement::Candidate> = nodes
        .iter()
        .map(|n| storage_cluster::placement::Candidate {
            id: &n.id,
            zone: &n.zone,
            weight: 100,
        })
        .collect();
    let targets = storage_cluster::erasure::shard_nodes(&big.blob_id, &pool, 6);
    let victim = targets
        .iter()
        .find(|t| !copies.contains(t))
        .unwrap()
        .clone();
    let at = nodes.iter().position(|n| n.id == victim).unwrap();
    nodes[at].server.abort();
    let r = run(&nodes, &options()).await;
    assert_eq!((r.errors, r.to_shards), (1, 0), "{r:?}");
    let (layout, copies, shards) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len(), shards.len()), (Some((4, 2)), 2, 5));
    let dead = nodes.remove(at);
    kill(&meta, &dead, &nodes).await;
    reads_ok(&nodes, &big, &body).await;
    // Repair leaves a blob mid-transcode to the transcoder.
    repair(&nodes).await;
    assert_eq!(recorded(&meta, &big.blob_id).await.2.len(), 5);

    // A crash between the new layout and the switch: both layouts.
    let r = run(
        &nodes,
        &TranscodeOptions {
            stop_before_switch: true,
            ..options()
        },
    )
    .await;
    assert_eq!((r.interrupted, r.errors), (1, 0), "{r:?}");
    let (layout, copies, shards) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len()), (Some((4, 2)), 2));
    assert_complete(&shards, 6);
    assert!(!shards.values().flatten().any(|id| *id == victim));
    reads_ok(&nodes, &big, &body).await;
    // Restart and an orphan sweep: everything is recorded, nothing goes.
    nodes = restart(&meta, nodes, &coded).await;
    for n in &nodes {
        let swept = workers::local_orphan_pass(&n.store, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(swept.removed, 0, "node {}", n.id);
    }
    assert_eq!(files(&nodes, &big.blob_id).await, (2, 6));

    // The next pass finishes: shards only, copies gone from the disks.
    settle(&nodes).await;
    let (layout, copies, shards) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len()), (Some((4, 2)), 0));
    assert_complete(&shards, 6);
    assert_eq!(files(&nodes, &big.blob_id).await, (0, 6));
    reads_ok(&nodes, &big, &body).await;
    // Small blobs and other classes keep their copies.
    for seg in [&small, &std] {
        let (layout, copies, _) = recorded(&meta, &seg.blob_id).await;
        assert_eq!((layout, copies.len()), (None, 2));
    }
    reads_ok(&nodes, &small, &small_body).await;
    let status = nodes[0].store.transcoding().snapshot();
    assert!(!status.paused);
    assert!(status.last.unwrap().pending.is_empty());

    // And back to replicas.
    nodes = restart(&meta, nodes, &replicated).await;
    // Crash after the copies are made, before the switch.
    let r = run(
        &nodes,
        &TranscodeOptions {
            stop_before_switch: true,
            ..options()
        },
    )
    .await;
    assert_eq!(r.interrupted, 1, "{r:?}");
    let (layout, copies, shards) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len()), (Some((4, 2)), 2));
    assert_complete(&shards, 6);
    reads_ok(&nodes, &big, &body).await;
    settle(&nodes).await;
    let (layout, copies, shards) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len(), shards.len()), (None, 2, 0));
    assert_eq!(files(&nodes, &big.blob_id).await, (2, 0));
    reads_ok(&nodes, &big, &body).await;
    let r = run(&nodes, &options()).await;
    assert_eq!((r.pending, r.bytes), (0, 0));
}

/// ec:4+2 → ec:6+3 (through copies) with a node dying in between.
async fn shards_to_other_shards(meta: Arc<dyn MetadataStore>) {
    let zones = ["z1", "z1", "z2", "z2", "z3", "z3", "z4", "z4", "z5", "z5"];
    let mut nodes = cluster(&meta, &zones, &settings(&[(CLASS, ec(4, 2))])).await;
    let b = bucket(&meta).await;
    let body = sample(500_000, 4);
    let big = put(&meta, &nodes[0], &b, "big", &body, Some(CLASS)).await;
    let (layout, copies, shards) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len()), (Some((4, 2)), 0));
    assert_complete(&shards, 6);

    let wider = settings(&[(CLASS, ec(6, 3))]);
    nodes = restart(&meta, nodes, &wider).await;
    // First half, interrupted: copies next to the old shards.
    let r = run(
        &nodes,
        &TranscodeOptions {
            stop_before_switch: true,
            ..options()
        },
    )
    .await;
    assert_eq!(r.interrupted, 1, "{r:?}");
    let (layout, copies, _) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len()), (Some((4, 2)), 2));
    reads_ok(&nodes, &big, &body).await;

    // A node holding a copy dies; nine are left, exactly K'+M'.
    let at = nodes.iter().position(|n| n.id == copies[0]).unwrap();
    let dead = nodes.remove(at);
    kill(&meta, &dead, &nodes).await;
    reads_ok(&nodes, &big, &body).await;

    settle(&nodes).await;
    let (layout, copies, shards) = recorded(&meta, &big.blob_id).await;
    assert_eq!((layout, copies.len()), (Some((6, 3)), 0));
    assert_complete(&shards, 9);
    let live: HashSet<&String> = nodes.iter().map(|n| &n.id).collect();
    assert!(shards.values().flatten().all(|id| live.contains(id)));
    assert_eq!(files(&nodes, &big.blob_id).await, (0, 9));
    reads_ok(&nodes, &big, &body).await;
    let layout = meta.erasure_layout(&big.blob_id).await.unwrap().unwrap();
    assert_eq!(layout.stored_size, big.size);
}

/// One blob, several classes: the most durable policy wins, and follows
/// the versions using it.
async fn shared_blobs(meta: Arc<dyn MetadataStore>) {
    let nodes = cluster(
        &meta,
        &ZONES8,
        &settings(&[(CLASS, ec(4, 2)), (COLD, ec(2, 1))]),
    )
    .await;
    let b = bucket(&meta).await;
    // STANDARD (2 replicas) shared with STANDARD_IA (ec:4+2).
    let body = sample(300_000, 5);
    let blob = put(&meta, &nodes[0], &b, "a", &body, None).await;
    replicate(&nodes).await;
    share(&meta, &b, "a-ia", &blob.blob_id, CLASS).await;
    // GLACIER_IR (ec:2+1, written coded) shared with STANDARD_IA.
    let cold_body = sample(200_000, 6);
    let cold = put(&meta, &nodes[1], &b, "c", &cold_body, Some(COLD)).await;
    assert_eq!(recorded(&meta, &cold.blob_id).await.0, Some((2, 1)));
    share(&meta, &b, "c-ia", &cold.blob_id, CLASS).await;

    // Survives two losses either way: ec:4+2 for both.
    settle(&nodes).await;
    for (seg, body) in [(&blob, &body), (&cold, &cold_body)] {
        let (layout, copies, shards) = recorded(&meta, &seg.blob_id).await;
        assert_eq!((layout, copies.len()), (Some((4, 2)), 0));
        assert_complete(&shards, 6);
        reads_ok(&nodes, seg, body).await;
    }

    // The coded user goes: each blob follows the classes left.
    delete(&meta, &b, "a-ia").await;
    delete(&meta, &b, "c-ia").await;
    settle(&nodes).await;
    let (layout, copies, _) = recorded(&meta, &blob.blob_id).await;
    assert_eq!((layout, copies.len()), (None, 2));
    let (layout, copies, shards) = recorded(&meta, &cold.blob_id).await;
    assert_eq!((layout, copies.len()), (Some((2, 1)), 0));
    assert_complete(&shards, 3);
    reads_ok(&nodes, &blob, &body).await;
    reads_ok(&nodes, &cold, &cold_body).await;
}

async fn sqlite() -> (Arc<dyn MetadataStore>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let meta: Arc<dyn MetadataStore> = Arc::new(
        SqliteMetadataStore::open(SqliteConfig::new(dir.path().join("m.db")))
            .await
            .unwrap(),
    );
    (meta, dir)
}

/// A fresh PostgreSQL database (dropped by [`drop_postgres`]).
async fn postgres() -> Option<(Arc<dyn MetadataStore>, String, String)> {
    use sqlx::Connection;
    let admin = std::env::var("JAFARI_TEST_POSTGRES_URL")
        .ok()
        .filter(|u| !u.is_empty())?;
    let name = format!(
        "jafari_tc_{}_{}",
        std::process::id(),
        BlobId::generate().as_str()
    );
    let mut conn = sqlx::PgConnection::connect(&admin).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut conn)
        .await
        .unwrap();
    let base = admin.rsplit_once('/').map_or(admin.as_str(), |(b, _)| b);
    let url = format!("{base}/{name}");
    let meta: Arc<dyn MetadataStore> =
        Arc::new(PgMetadataStore::open(PgConfig::new(url)).await.unwrap());
    Some((meta, admin, name))
}

async fn drop_postgres(admin: &str, name: &str) {
    use sqlx::Connection;
    let mut conn = sqlx::PgConnection::connect(admin).await.unwrap();
    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
    )))
    .execute(&mut conn)
    .await;
}

macro_rules! on_both {
    ($($scenario:ident => $sqlite:ident, $postgres:ident;)*) => {$(
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $sqlite() {
            let (meta, _dir) = sqlite().await;
            $scenario(meta).await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $postgres() {
            let Some((meta, admin, name)) = postgres().await else {
                eprintln!("skipping: JAFARI_TEST_POSTGRES_URL is not set");
                return;
            };
            $scenario(meta).await;
            drop_postgres(&admin, &name).await;
        }
    )*};
}

on_both! {
    replicas_to_shards_and_back => replicas_to_shards_and_back_on_sqlite,
        replicas_to_shards_and_back_on_postgres;
    shards_to_other_shards => shards_to_other_shards_on_sqlite,
        shards_to_other_shards_on_postgres;
    shared_blobs => shared_blobs_on_sqlite, shared_blobs_on_postgres;
}
