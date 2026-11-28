//! S3 RestoreObject: instant archive classes by default (restores complete
//! at once), and classes configured to require a restore — reads refused
//! until a restore job recalls the data from the class's backend (another
//! Jafari node here), restore status on HEAD/GET and in listings, expiry
//! with time travel, errors and authorization.

mod common;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    BucketLifecycleConfiguration, ExpirationStatus, GlacierJobParameters, LifecycleExpiration,
    LifecycleRule, LifecycleRuleFilter, OptionalObjectAttributes, RestoreRequest, StorageClass,
    Tier,
};
use chrono::{DateTime, Duration, Utc};
use common::*;
use serde_json::{Value, json};
use storage_cluster::restore::{RestoreOptions, RestoreReport};
use storage_cluster::tiering::{TierOptions, TierReport};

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

async fn get(node: &TestNode, bucket: &str, key: &str) -> Result<Vec<u8>, String> {
    match node
        .client
        .get_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
    {
        Ok(out) => Ok(out.body.collect().await.unwrap().into_bytes().to_vec()),
        Err(err) => Err(code_of(&err)),
    }
}

/// `x-amz-restore` of a HEAD.
async fn restore_header(node: &TestNode, bucket: &str, key: &str) -> Option<String> {
    node.client
        .head_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .unwrap()
        .restore()
        .map(str::to_owned)
}

fn restore_body(days: i32, tier: &str) -> Vec<u8> {
    format!(
        "<RestoreRequest xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Days>{days}</Days>\
         <GlacierJobParameters><Tier>{tier}</Tier></GlacierJobParameters></RestoreRequest>"
    )
    .into_bytes()
}

/// A raw signed RestoreObject: (status, S3 error code or "").
async fn restore_raw(node: &TestNode, path: &str, body: Vec<u8>) -> (u16, String) {
    let url = format!("{}/{path}", node.endpoint);
    let response = signed_request("POST", &url, body, ACCESS_KEY, SECRET_KEY).await;
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    let code = text
        .split("<Code>")
        .nth(1)
        .and_then(|rest| rest.split("</Code>").next())
        .unwrap_or_default()
        .to_owned();
    (status, code)
}

/// RestoreObject through the SDK; the error code on failure.
async fn restore(node: &TestNode, bucket: &str, key: &str, days: i32) -> Result<(), String> {
    node.client
        .restore_object()
        .bucket(bucket)
        .key(key)
        .restore_request(
            RestoreRequest::builder()
                .days(days)
                .glacier_job_parameters(
                    GlacierJobParameters::builder()
                        .tier(Tier::Standard)
                        .build()
                        .unwrap(),
                )
                .build(),
        )
        .send()
        .await
        .map(|_| ())
        .map_err(|e| code_of(&e))
}

/// Restore status of each key in a ListObjectsV2 page:
/// (key, in progress, expiry) for the objects that have one.
async fn listed_restores(node: &TestNode, bucket: &str) -> Vec<(String, bool, bool)> {
    node.client
        .list_objects_v2()
        .bucket(bucket)
        .optional_object_attributes(OptionalObjectAttributes::RestoreStatus)
        .send()
        .await
        .unwrap()
        .contents()
        .iter()
        .filter_map(|o| {
            let status = o.restore_status()?;
            Some((
                o.key().unwrap().to_owned(),
                status.is_restore_in_progress().unwrap_or_default(),
                status.restore_expiry_date().is_some(),
            ))
        })
        .collect()
}

fn expiry_of(header: &str) -> DateTime<Utc> {
    let date = header
        .split("expiry-date=\"")
        .nth(1)
        .unwrap()
        .trim_end_matches('"');
    DateTime::parse_from_rfc2822(date)
        .unwrap()
        .with_timezone(&Utc)
}

