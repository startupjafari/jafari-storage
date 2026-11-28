//! A real cluster: three nodes (each a full server with its own disk)
//! sharing one PostgreSQL database. Writes on any node, reads from every
//! node, replication across zones, failover when a node stops, and garbage
//! collection removing every copy. Runs when `JAFARI_TEST_POSTGRES_URL` is
//! set (a cluster needs PostgreSQL).

mod common;

use std::time::Duration;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use storage_cluster::residency::ResidencyIndex;
use storage_cluster::workers;
use storage_core::ports::{Location, LocationState};
use storage_server::config::Secret;

const CLUSTER_SECRET: &str = "cluster-secret-for-tests-0123456789abcdef";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn start_node(id: &str, zone: &str, shared_db: Option<Secret>) -> TestNode {
    let port = free_port();
    let id = id.to_owned();
    let zone = zone.to_owned();
    TestNode::start_with(tempfile::tempdir().unwrap(), move |c| {
        if let Some(url) = shared_db {
            c.metadata.postgres_url = Some(url);
        }
        // Every node reads secrets sealed by the others.
        c.security.master_key = Some(Secret::new("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="));
        c.cluster.enabled = true;
        c.cluster.node_id = id;
        c.cluster.zone = zone;
        c.cluster.listen = format!("127.0.0.1:{port}");
        c.cluster.advertise_url = format!("http://127.0.0.1:{port}");
        c.cluster.secret = Some(Secret::new(CLUSTER_SECRET));
        c.cluster.replicas = 2;
        c.cluster.node_timeout_secs = 2;
        // Passes run from the test, deterministically.
        c.cluster.heartbeat_secs = 3600;
        c.cluster.replication_interval_secs = 3600;
        c.cluster.verify_interval_secs = 3600;
        c.portable.migration_interval_secs = 3600;
        c.maintenance.gc_grace_period_secs = 0;
    })
    .await
}

async fn tick(nodes: &[&TestNode]) {
    for n in nodes {
        workers::heartbeat(&n.runtime().placement, "test", chrono::Utc::now())
            .await
            .unwrap();
    }
    for n in nodes {
        workers::heartbeat(&n.runtime().placement, "test", chrono::Utc::now())
            .await
            .unwrap();
    }
    for _ in 0..2 {
        for n in nodes {
            workers::replication_pass(
                &n.runtime().placement,
                &ResidencyIndex::default(),
                None,
                1000,
                u64::MAX,
            )
            .await
            .unwrap();
        }
    }
}

async fn get(node: &TestNode, key: &str) -> Vec<u8> {
    node.client
        .get_object()
        .bucket("shared")
        .key(key)
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes()
        .to_vec()
}

