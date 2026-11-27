//! Stage 4 transfer efficiency through the Rust SDK: delta transfer,
//! chunk-level dedup, resumable uploads, prefetch budgets, reconciliation.

mod common;

use common::*;
use jafari_sdk::{Client, Config, Profile, WriteOptions, cdc};
use serde_json::json;
use storage_core::ports::MetadataStore;

const SMALL: Profile = Profile {
    min: 4096,
    avg: 16384,
    max: 65536,
};

fn sdk(node: &TestNode) -> Client {
    let mut config = Config::new(&node.endpoint, ACCESS_KEY, SECRET_KEY);
    config.profile = SMALL;
    Client::new(config).unwrap()
}

async fn get(node: &TestNode, bucket: &str, key: &str) -> Vec<u8> {
    node.client
        .get_object()
        .bucket(bucket)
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

#[tokio::test]
async fn delta_uploads_send_only_new_chunks() {
    let node = TestNode::start().await;
    node.bucket("backups").await;
    let client = sdk(&node);
    let v1 = cdc::test_data(11, 1_500_000);
    let first = client
        .upload_delta("backups", "db.dump", &v1, &WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(first.uploaded_chunks, first.chunks, "nothing stored yet");
    assert_eq!(first.size, v1.len() as u64);
    assert!(first.etag.ends_with(&format!("-{}", first.chunks)));
    assert_eq!(get(&node, "backups", "db.dump").await, v1);

    // Edit 100 bytes in the middle: only the chunks around them move.
    let mut v2 = v1.clone();
    v2[700_000..700_100].copy_from_slice(&[0xAB; 100]);
    let second = client
        .upload_delta("backups", "db.dump", &v2, &WriteOptions::default())
        .await
        .unwrap();
    assert!(second.uploaded_chunks <= 2, "{second:?}");
    assert!(second.uploaded_bytes < 3 * SMALL.max as u64);
    assert_eq!(get(&node, "backups", "db.dump").await, v2);

    // A second key with the same content stores nothing new.
    let copy = client
        .upload_delta(
            "backups",
            "db-copy.dump",
            &v2,
            &WriteOptions {
                content_type: Some("application/octet-stream".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(copy.uploaded_chunks, 0);
    let stats = node.runtime().metadata.stats().await.unwrap();
    assert!(
        stats.blobs <= (first.chunks + 2) as u64,
        "{stats:?} vs {} chunks",
        first.chunks
    );

    // Delta download: a client holding v1 fetches only the changed chunks.
    let down = client
        .download_delta("backups", "db.dump", &v1)
        .await
        .unwrap();
    assert_eq!(down.data, v2);
    assert!(
        down.fetched_bytes < 3 * SMALL.max as u64,
        "{}",
        down.fetched_bytes
    );
    assert!(down.reused_bytes > 1_000_000);
}

#[tokio::test]
async fn chunks_are_verified_and_scoped() {
    let node = TestNode::start().await;
    node.bucket("chunks").await;
    let data = b"some chunk content".to_vec();
    let honest = blake3::hash(&data).to_hex().to_string();
    let lying = blake3::hash(b"other").to_hex().to_string();
    let url = |h: &str| format!("{}/jtp/v1/chunks/{h}?bucket=chunks&key=k", node.endpoint);
    let r = signed_request("PUT", &url(&lying), data.clone(), ACCESS_KEY, SECRET_KEY).await;
    assert_eq!(r.status(), 400, "a chunk must hash to its name");
    let r = signed_request("PUT", &url(&honest), data.clone(), ACCESS_KEY, SECRET_KEY).await;
    assert_eq!(r.status(), 200);

    // Committing a chunk that was never uploaded fails.
    let (status, body) = jtp(
        &node,
        "POST",
        "/jtp/v1/delta/commit",
        Some(json!({ "bucket": "chunks", "key": "k", "chunks": [{ "hash": lying, "size": 5 }] })),
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (400, Some("InvalidPart"))
    );
    let (status, done) = jtp(
        &node,
        "POST",
        "/jtp/v1/delta/commit",
        Some(json!({ "bucket": "chunks", "key": "k", "chunks": [{ "hash": honest, "size": data.len() }], "contentType": "text/plain", "intent": "document" })),
    )
    .await;
    assert_eq!(status, 200, "{done}");
    let head = node
        .client
        .head_object()
        .bucket("chunks")
        .key("k")
        .send()
        .await
        .unwrap();
    assert_eq!(head.content_type(), Some("text/plain"));

    // A key scoped to another bucket cannot even ask what exists here.
    let created = json_of(
        with_json(
            reqwest::Client::new()
                .post(format!("{}/admin/v1/access-keys", node.admin))
                .bearer_auth(ADMIN_TOKEN),
            json!({ "role": "read-write", "bucketScope": ["elsewhere"] }),
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    let r = signed_request(
        "POST",
        &format!("{}/jtp/v1/chunks/query", node.endpoint),
        json!({ "bucket": "chunks", "key": "x", "chunks": [{ "hash": honest, "size": data.len() }] })
            .to_string()
            .into_bytes(),
        created["accessKeyId"].as_str().unwrap(),
        created["secretAccessKey"].as_str().unwrap(),
    )
    .await;
    assert_eq!(r.status(), 403);
}

#[tokio::test]
async fn resumable_uploads_survive_interruptions() {
    let node = TestNode::start().await;
    node.bucket("videos").await;
    let client = sdk(&node);
    let data = cdc::test_data(5, 700_000);
    let upload = client
        .resumable(
            "videos",
            "raw.mov",
            &WriteOptions {
                content_type: Some("video/quicktime".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // Small parts are fine for resumable uploads.
    let part = 256 * 1024;
    upload.part(1, &data[..part]).await.unwrap();
    upload.part(2, &data[part..2 * part]).await.unwrap();
    let id = upload.id.clone();
    drop(upload); // "the app crashed"

    let resumed = client.resume(&id, part);
    assert_eq!(resumed.received().await.unwrap(), vec![1, 2]);
    let done = resumed.upload(&data).await.unwrap();
    assert_eq!(done["size"], data.len());
    assert_eq!(get(&node, "videos", "raw.mov").await, data);

    // Aborting forgets the session.
    let other = client
        .resumable("videos", "tmp.bin", &WriteOptions::default())
        .await
        .unwrap();
    other.part(1, b"x").await.unwrap();
    other.abort().await.unwrap();
    assert!(other.received().await.is_err());
}

#[tokio::test]
async fn capabilities_prefetch_and_reconciliation() {
    let node = TestNode::start().await;
    let client = sdk(&node);
    let caps = client.capabilities().await.unwrap();
    for flag in [
        "deltaTransfer",
        "resumableUpload",
        "adaptiveDelivery",
        "objectGraph",
    ] {
        assert_eq!(caps["features"][flag], true, "{flag}");
    }
    assert_eq!(caps["chunking"]["algorithm"], "jtp-fastcdc-v1");
    let budget = client.prefetch_budget().await.unwrap();
    assert_eq!(
        (budget.bytes_per_minute, budget.concurrency),
        (32 * 1024 * 1024, 2),
        "balanced mode"
    );

    let report = json_of(
        reqwest::Client::new()
            .post(format!("{}/admin/v1/reconcile", node.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(report["refcountsFixed"], 0);

    // Presigned delivery URLs work without any other credentials.
    node.bucket("pics").await;
    node.client
        .put_object()
        .bucket("pics")
        .key("a b.txt")
        .body(aws_sdk_s3::primitives::ByteStream::from_static(b"hello"))
        .send()
        .await
        .unwrap();
    let url = client
        .delivery_url("pics", "a b.txt", &jafari_sdk::DeliveryOptions::default())
        .unwrap();
    let r = reqwest::get(&url).await.unwrap();
    assert_eq!(r.status(), 200, "{url}");
    assert!(r.headers().contains_key("x-jafari-prefetch"));
    assert_eq!(r.text().await.unwrap(), "hello");
}
