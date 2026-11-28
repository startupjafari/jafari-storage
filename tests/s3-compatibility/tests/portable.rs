//! Portable Objects: an external backend (here another Jafari node, the
//! "remote node" kind), migrations (move, rollback, copy, recall),
//! residency rules, and the Smart Cache serving migrated data.

mod common;

use std::time::Duration;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use serde_json::{Value, json};

async fn admin(node: &TestNode, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let client = reqwest::Client::new();
    let url = format!("{}{path}", node.admin);
    let mut request = match method {
        "POST" => client.post(url),
        "PUT" => client.put(url),
        "DELETE" => client.delete(url),
        "PATCH" => client.patch(url),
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

async fn archived(remote: &TestNode) -> Vec<String> {
    remote
        .client
        .list_objects_v2()
        .bucket("archive")
        .send()
        .await
        .unwrap()
        .contents()
        .iter()
        .filter_map(|o| o.key().map(str::to_owned))
        .collect()
}

/// Run migration passes until `id` settles.
async fn settle(node: &TestNode, id: &str) -> Value {
    for _ in 0..50 {
        storage_cluster::migrate::migration_pass(
            &node.runtime().placement,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        let (_, m) = admin(node, "GET", &format!("/admin/v1/migrations/{id}"), None).await;
        if !matches!(m["state"].as_str(), Some("running" | "rolling-back")) {
            return m;
        }
    }
    panic!("migration {id} did not settle");
}

#[tokio::test]
async fn backends_migrations_residency_and_cache() {
    let remote = TestNode::start().await;
    remote.bucket("archive").await;
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.encryption.enabled = true;
        c.cluster.jurisdiction = "kz".into();
        c.portable.migration_interval_secs = 3600;
    })
    .await;
    node.bucket("docs").await;
    let text: Vec<u8> = b"confidential quarterly numbers\n".repeat(8000);
    let photo = payload(300_000, 7);
    for (key, body, ct) in [
        ("reports/q3.txt", text.clone(), "text/plain"),
        ("img/photo.jpg", photo.clone(), "image/jpeg"),
        (
            "keep/other.bin",
            payload(5_000, 8),
            "application/octet-stream",
        ),
    ] {
        node.client
            .put_object()
            .bucket("docs")
            .key(key)
            .content_type(ct)
            .body(ByteStream::from(body))
            .send()
            .await
            .unwrap();
    }
    assert_eq!(local_blob_files(&node), 3);

    // Register the backend (credentials are checked, then sealed).
    let backend = |secret: &str| {
        json!({
            "name": "archive", "kind": "jafari", "endpoint": remote.endpoint,
            "bucket": "archive", "accessKey": ACCESS_KEY, "secretKey": secret,
            "jurisdiction": "eu",
        })
    };
    let (status, _) = admin(&node, "POST", "/admin/v1/backends", Some(backend("wrong"))).await;
    assert_eq!(
        status, 502,
        "unreachable or refused backends are not registered"
    );
    let (status, created) = admin(
        &node,
        "POST",
        "/admin/v1/backends",
        Some(backend(SECRET_KEY)),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert!(created.get("secretKey").is_none());
    let backend_id = created["id"].as_str().unwrap().to_owned();
    let (_, check) = admin(
        &node,
        "POST",
        &format!("/admin/v1/backends/{backend_id}/check"),
        None,
    )
    .await;
    assert_eq!(check["reachable"], true);

    // Residency: the bucket may only live in kz; the backend is in eu.
    let (status, rule) = admin(
        &node,
        "PUT",
        "/admin/v1/buckets/docs/residency",
        Some(json!({ "allowed": ["kz"] })),
    )
    .await;
    assert_eq!((status, rule["violations"].as_u64()), (200, Some(0)));
    let start = |mode: &str, prefix: &str| json!({ "bucket": "docs", "prefix": prefix, "backend": "archive", "mode": mode });
    let (status, refused) = admin(
        &node,
        "POST",
        "/admin/v1/migrations",
        Some(start("move", "")),
    )
    .await;
    assert_eq!(
        (status, refused["error"]["code"].as_str()),
        (409, Some("ResidencyViolation"))
    );
    admin(
        &node,
        "PUT",
        "/admin/v1/buckets/docs/residency",
        Some(json!({ "allowed": ["kz", "eu"] })),
    )
    .await;

    // Move everything but keep/: copies go to the backend, local ones go.
    let (status, m) = admin(
        &node,
        "POST",
        "/admin/v1/migrations",
        Some(start("move", "reports/")),
    )
    .await;
    assert_eq!(status, 201, "{m}");
    let id = m["id"].as_str().unwrap().to_owned();
    // Paused migrations do nothing until resumed.
    admin(
        &node,
        "POST",
        &format!("/admin/v1/migrations/{id}/pause"),
        None,
    )
    .await;
    storage_cluster::migrate::migration_pass(&node.runtime().placement, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(archived(&remote).await.is_empty());
    admin(
        &node,
        "POST",
        &format!("/admin/v1/migrations/{id}/resume"),
        None,
    )
    .await;
    let done = settle(&node, &id).await;
    assert_eq!(done["state"], "completed", "{done}");
    assert_eq!(done["objects"], 1);
    let (_, m2) = admin(
        &node,
        "POST",
        "/admin/v1/migrations",
        Some(start("move", "img/")),
    )
    .await;
    settle(&node, m2["id"].as_str().unwrap()).await;

    assert_eq!(archived(&remote).await.len(), 2);
    assert_eq!(
        local_blob_files(&node),
        1,
        "only keep/other.bin stays local"
    );
    // The backend holds ciphertext only.
    for key in archived(&remote).await {
        let bytes = get(&remote, "archive", &key).await;
        assert_eq!(&bytes[..4], b"JSB1");
        assert!(!bytes.windows(12).any(|w| w == b"confidential"));
    }

    // Reads come back through L2, verified; ranges too.
    assert_eq!(get(&node, "docs", "reports/q3.txt").await, text);
    let range = node
        .client
        .get_object()
        .bucket("docs")
        .key("img/photo.jpg")
        .range("bytes=100000-100099")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(&range[..], &photo[100_000..100_100]);
    let (_, cache) = admin(&node, "GET", "/admin/v1/cache", None).await;
    assert!(cache["l2"]["entries"].as_u64().unwrap() >= 2, "{cache}");
    let (_, detail) = admin(
        &node,
        "GET",
        "/admin/v1/buckets/docs/object?key=reports/q3.txt",
        None,
    )
    .await;
    let locations = detail["segments"][0]["locations"].as_array().unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0]["location"], format!("backend:{backend_id}"));

    // The backend cannot be removed while it holds data.
    let (status, _) = admin(
        &node,
        "DELETE",
        &format!("/admin/v1/backends/{backend_id}"),
        None,
    )
    .await;
    assert_eq!(status, 409);

    // Rollback of the first move brings reports/ home and empties its
    // backend copies.
    admin(
        &node,
        "POST",
        &format!("/admin/v1/migrations/{id}/rollback"),
        None,
    )
    .await;
    let rolled = settle(&node, &id).await;
    assert_eq!(rolled["state"], "rolled-back", "{rolled}");
    assert_eq!(archived(&remote).await.len(), 1);
    assert_eq!(local_blob_files(&node), 2);
    node.runtime().placement.l2().purge();
    assert_eq!(get(&node, "docs", "reports/q3.txt").await, text);

    // Copy keeps local copies; recall drops the backend ones.
    let (_, copy) = admin(
        &node,
        "POST",
        "/admin/v1/migrations",
        Some(start("copy", "keep/")),
    )
    .await;
    settle(&node, copy["id"].as_str().unwrap()).await;
    assert_eq!(archived(&remote).await.len(), 2);
    assert_eq!(local_blob_files(&node), 2);

    // Tightening residency reports copies outside the allowed places.
    let (_, rule) = admin(
        &node,
        "PUT",
        "/admin/v1/buckets/docs/residency",
        Some(json!({ "allowed": ["kz"] })),
    )
    .await;
    assert_eq!(rule["violations"], 2, "{rule}");
    let (_, recall) = admin(
        &node,
        "POST",
        "/admin/v1/migrations",
        Some(start("recall", "")),
    )
    .await;
    let recalled = settle(&node, recall["id"].as_str().unwrap()).await;
    assert_eq!(recalled["state"], "completed");
    assert!(archived(&remote).await.is_empty());
    assert_eq!(local_blob_files(&node), 3);
    let (_, rule) = admin(
        &node,
        "PUT",
        "/admin/v1/buckets/docs/residency",
        Some(json!({ "allowed": ["kz"] })),
    )
    .await;
    assert_eq!(rule["violations"], 0);
    assert_eq!(get(&node, "docs", "img/photo.jpg").await, photo);

    let (status, _) = admin(
        &node,
        "DELETE",
        &format!("/admin/v1/backends/{backend_id}"),
        None,
    )
    .await;
    assert_eq!(status, 204);
    let (_, audit) = admin(&node, "GET", "/admin/v1/audit?action=migration.start", None).await;
    assert!(
        audit["events"].as_array().is_some_and(|e| e.len() >= 4),
        "{audit}"
    );
}

#[tokio::test]
async fn l1_serves_hot_small_objects() {
    let node = TestNode::start().await;
    node.bucket("hot").await;
    let body = payload(20_000, 3);
    node.client
        .put_object()
        .bucket("hot")
        .key("avatar.png")
        .body(ByteStream::from(body.clone()))
        .send()
        .await
        .unwrap();
    for _ in 0..4 {
        assert_eq!(get(&node, "hot", "avatar.png").await, body);
    }
    let (_, cache) = admin(&node, "GET", "/admin/v1/cache", None).await;
    assert!(cache["l1"]["hits"].as_u64().unwrap() >= 2, "{cache}");
    assert_eq!(cache["l1"]["entries"], 1);
    // Ranges of a cached blob come from memory too.
    let part = node
        .client
        .get_object()
        .bucket("hot")
        .key("avatar.png")
        .range("bytes=10-19")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(&part[..], &body[10..20]);
    let (status, _) = admin(&node, "POST", "/admin/v1/cache/purge", None).await;
    assert_eq!(status, 200);
    let (_, cache) = admin(&node, "GET", "/admin/v1/cache", None).await;
    assert_eq!(cache["l1"]["entries"], 0);
    // The node registered itself.
    let nodes = node.runtime().metadata.list_nodes().await.unwrap();
    assert_eq!(nodes.len(), 1);
    let (_, cluster) = admin(&node, "GET", "/admin/v1/cluster", None).await;
    assert_eq!(cluster["enabled"], false);
    assert_eq!(cluster["nodes"][0]["live"], true);
    // Transcoding only runs in a cluster; standalone it reports the
    // (replicated) policy and no work.
    let (status, transcoding) = admin(&node, "GET", "/admin/v1/cluster/transcoding", None).await;
    assert_eq!(status, 200);
    assert_eq!(transcoding["cluster"], false);
    assert_eq!(transcoding["policies"]["default"], "replicas");
    assert_eq!(transcoding["status"]["enabled"], false);
    assert_eq!(transcoding["status"]["totals"]["toShards"], 0);
}
