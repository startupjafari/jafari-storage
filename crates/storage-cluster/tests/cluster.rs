//! Three nodes in one process sharing one metadata store (as a cluster
//! shares PostgreSQL), each with its own disk and internal API: placement,
//! replication, remote reads, self-healing, node failure, draining, quorum
//! writes and deletion. Runs without PostgreSQL; the end-to-end cluster
//! test with real nodes and PostgreSQL lives in the S3 suite.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use storage_auth::SecretSealer;
use storage_cache::{L1Cache, L1Config, L2Cache, L2Config};
use storage_cluster::residency::ResidencyIndex;
use storage_cluster::server::{InternalState, router};
use storage_cluster::{
    BackendRegistry, ClusterView, NodeIdentity, PeerClient, TieredBlobStore, TieredConfig, workers,
};
use storage_core::ports::{
    BlobStore, Location, LocationState, MetadataStore, NewBlob, NodeState, WriteOptions,
};
use storage_core::types::stream::once_stream;
use storage_core::types::{BlobId, Segment, TenantId};
use storage_engine::{FsBlobStore, FsBlobStoreConfig};
use storage_metadata::{SqliteConfig, SqliteMetadataStore};

const SECRET: &[u8] = b"cluster-secret-0123456789abcdefghijkl";

struct Node {
    id: String,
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

async fn node(meta: &Arc<dyn MetadataStore>, id: &str, zone: &str, quorum: usize) -> Node {
    let data = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut config = FsBlobStoreConfig::new(data.path());
    config.min_free_bytes = 0;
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
            write_quorum: quorum,
            l2_max_item_bytes: 64 * 1024,
            erasure: storage_cluster::erasure::ErasureSettings::default(),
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
        store,
        server,
        _dirs: (data, cache),
    }
}

async fn heartbeat_all(nodes: &[&Node]) {
    for n in nodes {
        workers::heartbeat(&n.store, "test", chrono::Utc::now())
            .await
            .unwrap();
    }
    for n in nodes {
        workers::heartbeat(&n.store, "test", chrono::Utc::now())
            .await
            .unwrap();
    }
}

