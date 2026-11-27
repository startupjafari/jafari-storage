//! Bucket policies: storage, validation, public access, explicit deny,
//! extra grants, conditions and per-key decisions.

mod common;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{Delete, ObjectIdentifier};
use common::*;
use serde_json::{Value, json};
use storage_core::types::Role;

async fn put(node: &TestNode, bucket: &str, key: &str, body: &'static [u8]) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from_static(body))
        .send()
        .await
        .unwrap_or_else(|e| panic!("put {key}: {e:?}"));
}

async fn set_policy(node: &TestNode, bucket: &str, policy: Value) {
    node.client
        .put_bucket_policy()
        .bucket(bucket)
        .policy(policy.to_string())
        .send()
        .await
        .expect("put bucket policy");
}

async fn issue(
    node: &TestNode,
    role: Role,
    scope: Option<Vec<&str>>,
) -> (String, aws_sdk_s3::Client) {
    let issued = node
        .runtime()
        .credentials
        .issue(storage_auth::credentials::NewKeyRequest {
            tenant_id: node.runtime().tenant.clone(),
            user_id: node.runtime().user.clone(),
            role,
            bucket_scope: scope.map(|s| s.into_iter().map(String::from).collect()),
            description: None,
            fixed: None,
        })
        .await
        .unwrap();
    let client = client_for(&node.endpoint, &issued.key.access_key_id, &issued.secret);
    (issued.key.access_key_id, client)
}

async fn anonymous(method: reqwest::Method, url: String) -> u16 {
    reqwest::Client::new()
        .request(method, url)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn policy_roundtrip_and_validation() {
    let node = TestNode::start().await;
    node.bucket("docs").await;
    let policy = json!({
        "Version": "2012-10-17",
        "Statement": [{
            "Sid": "PublicRead", "Effect": "Allow", "Principal": "*",
            "Action": "s3:GetObject", "Resource": "arn:aws:s3:::docs/public/*"
        }]
    })
    .to_string();
    node.client
        .put_bucket_policy()
        .bucket("docs")
        .policy(&policy)
        .send()
        .await
        .unwrap();
    let stored = node
        .client
        .get_bucket_policy()
        .bucket("docs")
        .send()
        .await
        .unwrap();
    assert_eq!(stored.policy(), Some(policy.as_str()), "returned as stored");

    for (bad, why) in [
        (
            json!({"Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject",
                    "Resource": "arn:aws:s3:::other/*"}]}),
            "invalid resource",
        ),
        (
            json!({"Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject",
                    "Resource": "arn:aws:s3:::docs/*",
                    "Condition": {"DateLessThan": {"aws:CurrentTime": "2030-01-01T00:00:00Z"}}}]}),
            "unsupported condition",
        ),
        (
            json!({"Statement": [{"Effect": "Allow", "NotPrincipal": {"AWS": "x"},
                    "Action": "s3:GetObject", "Resource": "arn:aws:s3:::docs/*"}]}),
            "NotPrincipal",
        ),
    ] {
        let err = node
            .client
            .put_bucket_policy()
            .bucket("docs")
            .policy(bad.to_string())
            .send()
            .await
            .unwrap_err();
        assert_eq!(code_of(&err), "MalformedPolicy", "{why}");
    }
    // The valid policy survived the rejected attempts.
    assert_eq!(
        node.client
            .get_bucket_policy()
            .bucket("docs")
            .send()
            .await
            .unwrap()
            .policy(),
        Some(policy.as_str())
    );

    // Only owners manage policies; other roles may read them.
    let (_, writer) = issue(&node, Role::ReadWrite, None).await;
    let err = writer
        .put_bucket_policy()
        .bucket("docs")
        .policy(&policy)
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    let err = writer
        .delete_bucket_policy()
        .bucket("docs")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    let (_, reader) = issue(&node, Role::ReadOnly, None).await;
    reader
        .get_bucket_policy()
        .bucket("docs")
        .send()
        .await
        .expect("read-only keys may read the policy");

    node.client
        .delete_bucket_policy()
        .bucket("docs")
        .send()
        .await
        .unwrap();
    let err = node
        .client
        .get_bucket_policy()
        .bucket("docs")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchBucketPolicy");

    // Changes are audited.
    let response = reqwest::Client::new()
        .get(format!(
            "{}/admin/v1/audit?action=bucket.policy.&limit=10",
            node.admin
        ))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();
    let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    let actions: Vec<_> = body["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(actions, ["bucket.policy.delete", "bucket.policy.put"]);
}

