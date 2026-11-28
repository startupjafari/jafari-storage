//! Data at rest: compression, envelope encryption (local keyring, Vault
//! Transit, AWS KMS), KEK rotation with re-wrapping, and deduplication.

mod common;

use std::path::Path;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use serde_json::Value;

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

async fn put(node: &TestNode, bucket: &str, key: &str, body: Vec<u8>, ct: &str) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .content_type(ct)
        .body(ByteStream::from(body))
        .send()
        .await
        .unwrap();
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

async fn range(node: &TestNode, bucket: &str, key: &str, spec: &str) -> Vec<u8> {
    node.client
        .get_object()
        .bucket(bucket)
        .key(key)
        .range(spec)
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

async fn admin(node: &TestNode, method: &str, path: &str) -> Value {
    let client = reqwest::Client::new();
    let url = format!("{}{path}", node.admin);
    let request = match method {
        "POST" => client.post(url),
        _ => client.get(url),
    };
    json_of(request.bearer_auth(ADMIN_TOKEN).send().await.unwrap()).await
}

fn text(lines: u32) -> Vec<u8> {
    (0..lines)
        .flat_map(|i| format!("{{\"event\":\"login\",\"user\":{i},\"ok\":true}}\n").into_bytes())
        .collect()
}

#[tokio::test]
async fn compression_saves_space_and_keeps_ranges() {
    let node = TestNode::start().await;
    node.bucket("logs").await;
    let body = text(40_000);
    put(
        &node,
        "logs",
        "day.jsonl",
        body.clone(),
        "application/x-ndjson",
    )
    .await;
    // Media types are stored as they are.
    let jpeg: Vec<u8> = payload(100_000, 3);
    put(&node, "logs", "photo.jpg", jpeg.clone(), "image/jpeg").await;

    let stats = node.runtime().metadata.stats().await.unwrap();
    assert_eq!(stats.blob_bytes, (body.len() + jpeg.len()) as u64);
    assert!(stats.stored_bytes < stats.blob_bytes / 2, "{stats:?}");
    assert_eq!(get(&node, "logs", "day.jsonl").await, body);
    assert_eq!(get(&node, "logs", "photo.jpg").await, jpeg);
    // Ranges across block boundaries decode only what they need.
    let r = range(&node, "logs", "day.jsonl", "bytes=262000-530000").await;
    assert_eq!(r, &body[262_000..=530_000]);
    let status = admin(&node, "GET", "/admin/v1/encryption").await;
    assert_eq!(status["enabled"], false);
    assert!(status["storedBytes"].as_u64() < status["logicalBytes"].as_u64());
}

#[tokio::test]
async fn local_encryption_rotation_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::start_with(dir, |c| c.encryption.enabled = true).await;
    node.bucket("vault").await;
    let secret = b"top secret payroll 2026: alice 9000, bob 8000\n".repeat(2000);
    put(&node, "vault", "payroll.csv", secret.clone(), "text/csv").await;
    let photo = payload(70_000, 9);
    put(&node, "vault", "id.jpg", photo.clone(), "image/jpeg").await;

    // Nothing readable on disk, for compressible and media content alike.
    for file in blob_files(node.dir.path()) {
        let bytes = std::fs::read(file).unwrap();
        assert!(
            !bytes.windows(10).any(|w| w == b"top secret"),
            "plaintext leaked"
        );
        assert!(
            !bytes.windows(64).any(|w| w == &photo[1000..1064]),
            "media leaked"
        );
        assert_eq!(&bytes[..4], b"JSB1");
    }
    assert_eq!(get(&node, "vault", "payroll.csv").await, secret);
    assert_eq!(
        range(&node, "vault", "id.jpg", "bytes=60000-60099").await,
        &photo[60_000..60_100]
    );

    let status = admin(&node, "GET", "/admin/v1/encryption").await;
    assert_eq!(status["provider"], "local");
    assert_eq!(status["currentKeyId"], "local:1");
    assert_eq!(status["keys"][0]["blobs"], 2);

    // Rotation: new KEK, old data keys re-wrapped, data untouched.
    let before: Vec<Vec<u8>> = blob_files(node.dir.path())
        .into_iter()
        .map(|f| std::fs::read(f).unwrap())
        .collect();
    let report = admin(&node, "POST", "/admin/v1/encryption/rotate").await;
    assert_eq!(report["currentKeyId"], "local:2");
    assert_eq!(report["rewrapped"], 2);
    let after: Vec<Vec<u8>> = blob_files(node.dir.path())
        .into_iter()
        .map(|f| std::fs::read(f).unwrap())
        .collect();
    assert_eq!(before, after, "rotation never rewrites data");
    let status = admin(&node, "GET", "/admin/v1/encryption").await;
    assert_eq!(status["keys"].as_array().unwrap().len(), 1);
    assert_eq!(status["keys"][0]["keyId"], "local:2");

    // The scrubber can verify encrypted blobs.
    let scrub = node
        .runtime()
        .core
        .scrub(
            &storage_core::integrity::ScrubOptions {
                max_age: std::time::Duration::ZERO,
                bytes_per_sec: 0,
                yield_load: f64::INFINITY,
                ..Default::default()
            },
            None,
            None,
            &tokio_util::sync::CancellationToken::new(),
            |_, _| {},
        )
        .await
        .unwrap();
    assert_eq!((scrub.checked, scrub.healthy), (2, 2));

    // A restart reopens the keyring; turning encryption off keeps old data
    // readable and stores new data unencrypted.
    let dir = node.stop().await;
    let node = TestNode::start_with(dir, |c| c.encryption.enabled = false).await;
    assert_eq!(get(&node, "vault", "payroll.csv").await, secret);
    put(
        &node,
        "vault",
        "plain.txt",
        b"not secret".to_vec(),
        "text/plain",
    )
    .await;
    let status = admin(&node, "GET", "/admin/v1/encryption").await;
    let keys: Vec<Option<&str>> = status["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["keyId"].as_str())
        .collect();
    assert!(
        keys.contains(&None) && keys.contains(&Some("local:2")),
        "{keys:?}"
    );
}

#[tokio::test]
async fn vault_transit_encryption() {
    let (Ok(address), Ok(token)) = (
        std::env::var("JAFARI_TEST_VAULT_ADDR"),
        std::env::var("JAFARI_TEST_VAULT_TOKEN"),
    ) else {
        eprintln!("skipping: JAFARI_TEST_VAULT_ADDR not set");
        return;
    };
    let key = format!("jafari-e2e-{}", std::process::id());
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), move |c| {
        c.encryption.enabled = true;
        c.encryption.provider = "vault".into();
        c.encryption.vault.address = address;
        c.encryption.vault.token = Some(storage_server::config::Secret::new(&token));
        c.encryption.vault.key = key;
    })
    .await;
    node.bucket("vaulted").await;
    let body = text(5000);
    put(
        &node,
        "vaulted",
        "a.jsonl",
        body.clone(),
        "application/json",
    )
    .await;
    assert_eq!(get(&node, "vaulted", "a.jsonl").await, body);
    let status = admin(&node, "GET", "/admin/v1/encryption").await;
    assert_eq!(status["provider"], "vault");
    let first = status["currentKeyId"].as_str().unwrap().to_owned();
    let report = admin(&node, "POST", "/admin/v1/encryption/rotate").await;
    assert_ne!(report["currentKeyId"], first);
    assert_eq!(report["rewrapped"], 1);
    assert_eq!(get(&node, "vaulted", "a.jsonl").await, body);
}

