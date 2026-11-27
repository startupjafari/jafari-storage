//! Browser-facing features: bucket CORS (configuration, preflight, response
//! headers) and HTML form uploads (presigned POST).

mod common;

use std::time::Duration;

use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{CorsConfiguration, CorsRule};
use base64::Engine as _;
use chrono::{SecondsFormat, Utc};
use common::*;
use serde_json::{Value, json};
use storage_auth::sigv4::{CredentialScope, sign_post_policy};

const APP: &str = "https://app.studenthub.test";

fn cors_rules() -> CorsConfiguration {
    CorsConfiguration::builder()
        .cors_rules(
            CorsRule::builder()
                .id("app")
                .allowed_origins(APP)
                .allowed_origins("https://*.preview.studenthub.test")
                .allowed_methods("GET")
                .allowed_methods("PUT")
                .allowed_methods("POST")
                .allowed_headers("content-type")
                .allowed_headers("x-amz-*")
                .expose_headers("ETag")
                .expose_headers("x-amz-version-id")
                .max_age_seconds(600)
                .build()
                .unwrap(),
        )
        .cors_rules(
            CorsRule::builder()
                .allowed_origins("*")
                .allowed_methods("GET")
                .allowed_methods("HEAD")
                .build()
                .unwrap(),
        )
        .build()
        .unwrap()
}

async fn preflight(
    node: &TestNode,
    path: &str,
    origin: Option<&str>,
    method: &str,
    headers: Option<&str>,
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .request(reqwest::Method::OPTIONS, format!("{}{path}", node.endpoint))
        .header("access-control-request-method", method);
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    if let Some(headers) = headers {
        request = request.header("access-control-request-headers", headers);
    }
    request.send().await.unwrap()
}

fn header<'a>(response: &'a reqwest::Response, name: &str) -> Option<&'a str> {
    response.headers().get(name).and_then(|v| v.to_str().ok())
}

#[tokio::test]
async fn cors_configuration_roundtrip() {
    let node = TestNode::start().await;
    node.bucket("web").await;

    node.client
        .put_bucket_cors()
        .bucket("web")
        .cors_configuration(cors_rules())
        .send()
        .await
        .expect("put cors");
    let stored = node
        .client
        .get_bucket_cors()
        .bucket("web")
        .send()
        .await
        .expect("get cors");
    let rules = stored.cors_rules();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].id(), Some("app"));
    assert_eq!(
        rules[0].allowed_origins(),
        [APP, "https://*.preview.studenthub.test"]
    );
    assert_eq!(rules[0].allowed_methods(), ["GET", "PUT", "POST"]);
    assert_eq!(rules[0].allowed_headers(), ["content-type", "x-amz-*"]);
    assert_eq!(rules[0].expose_headers(), ["ETag", "x-amz-version-id"]);
    assert_eq!(rules[0].max_age_seconds(), Some(600));
    assert_eq!(rules[1].allowed_origins(), ["*"]);
    assert_eq!(rules[1].max_age_seconds(), None);

    // Invalid configurations are refused and leave the stored one intact.
    let err = node
        .client
        .put_bucket_cors()
        .bucket("web")
        .cors_configuration(
            CorsConfiguration::builder()
                .cors_rules(
                    CorsRule::builder()
                        .allowed_origins("*")
                        .allowed_methods("PATCH")
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "InvalidRequest");
    assert_eq!(
        node.client
            .get_bucket_cors()
            .bucket("web")
            .send()
            .await
            .unwrap()
            .cors_rules()
            .len(),
        2
    );

    node.client
        .delete_bucket_cors()
        .bucket("web")
        .send()
        .await
        .expect("delete cors");
    let err = node
        .client
        .get_bucket_cors()
        .bucket("web")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchCORSConfiguration");

    // Only owners may change CORS; read-only keys may read it.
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
        .put_bucket_cors()
        .bucket("web")
        .cors_configuration(cors_rules())
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");

    // A deleted bucket takes its configuration with it.
    node.client
        .put_bucket_cors()
        .bucket("web")
        .cors_configuration(cors_rules())
        .send()
        .await
        .unwrap();
    node.client
        .delete_bucket()
        .bucket("web")
        .send()
        .await
        .unwrap();
    node.bucket("web").await;
    let err = node
        .client
        .get_bucket_cors()
        .bucket("web")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchCORSConfiguration");
}

