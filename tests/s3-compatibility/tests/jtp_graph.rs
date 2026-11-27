//! JTP object graph: relations, traversal, cycle checks, safe deletion.

mod common;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use serde_json::json;

async fn put(node: &TestNode, bucket: &str, key: &str) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from_static(b"data"))
        .send()
        .await
        .unwrap();
}

async fn relate(
    node: &TestNode,
    source: &str,
    relation: &str,
    target: &str,
) -> (u16, serde_json::Value) {
    jtp(
        node,
        "PUT",
        &format!("/jtp/v1/relations/media/{source}"),
        Some(json!({ "relation": relation, "target": { "bucket": "media", "key": target } })),
    )
    .await
}

async fn exists(node: &TestNode, key: &str) -> bool {
    node.client
        .head_object()
        .bucket("media")
        .key(key)
        .send()
        .await
        .is_ok()
}

#[tokio::test]
async fn relations_traversal_and_cycles() {
    let node = TestNode::start().await;
    node.bucket("media").await;
    for key in [
        "story/1.json",
        "photo.jpg",
        "photo/thumb.webp",
        "photo/large.avif",
        "doc.pdf",
    ] {
        put(&node, "media", key).await;
    }

    let (status, edge) = relate(&node, "photo/thumb.webp", "thumbnail_of", "photo.jpg").await;
    assert_eq!(status, 200, "{edge}");
    assert_eq!(edge["relation"], "thumbnail_of");
    assert_eq!(edge["target"]["key"], "photo.jpg");
    // Idempotent.
    assert_eq!(
        relate(&node, "photo/thumb.webp", "thumbnail_of", "photo.jpg")
            .await
            .0,
        200
    );
    relate(&node, "photo/large.avif", "variant_of", "photo.jpg").await;
    relate(&node, "story/1.json", "references", "photo.jpg").await;
    relate(&node, "doc.pdf", "related_to", "story/1.json").await;

    // A dependency cycle is refused; non-dependency cycles are fine.
    let (status, err) = relate(&node, "photo.jpg", "derived_from", "photo/thumb.webp").await;
    assert_eq!(status, 400, "{err}");
    assert!(err["error"]["message"].as_str().unwrap().contains("cycle"));
    assert!(err["error"]["requestId"].is_string());
    assert_eq!(
        relate(&node, "photo.jpg", "related_to", "story/1.json")
            .await
            .0,
        200
    );

    // Missing objects and unknown types are rejected.
    assert_eq!(
        relate(&node, "photo.jpg", "references", "nope").await.0,
        404
    );
    assert_eq!(relate(&node, "photo.jpg", "owns", "doc.pdf").await.0, 400);

    // One hop, incoming, filtered.
    let (_, page) = jtp(
        &node,
        "GET",
        "/jtp/v1/relations/media/photo.jpg?direction=in",
        None,
    )
    .await;
    assert_eq!(page["relations"].as_array().unwrap().len(), 3);
    let (_, page) = jtp(
        &node,
        "GET",
        "/jtp/v1/relations/media/photo.jpg?direction=in&relation=references",
        None,
    )
    .await;
    assert_eq!(page["relations"][0]["source"]["key"], "story/1.json");

    // Bounded traversal from the story.
    let (status, graph) = jtp(
        &node,
        "GET",
        "/jtp/v1/graph/media/story/1.json?depth=2",
        None,
    )
    .await;
    assert_eq!(status, 200, "{graph}");
    let keys: Vec<&str> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["key"].as_str().unwrap())
        .collect();
    for key in [
        "story/1.json",
        "photo.jpg",
        "doc.pdf",
        "photo/thumb.webp",
        "photo/large.avif",
    ] {
        assert!(keys.contains(&key), "{key} in {keys:?}");
    }
    assert_eq!(graph["truncated"], false);
    let (_, shallow) = jtp(
        &node,
        "GET",
        "/jtp/v1/graph/media/story/1.json?depth=1",
        None,
    )
    .await;
    assert_eq!(shallow["truncated"], true);

    // Removing an edge.
    let (status, _) = jtp(
        &node,
        "DELETE",
        "/jtp/v1/relations/media/doc.pdf?relation=related_to&targetBucket=media&targetKey=story/1.json",
        None,
    )
    .await;
    assert_eq!(status, 204);
}