/// `CreateKey` on an AWS KMS emulator (LocalStack), signed with its dummy
/// credentials; returns the key ARN.
async fn create_kms_key(endpoint: &str) -> String {
    use aws_credential_types::Credentials;
    use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
    use aws_sigv4::sign::v4;
    let identity = Credentials::new("test", "test", None, None, "test").into();
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region("us-east-1")
        .name("kms")
        .time(std::time::SystemTime::now())
        .settings(SigningSettings::default())
        .build()
        .unwrap()
        .into();
    let url = format!("{}/", endpoint.trim_end_matches('/'));
    let host = url.split("://").nth(1).unwrap().split('/').next().unwrap();
    let body = br#"{"Description":"jafari-storage e2e"}"#;
    let headers = [
        ("host", host),
        ("content-type", "application/x-amz-json-1.1"),
        ("x-amz-target", "TrentService.CreateKey"),
    ];
    let signable =
        SignableRequest::new("POST", &url, headers.into_iter(), SignableBody::Bytes(body)).unwrap();
    let (instructions, _) = sign(signable, &params).unwrap().into_parts();
    // reqwest has no default crypto provider; TestNode installs ring, but
    // this runs before any node starts (and test order is not fixed).
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut request = reqwest::Client::new()
        .post(&url)
        .header("content-type", "application/x-amz-json-1.1")
        .header("x-amz-target", "TrentService.CreateKey")
        .body(body.to_vec());
    for (name, value) in instructions.headers() {
        request = request.header(name, value);
    }
    let created = json_of(request.send().await.unwrap()).await;
    created["KeyMetadata"]["Arn"].as_str().unwrap().to_owned()
}

