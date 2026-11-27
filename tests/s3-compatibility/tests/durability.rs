//! Durability, recovery and operations: restarts, crash leftovers, garbage
//! collection, corruption detection, concurrency, control plane.

mod common;

use std::path::Path;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use storage_core::ports::{MetadataStore, NewBlob};
use storage_core::types::BlobId;
use storage_server::maintenance;

fn blob_files(data_dir: &Path) -> Vec<std::path::PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&data_dir.join("blobs"), &mut out);
    out
}

async fn put(node: &TestNode, bucket: &str, key: &str, data: Vec<u8>) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from(data))
        .send()
        .await
        .expect("put");
}

#[tokio::test]
async fn restart_preserves_data_and_rolls_back_interrupted_writes() {
    let node = TestNode::start().await;
    node.bucket("durable").await;
    let data = payload(1_000_000, 3);
    put(&node, "durable", "kept", data.clone()).await;
    let dir = node.stop().await;

    // Simulate a crash in the middle of a write: a staging file, plus a blob
    // that was placed and journalled as pending but never committed.
    let config = config_for(dir.path().to_path_buf());
    let runtime = storage_server::Runtime::open(config, false).await.unwrap();
    std::fs::write(
        dir.path().join("staging").join("orphan.tmp"),
        b"half a write",
    )
    .unwrap();
    let orphan = BlobId::generate();
    runtime
        .metadata
        .insert_pending_blob(&NewBlob {
            id: orphan.clone(),
            tenant_id: runtime.tenant.clone(),
            size: 4,
            blake3: "00".into(),
        })
        .await
        .unwrap();
    let orphan_path = runtime.blobs.layout().blob_path(&orphan);
    std::fs::create_dir_all(orphan_path.parent().unwrap()).unwrap();
    std::fs::write(&orphan_path, b"lost").unwrap();
    runtime.close().await;
    drop(runtime);

    let node = TestNode::start_in(dir).await;
    assert!(
        !orphan_path.exists(),
        "uncommitted blob must be rolled back"
    );
    assert_eq!(
        std::fs::read_dir(node.dir.path().join("staging"))
            .unwrap()
            .count(),
        0
    );
    let stats = node.runtime().metadata.stats().await.unwrap();
    assert_eq!(stats.pending_blobs, 0);

    let back = node
        .client
        .get_object()
        .bucket("durable")
        .key("kept")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(sha256_hex(&back), sha256_hex(&data));
}

#[tokio::test]
async fn data_directory_is_locked_while_serving() {
    let node = TestNode::start().await;
    let config = config_for(node.dir.path().to_path_buf());
    let err = match storage_server::start(config).await {
        Ok(_) => panic!("a second server on the same data directory must be refused"),
        Err(err) => err,
    };
    assert!(format!("{err:#}").contains("in use"), "{err:#}");
}

#[tokio::test]
async fn garbage_collection_reclaims_only_unreferenced_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::start_with(dir, |c| c.maintenance.gc_grace_period_secs = 0).await;
    node.bucket("gc-test").await;
    put(&node, "gc-test", "keep", b"keep me".to_vec()).await;
    put(&node, "gc-test", "drop", b"drop me".to_vec()).await;
    put(&node, "gc-test", "drop", b"overwritten".to_vec()).await;
    node.client
        .copy_object()
        .bucket("gc-test")
        .key("copy-of-keep")
        .copy_source("gc-test/keep")
        .send()
        .await
        .unwrap();
    node.client
        .delete_object()
        .bucket("gc-test")
        .key("drop")
        .send()
        .await
        .unwrap();
    assert_eq!(blob_files(node.dir.path()).len(), 3);

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let report = maintenance::gc_pass(node.runtime()).await.unwrap();
    assert_eq!(report.blobs_deleted, 2);
    assert_eq!(
        blob_files(node.dir.path()).len(),
        1,
        "shared blob of keep/copy stays"
    );

    let verify = maintenance::verify_all(
        node.runtime().metadata.as_ref(),
        node.runtime().blobs.as_ref(),
        |_, _| {},
    )
    .await
    .unwrap();
    assert_eq!((verify.checked, verify.healthy), (1, 1));

    // Both remaining keys still read back.
    for key in ["keep", "copy-of-keep"] {
        let body = node
            .client
            .get_object()
            .bucket("gc-test")
            .key(key)
            .send()
            .await
            .unwrap()
            .body
            .collect()
            .await
            .unwrap()
            .into_bytes();
        assert_eq!(body.as_ref(), b"keep me");
    }
}

#[tokio::test]
async fn corruption_is_detected_and_never_served_silently() {
    let node = TestNode::start().await;
    node.bucket("health").await;
    put(&node, "health", "fragile", payload(200_000, 11)).await;

    let files = blob_files(node.dir.path());
    assert_eq!(files.len(), 1);
    let mut bytes = std::fs::read(&files[0]).unwrap();
    bytes[123_456] ^= 0x01;
    std::fs::write(&files[0], bytes).unwrap();

    let read = async {
        node.client
            .get_object()
            .bucket("health")
            .key("fragile")
            .send()
            .await
            .map_err(|e| format!("{e:?}"))?
            .body
            .collect()
            .await
            .map_err(|e| format!("{e:?}"))
    };
    assert!(
        read.await.is_err(),
        "a corrupted blob must fail the transfer"
    );

    let mut problems = Vec::new();
    let report = maintenance::verify_all(
        node.runtime().metadata.as_ref(),
        node.runtime().blobs.as_ref(),
        |id, health| problems.push((id.to_owned(), health.clone())),
    )
    .await
    .unwrap();
    assert_eq!(report.corrupted, 1);
    assert_eq!(problems.len(), 1);
}

