//! Audit log, per-key rate limiting and failed-authentication throttling.

mod common;

use std::time::Duration;

use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    BucketVersioningStatus, CorsConfiguration, CorsRule, VersioningConfiguration,
};
use common::*;
use serde_json::{Value, json};

async fn json_of(response: reqwest::Response) -> Value {
    serde_json::from_str(&response.text().await.unwrap()).unwrap()
}

fn with_json(request: reqwest::RequestBuilder, body: Value) -> reqwest::RequestBuilder {
    request
        .header("content-type", "application/json")
        .body(body.to_string())
}

async fn put_k(node: &TestNode, bucket: &str) {
    node.client
        .put_object()
        .bucket(bucket)
        .key("k")
        .body(ByteStream::from_static(b"x"))
        .send()
        .await
        .unwrap();
}

async fn audit(node: &TestNode, query: &str) -> Vec<Value> {
    let response = reqwest::Client::new()
        .get(format!("{}/admin/v1/audit?{query}", node.admin))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = json_of(response).await;
    body["events"].as_array().unwrap().clone()
}

fn find<'a>(events: &'a [Value], action: &str, resource: &str) -> &'a Value {
    events
        .iter()
        .find(|e| e["action"] == action && e["resource"] == resource)
        .unwrap_or_else(|| panic!("no {action} on {resource} in {events:#?}"))
}