/// Runs against LocalStack when `JAFARI_TEST_AWS_KMS_ENDPOINT` is set (see
/// DEVELOPMENT.md).
#[tokio::test]
async fn aws_kms_encryption() {
    let Ok(endpoint) = std::env::var("JAFARI_TEST_AWS_KMS_ENDPOINT") else {
        eprintln!("skipping: JAFARI_TEST_AWS_KMS_ENDPOINT not set");
        return;
    };
    let key = create_kms_key(&endpoint).await;
    let configured = key.clone();
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), move |c| {
        c.encryption.enabled = true;
        c.encryption.provider = "aws".into();
        let aws = &mut c.encryption.aws;
        aws.key_id = Some(configured);
        aws.region = Some("us-east-1".into());
        aws.endpoint = Some(endpoint);
        aws.access_key_id = Some("test".into());
        aws.secret_access_key = Some(storage_server::config::Secret::new("test"));
    })
    .await;
    node.bucket("kms").await;
    let body = text(5000);
    put(&node, "kms", "a.jsonl", body.clone(), "application/json").await;
    assert_eq!(get(&node, "kms", "a.jsonl").await, body);
    assert_eq!(
        range(&node, "kms", "a.jsonl", "bytes=100-199").await,
        body[100..200]
    );

    let status = admin(&node, "GET", "/admin/v1/encryption").await;
    assert_eq!(status["provider"], "aws");
    assert_eq!(status["currentKeyId"], format!("aws:{key}"));
    let ready = json_of(
        reqwest::Client::new()
            .get(format!("{}/health/ready", node.admin))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(ready["checks"]["kms"]["status"], "ok", "{ready}");

    // AWS rotates key material behind the same key id: nothing to re-wrap.
    let report = admin(&node, "POST", "/admin/v1/encryption/rotate").await;
    assert_eq!(report["currentKeyId"], format!("aws:{key}"));
    assert_eq!(report["rewrapped"], 0);
    assert_eq!(get(&node, "kms", "a.jsonl").await, body);
}

#[tokio::test]
async fn deduplication_shares_blobs_safely() {
    let node = TestNode::start().await;
    node.bucket("dup-a").await;
    node.bucket("dup-b").await;
    let body = payload(300_000, 42);
    put(
        &node,
        "dup-a",
        "copy-1.bin",
        body.clone(),
        "application/octet-stream",
    )
    .await;
    put(
        &node,
        "dup-a",
        "copy-2.bin",
        body.clone(),
        "application/octet-stream",
    )
    .await;
    put(
        &node,
        "dup-b",
        "copy-3.bin",
        body.clone(),
        "application/octet-stream",
    )
    .await;
    put(
        &node,
        "dup-b",
        "other.bin",
        payload(1000, 1),
        "application/octet-stream",
    )
    .await;
    assert_eq!(
        blob_files(node.dir.path()).len(),
        2,
        "three copies, one blob"
    );
    let stats = node.runtime().metadata.stats().await.unwrap();
    assert_eq!(stats.blobs, 2);

    // Deleting copies keeps the shared bytes until the last reference.
    node.client
        .delete_object()
        .bucket("dup-a")
        .key("copy-1.bin")
        .send()
        .await
        .unwrap();
    node.client
        .delete_object()
        .bucket("dup-a")
        .key("copy-2.bin")
        .send()
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    storage_server::maintenance::gc_pass(node.runtime())
        .await
        .unwrap();
    assert_eq!(get(&node, "dup-b", "copy-3.bin").await, body);

    // Once the last copy is gone and collected, a new upload stores fresh
    // bytes (a reference to a collected blob is never made).
    node.client
        .delete_object()
        .bucket("dup-b")
        .key("copy-3.bin")
        .send()
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let reclaimed = node
        .runtime()
        .metadata
        .claim_garbage_blobs(chrono::Utc::now(), 10)
        .await
        .unwrap();
    assert_eq!(reclaimed.len(), 1);
    // The claimed blob is `deleting`: it must not be found for dedup.
    put(
        &node,
        "dup-a",
        "again.bin",
        body.clone(),
        "application/octet-stream",
    )
    .await;
    assert_eq!(get(&node, "dup-a", "again.bin").await, body);
}
