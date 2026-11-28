//! Virtual-hosted-style addressing (`bucket.<domain>/key`) next to path
//! style: the AWS SDK in its default addressing mode, SigV4 headers and
//! presigned URLs over bucket host names, POST policy uploads, CORS, routing
//! precedence over the JTP prefixes, and invalid host names.
//!
//! The node serves `*.localhost`; DNS is not involved: the SDK and reqwest
//! resolve every name to the loopback address.

mod common;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{CompletedMultipartUpload, CompletedPart, CorsConfiguration, CorsRule};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_smithy_runtime_api::client::dns::{DnsFuture, ResolveDns};
use base64::Engine as _;
use chrono::{SecondsFormat, Utc};
use common::*;
use serde_json::{Value, json};
use storage_auth::sigv4::{CredentialScope, sign_post_policy};

const ORIGIN: &str = "https://app.studenthub.test";

/// Every name is the loopback address (`bucket.localhost` included).
#[derive(Debug, Clone)]
struct Loopback;

impl ResolveDns for Loopback {
    fn resolve_dns<'a>(&'a self, _name: &'a str) -> DnsFuture<'a> {
        DnsFuture::ready(Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]))
    }
}

async fn start() -> TestNode {
    let dir = tempfile::tempdir().unwrap();
    TestNode::start_with(dir, |c| {
        c.server.virtual_host_domains = vec!["LocalHost.".into()];
    })
    .await
}

fn data_addr(node: &TestNode) -> SocketAddr {
    node.handle.as_ref().unwrap().data_addr
}

/// An SDK client in its default (virtual-hosted) addressing mode.
fn virtual_client(node: &TestNode) -> aws_sdk_s3::Client {
    let http = aws_smithy_http_client::Builder::new()
        .tls_provider(Provider::Rustls(CryptoMode::AwsLc))
        .build_with_resolver(Loopback);
    let config = node
        .client
        .config()
        .to_builder()
        .endpoint_url(format!("http://localhost:{}", data_addr(node).port()))
        .force_path_style(false)
        .http_client(http)
        .build();
    aws_sdk_s3::Client::from_conf(config)
}

/// Plain HTTP with `bucket.localhost` resolved to the node.
fn http(node: &TestNode, buckets: &[&str]) -> reqwest::Client {
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    for bucket in buckets {
        builder = builder.resolve(&format!("{bucket}.localhost"), data_addr(node));
    }
    builder.build().unwrap()
}

fn url(node: &TestNode, bucket: &str, path: &str) -> String {
    format!("http://{bucket}.localhost:{}{path}", data_addr(node).port())
}

async fn body_of(object: aws_sdk_s3::operation::get_object::GetObjectOutput) -> Vec<u8> {
    object.body.collect().await.unwrap().into_bytes().to_vec()
}