async fn copies(node: &TestNode, key: &str) -> Vec<String> {
    let meta = &node.runtime().metadata;
    let bucket = meta.get_bucket("shared").await.unwrap().unwrap();
    let version = meta
        .get_version(&bucket.id, key, None)
        .await
        .unwrap()
        .unwrap();
    let mut out: Vec<String> = meta
        .blob_locations(&version.segments[0].blob_id)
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

#[tokio::test]
async fn three_nodes_replicate_fail_over_and_collect() {
    if postgres_admin_url().is_none() {
        eprintln!("skipping: {POSTGRES_ENV} is not set");
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
    let a = start_node("a", "z1", None).await;
    let shared = a.runtime().config.metadata.postgres_url.clone();
    let b = start_node("b", "z2", shared.clone()).await;
    let c = start_node("c", "z3", shared).await;
    tick(&[&a, &b, &c]).await;

    a.bucket("shared").await;
    let small = payload(40_000, 1);
    let large = payload(3_000_000, 2);
    for (node, key, body) in [(&a, "small.bin", &small), (&b, "large.bin", &large)] {
        node.client
            .put_object()
            .bucket("shared")
            .key(key)
            .body(ByteStream::from(body.clone()))
            .send()
            .await
            .unwrap();
    }
    tick(&[&a, &b, &c]).await;
    assert_eq!(copies(&a, "small.bin").await.len(), 2);
    assert_eq!(copies(&a, "large.bin").await.len(), 2);
    for n in [&a, &b, &c] {
        assert_eq!(get(n, "small.bin").await, small);
        assert_eq!(get(n, "large.bin").await, large);
    }
    let cluster = json_of(
        reqwest::Client::new()
            .get(format!("{}/admin/v1/cluster", c.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(cluster["enabled"], true);
    assert_eq!(cluster["nodes"].as_array().unwrap().len(), 3);
    // Every class replicated: nothing to transcode.
    let transcoding = json_of(
        reqwest::Client::new()
            .get(format!("{}/admin/v1/cluster/transcoding", c.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(transcoding["cluster"], true);
    assert_eq!(transcoding["status"]["enabled"], true);
    assert_eq!(transcoding["status"]["paused"], false);
    assert_eq!(transcoding["policies"]["default"], "replicas");
    if let Some(last) = transcoding["status"]["last"].as_object() {
        assert_eq!(last["pending"], serde_json::json!([]));
    }
    let info = json_of(
        reqwest::get(format!("{}/jtp/v1/capabilities", b.endpoint))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(info["server"]["mode"], "cluster");

    // Stop a node that holds the large object: the others restore two copies.
    let holders = copies(&a, "large.bin").await;
    let (gone, rest): (Vec<TestNode>, Vec<TestNode>) = [a, b, c]
        .into_iter()
        .partition(|n| n.runtime().config.cluster.node_id == holders[0]);
    let gone_id = holders[0].clone();
    for n in gone {
        drop(n.stop().await);
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let live: Vec<&TestNode> = rest.iter().collect();
    tick(&live).await;
    let after = copies(live[0], "large.bin").await;
    assert_eq!(
        after.iter().filter(|id| **id != gone_id).count(),
        2,
        "{after:?}"
    );
    for n in &live {
        assert_eq!(get(n, "large.bin").await, large);
        assert_eq!(get(n, "small.bin").await, small);
    }

    // Deleting the object and collecting garbage removes every copy.
    live[0]
        .client
        .delete_object()
        .bucket("shared")
        .key("small.bin")
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    storage_server::maintenance::gc_pass(live[1].runtime())
        .await
        .unwrap();
    for n in &live {
        let files = walk(&n.dir.path().join("blobs"));
        assert_eq!(
            files,
            1,
            "only large.bin remains on {}",
            n.runtime().config.cluster.node_id
        );
    }
}

fn walk(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .map(|e| {
                    let p = e.unwrap().path();
                    if p.is_dir() { walk(&p) } else { 1 }
                })
                .sum()
        })
        .unwrap_or(0)
}

/// A GET for an object whose only copy is unreachable fails with 503 before
/// any body is sent (it used to answer 200 and then cut the body off).
#[tokio::test]
async fn get_without_a_reachable_copy_is_unavailable() {
    if postgres_admin_url().is_none() {
        eprintln!("skipping: {POSTGRES_ENV} is not set");
        return;
    }
    let a = start_node("a", "z1", None).await;
    let shared = a.runtime().config.metadata.postgres_url.clone();
    let b = start_node("b", "z2", shared).await;
    tick(&[&a, &b]).await;
    a.bucket("shared").await;
    let body = payload(3_000_000, 3);
    // Written with the default write quorum of 1: until a replication pass
    // runs, the writer holds the only copy.
    a.client
        .put_object()
        .bucket("shared")
        .key("lonely.bin")
        .body(ByteStream::from(body.clone()))
        .send()
        .await
        .unwrap();
    assert_eq!(copies(&b, "lonely.bin").await, vec!["a".to_owned()]);
    drop(a.stop().await);
    tokio::time::sleep(Duration::from_secs(3)).await;
    tick(&[&b]).await;

    let error = b
        .client
        .get_object()
        .bucket("shared")
        .key("lonely.bin")
        .send()
        .await
        .expect_err("no reachable copy");
    let status = error.raw_response().map(|r| r.status().as_u16());
    assert_eq!(status, Some(503), "{error:?}");
}