#[tokio::test]
async fn public_read_through_a_policy() {
    let node = TestNode::start().await;
    node.bucket("media").await;
    put(&node, "media", "avatars/42.png", b"avatar").await;
    put(&node, "media", "private/report.pdf", b"secret").await;
    let url = |key: &str| format!("{}/media/{key}", node.endpoint);

    // Nothing is public by default.
    assert_eq!(
        anonymous(reqwest::Method::GET, url("avatars/42.png")).await,
        403
    );

    set_policy(
        &node,
        "media",
        json!({"Version": "2012-10-17", "Statement": [
            {"Sid": "PublicAvatars", "Effect": "Allow", "Principal": "*",
             "Action": "s3:GetObject", "Resource": "arn:aws:s3:::media/avatars/*"},
            {"Sid": "ListAvatars", "Effect": "Allow", "Principal": {"AWS": "*"},
             "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::media",
             "Condition": {"StringLike": {"s3:prefix": "avatars/*"}}}
        ]}),
    )
    .await;

    let response = reqwest::get(url("avatars/42.png")).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "avatar");
    assert_eq!(
        anonymous(reqwest::Method::HEAD, url("avatars/42.png")).await,
        200
    );
    assert_eq!(
        anonymous(reqwest::Method::GET, url("avatars/missing.png")).await,
        404
    );
    assert_eq!(
        anonymous(reqwest::Method::GET, url("private/report.pdf")).await,
        403
    );
    assert_eq!(
        anonymous(reqwest::Method::PUT, url("avatars/new.png")).await,
        403
    );
    assert_eq!(
        anonymous(reqwest::Method::DELETE, url("avatars/42.png")).await,
        403
    );
    assert_eq!(
        anonymous(
            reqwest::Method::GET,
            format!("{}/media?list-type=2&prefix=avatars/", node.endpoint)
        )
        .await,
        200
    );
    assert_eq!(
        anonymous(
            reqwest::Method::GET,
            format!("{}/media?list-type=2&prefix=private/", node.endpoint)
        )
        .await,
        403
    );
    assert_eq!(
        anonymous(reqwest::Method::GET, format!("{}/", node.endpoint)).await,
        403
    );
    assert_eq!(
        anonymous(
            reqwest::Method::GET,
            format!("{}/media?policy", node.endpoint)
        )
        .await,
        403,
        "a policy never grants policy management"
    );

    // Removing the policy takes effect at once.
    node.client
        .delete_bucket_policy()
        .bucket("media")
        .send()
        .await
        .unwrap();
    assert_eq!(
        anonymous(reqwest::Method::GET, url("avatars/42.png")).await,
        403
    );
}

#[tokio::test]
async fn anonymous_uploads_land_in_the_bucket_tenant() {
    let node = TestNode::start().await;
    node.bucket("dropbox").await;
    set_policy(
        &node,
        "dropbox",
        json!({"Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:PutObject",
                              "Resource": "arn:aws:s3:::dropbox/incoming/*"}]}),
    )
    .await;
    let response = reqwest::Client::new()
        .put(format!("{}/dropbox/incoming/hello.txt", node.endpoint))
        .body("hi")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let head = node
        .client
        .head_object()
        .bucket("dropbox")
        .key("incoming/hello.txt")
        .send()
        .await
        .unwrap();
    assert_eq!(head.content_length(), Some(2));
    // A streaming (aws-chunked) body cannot be sent without a signature.
    let response = reqwest::Client::new()
        .put(format!("{}/dropbox/incoming/stream.txt", node.endpoint))
        .header("x-amz-content-sha256", "STREAMING-UNSIGNED-PAYLOAD-TRAILER")
        .body("0\r\n\r\n")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
}

