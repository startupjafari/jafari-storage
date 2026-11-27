//! Jafari Intent end to end: policies, outbox-driven media jobs (libvips,
//! FFmpeg), manifests, adaptive and instant delivery, expiry.
//!
//! Skipped when libvips, FFmpeg or prlimit are not installed.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use serde_json::{Value, json};
use storage_core::ports::MetadataStore;

fn tools_available() -> bool {
    ["vips", "vipsheader", "ffmpeg", "ffprobe", "prlimit"]
        .iter()
        .all(|t| {
            Command::new("which")
                .arg(t)
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn ffmpeg(args: &[&str]) {
    let ok = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "ffmpeg {args:?}");
}

fn test_image(dir: &Path, w: u32, h: u32) -> Vec<u8> {
    let out = dir.join(format!("img-{w}x{h}.jpg"));
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc=size={w}x{h}"),
        "-frames:v",
        "1",
        out.to_str().unwrap(),
    ]);
    std::fs::read(out).unwrap()
}

fn test_video(dir: &Path) -> Vec<u8> {
    let out = dir.join("clip.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=duration=2:size=640x360:rate=25",
        "-f",
        "lavfi",
        "-i",
        "sine=duration=2",
        "-c:v",
        "libx264",
        "-c:a",
        "aac",
        "-shortest",
        out.to_str().unwrap(),
    ]);
    std::fs::read(out).unwrap()
}

async fn node(jobs_poll_ms: u64) -> TestNode {
    TestNode::start_with(tempfile::tempdir().unwrap(), move |c| {
        c.maintenance.outbox_poll_interval_ms = 20;
        c.jobs.poll_interval_ms = jobs_poll_ms;
    })
    .await
}

async fn upload(node: &TestNode, bucket: &str, key: &str, body: Vec<u8>, ct: &str, intent: &str) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .content_type(ct)
        .body(ByteStream::from(body))
        .customize()
        .mutate_request({
            let intent = intent.to_owned();
            move |r| {
                r.headers_mut().insert("x-jafari-intent", intent.clone());
            }
        })
        .send()
        .await
        .unwrap();
}