#[tokio::test]
async fn safe_deletion_plans() {
    let node = TestNode::start().await;
    node.bucket("media").await;
    for key in [
        "video.mp4",
        "video/poster.jpg",
        "video/poster-small.webp",
        "video/720p.mp4",
        "post.json",
    ] {
        put(&node, "media", key).await;
    }
    relate(&node, "video/poster.jpg", "derived_from", "video.mp4").await;
    relate(
        &node,
        "video/poster-small.webp",
        "thumbnail_of",
        "video/poster.jpg",
    )
    .await;
    relate(&node, "video/720p.mp4", "variant_of", "video.mp4").await;
    relate(&node, "post.json", "references", "video.mp4").await;

    // Dry run: dependents (transitively) first, root last; the reference blocks.
    let (status, plan) = jtp(&node, "GET", "/jtp/v1/delete-plan/media/video.mp4", None).await;
    assert_eq!(status, 200, "{plan}");
    let delete: Vec<&str> = plan["delete"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["key"].as_str().unwrap())
        .collect();
    assert_eq!(delete.len(), 4);
    assert_eq!(*delete.last().unwrap(), "video.mp4");
    let pos = |k: &str| delete.iter().position(|d| *d == k).unwrap();
    assert!(pos("video/poster-small.webp") < pos("video/poster.jpg"));
    assert_eq!(plan["blockedBy"][0]["source"]["key"], "post.json");
    assert!(exists(&node, "video.mp4").await, "a plan deletes nothing");

    // Executing refuses while blocked, unless forced.
    let (status, err) = jtp(&node, "POST", "/jtp/v1/delete-plan/media/video.mp4", None).await;
    assert_eq!(
        (status, err["error"]["code"].as_str()),
        (409, Some("DeletePlanBlocked"))
    );
    let (status, done) = jtp(
        &node,
        "POST",
        "/jtp/v1/delete-plan/media/video.mp4?force=true",
        None,
    )
    .await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["deleted"], 4);
    for key in [
        "video.mp4",
        "video/poster.jpg",
        "video/poster-small.webp",
        "video/720p.mp4",
    ] {
        assert!(!exists(&node, key).await, "{key} deleted");
    }
    assert!(exists(&node, "post.json").await);
    // Its edges went with it.
    let (_, page) = jtp(&node, "GET", "/jtp/v1/relations/media/post.json", None).await;
    assert!(page["relations"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn jtp_authorization_matches_s3() {
    let node = TestNode::start().await;
    node.bucket("media").await;
    node.bucket("private").await;
    put(&node, "media", "a").await;
    put(&node, "media", "b").await;
    put(&node, "private", "secret").await;

    // Unsigned requests are anonymous: no policy, no access.
    let url = format!("{}/jtp/v1/relations/media/a", node.endpoint);
    let response = reqwest::get(&url).await.unwrap();
    assert_eq!(response.status(), 403);
    let body: serde_json::Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "AccessDenied");
    assert_eq!(body["error"]["retryable"], false);

    // A read-only key may read edges but not add them.
    let created = with_json(
        reqwest::Client::new()
            .post(format!("{}/admin/v1/access-keys", node.admin))
            .bearer_auth(ADMIN_TOKEN),
        json!({ "role": "read-only", "bucketScope": ["media"] }),
    )
    .send()
    .await
    .unwrap();
    let key = json_of(created).await;
    let (ak, sk) = (
        key["accessKeyId"].as_str().unwrap(),
        key["secretAccessKey"].as_str().unwrap(),
    );
    let get = signed_request("GET", &url, Vec::new(), ak, sk).await;
    assert_eq!(get.status(), 200);
    let add = signed_request(
        "PUT",
        &url,
        json!({ "relation": "references", "target": { "bucket": "media", "key": "b" } })
            .to_string()
            .into_bytes(),
        ak,
        sk,
    )
    .await;
    assert_eq!(add.status(), 403);
    // Its bucket scope also hides other buckets as relation targets.
    let (status, _) = jtp(
        &node,
        "PUT",
        "/jtp/v1/relations/media/a",
        Some(
            json!({ "relation": "references", "target": { "bucket": "private", "key": "secret" } }),
        ),
    )
    .await;
    assert_eq!(status, 200, "the owner may link across its buckets");
    let graph = signed_request(
        "GET",
        &format!("{}/jtp/v1/graph/media/a", node.endpoint),
        Vec::new(),
        ak,
        sk,
    )
    .await;
    let graph: serde_json::Value = serde_json::from_str(&graph.text().await.unwrap()).unwrap();
    assert_eq!(graph["redacted"], true);
    assert!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n["bucket"] != "private")
    );

    // A bad signature counts as an authentication failure.
    let forged = signed_request(
        "GET",
        &url,
        Vec::new(),
        ACCESS_KEY,
        "wrong-secret-0123456789",
    )
    .await;
    assert_eq!(forged.status(), 403);
}