#[tokio::test]
async fn archive_classes_restore_instantly_by_default() {
    let node = TestNode::start().await;
    node.bucket("arch").await;
    let data = payload(70_000, 1);
    put(
        &node,
        "arch",
        "cold.bin",
        &data,
        Some(StorageClass::Glacier),
    )
    .await;
    put(
        &node,
        "arch",
        "deep.bin",
        b"deep",
        Some(StorageClass::DeepArchive),
    )
    .await;
    put(
        &node,
        "arch",
        "ir.bin",
        b"ir",
        Some(StorageClass::GlacierIr),
    )
    .await;
    put(&node, "arch", "std.bin", b"std", None).await;

    // Archived objects read like any other; nothing is restored yet.
    assert_eq!(get(&node, "arch", "cold.bin").await.unwrap(), data);
    assert_eq!(restore_header(&node, "arch", "cold.bin").await, None);

    // A restore is accepted (202) and done at once; repeating it extends it (200).
    let (status, _) = restore_raw(&node, "arch/cold.bin?restore", restore_body(2, "Bulk")).await;
    assert_eq!(status, 202);
    let header = restore_header(&node, "arch", "cold.bin").await.unwrap();
    assert!(
        header.starts_with("ongoing-request=\"false\", expiry-date=\""),
        "{header}"
    );
    // Two days, rounded up to midnight UTC.
    let expiry = expiry_of(&header);
    assert!(expiry > Utc::now() + Duration::days(1) && expiry <= Utc::now() + Duration::days(3));
    assert_eq!(
        expiry,
        expiry.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc()
    );
    let (status, _) =
        restore_raw(&node, "arch/cold.bin?restore", restore_body(10, "Standard")).await;
    assert_eq!(status, 200);
    let extended = expiry_of(&restore_header(&node, "arch", "cold.bin").await.unwrap());
    assert!(extended >= expiry + Duration::days(7));
    // GET carries the header too; the SDK's own call works unchanged.
    let out = node
        .client
        .get_object()
        .bucket("arch")
        .key("cold.bin")
        .send()
        .await
        .unwrap();
    assert!(out.restore().unwrap().contains("ongoing-request=\"false\""));
    restore(&node, "arch", "deep.bin", 1).await.unwrap();
    assert_eq!(get(&node, "arch", "deep.bin").await.unwrap(), b"deep");

    // Listings report restore status when asked for, only for restored objects.
    assert_eq!(
        listed_restores(&node, "arch").await,
        [
            ("cold.bin".to_owned(), false, true),
            ("deep.bin".to_owned(), false, true)
        ]
    );
    let plain = node
        .client
        .list_objects_v2()
        .bucket("arch")
        .send()
        .await
        .unwrap();
    assert!(
        plain
            .contents()
            .iter()
            .all(|o| o.restore_status().is_none())
    );
    let v1 = node
        .client
        .list_objects()
        .bucket("arch")
        .optional_object_attributes(OptionalObjectAttributes::RestoreStatus)
        .send()
        .await
        .unwrap();
    let restored: Vec<_> = v1
        .contents()
        .iter()
        .filter(|o| o.restore_status().is_some())
        .map(|o| o.key().unwrap())
        .collect();
    assert_eq!(restored, ["cold.bin", "deep.bin"]);
    let versions = node
        .client
        .list_object_versions()
        .bucket("arch")
        .optional_object_attributes(OptionalObjectAttributes::RestoreStatus)
        .send()
        .await
        .unwrap();
    let restored: Vec<_> = versions
        .versions()
        .iter()
        .filter(|v| {
            v.restore_status()
                .is_some_and(|s| s.is_restore_in_progress() == Some(false))
        })
        .map(|v| v.key().unwrap())
        .collect();
    assert_eq!(restored, ["cold.bin", "deep.bin"]);

    // Errors: classes that are not archived (S3 answers InvalidObjectState
    // for STANDARD, and GLACIER_IR is instant retrieval), missing objects,
    // invalid requests.
    for key in ["std.bin", "ir.bin"] {
        assert_eq!(
            restore(&node, "arch", key, 1).await,
            Err("InvalidObjectState".into()),
            "{key}"
        );
    }
    assert_eq!(
        restore(&node, "arch", "missing", 1).await,
        Err("NoSuchKey".into())
    );
    assert_eq!(
        restore(&node, "nobucket", "cold.bin", 1).await,
        Err("NoSuchBucket".into())
    );
    assert_eq!(
        restore_raw(&node, "arch/cold.bin?restore", restore_body(0, "Standard")).await,
        (400, "InvalidArgument".into())
    );
    assert_eq!(
        restore_raw(&node, "arch/cold.bin?restore", restore_body(36_501, "Bulk")).await,
        (400, "InvalidArgument".into())
    );
    assert_eq!(
        restore_raw(&node, "arch/cold.bin?restore", restore_body(1, "Slow")).await,
        (400, "MalformedXML".into())
    );
    assert_eq!(
        restore_raw(&node, "arch/cold.bin?restore", Vec::new()).await,
        (400, "MalformedXML".into())
    );
    let select = b"<RestoreRequest><Type>SELECT</Type><Tier>Standard</Tier>\
        <SelectParameters><Expression>SELECT * FROM S3Object</Expression></SelectParameters>\
        </RestoreRequest>"
        .to_vec();
    assert_eq!(
        restore_raw(&node, "arch/cold.bin?restore", select).await,
        (501, "NotImplemented".into())
    );

    // Authorization: s3:RestoreObject. Writers may restore, readers may not,
    // and a bucket policy can deny it.
    let created = with_json(
        reqwest::Client::new()
            .post(format!("{}/admin/v1/access-keys", node.admin))
            .bearer_auth(ADMIN_TOKEN),
        json!({ "role": "read-only" }),
    )
    .send()
    .await
    .unwrap();
    let key: Value = json_of(created).await;
    let reader = client_for(
        &node.endpoint,
        key["accessKeyId"].as_str().unwrap(),
        key["secretAccessKey"].as_str().unwrap(),
    );
    let err = reader
        .restore_object()
        .bucket("arch")
        .key("cold.bin")
        .restore_request(RestoreRequest::builder().days(1).build())
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    reader
        .get_object()
        .bucket("arch")
        .key("cold.bin")
        .send()
        .await
        .expect("readers still read");
    node.client
        .put_bucket_policy()
        .bucket("arch")
        .policy(
            json!({
                "Version": "2012-10-17",
                "Statement": [{
                    "Effect": "Deny", "Principal": "*", "Action": "s3:RestoreObject",
                    "Resource": "arn:aws:s3:::arch/deep*"
                }]
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        restore(&node, "arch", "deep.bin", 1).await,
        Err("AccessDenied".into())
    );
    restore(&node, "arch", "cold.bin", 1).await.unwrap();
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

/// One restore worker pass `days` from now.
async fn restore_pass(node: &TestNode, days: i64) -> RestoreReport {
    let rt = node.runtime();
    storage_cluster::restore::restore_pass(
        &rt.placement,
        rt.core.storage_classes(),
        RestoreOptions {
            max_restores: 100,
            max_bytes: u64::MAX,
        },
        Utc::now() + Duration::days(days),
    )
    .await
    .unwrap()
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

#[tokio::test]
async fn required_restores_recall_archived_data_until_they_expire() {
    let remote = TestNode::start().await;
    remote.bucket("archive").await;
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.portable.tiering_interval_secs = 0;
        c.portable.migration_interval_secs = 3600;
        c.restore.interval_secs = 0;
        c.storage_classes.insert("GLACIER".into(), "archive".into());
        c.restore.required_classes = vec!["GLACIER".into(), "DEEP_ARCHIVE".into()];
    })
    .await;
    let response = with_json(
        reqwest::Client::new()
            .post(format!("{}/admin/v1/backends", node.admin))
            .bearer_auth(ADMIN_TOKEN),
        json!({
            "name": "archive", "kind": "jafari", "endpoint": remote.endpoint,
            "bucket": "archive", "accessKey": ACCESS_KEY, "secretKey": SECRET_KEY,
            "jurisdiction": "eu",
        }),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), 201);

    node.bucket("vault").await;
    let a = payload(200_000, 7);
    let b = payload(90_000, 8);
    put(&node, "vault", "a.bin", &a, Some(StorageClass::Glacier)).await;
    put(&node, "vault", "b.bin", &b, Some(StorageClass::Glacier)).await;
    put(
        &node,
        "vault",
        "local.bin",
        b"kept here",
        Some(StorageClass::DeepArchive),
    )
    .await;
    put(&node, "vault", "std.bin", b"standard", None).await;
    assert_eq!(local_blob_files(&node), 4);
    let moved = tier(&node).await;
    assert_eq!((moved.moved, moved.blobs), (2, 2), "{moved:?}");
    assert_eq!(local_blob_files(&node), 2, "GLACIER data is on the backend");

    // Not restored: no data, but metadata (HEAD keeps working).
    for key in ["a.bin", "local.bin"] {
        assert_eq!(
            get(&node, "vault", key).await,
            Err("InvalidObjectState".into())
        );
    }
    let head = node
        .client
        .head_object()
        .bucket("vault")
        .key("a.bin")
        .send()
        .await
        .unwrap();
    assert_eq!(head.storage_class(), Some(&StorageClass::Glacier));
    assert_eq!(head.content_length(), Some(a.len() as i64));
    assert_eq!(head.restore(), None);
    let copy = node
        .client
        .copy_object()
        .bucket("vault")
        .key("a-copy.bin")
        .copy_source("vault/a.bin")
        .storage_class(StorageClass::Standard)
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&copy), "InvalidObjectState");
    assert_eq!(get(&node, "vault", "std.bin").await.unwrap(), b"standard");
    assert_eq!(
        restore(&node, "vault", "std.bin", 1).await,
        Err("InvalidObjectState".into())
    );

    // A restore starts a job: in progress until the worker ran.
    let (status, _) = restore_raw(&node, "vault/a.bin?restore", restore_body(1, "Expedited")).await;
    assert_eq!(status, 202);
    assert_eq!(
        restore_raw(&node, "vault/a.bin?restore", restore_body(3, "Bulk")).await,
        (409, "RestoreAlreadyInProgress".into())
    );
    restore(&node, "vault", "local.bin", 1).await.unwrap();
    assert_eq!(
        restore_header(&node, "vault", "a.bin").await.as_deref(),
        Some("ongoing-request=\"true\"")
    );
    assert_eq!(
        listed_restores(&node, "vault").await,
        [
            ("a.bin".to_owned(), true, false),
            ("local.bin".to_owned(), true, false)
        ]
    );
    assert_eq!(
        get(&node, "vault", "a.bin").await,
        Err("InvalidObjectState".into())
    );

    // The worker recalls the backend data into a temporary local copy;
    // locally kept data just becomes readable.
    let report = restore_pass(&node, 0).await;
    assert_eq!(
        (report.restored, report.blobs, report.bytes, report.backlog),
        (2, 1, a.len() as u64, 0),
        "{report:?}"
    );
    assert_eq!(local_blob_files(&node), 3);
    assert_eq!(get(&node, "vault", "a.bin").await.unwrap(), a);
    assert_eq!(
        get(&node, "vault", "local.bin").await.unwrap(),
        b"kept here"
    );
    let header = restore_header(&node, "vault", "a.bin").await.unwrap();
    assert!(header.starts_with("ongoing-request=\"false\""), "{header}");
    assert_eq!(
        listed_restores(&node, "vault").await,
        [
            ("a.bin".to_owned(), false, true),
            ("local.bin".to_owned(), false, true)
        ]
    );
    assert_eq!(
        get(&node, "vault", "b.bin").await,
        Err("InvalidObjectState".into())
    );

    // A restored object is a valid copy source. A GLACIER copy shares its
    // blob: its tier move keeps the restore's local copy while it is valid.
    node.client
        .copy_object()
        .bucket("vault")
        .key("a-copy.bin")
        .copy_source("vault/a.bin")
        .storage_class(StorageClass::Glacier)
        .send()
        .await
        .unwrap();
    let moved = tier(&node).await;
    assert_eq!((moved.moved, moved.kept_local), (1, 1), "{moved:?}");
    assert_eq!(get(&node, "vault", "a.bin").await.unwrap(), a);
    assert_eq!(
        get(&node, "vault", "a-copy.bin").await,
        Err("InvalidObjectState".into()),
        "the copy itself is not restored"
    );
    // Restoring a restored object extends it (200).
    let (status, _) = restore_raw(&node, "vault/a.bin?restore", restore_body(2, "Standard")).await;
    assert_eq!(status, 200);
    assert_eq!(restore_pass(&node, 0).await.expired, 0);

    // After the expiry the object is unreadable again and the pass drops
    // the temporary copy (the data stays on the backend).
    let report = restore_pass(&node, 4).await;
    assert_eq!((report.expired, report.dropped), (2, 1), "{report:?}");
    assert_eq!(local_blob_files(&node), 2);
    assert_eq!(
        get(&node, "vault", "a.bin").await,
        Err("InvalidObjectState".into())
    );
    assert_eq!(restore_header(&node, "vault", "a.bin").await, None);
    assert!(listed_restores(&node, "vault").await.is_empty());
    // It can be restored again, from the backend.
    restore(&node, "vault", "a.bin", 1).await.unwrap();
    let report = restore_pass(&node, 0).await;
    assert_eq!((report.restored, report.blobs), (1, 1), "{report:?}");
    assert_eq!(get(&node, "vault", "a.bin").await.unwrap(), a);

    // Restore state goes with its version: deleting, or a lifecycle expiration.
    restore(&node, "vault", "b.bin", 1).await.unwrap();
    let backlog = node.runtime().metadata.restore_backlog().await.unwrap();
    assert_eq!(backlog, 1);
    node.client
        .delete_object()
        .bucket("vault")
        .key("b.bin")
        .send()
        .await
        .unwrap();
    assert_eq!(node.runtime().metadata.restore_backlog().await.unwrap(), 0);
    node.client
        .put_bucket_lifecycle_configuration()
        .bucket("vault")
        .lifecycle_configuration(
            BucketLifecycleConfiguration::builder()
                .rules(
                    LifecycleRule::builder()
                        .id("expire")
                        .status(ExpirationStatus::Enabled)
                        .filter(LifecycleRuleFilter::builder().prefix("a.bin").build())
                        .expiration(LifecycleExpiration::builder().days(30).build())
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    let rt = node.runtime();
    let bucket = rt.metadata.get_bucket("vault").await.unwrap().unwrap();
    let report = rt
        .core
        .run_lifecycle(&bucket, Utc::now() + Duration::days(31), false, 100)
        .await
        .unwrap();
    assert_eq!(report.expired, 1, "{report:?}");
    assert_eq!(get(&node, "vault", "a.bin").await, Err("NoSuchKey".into()));
    let expired = rt
        .metadata
        .expired_restores(Utc::now() + Duration::days(400), 10)
        .await
        .unwrap();
    assert!(
        expired.iter().all(|j| j.key != "a.bin"),
        "the restore went with the version"
    );
}