#[tokio::test]
async fn concurrent_writers_of_one_key_leave_exactly_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::start_with(dir, |c| c.maintenance.gc_grace_period_secs = 0).await;
    node.bucket("race").await;
    let mut tasks = Vec::new();
    for i in 0..16u8 {
        let client = node.client.clone();
        tasks.push(tokio::spawn(async move {
            client
                .put_object()
                .bucket("race")
                .key("contended")
                .body(ByteStream::from(vec![i; 64 * 1024]))
                .send()
                .await
                .unwrap();
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let body = node
        .client
        .get_object()
        .bucket("race")
        .key("contended")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(body.len(), 64 * 1024);
    assert!(
        body.iter().all(|b| *b == body[0]),
        "content must come from a single writer"
    );

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    maintenance::gc_pass(node.runtime()).await.unwrap();
    assert_eq!(blob_files(node.dir.path()).len(), 1);
    let stats = node.runtime().metadata.stats().await.unwrap();
    assert_eq!((stats.object_versions, stats.blobs), (1, 1));
}

#[tokio::test]
async fn control_plane_and_capabilities() {
    let node = TestNode::start().await;
    let http = reqwest::Client::new();

    let live = http
        .get(format!("{}/health/live", node.admin))
        .send()
        .await
        .unwrap();
    assert_eq!(live.status(), 200);
    let ready = http
        .get(format!("{}/health/ready", node.admin))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status(), 200);

    let denied = http
        .get(format!("{}/admin/v1/info", node.admin))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
    let wrong = http
        .get(format!("{}/admin/v1/info", node.admin))
        .header("authorization", "Bearer wrong-token-wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let info = http
        .get(format!("{}/admin/v1/info", node.admin))
        .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(info.status(), 200);
    let info: serde_json::Value = serde_json::from_str(&info.text().await.unwrap()).unwrap();
    assert_eq!(info["product"], "Jafari Storage");
    assert_eq!(info["backends"]["metadata"], "sqlite");

    // Issue a key through the admin API and use it with the SDK.
    let created = http
        .post(format!("{}/admin/v1/access-keys", node.admin))
        .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
        .header("content-type", "application/json")
        .body(r#"{"role":"owner","description":"ci"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let created: serde_json::Value = serde_json::from_str(&created.text().await.unwrap()).unwrap();
    let client = client_for(
        &node.endpoint,
        created["accessKeyId"].as_str().unwrap(),
        created["secretAccessKey"].as_str().unwrap(),
    );
    client
        .create_bucket()
        .bucket("from-admin-key")
        .send()
        .await
        .unwrap();

    // Secrets never appear in listings.
    let keys = http
        .get(format!("{}/admin/v1/access-keys", node.admin))
        .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!keys.contains(created["secretAccessKey"].as_str().unwrap()));
    assert!(!keys.contains(SECRET_KEY));

    let metrics = http
        .get(format!("{}/metrics", node.admin))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(metrics.contains("jafari_s3_requests_total"), "{metrics}");

    let caps = http
        .get(format!("{}/jtp/v1/capabilities", node.endpoint))
        .send()
        .await
        .unwrap();
    assert_eq!(caps.status(), 200);
    let caps: serde_json::Value = serde_json::from_str(&caps.text().await.unwrap()).unwrap();
    assert_eq!(caps["protocol"], "jtp");
    assert_eq!(caps["features"]["s3"], true);
    assert_eq!(caps["features"]["deltaTransfer"], false);
    let unknown = http
        .get(format!("{}/jtp/v1/nope", node.endpoint))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);

    // The reserved protocol prefix cannot be claimed as a bucket.
    let err = node
        .client
        .create_bucket()
        .bucket("jtp")
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 400);
}

#[tokio::test]
async fn intent_header_is_recorded() {
    let node = TestNode::start().await;
    node.bucket("media").await;
    node.client
        .put_object()
        .bucket("media")
        .key("posts/123/photo.jpg")
        .body(ByteStream::from_static(b"jpeg bytes"))
        .customize()
        .mutate_request(|req| {
            req.headers_mut().insert("x-jafari-intent", "social-feed");
        })
        .send()
        .await
        .unwrap();
    // `x-jafari-intent` is not modelled by the AWS SDK; read the raw header
    // through a presigned HEAD request.
    let response = reqwest::Client::new()
        .head(
            node.client
                .head_object()
                .bucket("media")
                .key("posts/123/photo.jpg")
                .presigned(
                    aws_sdk_s3::presigning::PresigningConfig::expires_in(
                        std::time::Duration::from_secs(60),
                    )
                    .unwrap(),
                )
                .await
                .unwrap()
                .uri(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        response
            .headers()
            .get("x-jafari-intent")
            .and_then(|v| v.to_str().ok()),
        Some("social-feed")
    );
}