#[tokio::test]
async fn audit_trail() {
    let node = TestNode::start().await;
    let http = reqwest::Client::new();

    // Bucket administration through S3.
    node.bucket("audited").await;
    node.client
        .put_bucket_versioning()
        .bucket("audited")
        .versioning_configuration(
            VersioningConfiguration::builder()
                .status(BucketVersioningStatus::Enabled)
                .build(),
        )
        .send()
        .await
        .unwrap();
    node.client
        .put_bucket_cors()
        .bucket("audited")
        .cors_configuration(
            CorsConfiguration::builder()
                .cors_rules(
                    CorsRule::builder()
                        .allowed_origins("*")
                        .allowed_methods("GET")
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    node.client
        .delete_bucket_cors()
        .bucket("audited")
        .send()
        .await
        .unwrap();
    node.bucket("temporary").await;
    node.client
        .delete_bucket()
        .bucket("temporary")
        .send()
        .await
        .unwrap();
    // Plain data traffic is not audited.
    node.client
        .put_object()
        .bucket("audited")
        .key("k")
        .body(ByteStream::from_static(b"x"))
        .send()
        .await
        .unwrap();

    // Access keys through the admin API.
    let created = json_of(
        with_json(
            http.post(format!("{}/admin/v1/access-keys", node.admin))
                .bearer_auth(ADMIN_TOKEN),
            json!({ "role": "read-only", "description": "reports" }),
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    let key_id = created["accessKeyId"].as_str().unwrap().to_owned();
    let key_secret = created["secretAccessKey"].as_str().unwrap().to_owned();
    let status = with_json(
        http.patch(format!("{}/admin/v1/access-keys/{key_id}", node.admin))
            .bearer_auth(ADMIN_TOKEN),
        json!({ "status": "disabled" }),
    )
    .send()
    .await
    .unwrap()
    .status();
    assert_eq!(status, 204);
    with_json(
        http.patch(format!("{}/admin/v1/access-keys/{key_id}", node.admin))
            .bearer_auth(ADMIN_TOKEN),
        json!({ "status": "active" }),
    )
    .send()
    .await
    .unwrap();

    // Denied: a read-only key trying to write.
    let reader = client_for(&node.endpoint, &key_id, &key_secret);
    reader
        .put_object()
        .bucket("audited")
        .key("nope")
        .body(ByteStream::from_static(b"x"))
        .send()
        .await
        .unwrap_err();

    // Failures: three bad signatures, one unknown key, one bad admin token.
    let forger = client_for(&node.endpoint, ACCESS_KEY, "definitely-not-the-secret-key");
    for _ in 0..3 {
        forger.list_buckets().send().await.unwrap_err();
    }
    client_for(&node.endpoint, "JSNOSUCHKEY000000000", SECRET_KEY)
        .list_buckets()
        .send()
        .await
        .unwrap_err();
    let bad_admin = http
        .get(format!("{}/admin/v1/info", node.admin))
        .bearer_auth("wrong-token-wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_admin.status(), 401);

    http.delete(format!("{}/admin/v1/access-keys/{key_id}", node.admin))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();

    let events = audit(&node, "limit=1000").await;

    // Bootstrap of the root key by the server itself.
    let bootstrap = find(&events, "access-key.create", ACCESS_KEY);
    assert_eq!(bootstrap["actor"]["kind"], "system");

    for (action, bucket) in [
        ("bucket.create", "audited"),
        ("bucket.versioning.put", "audited"),
        ("bucket.cors.put", "audited"),
        ("bucket.cors.delete", "audited"),
        ("bucket.create", "temporary"),
        ("bucket.delete", "temporary"),
    ] {
        let event = find(&events, action, bucket);
        assert_eq!(event["outcome"], "success");
        assert_eq!(event["actor"]["kind"], "access-key");
        assert_eq!(event["actor"]["id"], ACCESS_KEY);
        assert_eq!(event["actor"]["sourceIp"], "127.0.0.1");
        assert_eq!(event["tenantId"], "ten_default");
        assert_eq!(event["requestId"].as_str().unwrap().len(), 16);
    }
    assert!(!events.iter().any(|e| e["resource"] == "k"));

    let created = find(&events, "access-key.create", &key_id);
    assert_eq!(created["actor"]["kind"], "admin-token");
    assert_eq!(created["actor"]["sourceIp"], "127.0.0.1");
    assert_eq!(created["detail"]["role"], "read-only");
    assert_eq!(created["detail"]["description"], "reports");
    find(&events, "access-key.disable", &key_id);
    find(&events, "access-key.enable", &key_id);
    find(&events, "access-key.delete", &key_id);

    let denied = events
        .iter()
        .find(|e| e["action"] == "s3.access" && e["actor"]["id"] == key_id.as_str())
        .expect("denied write is audited");
    assert_eq!(denied["outcome"], "denied");
    assert_eq!(denied["resource"], "/audited/nope");

    let bad_signatures = events
        .iter()
        .find(|e| e["action"] == "s3.auth" && e["detail"]["reason"] == "SignatureDoesNotMatch")
        .expect("bad signatures are audited");
    assert_eq!(bad_signatures["outcome"], "failure");
    assert_eq!(bad_signatures["actor"]["id"], ACCESS_KEY);
    // SDK retries are not expected for 403, so exactly three attempts.
    assert_eq!(bad_signatures["detail"]["count"], 3);
    let unknown = events
        .iter()
        .find(|e| e["detail"]["reason"] == "InvalidAccessKeyId")
        .unwrap();
    assert_eq!(unknown["actor"]["id"], "JSNOSUCHKEY000000000");
    let admin = events.iter().find(|e| e["action"] == "admin.auth").unwrap();
    assert_eq!(admin["detail"]["reason"], "InvalidToken");

    // Filters.
    let keys = audit(&node, "action=access-key.&limit=100").await;
    assert!(
        keys.iter()
            .all(|e| e["action"].as_str().unwrap().starts_with("access-key."))
    );
    assert_eq!(keys.len(), 5);
    let failures = audit(&node, "outcome=failure&limit=100").await;
    assert!(failures.iter().all(|e| e["outcome"] == "failure"));
    let by_key = audit(&node, &format!("actorId={key_id}&limit=100")).await;
    assert!(by_key.iter().all(|e| e["actor"]["id"] == key_id.as_str()));
    let page = json_of(
        http.get(format!("{}/admin/v1/audit?limit=2", node.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let next = page["nextBefore"].as_i64().unwrap();
    let rest = audit(&node, &format!("before={next}&limit=1000")).await;
    assert!(rest.iter().all(|e| e["id"].as_i64().unwrap() < next));
    let bad = http
        .get(format!("{}/admin/v1/audit?outcome=maybe", node.admin))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);

    // Secrets never reach the log.
    let everything = serde_json::to_string(&audit(&node, "limit=1000").await).unwrap();
    for secret in [
        SECRET_KEY,
        key_secret.as_str(),
        ADMIN_TOKEN,
        "wrong-token-wrong-token",
    ] {
        assert!(!everything.contains(secret), "audit log leaks a secret");
    }

    // Entries survive a restart (failures counted in memory are flushed on
    // shutdown).
    forger.list_buckets().send().await.unwrap_err();
    let dir = node.stop().await;
    let node = TestNode::start_in(dir).await;
    let after = audit(&node, "outcome=failure&limit=1000").await;
    let total: u64 = after
        .iter()
        .filter(|e| e["detail"]["reason"] == "SignatureDoesNotMatch")
        .map(|e| e["detail"]["count"].as_u64().unwrap())
        .sum();
    assert_eq!(total, 4);
    assert!(
        audit(&node, "action=bucket.*&limit=100").await.len() >= 6,
        "administrative entries are durable"
    );
}

#[tokio::test]
async fn per_key_rate_limit() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |config| {
        config.limits.per_key_requests_per_second = 1;
        config.limits.per_key_burst = 3;
    })
    .await;
    // Setup spends tokens of the root key; let the bucket refill.
    node.bucket("limited").await;
    put_k(&node, "limited").await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    let presign = PresigningConfig::expires_in(Duration::from_secs(300)).unwrap();
    let url = node
        .client
        .get_object()
        .bucket("limited")
        .key("k")
        .presigned(presign)
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let mut statuses = Vec::new();
    for _ in 0..5 {
        let response = http.get(url.uri()).send().await.unwrap();
        statuses.push(response.status().as_u16());
        if response.status() == 503 {
            assert_eq!(
                response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok()),
                Some("1")
            );
            assert!(
                response
                    .text()
                    .await
                    .unwrap()
                    .contains("<Code>SlowDown</Code>")
            );
        }
    }
    assert_eq!(statuses, [200, 200, 200, 503, 503]);

    // Another key has its own budget.
    let issued = node
        .runtime()
        .credentials
        .issue(storage_auth::credentials::NewKeyRequest {
            tenant_id: node.runtime().tenant.clone(),
            user_id: node.runtime().user.clone(),
            role: storage_core::types::Role::ReadOnly,
            bucket_scope: None,
            description: None,
            fixed: None,
        })
        .await
        .unwrap();
    let other = client_for(&node.endpoint, &issued.key.access_key_id, &issued.secret);
    let url = other
        .get_object()
        .bucket("limited")
        .key("k")
        .presigned(PresigningConfig::expires_in(Duration::from_secs(300)).unwrap())
        .await
        .unwrap();
    assert_eq!(http.get(url.uri()).send().await.unwrap().status(), 200);

    // The budget refills.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let url = node
        .client
        .get_object()
        .bucket("limited")
        .key("k")
        .presigned(PresigningConfig::expires_in(Duration::from_secs(300)).unwrap())
        .await
        .unwrap();
    assert_eq!(http.get(url.uri()).send().await.unwrap().status(), 200);
}

#[tokio::test]
async fn failed_authentication_blocks_the_address() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |config| {
        config.server.trust_forwarded_for = true;
        config.limits.auth_failure_threshold = 3;
        config.limits.auth_failure_block_secs = 120;
    })
    .await;
    node.bucket("guarded").await;
    put_k(&node, "guarded").await;
    let presign = || PresigningConfig::expires_in(Duration::from_secs(300)).unwrap();
    let forged = client_for(&node.endpoint, ACCESS_KEY, "definitely-not-the-secret-key")
        .get_object()
        .bucket("guarded")
        .key("k")
        .presigned(presign())
        .await
        .unwrap();
    let valid = node
        .client
        .get_object()
        .bucket("guarded")
        .key("k")
        .presigned(presign())
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let from = |url: &str, ip: &str| {
        http.get(url)
            .header("x-forwarded-for", format!("10.9.9.9, {ip}"))
    };

    for _ in 0..3 {
        let response = from(forged.uri(), "203.0.113.9").send().await.unwrap();
        assert_eq!(response.status(), 403);
    }
    // Blocked now — even with valid credentials.
    let response = from(valid.uri(), "203.0.113.9").send().await.unwrap();
    assert_eq!(response.status(), 503);
    let retry: u64 = response
        .headers()
        .get("retry-after")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((100..=120).contains(&retry), "retry-after {retry}");
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("Too many failed authentication attempts")
    );

    // Other addresses, and the proxy itself, are unaffected. The first
    // X-Forwarded-For entry (client-controlled) is not what counts.
    assert_eq!(
        from(valid.uri(), "198.51.100.7")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(http.get(valid.uri()).send().await.unwrap().status(), 200);
    let spoof = http
        .get(valid.uri())
        .header("x-forwarded-for", "203.0.113.9, 198.51.100.8")
        .send()
        .await
        .unwrap();
    assert_eq!(spoof.status(), 200);

    // Permission errors from valid keys do not count as failed logins.
    let issued = node
        .runtime()
        .credentials
        .issue(storage_auth::credentials::NewKeyRequest {
            tenant_id: node.runtime().tenant.clone(),
            user_id: node.runtime().user.clone(),
            role: storage_core::types::Role::ReadOnly,
            bucket_scope: Some(vec!["elsewhere".into()]),
            description: None,
            fixed: None,
        })
        .await
        .unwrap();
    let scoped = client_for(&node.endpoint, &issued.key.access_key_id, &issued.secret)
        .get_object()
        .bucket("guarded")
        .key("k")
        .presigned(presign())
        .await
        .unwrap();
    for _ in 0..5 {
        let response = from(scoped.uri(), "198.51.100.9").send().await.unwrap();
        assert_eq!(response.status(), 403);
    }
    assert_eq!(
        from(valid.uri(), "198.51.100.9")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn forwarded_for_is_ignored_unless_trusted() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |config| {
        config.limits.auth_failure_threshold = 2;
    })
    .await;
    node.bucket("plain").await;
    put_k(&node, "plain").await;
    let forged = client_for(&node.endpoint, ACCESS_KEY, "definitely-not-the-secret-key")
        .get_object()
        .bucket("plain")
        .key("k")
        .presigned(PresigningConfig::expires_in(Duration::from_secs(300)).unwrap())
        .await
        .unwrap();
    let http = reqwest::Client::new();
    for _ in 0..5 {
        let response = http
            .get(forged.uri())
            .header("x-forwarded-for", "203.0.113.9")
            .send()
            .await
            .unwrap();
        // The peer is loopback (never blocked) and the header is not trusted.
        assert_eq!(response.status(), 403);
    }
    let events = audit(&node, "outcome=failure&limit=10").await;
    assert_eq!(events[0]["actor"]["sourceIp"], "127.0.0.1");
}