async fn manifest(node: &TestNode, bucket: &str, key: &str) -> Value {
    let (status, body) = jtp(
        node,
        "GET",
        &format!("/jtp/v1/manifests/{bucket}/{key}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body
}

/// Poll the manifest until `done` holds.
async fn wait_manifest(
    node: &TestNode,
    bucket: &str,
    key: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    for _ in 0..600 {
        let m = manifest(node, bucket, key).await;
        if done(&m) {
            return m;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "manifest never settled: {}",
        manifest(node, bucket, key).await
    );
}

/// A signed GET with extra (unsigned) client-hint headers.
async fn deliver(node: &TestNode, path: &str, headers: &[(&str, &str)]) -> reqwest::Response {
    signed_request_with_headers("GET", &format!("{}{path}", node.endpoint), headers).await
}

async fn signed_request_with_headers(
    method: &str,
    url: &str,
    extra: &[(&str, &str)],
) -> reqwest::Response {
    use aws_credential_types::Credentials;
    use aws_sigv4::http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    };
    use aws_sigv4::sign::v4;
    let identity = Credentials::new(ACCESS_KEY, SECRET_KEY, None, None, "test").into();
    let mut settings = SigningSettings::default();
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(REGION)
        .name("s3")
        .time(std::time::SystemTime::now())
        .settings(settings)
        .build()
        .unwrap()
        .into();
    let host = url.split("://").nth(1).unwrap().split('/').next().unwrap();
    let signable = SignableRequest::new(
        method,
        url,
        [("host", host)].into_iter(),
        SignableBody::Bytes(&[]),
    )
    .unwrap();
    let (instructions, _) = sign(signable, &params).unwrap().into_parts();
    let mut request = http::Request::builder()
        .method(method)
        .uri(url)
        .body(())
        .unwrap();
    instructions.apply_to_request_http1x(&mut request);
    let mut builder = reqwest::Client::new().get(url);
    for (name, value) in request.headers() {
        builder = builder.header(name.as_str(), value.to_str().unwrap());
    }
    for (k, v) in extra {
        builder = builder.header(*k, *v);
    }
    builder.send().await.unwrap()
}

fn variant<'a>(m: &'a Value, name: &str) -> &'a Value {
    m["variants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == name)
        .unwrap_or_else(|| panic!("variant {name} in {m}"))
}

#[tokio::test]
async fn avatar_pipeline_manifest_and_adaptive_delivery() {
    if !tools_available() {
        eprintln!("skipping: media tools not installed");
        return;
    }
    let node = node(20).await;
    node.bucket("users").await;
    let dir = tempfile::tempdir().unwrap();
    upload(
        &node,
        "users",
        "u/42.jpg",
        test_image(dir.path(), 1200, 900),
        "image/jpeg",
        "avatar",
    )
    .await;

    let m = wait_manifest(&node, "users", "u/42.jpg", |m| m["status"] == "ready").await;
    assert_eq!(m["intent"], "avatar");
    assert_eq!(m["policyVersion"], 0, "built-in policy");
    assert_eq!(m["media"]["kind"], "image");
    assert_eq!(
        (m["media"]["width"].as_u64(), m["media"]["height"].as_u64()),
        (Some(1200), Some(900))
    );
    assert_eq!(
        m["media"]["placeholder"]["blurhash"]
            .as_str()
            .unwrap()
            .len(),
        28
    );
    assert!(
        m["media"]["placeholder"]["thumbhash"]
            .as_str()
            .unwrap()
            .len()
            > 10
    );
    for (name, side) in [("s64", 64), ("s128", 128), ("s256", 256), ("s512", 512)] {
        let v = variant(&m, name);
        assert_eq!(
            (v["width"].as_u64(), v["height"].as_u64()),
            (Some(side), Some(side)),
            "{v}"
        );
        assert_eq!(v["contentType"], "image/webp");
        assert_eq!(v["ready"], true);
    }
    assert_eq!(variant(&m, "s256-avif")["contentType"], "image/avif");
    assert!(m["srcset"].as_str().unwrap().contains("128w"));
    assert_eq!(m["cacheControl"], "public, max-age=31536000, immutable");

    // 64 CSS px on a 2x screen, WebP-capable browser: the 128 px WebP.
    let r = deliver(
        &node,
        "/jtp/v1/delivery/users/u/42.jpg?w=64&dpr=2",
        &[("accept", "image/webp,image/*")],
    )
    .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-jafari-variant"], "s128");
    assert_eq!(r.headers()["content-type"], "image/webp");
    assert!(r.headers()["vary"].to_str().unwrap().contains("Accept"));
    let etag = r.headers()["etag"].to_str().unwrap().to_owned();
    let body = r.bytes().await.unwrap();
    assert_eq!(&body[..4], b"RIFF");
    assert_eq!(&body[8..12], b"WEBP");

    // AVIF-capable at 256 px: the AVIF rendition; client hints work too.
    let r = deliver(
        &node,
        "/jtp/v1/delivery/users/u/42.jpg",
        &[("accept", "image/avif,image/webp"), ("sec-ch-width", "256")],
    )
    .await;
    assert_eq!(r.headers()["x-jafari-variant"], "s256-avif");

    // Conditional and ranged requests.
    let r = deliver(
        &node,
        "/jtp/v1/delivery/users/u/42.jpg?w=64&dpr=2",
        &[("accept", "image/webp"), ("if-none-match", &etag)],
    )
    .await;
    assert_eq!(r.status(), 304);
    let r = deliver(
        &node,
        "/jtp/v1/delivery/users/u/42.jpg?variant=s512",
        &[("range", "bytes=0-3")],
    )
    .await;
    assert_eq!(r.status(), 206);
    assert_eq!(r.bytes().await.unwrap().as_ref(), b"RIFF");

    // Explain mode shows the scoring; unknown renditions are refused.
    let (status, explain) = jtp(
        &node,
        "GET",
        "/jtp/v1/delivery/users/u/42.jpg?w=500&formats=webp&explain=true",
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(explain["selection"]["chosen"], "s512");
    assert!(explain["selection"]["candidates"].as_array().unwrap().len() >= 5);
    let (status, _) = jtp(
        &node,
        "GET",
        "/jtp/v1/delivery/users/u/42.jpg?variant=w9999",
        None,
    )
    .await;
    assert_eq!(status, 400);

    // Deleting the object releases every rendition's blob.
    node.client
        .delete_object()
        .bucket("users")
        .key("u/42.jpg")
        .send()
        .await
        .unwrap();
    let stats = node.runtime().metadata.stats().await.unwrap();
    assert_eq!(stats.garbage_blobs, 6, "original + 5 renditions await GC");
}

#[tokio::test]
async fn accept_rules_and_custom_policies() {
    if !tools_available() {
        return;
    }
    let node = node(20).await;
    node.bucket("docs").await;
    // The avatar policy accepts images only.
    let err = node
        .client
        .put_object()
        .bucket("docs")
        .key("cv.pdf")
        .content_type("application/pdf")
        .body(ByteStream::from_static(b"%PDF-1.4"))
        .customize()
        .mutate_request(|r| {
            r.headers_mut().insert("x-jafari-intent", "avatar");
        })
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "InvalidRequest");

    // A custom intent: versioned, validated, audited, listed in the registry.
    let admin = node.admin.clone();
    let put = |body: Value| {
        let url = format!("{admin}/admin/v1/intents/product-shot");
        async move {
            reqwest::Client::new()
                .put(url)
                .bearer_auth(ADMIN_TOKEN)
                .body(body.to_string())
                .send()
                .await
                .unwrap()
        }
    };
    let bad = put(
        json!({ "image": { "variants": [{ "name": "x", "width": 99999, "format": "webp" }] } }),
    )
    .await;
    assert_eq!(bad.status(), 400);
    let v1 = json_of(put(json!({ "accept": { "maxBytes": 100 } })).await).await;
    assert_eq!(v1["version"], 1);
    let v2 = json_of(
        put(json!({
            "accept": { "contentTypes": ["image/*"], "maxBytes": 5_000_000 },
            "image": { "variants": [{ "name": "card", "width": 300, "height": 200, "fit": "cover", "format": "jpeg", "quality": 70 }], "placeholders": false }
        }))
        .await,
    )
    .await;
    assert_eq!(v2["version"], 2);
    let (_, registry) = jtp(&node, "GET", "/jtp/v1/intents", None).await;
    let names: Vec<&str> = registry["intents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["intent"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"avatar") && names.contains(&"product-shot"),
        "{names:?}"
    );
    let (_, history) = jtp(&node, "GET", "/jtp/v1/intents/product-shot", None).await;
    assert_eq!(history["current"]["version"], 2);
    assert_eq!(history["versions"].as_array().unwrap().len(), 2);

    let dir = tempfile::tempdir().unwrap();
    upload(
        &node,
        "docs",
        "shoe.jpg",
        test_image(dir.path(), 800, 800),
        "image/jpeg",
        "product-shot",
    )
    .await;
    let m = wait_manifest(&node, "docs", "shoe.jpg", |m| m["status"] == "ready").await;
    assert_eq!(m["policyVersion"], 2);
    let card = variant(&m, "card");
    assert_eq!(
        (
            card["width"].as_u64(),
            card["height"].as_u64(),
            card["contentType"].as_str()
        ),
        (Some(300), Some(200), Some("image/jpeg"))
    );
    assert!(
        m["media"]["placeholder"]["blurhash"].is_null(),
        "placeholders off"
    );

    // An unknown intent is plain metadata.
    upload(
        &node,
        "docs",
        "x.bin",
        b"abc".to_vec(),
        "application/octet-stream",
        "my-own-thing",
    )
    .await;
    assert_eq!(manifest(&node, "docs", "x.bin").await["status"], "none");
}

#[tokio::test]
async fn video_posters_renditions_and_kinds() {
    if !tools_available() {
        return;
    }
    let node = node(20).await;
    node.bucket("feed").await;
    let dir = tempfile::tempdir().unwrap();
    upload(
        &node,
        "feed",
        "clip.mp4",
        test_video(dir.path()),
        "video/mp4",
        "social-feed",
    )
    .await;
    let m = wait_manifest(&node, "feed", "clip.mp4", |m| m["status"] == "ready").await;
    assert_eq!(m["media"]["kind"], "video");
    assert!(m["media"]["durationMs"].as_u64().unwrap() >= 1900);
    assert!(
        m["media"]["placeholder"]["blurhash"].is_string(),
        "from the poster"
    );
    assert_eq!(variant(&m, "poster")["contentType"], "image/jpeg");
    let p360 = variant(&m, "360p");
    assert_eq!(
        (p360["width"].as_u64(), p360["height"].as_u64()),
        (Some(640), Some(360))
    );
    // 720p would upscale a 360p source: it is capped at the source height.
    assert_eq!(variant(&m, "720p")["height"], 360);
    assert_eq!(
        variant(&m, "w320")["width"],
        320,
        "image renditions of the poster"
    );

    let r = deliver(&node, "/jtp/v1/delivery/feed/clip.mp4?w=320", &[]).await;
    assert_eq!(r.headers()["content-type"], "video/mp4");
    let r = deliver(
        &node,
        "/jtp/v1/delivery/feed/clip.mp4?kind=image&w=320",
        &[("accept", "image/webp")],
    )
    .await;
    assert_eq!(r.headers()["x-jafari-variant"], "w320");
}

#[tokio::test]
async fn instant_renditions_on_first_request() {
    if !tools_available() {
        return;
    }
    // The background worker effectively never runs: delivery must render.
    let node = node(3_600_000).await;
    node.bucket("users").await;
    let dir = tempfile::tempdir().unwrap();
    upload(
        &node,
        "users",
        "a.jpg",
        test_image(dir.path(), 600, 600),
        "image/jpeg",
        "avatar",
    )
    .await;
    // Wait for the outbox to schedule the media job.
    let jobs = || async {
        json_of(
            reqwest::Client::new()
                .get(format!("{}/admin/v1/jobs", node.admin))
                .bearer_auth(ADMIN_TOKEN)
                .send()
                .await
                .unwrap(),
        )
        .await
    };
    for _ in 0..200 {
        if jobs().await["counts"]["pending"].as_u64() == Some(1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        manifest(&node, "users", "a.jpg").await["status"],
        "processing"
    );

    let r = deliver(
        &node,
        "/jtp/v1/delivery/users/a.jpg?w=128",
        &[("accept", "image/webp")],
    )
    .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["x-jafari-variant"],
        "s128",
        "rendered on demand"
    );
    let counts = jobs().await["counts"].clone();
    assert_eq!(counts["done"], 2, "media + s128: {counts}");
    assert!(
        counts["pending"].as_u64().unwrap() >= 4,
        "the rest stays queued: {counts}"
    );
}

#[tokio::test]
async fn bad_inputs_fail_once_and_can_be_retried() {
    if !tools_available() {
        return;
    }
    let node = node(20).await;
    node.bucket("users").await;
    upload(
        &node,
        "users",
        "broken.jpg",
        b"not really a jpeg".to_vec(),
        "image/jpeg",
        "avatar",
    )
    .await;
    let m = wait_manifest(&node, "users", "broken.jpg", |m| m["status"] == "partial").await;
    assert!(m["variants"].as_array().unwrap().is_empty());
    let listing = json_of(
        reqwest::Client::new()
            .get(format!("{}/admin/v1/jobs?state=failed", node.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let job = &listing["jobs"][0];
    assert_eq!(job["action"], "media");
    assert_eq!(job["attempts"], 1, "permanent errors are not retried");
    assert!(
        job["lastError"].as_str().unwrap().contains("rejected"),
        "{job}"
    );
    // Delivery falls back to the original.
    let r = deliver(
        &node,
        "/jtp/v1/delivery/users/broken.jpg?w=64",
        &[("accept", "image/webp")],
    )
    .await;
    assert_eq!(r.headers()["x-jafari-variant"], "original");

    let retry = reqwest::Client::new()
        .post(format!("{}/admin/v1/jobs/{}/retry", node.admin, job["id"]))
        .bearer_auth(ADMIN_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), 204);
}

#[tokio::test]
async fn ephemeral_intents_expire() {
    let node = node(20).await;
    node.bucket("stories").await;
    // A story is admitted (built-in policy: images and videos)…
    upload(
        &node,
        "stories",
        "s/1.txt",
        b"x".to_vec(),
        "image/png",
        "story",
    )
    .await;
    // …and gets an expiry job a day out.
    let mut expire = None;
    for _ in 0..200 {
        let jobs = node
            .runtime()
            .metadata
            .list_jobs(&storage_core::ports::JobFilter {
                limit: 100,
                ..Default::default()
            })
            .await
            .unwrap();
        expire = jobs.into_iter().find(|j| j.job.action == "expire");
        if expire.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let expire = expire.expect("expire job scheduled");
    let due = expire.job.not_before - chrono::Utc::now();
    assert!(
        due > chrono::Duration::hours(23) && due <= chrono::Duration::hours(24),
        "{due}"
    );
    // Running it deletes the story; an overwrite would have been spared.
    assert!(node.runtime().core.expire_job(&expire).await.unwrap());
    assert!(
        node.client
            .head_object()
            .bucket("stories")
            .key("s/1.txt")
            .send()
            .await
            .is_err()
    );
    assert!(
        !node.runtime().core.expire_job(&expire).await.unwrap(),
        "idempotent"
    );
}