#[tokio::test]
async fn sdk_works_in_virtual_hosted_style() {
    let node = start().await;
    let vh = virtual_client(&node);
    let path = &node.client;

    // The SDK really addresses the bucket through its host name.
    let presigned = vh
        .get_object()
        .bucket("web")
        .key("k")
        .presigned(PresigningConfig::expires_in(Duration::from_secs(60)).unwrap())
        .await
        .unwrap();
    assert!(
        presigned.uri().starts_with(&url(&node, "web", "/k?")),
        "{}",
        presigned.uri()
    );

    vh.create_bucket().bucket("web").send().await.unwrap();
    vh.head_bucket().bucket("web").send().await.unwrap();
    let buckets = vh.list_buckets().send().await.unwrap();
    assert_eq!(buckets.buckets().len(), 1);

    // Keys that look like protocol paths are still objects of the bucket.
    let keys = ["dir/a b+c.txt", "jtp/v1/capabilities", "jafari/x", "/lead"];
    for (i, key) in keys.iter().enumerate() {
        vh.put_object()
            .bucket("web")
            .key(*key)
            .body(ByteStream::from(payload(1000 + i, i as u64)))
            .send()
            .await
            .unwrap_or_else(|e| panic!("put {key}: {e:?}"));
    }
    for (i, key) in keys.iter().enumerate() {
        let expected = payload(1000 + i, i as u64);
        // Both styles see the same objects.
        for client in [&vh, path] {
            let object = client
                .get_object()
                .bucket("web")
                .key(*key)
                .send()
                .await
                .unwrap_or_else(|e| panic!("get {key}: {e:?}"));
            assert_eq!(body_of(object).await, expected, "{key}");
        }
    }
    let listed = vh
        .list_objects_v2()
        .bucket("web")
        .prefix("dir/")
        .send()
        .await
        .unwrap();
    let names: Vec<&str> = listed.contents().iter().filter_map(|o| o.key()).collect();
    assert_eq!(names, ["dir/a b+c.txt"]);

    // Multipart with a copied part, and CopyObject.
    let id = vh
        .create_multipart_upload()
        .bucket("web")
        .key("joined")
        .send()
        .await
        .unwrap()
        .upload_id()
        .unwrap()
        .to_owned();
    let first = payload(5 * 1024 * 1024, 9);
    let p1 = vh
        .upload_part()
        .bucket("web")
        .key("joined")
        .upload_id(&id)
        .part_number(1)
        .body(ByteStream::from(first.clone()))
        .send()
        .await
        .unwrap();
    let p2 = vh
        .upload_part_copy()
        .bucket("web")
        .key("joined")
        .upload_id(&id)
        .part_number(2)
        .copy_source("web/dir/a%20b%2Bc.txt")
        .copy_source_range("bytes=10-19")
        .send()
        .await
        .unwrap();
    vh.complete_multipart_upload()
        .bucket("web")
        .key("joined")
        .upload_id(&id)
        .multipart_upload(
            CompletedMultipartUpload::builder()
                .parts(
                    CompletedPart::builder()
                        .part_number(1)
                        .e_tag(p1.e_tag().unwrap())
                        .build(),
                )
                .parts(
                    CompletedPart::builder()
                        .part_number(2)
                        .e_tag(p2.copy_part_result().unwrap().e_tag().unwrap())
                        .build(),
                )
                .build(),
        )
        .send()
        .await
        .unwrap();
    vh.copy_object()
        .bucket("web")
        .key("joined-copy")
        .copy_source("web/joined")
        .send()
        .await
        .unwrap();
    let object = path
        .get_object()
        .bucket("web")
        .key("joined-copy")
        .send()
        .await
        .unwrap();
    let expected = [&first[..], &payload(1000, 0)[10..20]].concat();
    assert_eq!(body_of(object).await, expected);

    vh.delete_object()
        .bucket("web")
        .key("jtp/v1/capabilities")
        .send()
        .await
        .unwrap();
    let err = path
        .head_object()
        .bucket("web")
        .key("jtp/v1/capabilities")
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 404);
}

