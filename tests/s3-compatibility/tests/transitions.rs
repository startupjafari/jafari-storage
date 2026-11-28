//! Lifecycle transitions and storage classes: configured classes on
//! writes and copies, transitions (current and noncurrent, dry run first)
//! with time travel, data moving to the class's backend (another Jafari
//! node here) and staying readable, shared blobs and residency rules.

mod common;

use std::time::Duration;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    BucketLifecycleConfiguration, BucketVersioningStatus, ExpirationStatus, LifecycleRule,
    LifecycleRuleFilter, NoncurrentVersionTransition, StorageClass, Transition,
    TransitionStorageClass, VersioningConfiguration,
};
use chrono::Utc;
use common::*;
use serde_json::{Value, json};
use storage_cluster::tiering::{TierOptions, TierReport};

async fn admin(node: &TestNode, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let client = reqwest::Client::new();
    let url = format!("{}{path}", node.admin);
    let mut request = match method {
        "POST" => client.post(url),
        "PUT" => client.put(url),
        _ => client.get(url),
    }
    .bearer_auth(ADMIN_TOKEN);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn put(node: &TestNode, bucket: &str, key: &str, body: &[u8], class: Option<StorageClass>) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .set_storage_class(class)
        .body(ByteStream::from(body.to_vec()))
        .send()
        .await
        .unwrap();
}

