//! Search: the index follows writes, overwrites and deletes through the
//! outbox; full-text (keys, metadata, tags, text content), semantic and
//! hybrid queries; results never include buckets the caller cannot list.

mod common;

use std::time::Duration;

use aws_sdk_s3::primitives::ByteStream;
use common::*;
use jafari_sdk::{Client, Config, SearchOptions};
use serde_json::{Value, json};

async fn admin_get(node: &TestNode, path: &str) -> Value {
    json_of(
        reqwest::Client::new()
            .get(format!("{}{path}", node.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await
}

async fn put(node: &TestNode, bucket: &str, key: &str, body: &[u8], ct: &str) {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .content_type(ct)
        .metadata("description", "")
        .body(ByteStream::from(body.to_vec()))
        .send()
        .await
        .unwrap();
}

/// Wait until the index holds `n` documents.
async fn indexed(node: &TestNode, n: u64) {
    for _ in 0..200 {
        let status = admin_get(node, "/admin/v1/search").await;
        if status["index"]["documents"].as_u64() == Some(n) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "index never reached {n} documents: {}",
        admin_get(node, "/admin/v1/search").await
    );
}

fn keys(results: &[jafari_sdk::SearchResult]) -> Vec<String> {
    results
        .iter()
        .map(|r| format!("{}/{}", r.bucket, r.key))
        .collect()
}

#[tokio::test]
async fn search_follows_writes_and_respects_access() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.maintenance.outbox_poll_interval_ms = 20;
    })
    .await;
    node.bucket("work").await;
    node.bucket("private").await;
    put(
        &node,
        "work",
        "notes/quarterly-report.md",
        b"# Q3\nMarketing budget for the third quarter, approved by finance.",
        "text/markdown",
    )
    .await;
    put(
        &node,
        "work",
        "docs/отчёт.txt",
        "Отчёт о продажах за квартал".as_bytes(),
        "text/plain",
    )
    .await;
    put(&node, "work", "site/index.html",
        b"<html><body><h1>Welcome</h1><p>Holiday schedule</p><script>var budget=1</script></body></html>",
        "text/html").await;
    node.client
        .put_object()
        .bucket("work")
        .key("photos/cat.jpg")
        .content_type("image/jpeg")
        .metadata("description", "a sleepy ginger cat")
        .tagging("album=pets")
        .body(ByteStream::from(payload(10_000, 1)))
        .send()
        .await
        .unwrap();
    put(
        &node,
        "private",
        "salaries.csv",
        b"name,salary,budget\nalice,9000,x",
        "text/csv",
    )
    .await;
    indexed(&node, 5).await;

    let sdk = Client::new(Config::new(&node.endpoint, ACCESS_KEY, SECRET_KEY)).unwrap();
    let text = |q: &'static str| {
        let sdk = &sdk;
        async move {
            sdk.search(
                q,
                &SearchOptions {
                    mode: Some("text".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        }
    };
    let hits = text("budget").await;
    let mut found = keys(&hits);
    found.sort();
    assert_eq!(
        found,
        vec!["private/salaries.csv", "work/notes/quarterly-report.md"]
    );
    assert_eq!(hits.len(), 2, "scripts are not content: {hits:?}");
    assert!(
        hits.iter()
            .any(|h| h.snippet.as_deref().is_some_and(|s| s.contains("[budget]")))
    );
    assert_eq!(
        keys(&text("ginger").await),
        vec!["work/photos/cat.jpg"],
        "metadata"
    );
    assert_eq!(
        keys(&text("pets").await),
        vec!["work/photos/cat.jpg"],
        "tags"
    );
    assert_eq!(
        keys(&text("отчет").await),
        vec!["work/docs/отчёт.txt"],
        "ё folded, key words"
    );
    assert_eq!(
        keys(&text("holiday").await),
        vec!["work/site/index.html"],
        "HTML text"
    );
    assert_eq!(
        keys(&text("quarter rep").await),
        vec!["work/notes/quarterly-report.md"],
        "prefixes"
    );

    // Semantic (hashing embedder): typos still find the report.
    let semantic = sdk
        .search(
            "markting budgte quartr",
            &SearchOptions {
                mode: Some("semantic".into()),
                bucket: Some("work".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(semantic[0].key, "notes/quarterly-report.md", "{semantic:?}");
    let hybrid = sdk
        .search("budget", &SearchOptions::default())
        .await
        .unwrap();
    assert!(!hybrid.is_empty());

    // Filters.
    let scoped = sdk
        .search(
            "budget",
            &SearchOptions {
                bucket: Some("private".into()),
                mode: Some("text".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(keys(&scoped), vec!["private/salaries.csv"]);

    // A key scoped to `work` never sees `private`, even without a bucket filter.
    let created = json_of(
        with_json(
            reqwest::Client::new()
                .post(format!("{}/admin/v1/access-keys", node.admin))
                .bearer_auth(ADMIN_TOKEN),
            json!({ "role": "read-only", "bucketScope": ["work"] }),
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    let limited = Client::new(Config::new(
        &node.endpoint,
        created["accessKeyId"].as_str().unwrap(),
        created["secretAccessKey"].as_str().unwrap(),
    ))
    .unwrap();
    let seen = limited
        .search(
            "budget",
            &SearchOptions {
                mode: Some("text".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(keys(&seen), vec!["work/notes/quarterly-report.md"]);
    assert!(
        limited
            .search(
                "budget",
                &SearchOptions {
                    bucket: Some("private".into()),
                    ..Default::default()
                }
            )
            .await
            .is_err(),
        "an explicit foreign bucket is refused"
    );

    // Overwrite and delete update the index.
    put(
        &node,
        "work",
        "notes/quarterly-report.md",
        b"Revised forecast",
        "text/markdown",
    )
    .await;
    node.client
        .delete_object()
        .bucket("private")
        .key("salaries.csv")
        .send()
        .await
        .unwrap();
    indexed(&node, 4).await;
    for _ in 0..100 {
        if text("budget").await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(text("budget").await.is_empty());
    assert_eq!(
        keys(&text("forecast").await),
        vec!["work/notes/quarterly-report.md"]
    );

    // Admin: status, query, reindex (nothing changed).
    let status = admin_get(&node, "/admin/v1/search").await;
    assert_eq!(status["embedder"], "hashing-384");
    assert_eq!(status["index"]["embedded"], 4);
    let found = admin_get(&node, "/admin/v1/search/query?q=ginger&mode=text").await;
    assert_eq!(found["results"][0]["key"], "photos/cat.jpg");
    let report = json_of(
        reqwest::Client::new()
            .post(format!("{}/admin/v1/search/reindex?wait=true", node.admin))
            .bearer_auth(ADMIN_TOKEN)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(report["indexed"], 0, "{report}");
    assert_eq!(report["unchanged"], 4);
    let caps = json_of(
        reqwest::get(format!("{}/jtp/v1/capabilities", node.endpoint))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(caps["features"]["semanticSearch"], true);
}

/// Above `search.ann.threshold` vectors, semantic queries are answered from
/// the HNSW graph: same results, filters and access rules, deletions never
/// returned.
#[tokio::test]
async fn semantic_search_uses_the_vector_index_above_the_threshold() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.maintenance.outbox_poll_interval_ms = 20;
        c.search.ann.threshold = 20;
    })
    .await;
    node.bucket("library").await;
    node.bucket("vault").await;
    let topics = [
        "astronomy telescope galaxy orbit",
        "cooking recipe garlic oven",
        "football match goal stadium",
        "gardening tomato soil compost",
        "chemistry molecule reaction acid",
    ];
    for i in 0..40 {
        let text = format!("{} notes part {i}", topics[i % topics.len()]);
        put(
            &node,
            "library",
            &format!("notes/{i:02}.txt"),
            text.as_bytes(),
            "text/plain",
        )
        .await;
    }
    put(
        &node,
        "library",
        "finance/quarterly-budget.txt",
        b"Marketing budget for the third quarter, approved by finance.",
        "text/plain",
    )
    .await;
    put(
        &node,
        "vault",
        "finance/salaries.txt",
        b"Marketing budget salaries for the third quarter.",
        "text/plain",
    )
    .await;
    indexed(&node, 42).await;

    let sdk = Client::new(Config::new(&node.endpoint, ACCESS_KEY, SECRET_KEY)).unwrap();
    let semantic = |q: &'static str, bucket: Option<&'static str>| {
        let sdk = &sdk;
        async move {
            sdk.search(
                q,
                &SearchOptions {
                    mode: Some("semantic".into()),
                    bucket: bucket.map(Into::into),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        }
    };
    // The first query is exact and starts building the graph.
    let exact = semantic("markting budgte quartr", Some("library")).await;
    assert_eq!(exact[0].key, "finance/quarterly-budget.txt", "{exact:?}");
    let mut ready = false;
    for _ in 0..200 {
        let status = admin_get(&node, "/admin/v1/search").await;
        if status["ann"]["indexes"].as_array().is_some_and(|a| {
            a.iter()
                .any(|i| i["state"] == "ready" && i["vectors"] == 42)
        }) {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "{}", admin_get(&node, "/admin/v1/search").await);
    let approximate = semantic("markting budgte quartr", Some("library")).await;
    // Same ranking as exact search (documents with equal scores may come in
    // another order).
    assert_eq!(approximate[0].key, "finance/quarterly-budget.txt");
    assert_eq!(approximate.len(), exact.len());
    for (a, e) in approximate.iter().zip(&exact) {
        assert!(
            (a.score - e.score).abs() < 1e-9,
            "{approximate:?} vs {exact:?}"
        );
    }
    let all = semantic("markting budgte quartr", None).await;
    assert!(keys(&all).contains(&"vault/finance/salaries.txt".to_owned()));
    let metrics = reqwest::get(format!("{}/metrics", node.admin))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("jafari_search_vector_queries_total{path=\"ann\"}"),
        "the graph answered"
    );

    // A key scoped to `library` never sees `vault` through the graph either.
    let created = json_of(
        with_json(
            reqwest::Client::new()
                .post(format!("{}/admin/v1/access-keys", node.admin))
                .bearer_auth(ADMIN_TOKEN),
            json!({ "role": "read-only", "bucketScope": ["library"] }),
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    let limited = Client::new(Config::new(
        &node.endpoint,
        created["accessKeyId"].as_str().unwrap(),
        created["secretAccessKey"].as_str().unwrap(),
    ))
    .unwrap();
    let seen = limited
        .search(
            "markting budgte quartr",
            &SearchOptions {
                mode: Some("semantic".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!seen.is_empty() && seen.iter().all(|h| h.bucket == "library"));

    // Deleted documents are never returned.
    node.client
        .delete_object()
        .bucket("library")
        .key("finance/quarterly-budget.txt")
        .send()
        .await
        .unwrap();
    indexed(&node, 41).await;
    let after = semantic("markting budgte quartr", Some("library")).await;
    assert!(
        after
            .iter()
            .all(|h| h.key != "finance/quarterly-budget.txt"),
        "{after:?}"
    );
}

/// Every result of a query, page by page.
async fn all_pages(sdk: &Client, q: &str, mut options: SearchOptions) -> (Vec<String>, usize) {
    let mut keys = Vec::new();
    let mut pages = 0;
    loop {
        let page = sdk.search_page(q, &options).await.unwrap();
        pages += 1;
        assert!(page.results.len() <= options.limit.unwrap_or(20) as usize);
        keys.extend(page.results.iter().map(|r| r.key.clone()));
        match page.next {
            Some(next) => options.after = Some(next),
            None => return (keys, pages),
        }
        assert!(pages < 50, "pagination must end");
    }
}

#[tokio::test]
async fn search_pages_through_every_result_once() {
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.maintenance.outbox_poll_interval_ms = 20;
    })
    .await;
    node.bucket("many").await;
    for i in 0..25 {
        put(
            &node,
            "many",
            &format!("notes/n{i:02}.txt"),
            format!("budget line {i} {}", "and more words ".repeat(i)).as_bytes(),
            "text/plain",
        )
        .await;
    }
    put(
        &node,
        "many",
        "other.txt",
        b"nothing relevant",
        "text/plain",
    )
    .await;
    indexed(&node, 26).await;

    let sdk = Client::new(Config::new(&node.endpoint, ACCESS_KEY, SECRET_KEY)).unwrap();
    for mode in ["text", "keyword", "semantic", "hybrid"] {
        let options = SearchOptions {
            mode: Some(mode.into()),
            prefix: Some("notes/".into()),
            limit: Some(10),
            ..Default::default()
        };
        let (keys, pages) = all_pages(&sdk, "budget", options.clone()).await;
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), keys.len(), "{mode}: no result twice");
        let every = sdk.search_all("budget", &options).await.unwrap();
        assert_eq!(
            every.iter().map(|r| r.key.clone()).collect::<Vec<_>>(),
            keys
        );
        // Pages join up into the ranking a single request returns.
        let whole = sdk
            .search(
                "budget",
                &SearchOptions {
                    limit: Some(100),
                    ..options.clone()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            keys,
            whole.iter().map(|r| r.key.clone()).collect::<Vec<_>>(),
            "{mode}"
        );
        if mode == "text" || mode == "keyword" {
            assert_eq!((keys.len(), pages), (25, 3), "{mode}");
        }
    }

    // A cursor only continues its own query.
    let first = sdk
        .search_page(
            "budget",
            &SearchOptions {
                mode: Some("text".into()),
                limit: Some(5),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let cursor = first.next.clone().expect("more pages");
    for wrong in [
        SearchOptions {
            mode: Some("hybrid".into()),
            limit: Some(5),
            after: Some(cursor.clone()),
            ..Default::default()
        },
        SearchOptions {
            mode: Some("text".into()),
            bucket: Some("many".into()),
            after: Some(cursor.clone()),
            ..Default::default()
        },
        SearchOptions {
            mode: Some("text".into()),
            after: Some("garbage".into()),
            ..Default::default()
        },
    ] {
        match sdk.search_page("budget", &wrong).await {
            Err(jafari_sdk::Error::Api { status, code, .. }) => {
                assert_eq!((status, code.as_str()), (400, "InvalidArgument"));
            }
            other => panic!("a foreign cursor must be refused: {other:?}"),
        }
    }
    let second = sdk
        .search_page(
            "budget",
            &SearchOptions {
                mode: Some("text".into()),
                limit: Some(5),
                after: Some(cursor),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(second.results.len(), 5);
    assert!(
        second
            .results
            .iter()
            .all(|r| first.results.iter().all(|f| f.key != r.key))
    );

    // Bounds are advertised.
    let caps = json_of(
        reqwest::get(format!("{}/jtp/v1/capabilities", node.endpoint))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(caps["search"]["maxLimit"], 100);
    assert_eq!(caps["search"]["maxResults"], 200);
}