#[tokio::test]
async fn explicit_deny_beats_roles_but_never_locks_out_the_owner() {
    let node = TestNode::start().await;
    node.bucket("vault").await;
    put(&node, "vault", "protected/contract.pdf", b"keep").await;
    put(&node, "vault", "scratch/tmp.txt", b"tmp").await;
    set_policy(
        &node,
        "vault",
        json!({"Statement": [
            {"Sid": "NoDeletes", "Effect": "Deny", "Principal": "*",
             "Action": ["s3:DeleteObject", "s3:DeleteObjectVersion"],
             "Resource": "arn:aws:s3:::vault/protected/*"}
        ]}),
    )
    .await;

    // Even the owner key cannot delete protected objects…
    let err = node
        .client
        .delete_object()
        .bucket("vault")
        .key("protected/contract.pdf")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    // …and multi-object delete decides key by key.
    let result = node
        .client
        .delete_objects()
        .bucket("vault")
        .delete(
            Delete::builder()
                .objects(
                    ObjectIdentifier::builder()
                        .key("protected/contract.pdf")
                        .build()
                        .unwrap(),
                )
                .objects(
                    ObjectIdentifier::builder()
                        .key("scratch/tmp.txt")
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(result.deleted().len(), 1);
    assert_eq!(result.deleted()[0].key(), Some("scratch/tmp.txt"));
    assert_eq!(result.errors().len(), 1);
    assert_eq!(result.errors()[0].key(), Some("protected/contract.pdf"));
    assert_eq!(result.errors()[0].code(), Some("AccessDenied"));

    // A blanket deny on everything still leaves the owner in charge of the
    // policy itself.
    set_policy(
        &node,
        "vault",
        json!({"Statement": [{"Effect": "Deny", "Principal": "*", "Action": "s3:*",
                              "Resource": ["arn:aws:s3:::vault", "arn:aws:s3:::vault/*"]}]}),
    )
    .await;
    let err = node
        .client
        .list_objects_v2()
        .bucket("vault")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    node.client
        .get_bucket_policy()
        .bucket("vault")
        .send()
        .await
        .expect("owner can read the policy");
    node.client
        .delete_bucket_policy()
        .bucket("vault")
        .send()
        .await
        .expect("owner can remove the policy");
    node.client
        .list_objects_v2()
        .bucket("vault")
        .send()
        .await
        .expect("access is back");
}

#[tokio::test]
async fn policies_grant_extra_rights_to_named_keys() {
    let node = TestNode::start().await;
    node.bucket("shared").await;
    put(&node, "shared", "secret/plan.txt", b"plan").await;
    let (uploader_id, uploader) = issue(&node, Role::ReadOnly, None).await;
    let (scoped_id, scoped) = issue(&node, Role::ReadWrite, Some(vec!["elsewhere"])).await;
    set_policy(
        &node,
        "shared",
        json!({"Statement": [
            {"Sid": "Uploads", "Effect": "Allow", "Principal": {"AWS": [uploader_id, scoped_id]},
             "Action": "s3:PutObject", "Resource": "arn:aws:s3:::shared/uploads/*"},
            {"Sid": "NoSecrets", "Effect": "Deny", "Principal": {"AWS": uploader_id},
             "Action": "s3:GetObject", "Resource": "arn:aws:s3:::shared/secret/*"}
        ]}),
    )
    .await;

    // A read-only key gains PutObject under uploads/ only.
    uploader
        .put_object()
        .bucket("shared")
        .key("uploads/a.txt")
        .body(ByteStream::from_static(b"a"))
        .send()
        .await
        .expect("granted by the policy");
    let err = uploader
        .put_object()
        .bucket("shared")
        .key("other/a.txt")
        .body(ByteStream::from_static(b"a"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    // Its role still allows reads — except where the policy denies them,
    // also as the source of a copy.
    uploader
        .get_object()
        .bucket("shared")
        .key("uploads/a.txt")
        .send()
        .await
        .unwrap();
    let err = uploader
        .get_object()
        .bucket("shared")
        .key("secret/plan.txt")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    let err = uploader
        .copy_object()
        .bucket("shared")
        .key("uploads/leak.txt")
        .copy_source("shared/secret/plan.txt")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");

    // A bucket scope is a hard boundary that a policy cannot widen.
    let err = scoped
        .put_object()
        .bucket("shared")
        .key("uploads/b.txt")
        .body(ByteStream::from_static(b"b"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
}

#[tokio::test]
async fn source_ip_conditions() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |config| {
        config.server.trust_forwarded_for = true;
    })
    .await;
    node.bucket("campus").await;
    put(&node, "campus", "timetable.pdf", b"t").await;
    set_policy(
        &node,
        "campus",
        json!({"Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject",
                              "Resource": "arn:aws:s3:::campus/*",
                              "Condition": {"IpAddress": {"aws:SourceIp": ["198.51.100.0/24", "2001:db8::/32"]}}}]}),
    )
    .await;
    let get = |ip: &'static str| {
        reqwest::Client::new()
            .get(format!("{}/campus/timetable.pdf", node.endpoint))
            .header("x-forwarded-for", ip)
            .send()
    };
    assert_eq!(get("198.51.100.23").await.unwrap().status(), 200);
    assert_eq!(get("2001:db8::5").await.unwrap().status(), 200);
    assert_eq!(get("203.0.113.9").await.unwrap().status(), 403);
}
