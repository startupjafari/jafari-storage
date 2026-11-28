//! Erasure coding across in-process nodes sharing one metadata store:
//! writes as `ec:4+2` shards spread over zones, reads with nodes down and
//! corrupt shards, range reads that touch only their stripes, repair after
//! node loss, self-healing of corrupt shards, draining, deletion, write
//! quorum, and the replicated default left unchanged.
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
use storage_cluster::{
    BackendRegistry, ClusterView, NodeIdentity, PeerClient, TieredBlobStore, TieredConfig, workers,
};
use storage_core::ports::{
    BlobStore, Location, LocationState, MetadataStore, NewBlob, NodeState, ReadRange, WriteOptions,
};
use storage_core::types::stream::once_stream;
use storage_core::types::{BlobFormat, BlobId, Segment, TenantId};
use storage_engine::{FsBlobStore, FsBlobStoreConfig};
use storage_metadata::{PgConfig, PgMetadataStore, SqliteConfig, SqliteMetadataStore};

const SECRET: &[u8] = b"cluster-secret-0123456789abcdefghijkl";
const CELL: u32 = 16 * 1024;
const CLASS: &str = "STANDARD_IA";

struct Node {
    id: String,
    zone: String,
    store: Arc<TieredBlobStore>,
    server: tokio::task::JoinHandle<()>,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

fn tls() -> rustls::ClientConfig {
    let _ = rustls::crypto::ring::default_provider().install_default();
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth()
}

fn settings() -> ErasureSettings {
    ErasureSettings {
        default: Policy::Replicas,
        classes: HashMap::from([(CLASS.to_owned(), Policy::Erasure { data: 4, parity: 2 })]),
        min_bytes: 64 * 1024,
        cell_size: CELL,
        write_extra: 1,
    }
}

async fn node(meta: &Arc<dyn MetadataStore>, id: &str, zone: &str) -> Node {
    let data = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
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
            erasure: settings(),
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
        _dirs: (data, cache),
    }
}

async fn heartbeat_all(nodes: &[&Node]) {
    for _ in 0..2 {
        for n in nodes {
            workers::heartbeat(&n.store, "test", chrono::Utc::now())
                .await
                .unwrap();
        }
    }
}

/// Stop a node and make the others see it as down.
async fn kill(meta: &Arc<dyn MetadataStore>, dead: &Node, live: &[&Node]) {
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

async fn write(
    meta: &Arc<dyn MetadataStore>,
    on: &Node,
    body: &[u8],
    class: Option<&str>,
    compressible: bool,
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
                compressible,
                storage_class: class.map(str::to_owned),
            },
        )
        .await
        .unwrap();
    meta.insert_pending_blob(&NewBlob {
        id: staged.blob_id.clone(),
        tenant_id: TenantId::from_raw("ten_ec"),
        size: staged.size,
        blake3: staged.blake3.clone(),
        format: staged.format,
        key: staged.key.clone(),
        stored_size: staged.stored_size,
    })
    .await
    .unwrap();
    on.store.place(&staged).await.unwrap();
    assert!(meta.activate_blob(&staged.blob_id).await.unwrap());
    meta.get_blob(&staged.blob_id)
        .await
        .unwrap()
        .unwrap()
        .segment()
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

/// Healthy shard holders: shard → nodes.
async fn shard_map(meta: &Arc<dyn MetadataStore>, blob: &BlobId) -> HashMap<u16, Vec<String>> {
    let mut out: HashMap<u16, Vec<String>> = HashMap::new();
    for s in meta.blob_shards(blob).await.unwrap() {
        if let (LocationState::Ok, Location::Node(id)) = (s.state, s.location) {
            out.entry(s.shard).or_default().push(id);
        }
    }
    out
}

fn holder_of<'a>(nodes: &'a [Node], map: &HashMap<u16, Vec<String>>, shard: u16) -> &'a Node {
    let id = &map[&shard][0];
    nodes.iter().find(|n| &n.id == id).unwrap()
}

async fn repair(nodes: &[&Node]) {
    for _ in 0..2 {
        for n in nodes {
            workers::erasure_pass(&n.store, &ResidencyIndex::default(), None, 1000, u64::MAX)
                .await
                .unwrap();
        }
    }
}

fn assert_complete(map: &HashMap<u16, Vec<String>>) {
    assert_eq!(map.len(), 6, "{map:?}");
    assert!(
        map.values().all(|h| h.len() == 1),
        "one holder each: {map:?}"
    );
    let distinct: HashSet<&String> = map.values().flatten().collect();
    assert_eq!(distinct.len(), 6, "distinct nodes: {map:?}");
}