#[tokio::test]
async fn cors_preflight() {
    let node = TestNode::start().await;
    node.bucket("web").await;

    // No configuration yet.
    let response = preflight(&node, "/web/a.jpg", Some(APP), "PUT", None).await;
    assert_eq!(response.status(), 403);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("CORS is not enabled")
    );

    node.client
        .put_bucket_cors()
        .bucket("web")
        .cors_configuration(cors_rules())
        .send()
        .await
        .unwrap();

    let response = preflight(
        &node,
        "/web/posts/1/a.jpg",
        Some(APP),
        "PUT",
        Some("Content-Type, X-Amz-Date, x-amz-content-sha256"),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(header(&response, "access-control-allow-origin"), Some(APP));
    assert_eq!(
        header(&response, "access-control-allow-credentials"),
        Some("true")
    );
    assert_eq!(
        header(&response, "access-control-allow-methods"),
        Some("GET, PUT, POST")
    );
    assert_eq!(
        header(&response, "access-control-allow-headers"),
        Some("content-type, x-amz-date, x-amz-content-sha256")
    );
    assert_eq!(
        header(&response, "access-control-expose-headers"),
        Some("ETag, x-amz-version-id")
    );
    assert_eq!(header(&response, "access-control-max-age"), Some("600"));
    assert!(header(&response, "vary").unwrap().contains("Origin"));

    // Wildcard origin pattern; bucket-level preflight (POST form uploads).
    let response = preflight(
        &node,
        "/web",
        Some("https://pr-42.preview.studenthub.test"),
        "POST",
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        header(&response, "access-control-allow-origin"),
        Some("https://pr-42.preview.studenthub.test")
    );

    // Any origin may GET through the second rule, which allows no headers.
    let response = preflight(&node, "/web/a.jpg", Some("https://other.test"), "GET", None).await;
    assert_eq!(response.status(), 200);
    assert_eq!(header(&response, "access-control-allow-origin"), Some("*"));
    assert_eq!(header(&response, "access-control-allow-credentials"), None);

    for (origin, method, headers) in [
        ("https://other.test", "PUT", None),
        ("https://other.test", "GET", Some("authorization")),
        (APP, "DELETE", None),
        (APP, "PUT", Some("authorization")),
        ("http://app.studenthub.test", "PUT", None),
    ] {
        let response = preflight(&node, "/web/a.jpg", Some(origin), method, headers).await;
        assert_eq!(response.status(), 403, "{origin} {method} {headers:?}");
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains("<Code>AccessForbidden</Code>")
        );
    }

    let response = preflight(&node, "/web/a.jpg", None, "GET", None).await;
    assert_eq!(response.status(), 400);
    let response = preflight(&node, "/missing/a.jpg", Some(APP), "GET", None).await;
    assert_eq!(response.status(), 404);
    assert!(response.text().await.unwrap().contains("NoSuchBucket"));
}

#[tokio::test]
async fn cors_headers_on_actual_requests() {
    let node = TestNode::start().await;
    node.bucket("web").await;
    node.client
        .put_bucket_cors()
        .bucket("web")
        .cors_configuration(cors_rules())
        .send()
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let presign = PresigningConfig::expires_in(Duration::from_secs(300)).unwrap();

    // A browser upload through a presigned PUT URL.
    let url = node
        .client
        .put_object()
        .bucket("web")
        .key("a.txt")
        .presigned(presign.clone())
        .await
        .unwrap();
    let response = http
        .put(url.uri())
        .header("origin", APP)
        .body("hello")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(header(&response, "access-control-allow-origin"), Some(APP));
    assert_eq!(
        header(&response, "access-control-expose-headers"),
        Some("ETag, x-amz-version-id")
    );
    assert!(header(&response, "etag").is_some());

    // Errors carry CORS headers too, so the page can read them.
    let url = node
        .client
        .get_object()
        .bucket("web")
        .key("missing.txt")
        .presigned(presign.clone())
        .await
        .unwrap();
    let response = http
        .get(url.uri())
        .header("origin", "https://other.test")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    assert_eq!(header(&response, "access-control-allow-origin"), Some("*"));

    // No matching rule: the request is still served, but without CORS headers.
    let url = node
        .client
        .delete_object()
        .bucket("web")
        .key("a.txt")
        .presigned(presign.clone())
        .await
        .unwrap();
    let response = http
        .delete(url.uri())
        .header("origin", APP)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    assert_eq!(header(&response, "access-control-allow-origin"), None);
    assert!(header(&response, "vary").is_some());

    // CORS never grants access: anonymous requests stay forbidden.
    let response = http
        .get(format!("{}/web/a.txt", node.endpoint))
        .header("origin", APP)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);

    // Requests without Origin are untouched.
    node.client
        .put_object()
        .bucket("web")
        .key("plain.txt")
        .body(ByteStream::from_static(b"x"))
        .send()
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// Presigned POST (HTML form uploads)
// ---------------------------------------------------------------------------

