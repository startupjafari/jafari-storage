//! Bucket lifecycle: configuration through S3, dry runs and execution.

mod common;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, BucketVersioningStatus,
    ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter,
    NoncurrentVersionExpiration, Transition, TransitionStorageClass, VersioningConfiguration,
};
use chrono::{Duration, Utc};
use common::*;
use serde_json::Value;

async fn put(node: &TestNode, bucket: &str, key: &str, body: &'static [u8]) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from_static(body))
        .send()
        .await
        .unwrap();
}

async fn exists(node: &TestNode, bucket: &str, key: &str) -> bool {
    node.client
        .head_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .is_ok()
}

fn rule(id: &str, prefix: &str) -> aws_sdk_s3::types::builders::LifecycleRuleBuilder {
    LifecycleRule::builder()
        .id(id)
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix(prefix).build())
}

async fn set_rules(node: &TestNode, bucket: &str, rules: Vec<LifecycleRule>) {
    node.client
        .put_bucket_lifecycle_configuration()
        .bucket(bucket)
        .lifecycle_configuration(
            BucketLifecycleConfiguration::builder()
                .set_rules(Some(rules))
                .build()
                .unwrap(),
        )
        .send()
        .await
        .expect("put lifecycle");
}

/// Run the lifecycle of `bucket` as if it were `days` days from now.
async fn run_in(
    node: &TestNode,
    bucket: &str,
    days: i64,
) -> storage_core::bucket::lifecycle::LifecycleReport {
    let rt = node.runtime();
    let found = rt.metadata_bucket(bucket).await;
    rt.core
        .run_lifecycle(&found, Utc::now() + Duration::days(days), false, 10_000)
        .await
        .unwrap()
}

trait BucketLookup {
    async fn metadata_bucket(&self, name: &str) -> storage_core::types::Bucket;
}

impl BucketLookup for storage_server::Runtime {
    async fn metadata_bucket(&self, name: &str) -> storage_core::types::Bucket {
        use storage_core::ports::MetadataStore;
        self.metadata.get_bucket(name).await.unwrap().unwrap()
    }
}