async fn write(meta: &Arc<dyn MetadataStore>, on: &Node, body: Vec<u8>) -> Segment {
    let staged = on
        .store
        .stage(
            once_stream(Bytes::from(body)),
            WriteOptions {
                expected_size: None,
                max_size: u64::MAX,
                compute_md5: false,
                compute_sha256: false,
                checksum: None,
                compressible: false,
                storage_class: None,
            },
        )
        .await
        .unwrap();
    meta.insert_pending_blob(&NewBlob {
        id: staged.blob_id.clone(),
        tenant_id: TenantId::from_raw("ten_c"),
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

async fn holders(meta: &Arc<dyn MetadataStore>, blob: &BlobId) -> Vec<String> {
    let mut out: Vec<String> = meta
        .blob_locations(blob)
        .await
        .unwrap()
        .into_iter()
        .filter(|l| l.state == LocationState::Ok)
        .filter_map(|l| match l.location {
            Location::Node(id) => Some(id),
            Location::Backend(_) => None,
        })
        .collect();
    out.sort();
    out
}

async fn replicate(nodes: &[&Node]) {
    for _ in 0..3 {
        for n in nodes {
            workers::replication_pass(&n.store, &ResidencyIndex::default(), None, 1000, u64::MAX)
                .await
                .unwrap();
        }
    }
}

async fn read(n: &Node, segment: &Segment) -> Vec<u8> {
    let parts: Vec<Bytes> = n
        .store
        .open(segment, None, true)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    parts.concat()
}

#[tokio::test]
async fn replication_healing_failover_draining_and_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let meta: Arc<dyn MetadataStore> = Arc::new(
        SqliteMetadataStore::open(SqliteConfig::new(dir.path().join("m.db")))
            .await
            .unwrap(),
    );
    let a = node(&meta, "a", "z1", 1).await;
    let b = node(&meta, "b", "z2", 1).await;
    let c = node(&meta, "c", "z3", 1).await;
    let all = [&a, &b, &c];
    heartbeat_all(&all).await;

    let small: Vec<u8> = (0..30_000u32).map(|i| (i * 7) as u8).collect();
    let large: Vec<u8> = (0..200_000u32).map(|i| (i * 13) as u8).collect();
    let s = write(&meta, &a, small.clone()).await;
    let l = write(&meta, &a, large.clone()).await;
    assert_eq!(holders(&meta, &s.blob_id).await, vec!["a"]);

    // Replication reaches the desired copies (two, in different zones).
    replicate(&all).await;
    for seg in [&s, &l] {
        let h = holders(&meta, &seg.blob_id).await;
        assert_eq!(h.len(), 2, "{h:?}");
    }
    // Every node reads both: small through L2, large streamed by a holder.
    for n in all {
        assert_eq!(read(n, &s).await, small, "node {}", n.id);
        assert_eq!(read(n, &l).await, large, "node {}", n.id);
    }

    // Self-healing: corrupt a holder's copy; its verification replaces it.
    let victim = all
        .iter()
        .find(|n| n.store.local().layout().blob_path(&s.blob_id).exists())
        .unwrap();
    let path = victim.store.local().layout().blob_path(&s.blob_id);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[10] ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
    let report = workers::verify_pass(&victim.store, Duration::ZERO, 100)
        .await
        .unwrap();
    assert_eq!(report.healed, 1, "{report:?}");
    assert_eq!(read(victim, &s).await, small);
    assert!(
        !meta
            .get_blob(&s.blob_id)
            .await
            .unwrap()
            .unwrap()
            .health
            .is_damaged(),
        "a healed copy never marks the blob damaged"
    );

    // A holder fails: the others restore two live copies.
    let h = holders(&meta, &l.blob_id).await;
    let dead = all.iter().find(|n| n.id == h[0]).unwrap();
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
    let live: Vec<&Node> = all.iter().copied().filter(|n| n.id != dead.id).collect();
    for n in &live {
        workers::heartbeat(&n.store, "test", chrono::Utc::now())
            .await
            .unwrap();
    }
    meta.heartbeat_node(&stale).await.unwrap();
    for n in &live {
        n.store.view().set(meta.list_nodes().await.unwrap());
    }
    replicate(&live).await;
    let after = holders(&meta, &l.blob_id).await;
    let live_holders = after.iter().filter(|id| **id != dead.id).count();
    assert_eq!(live_holders, 2, "{after:?}");
    for n in &live {
        assert_eq!(read(n, &l).await, large);
    }

    // Draining moves data off a node.
    let survivor = live[0];
    let drained = live[1];
    meta.set_node_state(&drained.id, NodeState::Draining)
        .await
        .unwrap();
    // Bring the failed node back so two active nodes remain.
    let d = node(&meta, &dead.id, "z9", 1).await;
    heartbeat_all(&[survivor, drained, &d]).await;
    replicate(&[survivor, drained, &d]).await;
    for seg in [&s, &l] {
        let h = holders(&meta, &seg.blob_id).await;
        assert!(!h.contains(&drained.id), "{h:?}");
        assert_eq!(h.len(), 2, "{h:?}");
    }
    assert!(
        !drained
            .store
            .local()
            .layout()
            .blob_path(&l.blob_id)
            .exists()
    );

    // Deleting a blob removes every copy.
    survivor.store.delete(&s.blob_id).await.unwrap();
    for n in [survivor, drained, &d] {
        assert!(
            !n.store.local().layout().blob_path(&s.blob_id).exists(),
            "{}",
            n.id
        );
    }
}

#[tokio::test]
async fn quorum_writes_and_authentication() {
    let dir = tempfile::tempdir().unwrap();
    let meta: Arc<dyn MetadataStore> = Arc::new(
        SqliteMetadataStore::open(SqliteConfig::new(dir.path().join("m.db")))
            .await
            .unwrap(),
    );
    let a = node(&meta, "a", "z1", 2).await;
    let b = node(&meta, "b", "z2", 2).await;
    heartbeat_all(&[&a, &b]).await;
    let seg = write(&meta, &a, vec![5u8; 50_000]).await;
    assert_eq!(
        holders(&meta, &seg.blob_id).await,
        vec!["a", "b"],
        "acknowledged with two copies"
    );

    // Without the cluster secret the internal API refuses.
    let url = format!(
        "{}/internal/v1/blobs/{}/stored",
        b.store.config().node.url,
        seg.blob_id
    );
    let r = reqwest::get(&url).await.unwrap();
    assert_eq!(r.status(), 401);
    let forged = PeerClient::new(
        "a",
        b"wrong-secret-0123456789abcdefghijklmn",
        tls(),
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(
        forged
            .get_stored("b", &b.store.config().node.url, &seg.blob_id)
            .await
            .is_err()
    );

    // A quorum that cannot be met fails the write.
    b.server.abort();
    let mut stale = meta
        .list_nodes()
        .await
        .unwrap()
        .into_iter()
        .find(|n| n.id == "b")
        .unwrap();
    stale.heartbeat_at = chrono::Utc::now() - chrono::Duration::hours(1);
    meta.heartbeat_node(&stale).await.unwrap();
    a.store.view().set(meta.list_nodes().await.unwrap());
    let staged = a
        .store
        .local()
        .stage(
            once_stream(Bytes::from_static(b"x")),
            WriteOptions {
                expected_size: None,
                max_size: 10,
                compute_md5: false,
                compute_sha256: false,
                checksum: None,
                compressible: false,
                storage_class: None,
            },
        )
        .await
        .unwrap();
    meta.insert_pending_blob(&NewBlob {
        id: staged.blob_id.clone(),
        tenant_id: TenantId::from_raw("ten_c"),
        size: 1,
        blake3: staged.blake3.clone(),
        format: staged.format,
        key: None,
        stored_size: 1,
    })
    .await
    .unwrap();
    let err = a.store.place(&staged).await.unwrap_err();
    assert!(
        matches!(err, storage_core::errors::StorageError::Unavailable(_)),
        "{err:?}"
    );
}
