//! Incremental usage counters and quotas (bucket and tenant).

mod common;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    BucketVersioningStatus, CompletedMultipartUpload, CompletedPart, VersioningConfiguration,
};
use common::*;
use serde_json::{Value, json};
use storage_core::ports::MetadataStore;

async fn put(node: &TestNode, bucket: &str, key: &str, len: usize) -> Result<(), String> {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from(vec![b'x'; len]))
        .send()
        .await
        .map(|_| ())
        .map_err(|e| format!("{} {}", http_status(&e), code_of(&e)))
}

async fn usage(node: &TestNode) -> Value {
    json_of(
        reqwest::Client::new()
            .get(format!("{}/admin/v1/usage", node.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await
}

/// (objects, bytes, deleteMarkers) of a bucket.
async fn bucket_usage(node: &TestNode, bucket: &str) -> (u64, u64, u64) {
    let all = usage(node).await;
    let entry = all["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["name"] == bucket)
        .unwrap_or_else(|| panic!("no usage for {bucket}: {all}"))
        .clone();
    (
        entry["objects"].as_u64().unwrap(),
        entry["bytes"].as_u64().unwrap(),
        entry["deleteMarkers"].as_u64().unwrap(),
    )
}

async fn set_quota(node: &TestNode, path: &str, quota: Value) -> reqwest::Response {
    with_json(
        reqwest::Client::new()
            .put(format!("{}/admin/v1/{path}/quota", node.admin))
            .bearer_auth(ADMIN_TOKEN),
        quota,
    )
    .send()
    .await
    .unwrap()
}

async fn versioned(node: &TestNode, bucket: &str) {
    node.bucket(bucket).await;
    node.client
        .put_bucket_versioning()
        .bucket(bucket)
        .versioning_configuration(
            VersioningConfiguration::builder()
                .status(BucketVersioningStatus::Enabled)
                .build(),
        )
        .send()
        .await
        .unwrap();
}

async fn multipart(node: &TestNode, bucket: &str, key: &str, len: usize) -> Result<(), String> {
    let c = &node.client;
    let upload_id = c
        .create_multipart_upload()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .unwrap()
        .upload_id()
        .unwrap()
        .to_owned();
    let part = c
        .upload_part()
        .bucket(bucket)
        .key(key)
        .upload_id(&upload_id)
        .part_number(1)
        .body(ByteStream::from(vec![b'm'; len]))
        .send()
        .await
        .map_err(|e| format!("{} {}", http_status(&e), code_of(&e)))?;
    c.complete_multipart_upload()
        .bucket(bucket)
        .key(key)
        .upload_id(&upload_id)
        .multipart_upload(
            CompletedMultipartUpload::builder()
                .parts(
                    CompletedPart::builder()
                        .part_number(1)
                        .e_tag(part.e_tag().unwrap())
                        .build(),
                )
                .build(),
        )
        .send()
        .await
        .map(|_| ())
        .map_err(|e| format!("{} {}", http_status(&e), code_of(&e)))
}

#[tokio::test]
async fn counters_follow_every_kind_of_change() {
    let node = TestNode::start().await;
    node.bucket("plain").await;
    assert_eq!(bucket_usage(&node, "plain").await, (0, 0, 0));

    put(&node, "plain", "a", 100).await.unwrap();
    put(&node, "plain", "b", 50).await.unwrap();
    put(&node, "plain", "a", 30).await.unwrap(); // overwrite replaces
    assert_eq!(bucket_usage(&node, "plain").await, (2, 80, 0));

    node.client
        .copy_object()
        .bucket("plain")
        .key("c")
        .copy_source("plain/a")
        .send()
        .await
        .unwrap();
    multipart(&node, "plain", "m", 70).await.unwrap();
    assert_eq!(bucket_usage(&node, "plain").await, (4, 180, 0));
    node.client
        .delete_object()
        .bucket("plain")
        .key("b")
        .send()
        .await
        .unwrap();
    assert_eq!(bucket_usage(&node, "plain").await, (3, 130, 0));

    // Versioned: history counts, delete markers are tracked separately.
    versioned(&node, "history").await;
    put(&node, "history", "k", 10).await.unwrap();
    put(&node, "history", "k", 20).await.unwrap();
    node.client
        .delete_object()
        .bucket("history")
        .key("k")
        .send()
        .await
        .unwrap();
    assert_eq!(bucket_usage(&node, "history").await, (2, 30, 1));

    // Tenant totals are the sum, and the store gauges agree.
    let all = usage(&node).await;
    let tenant = &all["tenants"][0];
    assert_eq!(
        (tenant["objects"].as_u64(), tenant["bytes"].as_u64()),
        (Some(5), Some(160))
    );
    let stats = node.runtime().metadata.stats().await.unwrap();
    assert_eq!(stats.object_versions, 6);
    // The copy shares a blob; replaced and deleted blobs remain until GC.
    assert_eq!(stats.blobs, 6);

    // A deleted bucket disappears from the report.
    for key in ["a", "c", "m"] {
        node.client
            .delete_object()
            .bucket("plain")
            .key(key)
            .send()
            .await
            .unwrap();
    }
    node.client
        .delete_bucket()
        .bucket("plain")
        .send()
        .await
        .unwrap();
    let all = usage(&node).await;
    assert!(
        all["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["name"] != "plain")
    );
}

#[tokio::test]
async fn bucket_quota_limits_bytes_and_objects() {
    let node = TestNode::start().await;
    node.bucket("small").await;
    let response = set_quota(&node, "buckets/small", json!({ "maxBytes": 100 })).await;
    assert_eq!(response.status(), 200);
    let body = json_of(response).await;
    assert_eq!(body["quota"]["maxBytes"], 100);

    put(&node, "small", "a", 60).await.unwrap();
    // An overwrite might shrink usage, so this one is refused at commit.
    assert_eq!(
        put(&node, "small", "b", 50).await.unwrap_err(),
        "403 QuotaExceeded"
    );
    put(&node, "small", "b", 40).await.unwrap();
    // Exactly full; an overwrite that does not grow usage still works.
    put(&node, "small", "a", 60).await.unwrap();
    put(&node, "small", "a", 10).await.unwrap();
    assert_eq!(bucket_usage(&node, "small").await, (2, 50, 0));

    // Copy and multipart completion are checked in the commit transaction.
    put(&node, "small", "big", 45).await.unwrap();
    let err = node
        .client
        .copy_object()
        .bucket("small")
        .key("copy")
        .copy_source("small/big")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "QuotaExceeded");
    assert_eq!(
        multipart(&node, "small", "mp", 20).await.unwrap_err(),
        "403 QuotaExceeded"
    );
    assert_eq!(bucket_usage(&node, "small").await, (3, 95, 0));

    // Deleting frees space.
    node.client
        .delete_object()
        .bucket("small")
        .key("big")
        .send()
        .await
        .unwrap();
    multipart(&node, "small", "mp", 20).await.unwrap();

    // Object count limit.
    set_quota(&node, "buckets/small", json!({ "maxObjects": 4 })).await;
    put(&node, "small", "c", 1).await.unwrap();
    assert_eq!(
        put(&node, "small", "d", 1).await.unwrap_err(),
        "403 QuotaExceeded"
    );

    // Removing the quota lifts the limit; the change is audited.
    let removed = reqwest::Client::new()
        .delete(format!("{}/admin/v1/buckets/small/quota", node.admin))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 204);
    put(&node, "small", "d", 1000).await.unwrap();
    let audit = node
        .runtime()
        .audit
        .query(&storage_core::audit::AuditQuery {
            action: Some("quota.".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.len(), 3);
    assert_eq!(audit[0].event.action, "quota.delete");
    assert_eq!(audit[0].event.resource.as_deref(), Some("bucket:small"));
}

#[tokio::test]
async fn tenant_quota_covers_all_buckets() {
    let node = TestNode::start().await;
    versioned(&node, "one").await;
    node.bucket("two").await;
    let tenant = usage(&node).await["tenants"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        set_quota(
            &node,
            &format!("tenants/{tenant}"),
            json!({ "maxBytes": 100 })
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        set_quota(&node, "tenants/ten_nobody", json!({ "maxBytes": 1 }))
            .await
            .status(),
        404
    );
    assert_eq!(
        set_quota(&node, "buckets/two", json!({})).await.status(),
        400,
        "an empty quota is refused"
    );

    put(&node, "one", "k", 60).await.unwrap();
    put(&node, "two", "k", 30).await.unwrap();
    // Versioned history counts too.
    assert_eq!(
        put(&node, "one", "k", 20).await.unwrap_err(),
        "403 QuotaExceeded"
    );
    put(&node, "two", "k", 40).await.unwrap(); // overwrite: 60 + 40
    // Refused before the body is read: no version could be replaced.
    assert_eq!(
        put(&node, "one", "x", 1).await.unwrap_err(),
        "403 QuotaExceeded"
    );
    assert_eq!(
        put(&node, "two", "other", 1).await.unwrap_err(),
        "403 QuotaExceeded"
    );
}