async fn admin_run(node: &TestNode, bucket: &str, query: &str) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!(
            "{}/admin/v1/buckets/{bucket}/lifecycle/run?{query}",
            node.admin
        ))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = serde_json::from_str(&response.text().await.unwrap()).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn lifecycle_configuration_roundtrip() {
    let node = TestNode::start().await;
    node.bucket("cfg").await;
    set_rules(
        &node,
        "cfg",
        vec![
            rule("stories", "stories/")
                .expiration(LifecycleExpiration::builder().days(1).build())
                .build()
                .unwrap(),
            rule("history", "")
                .noncurrent_version_expiration(
                    NoncurrentVersionExpiration::builder()
                        .noncurrent_days(30)
                        .newer_noncurrent_versions(3)
                        .build(),
                )
                .abort_incomplete_multipart_upload(
                    AbortIncompleteMultipartUpload::builder()
                        .days_after_initiation(7)
                        .build(),
                )
                .build()
                .unwrap(),
        ],
    )
    .await;
    let stored = node
        .client
        .get_bucket_lifecycle_configuration()
        .bucket("cfg")
        .send()
        .await
        .unwrap();
    let rules = stored.rules();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].id(), Some("stories"));
    assert_eq!(rules[0].filter().and_then(|f| f.prefix()), Some("stories/"));
    assert_eq!(rules[0].expiration().and_then(|e| e.days()), Some(1));
    let history = &rules[1];
    let noncurrent = history.noncurrent_version_expiration().unwrap();
    assert_eq!(noncurrent.noncurrent_days(), Some(30));
    assert_eq!(noncurrent.newer_noncurrent_versions(), Some(3));
    assert_eq!(
        history
            .abort_incomplete_multipart_upload()
            .and_then(|a| a.days_after_initiation()),
        Some(7)
    );

    // Storage-class transitions are refused rather than ignored.
    let err = node
        .client
        .put_bucket_lifecycle_configuration()
        .bucket("cfg")
        .lifecycle_configuration(
            BucketLifecycleConfiguration::builder()
                .rules(
                    rule("cold", "")
                        .transitions(
                            Transition::builder()
                                .days(30)
                                .storage_class(TransitionStorageClass::Glacier)
                                .build(),
                        )
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NotImplemented");
    let err = node
        .client
        .put_bucket_lifecycle_configuration()
        .bucket("cfg")
        .lifecycle_configuration(
            BucketLifecycleConfiguration::builder()
                .rules(
                    rule("zero", "")
                        .expiration(LifecycleExpiration::builder().days(0).build())
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "InvalidArgument");

    // Read-write keys may not change it.
    let issued = node
        .runtime()
        .credentials
        .issue(storage_auth::credentials::NewKeyRequest {
            tenant_id: node.runtime().tenant.clone(),
            user_id: node.runtime().user.clone(),
            role: storage_core::types::Role::ReadWrite,
            bucket_scope: None,
            description: None,
            fixed: None,
        })
        .await
        .unwrap();
    let writer = client_for(&node.endpoint, &issued.key.access_key_id, &issued.secret);
    let err = writer
        .delete_bucket_lifecycle()
        .bucket("cfg")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");

    node.client
        .delete_bucket_lifecycle()
        .bucket("cfg")
        .send()
        .await
        .unwrap();
    let err = node
        .client
        .get_bucket_lifecycle_configuration()
        .bucket("cfg")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchLifecycleConfiguration");
}

#[tokio::test]
async fn expiration_with_dry_run_first() {
    let node = TestNode::start().await;
    node.bucket("stories").await;
    put(&node, "stories", "stories/1.jpg", b"story").await;
    put(&node, "stories", "stories/2.jpg", b"story").await;
    put(&node, "stories", "highlights/1.jpg", b"keep").await;
    set_rules(
        &node,
        "stories",
        vec![
            rule("ttl", "stories/")
                .expiration(LifecycleExpiration::builder().days(1).build())
                .build()
                .unwrap(),
        ],
    )
    .await;

    // Nothing is due yet.
    let (status, now) = admin_run(&node, "stories", "").await;
    assert_eq!(status, 200);
    assert_eq!(now["expired"], 0);
    assert_eq!(now["dryRun"], true);

    // Preview two days ahead: both stories, not the highlight — and nothing
    // is deleted by the preview.
    let at = (Utc::now() + Duration::days(2)).to_rfc3339();
    let (status, preview) = admin_run(&node, "stories", &format!("at={}", urlencode(&at))).await;
    assert_eq!(status, 200);
    assert_eq!(preview["expired"], 2);
    let keys: Vec<_> = preview["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            assert_eq!(a["action"], "expire-current");
            assert_eq!(a["rule"], "ttl");
            a["key"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(keys, ["stories/1.jpg", "stories/2.jpg"]);
    assert!(exists(&node, "stories", "stories/1.jpg").await);
    // Time travel is for previews only.
    let (status, _) = admin_run(
        &node,
        "stories",
        &format!("dryRun=false&at={}", urlencode(&at)),
    )
    .await;
    assert_eq!(status, 400);

    let report = run_in(&node, "stories", 2).await;
    assert_eq!(report.expired, 2);
    assert!(!exists(&node, "stories", "stories/1.jpg").await);
    assert!(!exists(&node, "stories", "stories/2.jpg").await);
    assert!(exists(&node, "stories", "highlights/1.jpg").await);
    // Idempotent.
    assert_eq!(run_in(&node, "stories", 2).await.expired, 0);

    // Disabled rules do nothing.
    put(&node, "stories", "stories/3.jpg", b"story").await;
    node.client
        .put_bucket_lifecycle_configuration()
        .bucket("stories")
        .lifecycle_configuration(
            BucketLifecycleConfiguration::builder()
                .rules(
                    rule("ttl", "stories/")
                        .status(ExpirationStatus::Disabled)
                        .expiration(LifecycleExpiration::builder().days(1).build())
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(run_in(&node, "stories", 10).await.expired, 0);
    assert!(exists(&node, "stories", "stories/3.jpg").await);
}

fn urlencode(raw: &str) -> String {
    raw.replace('+', "%2B").replace(':', "%3A")
}

#[tokio::test]
async fn versioned_buckets_keep_history_by_the_rules() {
    let node = TestNode::start().await;
    node.bucket("docs").await;
    node.client
        .put_bucket_versioning()
        .bucket("docs")
        .versioning_configuration(
            VersioningConfiguration::builder()
                .status(BucketVersioningStatus::Enabled)
                .build(),
        )
        .send()
        .await
        .unwrap();
    for body in [b"v1" as &'static [u8], b"v2", b"v3"] {
        put(&node, "docs", "contract.pdf", body).await;
    }
    set_rules(
        &node,
        "docs",
        vec![
            rule("current", "")
                .expiration(LifecycleExpiration::builder().days(5).build())
                .noncurrent_version_expiration(
                    NoncurrentVersionExpiration::builder()
                        .noncurrent_days(1)
                        .newer_noncurrent_versions(1)
                        .build(),
                )
                .build()
                .unwrap(),
            rule("markers", "")
                .expiration(
                    LifecycleExpiration::builder()
                        .expired_object_delete_marker(true)
                        .build(),
                )
                .build()
                .unwrap(),
        ],
    )
    .await;

    let versions = |node: &TestNode| {
        let client = node.client.clone();
        async move {
            let out = client
                .list_object_versions()
                .bucket("docs")
                .send()
                .await
                .unwrap();
            (out.versions().len(), out.delete_markers().len())
        }
    };
    assert_eq!(versions(&node).await, (3, 0));

    // Two days on: the current version is young, v1 goes (v2 is the one
    // newer noncurrent version that is kept).
    let report = run_in(&node, "docs", 2).await;
    assert_eq!((report.expired, report.noncurrent_deleted), (0, 1));
    assert_eq!(versions(&node).await, (2, 0));

    // Six days on: the current version expires into a delete marker; the
    // data stays as a noncurrent version.
    let report = run_in(&node, "docs", 6).await;
    assert_eq!(report.expired, 1);
    assert_eq!(versions(&node).await.1, 1);
    assert!(!exists(&node, "docs", "contract.pdf").await);

    // Later: noncurrent versions beyond the newest one go; the marker stays
    // while a version remains behind it.
    run_in(&node, "docs", 10).await;
    assert_eq!(versions(&node).await, (1, 1));

    // Once the last version is removed by hand, the lone marker is cleaned up.
    let out = node
        .client
        .list_object_versions()
        .bucket("docs")
        .send()
        .await
        .unwrap();
    let last = out.versions()[0].version_id().unwrap().to_owned();
    node.client
        .delete_object()
        .bucket("docs")
        .key("contract.pdf")
        .version_id(last)
        .send()
        .await
        .unwrap();
    let report = run_in(&node, "docs", 10).await;
    assert_eq!(report.delete_markers_removed, 1);
    assert_eq!(versions(&node).await, (0, 0));
}

#[tokio::test]
async fn abandoned_multipart_uploads_are_aborted() {
    let node = TestNode::start().await;
    node.bucket("big").await;
    for key in ["tmp/a.bin", "keep/b.bin"] {
        node.client
            .create_multipart_upload()
            .bucket("big")
            .key(key)
            .send()
            .await
            .unwrap();
    }
    set_rules(
        &node,
        "big",
        vec![
            rule("abort", "tmp/")
                .abort_incomplete_multipart_upload(
                    AbortIncompleteMultipartUpload::builder()
                        .days_after_initiation(1)
                        .build(),
                )
                .build()
                .unwrap(),
        ],
    )
    .await;
    assert_eq!(run_in(&node, "big", 0).await.uploads_aborted, 0);
    assert_eq!(run_in(&node, "big", 2).await.uploads_aborted, 1);
    let uploads = node
        .client
        .list_multipart_uploads()
        .bucket("big")
        .send()
        .await
        .unwrap();
    let keys: Vec<_> = uploads.uploads().iter().filter_map(|u| u.key()).collect();
    assert_eq!(keys, ["keep/b.bin"]);
}