/// What an application does server-side: sign a policy for a form.
/// Returns the fields to put in the form (besides the caller's own).
fn signed_fields(
    access_key: &str,
    secret: &str,
    conditions: &[Value],
    expires_in: chrono::Duration,
) -> Vec<(String, String)> {
    let now = Utc::now();
    let date = now.format("%Y%m%d").to_string();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let credential = format!("{access_key}/{date}/{REGION}/s3/aws4_request");
    let mut all = conditions.to_vec();
    all.push(json!({ "x-amz-credential": credential }));
    all.push(json!({ "x-amz-algorithm": "AWS4-HMAC-SHA256" }));
    all.push(json!({ "x-amz-date": amz_date }));
    let policy = json!({
        "expiration": (now + expires_in).to_rfc3339_opts(SecondsFormat::Millis, true),
        "conditions": all,
    });
    let policy = base64::engine::general_purpose::STANDARD.encode(policy.to_string());
    let scope = CredentialScope {
        date,
        region: REGION.into(),
        service: "s3".into(),
    };
    let signature = sign_post_policy(secret, &scope, &policy);
    vec![
        ("x-amz-credential".into(), credential),
        ("x-amz-algorithm".into(), "AWS4-HMAC-SHA256".into()),
        ("x-amz-date".into(), amz_date),
        ("policy".into(), policy),
        ("x-amz-signature".into(), signature),
    ]
}

const BOUNDARY: &str = "----JafariFormBoundary7MA4YWxkTrZu0gW";