async fn get(node: &TestNode, bucket: &str, key: &str, version: Option<&str>) -> Vec<u8> {
    node.client
        .get_object()
        .bucket(bucket)
        .key(key)
        .set_version_id(version.map(str::to_owned))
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

async fn class_of(node: &TestNode, bucket: &str, key: &str) -> Option<StorageClass> {
    node.client
        .head_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .unwrap()
        .storage_class()
        .cloned()
}

fn local_blob_files(node: &TestNode) -> usize {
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
    walk(&node.dir.path().join("blobs"))
}

async fn archived(remote: &TestNode) -> usize {
    remote
        .client
        .list_objects_v2()
        .bucket("archive")
        .send()
        .await
        .unwrap()
        .key_count()
        .unwrap_or(0) as usize
}

async fn tier(node: &TestNode) -> TierReport {
    let rt = node.runtime();
    storage_cluster::tiering::tier_pass(
        &rt.placement,
        rt.core.storage_classes(),
        TierOptions {
            max_moves: 100,
            max_bytes: u64::MAX,
        },
        Utc::now(),
    )
    .await
    .unwrap()
}

async fn run_lifecycle(
    node: &TestNode,
    bucket: &str,
    days: i64,
) -> storage_core::bucket::lifecycle::LifecycleReport {
    let rt = node.runtime();
    let found = rt.metadata.get_bucket(bucket).await.unwrap().unwrap();
    rt.core
        .run_lifecycle(
            &found,
            Utc::now() + chrono::Duration::days(days),
            false,
            10_000,
        )
        .await
        .unwrap()
}

fn tiers_rule() -> LifecycleRule {
    LifecycleRule::builder()
        .id("tiers")
        .status(ExpirationStatus::Enabled)
        .filter(LifecycleRuleFilter::builder().prefix("logs/").build())
        .transitions(
            Transition::builder()
                .days(30)
                .storage_class(TransitionStorageClass::StandardIa)
                .build(),
        )
        .transitions(
            Transition::builder()
                .days(60)
                .storage_class(TransitionStorageClass::Glacier)
                .build(),
        )
        .noncurrent_version_transitions(
            NoncurrentVersionTransition::builder()
                .noncurrent_days(30)
                .storage_class(TransitionStorageClass::Glacier)
                .build(),
        )
        .build()
        .unwrap()
}

async fn put_rules(node: &TestNode, bucket: &str, rule: LifecycleRule) -> Result<(), String> {
    node.client
        .put_bucket_lifecycle_configuration()
        .bucket(bucket)
        .lifecycle_configuration(
            BucketLifecycleConfiguration::builder()
                .rules(rule)
                .build()
                .unwrap(),
        )
        .send()
        .await
        .map(|_| ())
        .map_err(|e| code_of(&e))
}

#[tokio::test]
async fn transitions_move_data_to_the_class_backend() {
    let remote = TestNode::start().await;
    remote.bucket("archive").await;
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.cluster.jurisdiction = "kz".into();
        c.portable.tiering_interval_secs = 0;
        c.portable.migration_interval_secs = 3600;
        c.storage_classes.insert("GLACIER".into(), "archive".into());
        c.storage_classes
            .insert("DEEP_ARCHIVE".into(), "off".into());
    })
    .await;
    let (status, created) = admin(
        &node,
        "POST",
        "/admin/v1/backends",
        Some(json!({
            "name": "archive", "kind": "jafari", "endpoint": remote.endpoint,
            "bucket": "archive", "accessKey": ACCESS_KEY, "secretKey": SECRET_KEY,
            "jurisdiction": "eu",
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");

    node.bucket("data").await;
    node.client
        .put_bucket_versioning()
        .bucket("data")
        .versioning_configuration(
            VersioningConfiguration::builder()
                .status(BucketVersioningStatus::Enabled)
                .build(),
        )
        .send()
        .await
        .unwrap();
    let first = payload(200_000, 1);
    let second = payload(150_000, 2);
    let other = payload(50_000, 3);
    let old = payload(80_000, 4);
    put(&node, "data", "logs/a.bin", &old, None).await;
    let old_version = node
        .client
        .head_object()
        .bucket("data")
        .key("logs/a.bin")
        .send()
        .await
        .unwrap()
        .version_id()
        .unwrap()
        .to_owned();
    put(&node, "data", "logs/a.bin", &first, None).await;
    put(&node, "data", "logs/b.bin", &second, None).await;
    put(&node, "data", "keep/c.bin", &other, None).await;
    assert_eq!(local_blob_files(&node), 4);

    // Classes: configured local ones are labels, off and unknown ones are refused.
    put(
        &node,
        "data",
        "keep/ia.bin",
        b"infrequent",
        Some(StorageClass::StandardIa),
    )
    .await;
    assert_eq!(
        class_of(&node, "data", "keep/ia.bin").await,
        Some(StorageClass::StandardIa)
    );
    assert_eq!(class_of(&node, "data", "keep/c.bin").await, None);
    for class in [StorageClass::DeepArchive, StorageClass::from("COLD")] {
        let err = node
            .client
            .put_object()
            .bucket("data")
            .key("x")
            .storage_class(class)
            .body(ByteStream::from_static(b"x"))
            .send()
            .await
            .unwrap_err();
        assert_eq!(code_of(&err), "InvalidStorageClass");
    }

    // Lifecycle documents: round trip, configured classes, S3's rules.
    put_rules(&node, "data", tiers_rule()).await.unwrap();
    let stored = node
        .client
        .get_bucket_lifecycle_configuration()
        .bucket("data")
        .send()
        .await
        .unwrap();
    let rule = &stored.rules()[0];
    let transitions: Vec<_> = rule
        .transitions()
        .iter()
        .map(|t| (t.days(), t.storage_class().cloned()))
        .collect();
    assert_eq!(
        transitions,
        [
            (Some(30), Some(TransitionStorageClass::StandardIa)),
            (Some(60), Some(TransitionStorageClass::Glacier))
        ]
    );
    let noncurrent = &rule.noncurrent_version_transitions()[0];
    assert_eq!(noncurrent.noncurrent_days(), Some(30));
    assert_eq!(
        noncurrent.storage_class(),
        Some(&TransitionStorageClass::Glacier)
    );
    let to = |days: i32, class: TransitionStorageClass| {
        LifecycleRule::builder()
            .id("bad")
            .status(ExpirationStatus::Enabled)
            .filter(LifecycleRuleFilter::builder().prefix("").build())
            .transitions(
                Transition::builder()
                    .days(days)
                    .storage_class(class)
                    .build(),
            )
            .build()
            .unwrap()
    };
    assert_eq!(
        put_rules(&node, "data", to(90, TransitionStorageClass::DeepArchive)).await,
        Err("InvalidStorageClass".into())
    );
    assert_eq!(
        put_rules(&node, "data", to(10, TransitionStorageClass::StandardIa)).await,
        Err("InvalidArgument".into())
    );

    // Dry run 61 days ahead: both current versions go to GLACIER, the
    // noncurrent one too; nothing changes yet.
    let at = (Utc::now() + chrono::Duration::days(61))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let response = reqwest::Client::new()
        .post(format!(
            "{}/admin/v1/buckets/data/lifecycle/run?dryRun=true&at={at}",
            node.admin
        ))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();
    let plan: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    assert_eq!(plan["transitioned"], 2, "{plan}");
    assert_eq!(plan["noncurrentTransitioned"], 1, "{plan}");
    assert!(
        plan["actions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["storage_class"] == "GLACIER"),
        "{plan}"
    );
    assert_eq!(class_of(&node, "data", "logs/a.bin").await, None);

    // 31 days ahead the current versions are due for STANDARD_IA (a local
    // class: no data moves) and the noncurrent one for GLACIER.
    let report = run_lifecycle(&node, "data", 31).await;
    assert_eq!(
        (report.transitioned, report.noncurrent_transitioned),
        (2, 1)
    );
    assert_eq!(
        class_of(&node, "data", "logs/a.bin").await,
        Some(StorageClass::StandardIa)
    );
    let report = tier(&node).await;
    assert_eq!((report.moved, report.blobs), (1, 1), "{report:?}");
    assert_eq!(archived(&remote).await, 1);
    // 61 days ahead they continue down the waterfall to GLACIER.
    let report = run_lifecycle(&node, "data", 61).await;
    assert_eq!(
        (report.transitioned, report.noncurrent_transitioned),
        (2, 0)
    );
    assert_eq!(run_lifecycle(&node, "data", 61).await.transitioned, 0);
    for key in ["logs/a.bin", "logs/b.bin"] {
        assert_eq!(
            class_of(&node, "data", key).await,
            Some(StorageClass::Glacier)
        );
    }
    let listed = node
        .client
        .list_objects_v2()
        .bucket("data")
        .prefix("logs/")
        .send()
        .await
        .unwrap();
    assert!(
        listed
            .contents()
            .iter()
            .all(|o| o.storage_class() == Some(&aws_sdk_s3::types::ObjectStorageClass::Glacier))
    );
    let versions = node
        .client
        .list_object_versions()
        .bucket("data")
        .prefix("logs/a.bin")
        .send()
        .await
        .unwrap();
    assert!(
        versions
            .versions()
            .iter()
            .all(|v| v.storage_class().map(|c| c.as_str()) == Some("GLACIER"))
    );

    // The tiering worker moves their data to the backend as well.
    let report = tier(&node).await;
    assert_eq!(
        (report.moved, report.blobs, report.backlog),
        (2, 2, 0),
        "{report:?}"
    );
    assert_eq!(archived(&remote).await, 3);
    assert_eq!(local_blob_files(&node), 2, "keep/ stays local");
    let again = tier(&node).await;
    assert_eq!((again.moved, again.backlog), (0, 0));
    // Reads (and ranges) come back from the tier transparently.
    assert_eq!(get(&node, "data", "logs/a.bin", None).await, first);
    assert_eq!(get(&node, "data", "logs/b.bin", None).await, second);
    assert_eq!(
        get(&node, "data", "logs/a.bin", Some(&old_version)).await,
        old
    );
    let range = node
        .client
        .get_object()
        .bucket("data")
        .key("logs/b.bin")
        .range("bytes=1000-1099")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(&range[..], &second[1000..1100]);

    // Writing straight into the class moves the data too.
    let direct = payload(30_000, 5);
    put(
        &node,
        "data",
        "direct.bin",
        &direct,
        Some(StorageClass::Glacier),
    )
    .await;
    assert_eq!(tier(&node).await.moved, 1);
    assert_eq!(archived(&remote).await, 4);
    assert_eq!(get(&node, "data", "direct.bin", None).await, direct);
    // A copy is STANDARD unless it asks for a class.
    node.client
        .copy_object()
        .bucket("data")
        .key("copy.bin")
        .copy_source("data/direct.bin")
        .send()
        .await
        .unwrap();
    assert_eq!(class_of(&node, "data", "copy.bin").await, None);
    assert_eq!(get(&node, "data", "copy.bin", None).await, direct);
    // A copy into the class shares its blob with a STANDARD object: the
    // blob gets a backend copy but keeps its local one.
    node.client
        .copy_object()
        .bucket("data")
        .key("keep/c-cold.bin")
        .copy_source("data/keep/c.bin")
        .storage_class(StorageClass::Glacier)
        .send()
        .await
        .unwrap();
    assert_eq!(
        class_of(&node, "data", "keep/c-cold.bin").await,
        Some(StorageClass::Glacier)
    );
    let shared = tier(&node).await;
    assert_eq!((shared.moved, shared.kept_local), (1, 1), "{shared:?}");
    assert_eq!(archived(&remote).await, 5);
    assert_eq!(local_blob_files(&node), 2);
    let err = node
        .client
        .copy_object()
        .bucket("data")
        .key("y")
        .copy_source("data/keep/c.bin")
        .storage_class(StorageClass::DeepArchive)
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "InvalidStorageClass");

    // Residency: a bucket that must stay in kz keeps its data here, in
    // the class it asked for.
    node.bucket("local-only").await;
    let (status, _) = admin(
        &node,
        "PUT",
        "/admin/v1/buckets/local-only/residency",
        Some(json!({ "allowed": ["kz"] })),
    )
    .await;
    assert_eq!(status, 200);
    let pinned = payload(10_000, 6);
    put(
        &node,
        "local-only",
        "p.bin",
        &pinned,
        Some(StorageClass::Glacier),
    )
    .await;
    let report = tier(&node).await;
    assert_eq!((report.moved, report.residency), (1, 1), "{report:?}");
    assert_eq!(archived(&remote).await, 5);
    assert_eq!(get(&node, "local-only", "p.bin", None).await, pinned);
    assert_eq!(
        class_of(&node, "local-only", "p.bin").await,
        Some(StorageClass::Glacier)
    );
}

#[tokio::test]
async fn tier_moves_wait_for_an_unreachable_backend() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.portable.tiering_interval_secs = 0;
        c.storage_classes.insert("GLACIER".into(), "missing".into());
    })
    .await;
    node.bucket("bkt").await;
    let body = payload(5_000, 9);
    put(&node, "bkt", "k", &body, Some(StorageClass::Glacier)).await;
    // The backend is not registered: the move stays queued with a back-off,
    // and the object stays readable from its local copy.
    let report = tier(&node).await;
    assert_eq!((report.moved, report.retried, report.backlog), (0, 1, 1));
    assert_eq!(tier(&node).await.retried, 0, "not due again yet");
    assert_eq!(get(&node, "bkt", "k", None).await, body);
    let due = node
        .runtime()
        .metadata
        .due_tier_moves(Utc::now() + chrono::Duration::hours(1), 10)
        .await
        .unwrap();
    assert_eq!(due[0].attempts, 1);
    assert!(due[0].last_error.is_some());
    // Deleting the object drops its queued move.
    node.client
        .delete_object()
        .bucket("bkt")
        .key("k")
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(node.runtime().metadata.tier_backlog().await.unwrap(), 0);
}
