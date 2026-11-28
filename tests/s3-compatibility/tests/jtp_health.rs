//! JTP object health passports: verdicts follow the scrubber, copies are
//! described without revealing where they live, and access follows the
//! rules for reading the object.

mod common;

use std::path::Path;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use jafari_sdk::{Client, Config};
use serde_json::{Value, json};
use storage_core::integrity::ScrubOptions;
use tokio_util::sync::CancellationToken;

fn blob_files(dir: &Path) -> Vec<std::path::PathBuf> {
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
    walk(&dir.join("blobs"), &mut out);
    out
}

async fn put(node: &TestNode, bucket: &str, key: &str, body: Vec<u8>) -> Option<String> {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from(body))
        .send()
        .await
        .unwrap()
        .version_id
}

async fn scrub(node: &TestNode) {
    let options = ScrubOptions {
        max_age: std::time::Duration::ZERO,
        bytes_per_sec: 0,
        yield_load: f64::INFINITY,
        ..ScrubOptions::default()
    };
    node.runtime()
        .core
        .scrub(&options, None, None, &CancellationToken::new(), |_, _| {})
        .await
        .unwrap();
}

#[tokio::test]
async fn passports_follow_the_scrubber_and_reveal_no_internals() {
    let node = TestNode::start().await;
    node.bucket("health").await;
    node.bucket("other").await;
    put(&node, "health", "docs/report one.bin", payload(150_000, 3)).await;

    let sdk = Client::new(Config::new(&node.endpoint, ACCESS_KEY, SECRET_KEY)).unwrap();
    let passport = sdk
        .object_health("health", "docs/report one.bin", None)
        .await
        .unwrap();
    assert_eq!(passport["bucket"], "health");
    assert_eq!(passport["key"], "docs/report one.bin");
    assert_eq!(passport["size"], 150_000);
    assert_eq!(passport["status"], "healthy", "{passport}");
    assert_eq!(passport["readable"], true);
    assert_eq!(passport["quarantined"], false);
    assert_eq!(
        passport["checksum"],
        json!({ "algorithm": "blake3", "status": "ok" })
    );
    assert_eq!(passport["segments"]["total"], 1);
    assert_eq!(passport["segments"]["healthy"], 1);
    assert!(passport["lastVerified"].is_string(), "verified on write");
    // The local copy: kind and zone, never the node id or a path.
    assert_eq!(passport["copies"]["minimum"], 1, "{passport}");
    assert_eq!(passport["copies"]["damaged"], 0);
    let placement = &passport["copies"]["placements"][0];
    assert_eq!(placement["kind"], "node");
    assert_eq!(placement["segments"], 1);
    let text = passport.to_string();
    let node_id = &node.runtime().config.cluster.node_id;
    let data_dir = node.dir.path().to_string_lossy().to_string();
    for secret in [node_id.as_str(), data_dir.as_str(), "node:", "blobId"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }

    // The raw response: never cached, carries a request id.
    let url = format!(
        "{}/jtp/v1/health/health/docs/report%20one.bin",
        node.endpoint
    );
    let response = signed_request("GET", &url, Vec::new(), ACCESS_KEY, SECRET_KEY).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.headers().contains_key("x-request-id"));

    // The liveness probe and unknown paths are unaffected.
    let (status, live) = jtp(&node, "GET", "/jtp/v1/health", None).await;
    assert_eq!((status, live), (200, json!({ "status": "ok" })));
    let (status, _) = jtp(&node, "GET", "/jtp/v1/healthz", None).await;
    assert_eq!(status, 404);

    // Errors: a missing key or bucket, a malformed or unknown version.
    let (status, err) = jtp(&node, "GET", "/jtp/v1/health/health/nope", None).await;
    assert_eq!(
        (status, err["error"]["code"].clone()),
        (404, json!("NoSuchKey"))
    );
    let (status, err) = jtp(&node, "GET", "/jtp/v1/health/nobucket/k", None).await;
    assert_eq!(
        (status, err["error"]["code"].clone()),
        (404, json!("NoSuchBucket"))
    );
    let (status, err) = jtp(
        &node,
        "GET",
        "/jtp/v1/health/health/docs/report%20one.bin?versionId=0000",
        None,
    )
    .await;
    assert_eq!(
        (status, err["error"]["code"].clone()),
        (400, json!("InvalidArgument"))
    );
    assert!(err["error"]["requestId"].is_string());
    let (status, _) = jtp(
        &node,
        "GET",
        &format!(
            "/jtp/v1/health/health/docs/report%20one.bin?versionId={}",
            "0".repeat(32)
        ),
        None,
    )
    .await;
    assert_eq!(status, 404);

    // Access is that of reading the object.
    let anonymous = reqwest::get(&url).await.unwrap();
    assert_eq!(anonymous.status(), 403);
    let created = json_of(
        with_json(
            reqwest::Client::new()
                .post(format!("{}/admin/v1/access-keys", node.admin))
                .bearer_auth(ADMIN_TOKEN),
            json!({ "role": "read-only", "bucketScope": ["other"] }),
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    let scoped = Client::new(Config::new(
        &node.endpoint,
        created["accessKeyId"].as_str().unwrap(),
        created["secretAccessKey"].as_str().unwrap(),
    ))
    .unwrap();
    match scoped
        .object_health("health", "docs/report one.bin", None)
        .await
    {
        Err(jafari_sdk::Error::Api { status, code, .. }) => {
            assert_eq!((status, code.as_str()), (403, "AccessDenied"));
        }
        other => panic!("a key scoped elsewhere must be refused: {other:?}"),
    }

    // Corruption: the scrubber's verdict shows up in the passport, and the
    // passport stays available while the object cannot be read.
    let files = blob_files(node.dir.path());
    assert_eq!(files.len(), 1);
    let mut bytes = std::fs::read(&files[0]).unwrap();
    bytes[100] ^= 0x01;
    std::fs::write(&files[0], bytes).unwrap();
    scrub(&node).await;
    let damaged = sdk
        .object_health("health", "docs/report one.bin", None)
        .await
        .unwrap();
    assert_eq!(damaged["status"], "damaged", "{damaged}");
    assert_eq!(damaged["readable"], false);
    assert_eq!(damaged["quarantined"], true);
    assert_eq!(damaged["checksum"]["status"], "mismatch");
    assert_eq!(damaged["segments"]["corrupted"], 1);
    assert!(damaged["lastVerified"].is_string());

    let caps: Value = json_of(
        reqwest::get(format!("{}/jtp/v1/capabilities", node.endpoint))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(caps["features"]["objectHealth"], true);
}

#[tokio::test]
async fn passports_address_versions() {
    let node = TestNode::start().await;
    node.bucket("versions").await;
    node.client
        .put_bucket_versioning()
        .bucket("versions")
        .versioning_configuration(
            aws_sdk_s3::types::VersioningConfiguration::builder()
                .status(aws_sdk_s3::types::BucketVersioningStatus::Enabled)
                .build(),
        )
        .send()
        .await
        .unwrap();
    let first = put(&node, "versions", "k", payload(1000, 1)).await.unwrap();
    put(&node, "versions", "k", payload(0, 2)).await.unwrap();

    let sdk = Client::new(Config::new(&node.endpoint, ACCESS_KEY, SECRET_KEY)).unwrap();
    let latest = sdk.object_health("versions", "k", None).await.unwrap();
    assert_eq!(latest["size"], 0);
    // An empty object has nothing to verify.
    assert_eq!(latest["segments"]["total"], 0);
    assert_eq!(latest["status"], "healthy");
    assert_eq!(latest["lastVerified"], Value::Null);
    let old = sdk
        .object_health("versions", "k", Some(&first))
        .await
        .unwrap();
    assert_eq!(old["versionId"], first.as_str());
    assert_eq!(old["size"], 1000);
    assert_eq!(old["segments"]["total"], 1);

    // A delete marker hides the object, as for GetObject.
    node.client
        .delete_object()
        .bucket("versions")
        .key("k")
        .send()
        .await
        .unwrap();
    let (status, _) = jtp(&node, "GET", "/jtp/v1/health/versions/k", None).await;
    assert_eq!(status, 404);
    let (status, _) = jtp(
        &node,
        "GET",
        &format!("/jtp/v1/health/versions/k?versionId={first}"),
        None,
    )
    .await;
    assert_eq!(status, 200);
}