/// A `multipart/form-data` body: `fields`, then the file, then `trailing`.
fn form_body(
    fields: &[(String, String)],
    file: Option<(&str, &[u8])>,
    trailing: &[(&str, &str)],
) -> Vec<u8> {
    let mut body = Vec::new();
    let mut field = |name: &str, value: &str| {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    };
    for (name, value) in fields {
        field(name, value);
    }
    if let Some((file_name, content)) = file {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
    }
    for (name, value) in trailing {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn post_form(
    node: &TestNode,
    bucket: &str,
    body: Vec<u8>,
    origin: Option<&str>,
) -> reqwest::Response {
    let mut request = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .post(format!("{}/{bucket}", node.endpoint))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(body);
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    request.send().await.unwrap()
}

fn with(mut base: Vec<(String, String)>, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = extra
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    fields.append(&mut base);
    fields
}

fn upload_policy() -> Vec<Value> {
    vec![
        json!({ "bucket": "uploads" }),
        json!(["starts-with", "$key", "posts/42/"]),
        json!(["starts-with", "$Content-Type", "image/"]),
        json!(["content-length-range", 1, 1024]),
        json!(["starts-with", "$x-amz-meta-owner", ""]),
        json!(["eq", "$success_action_status", "201"]),
    ]
}

#[tokio::test]
async fn post_policy_upload() {
    let node = TestNode::start().await;
    node.bucket("uploads").await;
    node.client
        .put_bucket_cors()
        .bucket("uploads")
        .cors_configuration(cors_rules())
        .send()
        .await
        .unwrap();
    let content = payload(700, 7);

    // 201 with a PostResponse document; ${filename} comes from the file part.
    let fields = with(
        signed_fields(
            ACCESS_KEY,
            SECRET_KEY,
            &upload_policy(),
            chrono::Duration::minutes(10),
        ),
        &[
            ("key", "posts/42/${filename}"),
            ("Content-Type", "image/png"),
            ("x-amz-meta-owner", "student-42"),
            ("success_action_status", "201"),
            ("x-ignore-client", "web"),
        ],
    );
    let response = post_form(
        &node,
        "uploads",
        form_body(&fields, Some(("C:\\fakepath\\avatar.png", &content)), &[]),
        Some(APP),
    )
    .await;
    assert_eq!(response.status(), 201);
    let etag = format!("\"{}\"", md5_hex(&content));
    assert_eq!(header(&response, "etag"), Some(etag.as_str()));
    assert_eq!(header(&response, "access-control-allow-origin"), Some(APP));
    assert!(
        header(&response, "location")
            .unwrap()
            .ends_with("/uploads/posts/42/avatar.png")
    );
    let xml = response.text().await.unwrap();
    assert!(xml.contains("<Key>posts/42/avatar.png</Key>"), "{xml}");
    assert!(xml.contains("<Bucket>uploads</Bucket>"));

    let object = node
        .client
        .get_object()
        .bucket("uploads")
        .key("posts/42/avatar.png")
        .send()
        .await
        .unwrap();
    assert_eq!(object.content_type(), Some("image/png"));
    assert_eq!(
        object.metadata().unwrap().get("owner").map(String::as_str),
        Some("student-42")
    );
    assert_eq!(
        object.body.collect().await.unwrap().into_bytes().as_ref(),
        content.as_slice()
    );

    // Default 204; fields after the file are ignored, even unsigned ones.
    let policy = vec![
        json!({ "bucket": "uploads" }),
        json!(["starts-with", "$key", "posts/42/"]),
    ];
    let fields = with(
        signed_fields(
            ACCESS_KEY,
            SECRET_KEY,
            &policy,
            chrono::Duration::minutes(10),
        ),
        &[("key", "posts/42/plain.bin")],
    );
    let response = post_form(
        &node,
        "uploads",
        form_body(
            &fields,
            Some(("plain.bin", b"abc")),
            &[("x-amz-meta-evil", "1")],
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), 204);
    let head = node
        .client
        .head_object()
        .bucket("uploads")
        .key("posts/42/plain.bin")
        .send()
        .await
        .unwrap();
    assert_eq!(head.content_length(), Some(3));
    assert!(head.metadata().is_none_or(|m| m.is_empty()));

    // success_action_redirect answers 303 with the object coordinates.
    let policy = vec![
        json!({ "bucket": "uploads" }),
        json!(["starts-with", "$key", "posts/42/"]),
        json!({ "success_action_redirect": "https://app.studenthub.test/done?from=form" }),
    ];
    let fields = with(
        signed_fields(
            ACCESS_KEY,
            SECRET_KEY,
            &policy,
            chrono::Duration::minutes(10),
        ),
        &[
            ("key", "posts/42/r.txt"),
            (
                "success_action_redirect",
                "https://app.studenthub.test/done?from=form",
            ),
        ],
    );
    let response = post_form(
        &node,
        "uploads",
        form_body(&fields, Some(("r.txt", b"r")), &[]),
        None,
    )
    .await;
    assert_eq!(response.status(), 303);
    let location = header(&response, "location").unwrap();
    assert!(
        location.starts_with(
            "https://app.studenthub.test/done?from=form&bucket=uploads&key=posts%2F42%2Fr.txt&etag="
        ),
        "{location}"
    );
}

#[tokio::test]
async fn post_policy_rejections() {
    let node = TestNode::start().await;
    node.bucket("uploads").await;
    node.bucket("other").await;
    let valid = |extra: &[(&str, &str)]| {
        with(
            signed_fields(
                ACCESS_KEY,
                SECRET_KEY,
                &upload_policy(),
                chrono::Duration::minutes(10),
            ),
            extra,
        )
    };
    let good = [
        ("key", "posts/42/a.png"),
        ("Content-Type", "image/png"),
        ("success_action_status", "201"),
    ];
    let exists = |key: &'static str| {
        let client = node.client.clone();
        async move {
            client
                .head_object()
                .bucket("uploads")
                .key(key)
                .send()
                .await
                .is_ok()
        }
    };

    async fn expect(response: reqwest::Response, status: u16, code: &str, message: &str) {
        assert_eq!(response.status(), status);
        let body = response.text().await.unwrap();
        assert!(body.contains(&format!("<Code>{code}</Code>")), "{body}");
        assert!(body.contains(message), "{body}");
    }

    // Size bounds from content-length-range.
    let big = payload(2000, 1);
    let response = post_form(
        &node,
        "uploads",
        form_body(&valid(&good), Some(("a.png", &big)), &[]),
        None,
    )
    .await;
    expect(response, 400, "EntityTooLarge", "").await;
    assert!(!exists("posts/42/a.png").await);
    let response = post_form(
        &node,
        "uploads",
        form_body(&valid(&good), Some(("a.png", b"")), &[]),
        None,
    )
    .await;
    expect(response, 400, "EntityTooSmall", "").await;
    assert!(!exists("posts/42/a.png").await);

    // Conditions.
    let mut wrong_key = good;
    wrong_key[0] = ("key", "posts/43/a.png");
    let response = post_form(
        &node,
        "uploads",
        form_body(&valid(&wrong_key), Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "AccessDenied", "Policy Condition failed").await;
    let mut wrong_type = good;
    wrong_type[1] = ("Content-Type", "text/html");
    let response = post_form(
        &node,
        "uploads",
        form_body(&valid(&wrong_type), Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "AccessDenied", "$content-type").await;
    let mut extra = good.to_vec();
    extra.push(("x-amz-meta-role", "admin"));
    let response = post_form(
        &node,
        "uploads",
        form_body(&valid(&extra), Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(
        response,
        403,
        "AccessDenied",
        "Extra input fields: x-amz-meta-role",
    )
    .await;
    let response = post_form(
        &node,
        "other",
        form_body(&valid(&good), Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "AccessDenied", "$bucket").await;

    // Expired policy.
    let expired = with(
        signed_fields(
            ACCESS_KEY,
            SECRET_KEY,
            &upload_policy(),
            chrono::Duration::seconds(-1),
        ),
        &good,
    );
    let response = post_form(
        &node,
        "uploads",
        form_body(&expired, Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "AccessDenied", "Policy expired").await;

    // Signature: wrong secret, unknown key, tampered policy.
    let forged = with(
        signed_fields(
            ACCESS_KEY,
            "not-the-secret",
            &upload_policy(),
            chrono::Duration::minutes(10),
        ),
        &good,
    );
    let response = post_form(
        &node,
        "uploads",
        form_body(&forged, Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "SignatureDoesNotMatch", "").await;
    let unknown = with(
        signed_fields(
            "JSUNKNOWNKEY00000000",
            SECRET_KEY,
            &upload_policy(),
            chrono::Duration::minutes(10),
        ),
        &good,
    );
    let response = post_form(
        &node,
        "uploads",
        form_body(&unknown, Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "InvalidAccessKeyId", "").await;
    let mut tampered = valid(&good);
    let wide_open = base64::engine::general_purpose::STANDARD.encode(
        json!({"expiration": "2099-01-01T00:00:00Z", "conditions": [["starts-with", "$key", ""]]})
            .to_string(),
    );
    for (name, value) in &mut tampered {
        if name == "policy" {
            *value = wide_open.clone();
        }
    }
    let response = post_form(
        &node,
        "uploads",
        form_body(&tampered, Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "SignatureDoesNotMatch", "").await;

    // Anonymous and malformed forms.
    let anonymous: Vec<(String, String)> = vec![("key".into(), "posts/42/a.png".into())];
    let response = post_form(
        &node,
        "uploads",
        form_body(&anonymous, Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "AccessDenied", "signed policy").await;
    let response = post_form(&node, "uploads", form_body(&valid(&good), None, &[]), None).await;
    expect(response, 400, "InvalidArgument", "exactly one file").await;
    let no_key: Vec<_> = valid(&good[1..]);
    let response = post_form(
        &node,
        "uploads",
        form_body(&no_key, Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "AccessDenied", "$key").await;
    let response = reqwest::Client::new()
        .post(format!("{}/uploads", node.endpoint))
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    expect(response, 412, "PreconditionFailed", "multipart/form-data").await;
    let response = reqwest::Client::new()
        .post(format!("{}/uploads", node.endpoint))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body("this is not multipart")
        .send()
        .await
        .unwrap();
    expect(response, 400, "MalformedPOSTRequest", "").await;

    // The signing key's permissions still apply.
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
    let read_only = with(
        signed_fields(
            &issued.key.access_key_id,
            &issued.secret,
            &upload_policy(),
            chrono::Duration::minutes(10),
        ),
        &good,
    );
    let response = post_form(
        &node,
        "uploads",
        form_body(&read_only, Some(("a.png", b"x")), &[]),
        None,
    )
    .await;
    expect(response, 403, "AccessDenied", "Access Denied").await;
    assert!(!exists("posts/42/a.png").await);

    // And after all that, the valid form still works.
    let response = post_form(
        &node,
        "uploads",
        form_body(&valid(&good), Some(("a.png", b"ok")), &[]),
        None,
    )
    .await;
    assert_eq!(response.status(), 201);
    assert!(exists("posts/42/a.png").await);
}