#[tokio::test]
async fn host_routing_presigned_urls_forms_and_cors() {
    let node = start().await;
    let vh = virtual_client(&node);
    vh.create_bucket().bucket("web").send().await.unwrap();
    vh.put_bucket_cors()
        .bucket("web")
        .cors_configuration(
            CorsConfiguration::builder()
                .cors_rules(
                    CorsRule::builder()
                        .allowed_origins(ORIGIN)
                        .allowed_methods("GET")
                        .allowed_methods("PUT")
                        .allowed_methods("POST")
                        .allowed_headers("*")
                        .expose_headers("ETag")
                        .build()
                        .unwrap(),
                )
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    let client = http(&node, &["web", "nosuch"]);

    // Presigned PUT and GET over the bucket host, with CORS headers.
    let presign = PresigningConfig::expires_in(Duration::from_secs(300)).unwrap();
    let put = vh
        .put_object()
        .bucket("web")
        .key("photos/cat.jpg")
        .presigned(presign.clone())
        .await
        .unwrap();
    let response = client
        .put(put.uri())
        .header("origin", ORIGIN)
        .body(b"meow".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .unwrap(),
        ORIGIN
    );
    let get = vh
        .get_object()
        .bucket("web")
        .key("photos/cat.jpg")
        .presigned(presign)
        .await
        .unwrap();
    let response = client.get(get.uri()).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"meow");
    // A presigned URL is bound to its host: the same path and query on the
    // path-style host is a different request.
    let (_, query) = get.uri().split_once('?').unwrap();
    let response = reqwest::get(format!("{}/web/photos/cat.jpg?{query}", node.endpoint))
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("<Code>SignatureDoesNotMatch</Code>")
    );

    // CORS preflight on the bucket host.
    let response = client
        .request(
            reqwest::Method::OPTIONS,
            url(&node, "web", "/photos/cat.jpg"),
        )
        .header("origin", ORIGIN)
        .header("access-control-request-method", "PUT")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .unwrap(),
        ORIGIN
    );

    // Browser form upload (POST policy) to the bucket host.
    let content = payload(700, 7);
    let fields = signed_fields(&[
        json!({ "bucket": "web" }),
        json!(["starts-with", "$key", "forms/"]),
        json!({ "success_action_status": "201" }),
    ]);
    let mut form = vec![
        ("key".to_owned(), "forms/${filename}".to_owned()),
        ("success_action_status".to_owned(), "201".to_owned()),
    ];
    form.extend(fields);
    let response = client
        .post(url(&node, "web", "/"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header("origin", ORIGIN)
        .body(form_body(&form, "avatar.png", &content))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    let location = response
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(location, url(&node, "web", "/forms/avatar.png"));
    let object = node
        .client
        .get_object()
        .bucket("web")
        .key("forms/avatar.png")
        .send()
        .await
        .unwrap();
    assert_eq!(body_of(object).await, content);

    // Bucket hosts go to S3 before the JTP routes: an anonymous read of a
    // key named like a JTP endpoint is an S3 decision, not JTP's JSON.
    let response = client
        .get(url(&node, "web", "/jtp/v1/capabilities"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("<Code>AccessDenied</Code>")
    );
    let response = reqwest::get(format!("{}/jtp/v1/capabilities", node.endpoint))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(json_of(response).await["protocol"], "jtp");

    let response = client.get(url(&node, "nosuch", "/k")).send().await.unwrap();
    assert_eq!(response.status(), 404);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("<Code>NoSuchBucket</Code>")
    );

    // Host names are case-insensitive; labels that are not bucket names are
    // refused instead of falling back to path style.
    let raw = |host: &str| {
        reqwest::Client::new()
            .get(format!("{}/k", node.endpoint))
            .header("host", host.to_owned())
            .send()
    };
    let response = raw(&format!("NoSuch.LocalHost:{}", data_addr(&node).port()))
        .await
        .unwrap();
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("<Code>NoSuchBucket</Code>")
    );
    for host in ["-web.localhost", "a_b.localhost", "xn--web.localhost:1"] {
        let response = raw(host).await.unwrap();
        assert_eq!(response.status(), 400, "{host}");
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains("<Code>InvalidBucketName</Code>"),
            "{host}"
        );
    }
}

/// Fields of a SigV4 POST policy signed with the root key.
fn signed_fields(conditions: &[Value]) -> Vec<(String, String)> {
    let now = Utc::now();
    let date = now.format("%Y%m%d").to_string();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let credential = format!("{ACCESS_KEY}/{date}/{REGION}/s3/aws4_request");
    let mut all = conditions.to_vec();
    all.push(json!({ "x-amz-credential": credential }));
    all.push(json!({ "x-amz-algorithm": "AWS4-HMAC-SHA256" }));
    all.push(json!({ "x-amz-date": amz_date }));
    let policy = json!({
        "expiration": (now + chrono::Duration::minutes(10))
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        "conditions": all,
    });
    let policy = base64::engine::general_purpose::STANDARD.encode(policy.to_string());
    let scope = CredentialScope {
        date,
        region: REGION.into(),
        service: "s3".into(),
    };
    let signature = sign_post_policy(SECRET_KEY, &scope, &policy);
    vec![
        ("x-amz-credential".into(), credential),
        ("x-amz-algorithm".into(), "AWS4-HMAC-SHA256".into()),
        ("x-amz-date".into(), amz_date),
        ("policy".into(), policy),
        ("x-amz-signature".into(), signature),
    ]
}

const BOUNDARY: &str = "----JafariFormBoundaryVirtualHost";

fn form_body(fields: &[(String, String)], file_name: &str, content: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"{file_name}\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}