fn sample(len: usize) -> Vec<u8> {
    // Deterministic, incompressible enough to stay raw.
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

async fn scenario(meta: Arc<dyn MetadataStore>) {
    // Eight nodes in four zones: six hold the shards of a blob, two spare.
    let mut nodes = Vec::new();
    for (i, zone) in ["z1", "z1", "z2", "z2", "z3", "z3", "z4", "z4"]
        .iter()
        .enumerate()
    {
        nodes.push(node(&meta, &format!("n{i}"), zone).await);
    }
    let all: Vec<&Node> = nodes.iter().collect();
    heartbeat_all(&all).await;
    let writer = &nodes[0];

    // Write: 5 stripes of 4 × 16 KiB, raw (incompressible).
    let body = sample(300_000);
    let seg = write(&meta, writer, &body, Some(CLASS), false).await;
    assert_eq!(seg.format, BlobFormat::Raw);
    let layout = meta.erasure_layout(&seg.blob_id).await.unwrap().unwrap();
    assert_eq!((layout.data_shards, layout.parity_shards), (4, 2));
    assert_eq!(layout.stripes(), 5);
    assert!(meta.blob_locations(&seg.blob_id).await.unwrap().is_empty());
    assert!(
        !writer
            .store
            .local()
            .layout()
            .blob_path(&seg.blob_id)
            .exists(),
        "no full copy"
    );
    let map = shard_map(&meta, &seg.blob_id).await;
    assert_complete(&map);
    let mut per_zone: HashMap<String, usize> = HashMap::new();
    for ids in map.values() {
        let n = nodes.iter().find(|n| n.id == ids[0]).unwrap();
        *per_zone.entry(n.zone.clone()).or_default() += 1;
    }
    assert!(
        storage_cluster::erasure::survives_zone_loss(&per_zone, 2),
        "{per_zone:?}"
    );

    // Every node reads it (whole and verified, and ranges).
    for n in &nodes {
        assert_eq!(read(n, &seg, None).await, body, "node {}", n.id);
    }
    for (offset, length) in [
        (0, 1),
        (100, 5000),
        (16_000, 1000),
        (65_530, 20),
        (299_990, 10),
    ] {
        let got = read(&nodes[3], &seg, Some(ReadRange { offset, length })).await;
        assert_eq!(got, &body[offset as usize..(offset + length) as usize]);
    }

    // A range touches only its stripes: a corrupt cell in stripe 0 of
    // data shard 1 goes unnoticed by a read of stripe 3...
    let s1 = holder_of(&nodes, &map, 1);
    let path = s1.store.local().shards().path(&seg.blob_id, 1);
    let mut raw = std::fs::read(&path).unwrap();
    raw[7] ^= 0xff;
    std::fs::write(&path, &raw).unwrap();
    let range = ReadRange {
        offset: 3 * 65_536 + 100,
        length: 30_000,
    };
    assert_eq!(
        read(&nodes[7], &seg, Some(range)).await,
        &body[range.offset as usize..(range.offset + range.length) as usize]
    );
    assert!(path.exists(), "stripe 0 was not read");
    // ...while a whole read detects it, reconstructs from parity and
    // reports the shard (quarantined, damaged), never serving bad bytes.
    assert_eq!(read(&nodes[7], &seg, None).await, body);
    assert!(!path.exists(), "quarantined");
    let damaged = meta
        .blob_shards(&seg.blob_id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.shard == 1)
        .unwrap();
    assert_eq!(damaged.state, LocationState::Damaged);

    // Repair rebuilds the damaged shard on a node without a shard.
    repair(&all).await;
    let map = shard_map(&meta, &seg.blob_id).await;
    assert_complete(&map);
    assert_ne!(map[&1][0], s1.id, "rebuilt elsewhere");
    assert!(
        meta.blob_shards(&seg.blob_id)
            .await
            .unwrap()
            .iter()
            .all(|s| s.state == LocationState::Ok),
        "damaged record trimmed"
    );
    assert_eq!(read(&nodes[2], &seg, None).await, body);

    // Self-healing: a holder's scrub finds a corrupt shard and rebuilds it
    // in place from the others.
    let s4 = holder_of(&nodes, &map, 4);
    let path = s4.store.local().shards().path(&seg.blob_id, 4);
    let mut raw = std::fs::read(&path).unwrap();
    let last = raw.len() - 40;
    raw[last] ^= 1;
    std::fs::write(&path, &raw).unwrap();
    let report = workers::verify_shards_pass(&s4.store, Duration::ZERO, 100)
        .await
        .unwrap();
    assert_eq!(report.healed, 1, "{report:?}");
    assert_eq!(
        s4.store
            .local()
            .shards()
            .verify(&seg.blob_id, 4, storage_cluster::erasure::geometry(&layout))
            .await
            .unwrap(),
        storage_engine::shards::ShardHealth::Healthy
    );
    assert!(
        !meta
            .get_blob(&seg.blob_id)
            .await
            .unwrap()
            .unwrap()
            .health
            .is_damaged()
    );

    // A compressed (framed) blob: EC works on the stored bytes; ranges
    // decode only the blocks they need.
    let text: Vec<u8> = (0..60_000u32)
        .flat_map(|i| format!("{i:08} {} jafari\n", i.wrapping_mul(2_654_435_761)).into_bytes())
        .collect();
    let framed = write(&meta, &nodes[5], &text, Some(CLASS), true).await;
    assert_eq!(framed.format, BlobFormat::Framed);
    let flayout = meta.erasure_layout(&framed.blob_id).await.unwrap().unwrap();
    assert!(flayout.stored_size < text.len() as u64);
    assert_eq!(read(&nodes[1], &framed, None).await, text);
    let r = ReadRange {
        offset: 500_000,
        length: 77_777,
    };
    assert_eq!(
        read(&nodes[6], &framed, Some(r)).await,
        &text[500_000..577_777]
    );

    // M = 2 shard holders fail: reads reconstruct.
    let map = shard_map(&meta, &seg.blob_id).await;
    let dead: Vec<&Node> = vec![holder_of(&nodes, &map, 0), holder_of(&nodes, &map, 2)];
    let dead_ids: Vec<String> = dead.iter().map(|n| n.id.clone()).collect();
    let live: Vec<&Node> = nodes.iter().filter(|n| !dead_ids.contains(&n.id)).collect();
    for d in &dead {
        kill(&meta, d, &live).await;
    }
    for n in &live {
        assert_eq!(
            read(n, &seg, None).await,
            body,
            "node {} reads degraded",
            n.id
        );
    }
    let r = ReadRange {
        offset: 70_000,
        length: 100_000,
    };
    assert_eq!(read(live[0], &seg, Some(r)).await, &body[70_000..170_000]);

    // Healing after node loss: the lost shards are rebuilt on the spare
    // nodes; the dead nodes' records go.
    repair(&live).await;
    let map = shard_map(&meta, &seg.blob_id).await;
    assert_complete(&map);
    assert!(
        map.values().flatten().all(|id| !dead_ids.contains(id)),
        "{map:?}"
    );
    assert!(
        meta.blob_shards(&seg.blob_id)
            .await
            .unwrap()
            .iter()
            .all(|s| !dead_ids.contains(&match &s.location {
                Location::Node(id) => id.clone(),
                Location::Backend(id) => id.clone(),
            })),
        "dead records trimmed"
    );
    for n in &live {
        assert_eq!(read(n, &seg, None).await, body);
    }

    // Draining: a returning node gives room, then a shard holder drains
    // and its shard moves there as it is.
    let back = node(&meta, &dead_ids[0], "z9").await;
    let mut live = live;
    live.push(&back);
    heartbeat_all(&live).await;
    let map = shard_map(&meta, &seg.blob_id).await;
    let drained = holder_of(&nodes, &map, 3);
    meta.set_node_state(&drained.id, NodeState::Draining)
        .await
        .unwrap();
    heartbeat_all(&live).await;
    repair(&live).await;
    let map = shard_map(&meta, &seg.blob_id).await;
    assert_complete(&map);
    assert!(
        map.values().flatten().all(|id| id != &drained.id),
        "{map:?}"
    );
    assert_eq!(map[&3][0], back.id, "moved to the only free node");
    assert!(
        !drained
            .store
            .local()
            .shards()
            .path(&seg.blob_id, 3)
            .exists()
    );
    assert_eq!(read(&back, &seg, None).await, body);
    meta.set_node_state(&drained.id, NodeState::Active)
        .await
        .unwrap();
    heartbeat_all(&live).await;

    // The replicated default is unchanged: other classes and small blobs
    // are full copies.
    let plain = write(&meta, writer, &sample(200_000), None, false).await;
    let small = write(&meta, writer, &sample(10_000), Some(CLASS), false).await;
    for s in [&plain, &small] {
        assert!(meta.erasure_layout(&s.blob_id).await.unwrap().is_none());
        assert_eq!(meta.blob_locations(&s.blob_id).await.unwrap().len(), 1);
    }

    // Orphan sweeps understand shards: a stray shard of a deleted blob
    // goes, recorded shards stay.
    let ghost = BlobId::generate();
    // On a live node: the writer may be one of the nodes killed above.
    let ghost_path = live[0].store.local().shards().path(&ghost, 0);
    std::fs::create_dir_all(ghost_path.parent().unwrap()).unwrap();
    std::fs::write(&ghost_path, b"stray").unwrap();
    for n in &live {
        workers::local_orphan_pass(&n.store, Duration::ZERO)
            .await
            .unwrap();
    }
    assert!(!ghost_path.exists());
    assert_complete(&shard_map(&meta, &seg.blob_id).await);

    // Deleting the blob removes every shard on every node.
    live[0].store.delete(&seg.blob_id).await.unwrap();
    for n in &live {
        for shard in 0..6 {
            assert!(
                !n.store.local().shards().path(&seg.blob_id, shard).exists(),
                "{} still has shard {shard}",
                n.id
            );
        }
    }
}

/// Write quorum: `K + 1` shards must land; fewer nodes fail the write, a
/// degraded write is completed by repair once nodes join.
async fn quorum_scenario(meta: Arc<dyn MetadataStore>) {
    let mut nodes = Vec::new();
    for i in 0..4 {
        nodes.push(node(&meta, &format!("q{i}"), &format!("z{i}")).await);
    }
    heartbeat_all(&nodes.iter().collect::<Vec<_>>()).await;
    let body = sample(200_000);
    let staged = nodes[0]
        .store
        .stage(
            once_stream(Bytes::from(body.clone())),
            WriteOptions {
                expected_size: None,
                max_size: u64::MAX,
                compute_md5: false,
                compute_sha256: false,
                checksum: None,
                compressible: false,
                storage_class: Some(CLASS.into()),
            },
        )
        .await
        .unwrap();
    meta.insert_pending_blob(&NewBlob {
        id: staged.blob_id.clone(),
        tenant_id: TenantId::from_raw("ten_ec"),
        size: staged.size,
        blake3: staged.blake3.clone(),
        format: staged.format,
        key: None,
        stored_size: staged.stored_size,
    })
    .await
    .unwrap();
    let err = nodes[0].store.place(&staged).await.unwrap_err();
    assert!(
        matches!(err, storage_core::errors::StorageError::Unavailable(_)),
        "{err:?}"
    );
    nodes[0]
        .store
        .discard_staged(&staged.blob_id)
        .await
        .unwrap();

    // Five nodes: quorum (5) met, one shard short.
    nodes.push(node(&meta, "q4", "z4").await);
    heartbeat_all(&nodes.iter().collect::<Vec<_>>()).await;
    let seg = write(&meta, &nodes[0], &body, Some(CLASS), false).await;
    assert_eq!(shard_map(&meta, &seg.blob_id).await.len(), 5);
    assert_eq!(read(&nodes[4], &seg, None).await, body);

    // A sixth node joins: repair adds the missing shard.
    nodes.push(node(&meta, "q5", "z5").await);
    let all: Vec<&Node> = nodes.iter().collect();
    heartbeat_all(&all).await;
    repair(&all).await;
    assert_complete(&shard_map(&meta, &seg.blob_id).await);
    assert_eq!(read(&nodes[5], &seg, None).await, body);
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
        "jafari_ec_{}_{}",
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn erasure_coding_on_sqlite() {
    let (meta, _dir) = sqlite().await;
    scenario(meta).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn erasure_write_quorum_on_sqlite() {
    let (meta, _dir) = sqlite().await;
    quorum_scenario(meta).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn erasure_coding_on_postgres() {
    let Some((meta, admin, name)) = postgres().await else {
        eprintln!("skipping: JAFARI_TEST_POSTGRES_URL is not set");
        return;
    };
    scenario(meta).await;
    drop_postgres(&admin, &name).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn erasure_write_quorum_on_postgres() {
    let Some((meta, admin, name)) = postgres().await else {
        eprintln!("skipping: JAFARI_TEST_POSTGRES_URL is not set");
        return;
    };
    quorum_scenario(meta).await;
    drop_postgres(&admin, &name).await;
}
