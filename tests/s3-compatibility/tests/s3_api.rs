//! S3 API compatibility, exercised through the official AWS SDK for Rust.

mod common;

use std::time::Duration;

use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{
    BucketVersioningStatus, ChecksumAlgorithm, ChecksumMode, CompletedMultipartUpload,
    CompletedPart, Delete, MetadataDirective, ObjectIdentifier, Tag, Tagging,
    VersioningConfiguration,
};
use common::*;

async fn get_bytes(node: &TestNode, bucket: &str, key: &str) -> Vec<u8> {
    node.client
        .get_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .expect("get object")
        .body
        .collect()
        .await
        .expect("read body")
        .into_bytes()
        .to_vec()
}

async fn put(node: &TestNode, bucket: &str, key: &str, data: Vec<u8>) -> String {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(ByteStream::from(data))
        .send()
        .await
        .expect("put object")
        .e_tag()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn bucket_lifecycle() {
    let node = TestNode::start().await;
    let c = &node.client;
    c.create_bucket().bucket("alpha").send().await.unwrap();
    c.create_bucket().bucket("beta").send().await.unwrap();
    c.head_bucket().bucket("alpha").send().await.unwrap();

    let names: Vec<_> = c
        .list_buckets()
        .send()
        .await
        .unwrap()
        .buckets()
        .iter()
        .filter_map(|b| b.name().map(str::to_owned))
        .collect();
    assert_eq!(names, ["alpha", "beta"]);

    let err = c.create_bucket().bucket("alpha").send().await.unwrap_err();
    assert_eq!(code_of(&err), "BucketAlreadyOwnedByYou");
    let err = c
        .create_bucket()
        .bucket("Invalid_Name")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "InvalidBucketName");

    let location = c
        .get_bucket_location()
        .bucket("alpha")
        .send()
        .await
        .unwrap();
    assert!(
        location
            .location_constraint()
            .is_none_or(|l| l.as_str().is_empty())
    );

    put(&node, "alpha", "k", b"x".to_vec()).await;
    let err = c.delete_bucket().bucket("alpha").send().await.unwrap_err();
    assert_eq!(code_of(&err), "BucketNotEmpty");
    c.delete_object()
        .bucket("alpha")
        .key("k")
        .send()
        .await
        .unwrap();
    c.delete_bucket().bucket("alpha").send().await.unwrap();
    let err = c.head_bucket().bucket("alpha").send().await.unwrap_err();
    assert_eq!(http_status(&err), 404);
}

#[tokio::test]
async fn object_roundtrip_with_metadata() {
    let node = TestNode::start().await;
    node.bucket("data").await;
    let body = b"hello, Jafari Storage".to_vec();
    let put = node
        .client
        .put_object()
        .bucket("data")
        .key("greetings/hello.txt")
        .body(ByteStream::from(body.clone()))
        .content_type("text/plain")
        .cache_control("max-age=60")
        .metadata("author", "mehman")
        .metadata("project", "studenthub")
        .send()
        .await
        .unwrap();
    // Single-part ETag is the MD5 of the content (S3 behaviour clients rely on).
    assert_eq!(
        put.e_tag(),
        Some(format!("\"{}\"", md5_hex(&body)).as_str())
    );

    let head = node
        .client
        .head_object()
        .bucket("data")
        .key("greetings/hello.txt")
        .send()
        .await
        .unwrap();
    assert_eq!(head.content_length(), Some(body.len() as i64));
    assert_eq!(head.content_type(), Some("text/plain"));
    assert_eq!(head.cache_control(), Some("max-age=60"));
    let meta = head.metadata().unwrap();
    assert_eq!(meta.get("author").map(String::as_str), Some("mehman"));
    assert_eq!(meta.get("project").map(String::as_str), Some("studenthub"));

    assert_eq!(get_bytes(&node, "data", "greetings/hello.txt").await, body);

    node.client
        .delete_object()
        .bucket("data")
        .key("greetings/hello.txt")
        .send()
        .await
        .unwrap();
    let err = node
        .client
        .get_object()
        .bucket("data")
        .key("greetings/hello.txt")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchKey");
}

#[tokio::test]
async fn empty_and_large_objects_stream_correctly() {
    let node = TestNode::start().await;
    node.bucket("data").await;
    put(&node, "data", "empty", Vec::new()).await;
    assert!(get_bytes(&node, "data", "empty").await.is_empty());

    let big = payload(24 * 1024 * 1024 + 123, 7);
    let etag = put(&node, "data", "big.bin", big.clone()).await;
    assert_eq!(etag, format!("\"{}\"", md5_hex(&big)));
    let back = get_bytes(&node, "data", "big.bin").await;
    assert_eq!(back.len(), big.len());
    assert_eq!(sha256_hex(&back), sha256_hex(&big));
}

#[tokio::test]
async fn unusual_keys_are_preserved() {
    let node = TestNode::start().await;
    node.bucket("keys").await;
    let keys = [
        "dir/sub dir/file with spaces.txt",
        "ключ/файл.txt",
        "special/!#$&'()*+,;=@[]~%25.bin",
        "trailing/slash/",
        "a//double//slashes",
        "../not-a-path-traversal",
    ];
    for (i, key) in keys.iter().enumerate() {
        put(&node, "keys", key, format!("value-{i}").into_bytes()).await;
    }
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(
            get_bytes(&node, "keys", key).await,
            format!("value-{i}").into_bytes(),
            "{key}"
        );
    }
    let listed: Vec<String> = node
        .client
        .list_objects_v2()
        .bucket("keys")
        .send()
        .await
        .unwrap()
        .contents()
        .iter()
        .filter_map(|o| o.key().map(str::to_owned))
        .collect();
    let mut expected: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
    expected.sort();
    assert_eq!(listed, expected);
}

#[tokio::test]
async fn range_requests() {
    let node = TestNode::start().await;
    node.bucket("data").await;
    let body: Vec<u8> = (0u8..100).collect();
    put(&node, "data", "digits", body.clone()).await;

    let read = |range: &'static str| {
        let client = node.client.clone();
        async move {
            client
                .get_object()
                .bucket("data")
                .key("digits")
                .range(range)
                .send()
                .await
        }
    };
    let out = read("bytes=10-19").await.unwrap();
    assert_eq!(out.content_range(), Some("bytes 10-19/100"));
    assert_eq!(
        out.body.collect().await.unwrap().into_bytes().to_vec(),
        body[10..20]
    );

    let out = read("bytes=-5").await.unwrap();
    assert_eq!(
        out.body.collect().await.unwrap().into_bytes().to_vec(),
        body[95..]
    );

    let out = read("bytes=90-").await.unwrap();
    assert_eq!(
        out.body.collect().await.unwrap().into_bytes().to_vec(),
        body[90..]
    );

    let err = read("bytes=100-200").await.unwrap_err();
    assert_eq!(http_status(&err), 416);
}

#[tokio::test]
async fn conditional_requests() {
    let node = TestNode::start().await;
    node.bucket("data").await;
    let etag = put(&node, "data", "doc", b"v1".to_vec()).await;

    let err = node
        .client
        .get_object()
        .bucket("data")
        .key("doc")
        .if_none_match(&etag)
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 304);

    let err = node
        .client
        .get_object()
        .bucket("data")
        .key("doc")
        .if_match("\"0000\"")
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 412);

    node.client
        .get_object()
        .bucket("data")
        .key("doc")
        .if_match(&etag)
        .send()
        .await
        .unwrap();

    // Conditional create: only succeeds if the key does not exist.
    let err = node
        .client
        .put_object()
        .bucket("data")
        .key("doc")
        .if_none_match("*")
        .body(ByteStream::from_static(b"v2"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 412);
    node.client
        .put_object()
        .bucket("data")
        .key("fresh")
        .if_none_match("*")
        .body(ByteStream::from_static(b"new"))
        .send()
        .await
        .unwrap();
    // If-None-Match with ETags: refused only when the current ETag matches.
    let err = node
        .client
        .put_object()
        .bucket("data")
        .key("doc")
        .if_none_match(&etag)
        .body(ByteStream::from_static(b"v3"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 412);
    node.client
        .put_object()
        .bucket("data")
        .key("doc")
        .if_none_match("\"0000\"")
        .body(ByteStream::from_static(b"v3"))
        .send()
        .await
        .unwrap();
}

#[tokio::test]
async fn list_objects_v2_prefixes_and_pagination() {
    let node = TestNode::start().await;
    node.bucket("tree").await;
    let keys = [
        "a.txt",
        "dir1/x.txt",
        "dir1/y.txt",
        "dir1/sub/z.txt",
        "dir2/q.txt",
        "m.txt",
        "z.txt",
    ];
    for key in keys {
        put(&node, "tree", key, key.as_bytes().to_vec()).await;
    }
    let c = &node.client;

    let out = c
        .list_objects_v2()
        .bucket("tree")
        .delimiter("/")
        .send()
        .await
        .unwrap();
    let objects: Vec<_> = out.contents().iter().filter_map(|o| o.key()).collect();
    let prefixes: Vec<_> = out
        .common_prefixes()
        .iter()
        .filter_map(|p| p.prefix())
        .collect();
    assert_eq!(objects, ["a.txt", "m.txt", "z.txt"]);
    assert_eq!(prefixes, ["dir1/", "dir2/"]);
    assert_eq!(out.key_count(), Some(5));

    let out = c
        .list_objects_v2()
        .bucket("tree")
        .prefix("dir1/")
        .delimiter("/")
        .send()
        .await
        .unwrap();
    let objects: Vec<_> = out.contents().iter().filter_map(|o| o.key()).collect();
    let prefixes: Vec<_> = out
        .common_prefixes()
        .iter()
        .filter_map(|p| p.prefix())
        .collect();
    assert_eq!(objects, ["dir1/x.txt", "dir1/y.txt"]);
    assert_eq!(prefixes, ["dir1/sub/"]);

    // Paginate everything two at a time, with and without a delimiter.
    for delimiter in [None, Some("/")] {
        let mut seen = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut request = c.list_objects_v2().bucket("tree").max_keys(2);
            if let Some(d) = delimiter {
                request = request.delimiter(d);
            }
            if let Some(t) = &token {
                request = request.continuation_token(t);
            }
            let page = request.send().await.unwrap();
            assert!(page.key_count().unwrap() <= 2);
            seen.extend(
                page.contents()
                    .iter()
                    .filter_map(|o| o.key().map(str::to_owned)),
            );
            seen.extend(
                page.common_prefixes()
                    .iter()
                    .filter_map(|p| p.prefix().map(str::to_owned)),
            );
            if page.is_truncated() == Some(true) {
                token = page.next_continuation_token().map(str::to_owned);
            } else {
                break;
            }
        }
        seen.sort();
        if delimiter.is_some() {
            assert_eq!(seen, ["a.txt", "dir1/", "dir2/", "m.txt", "z.txt"]);
        } else {
            let mut all: Vec<_> = keys.iter().map(|k| k.to_string()).collect();
            all.sort();
            assert_eq!(seen, all);
        }
    }

    let out = c
        .list_objects_v2()
        .bucket("tree")
        .start_after("dir2/q.txt")
        .send()
        .await
        .unwrap();
    let objects: Vec<_> = out.contents().iter().filter_map(|o| o.key()).collect();
    assert_eq!(objects, ["m.txt", "z.txt"]);
}

#[tokio::test]
async fn list_objects_v1_marker_pagination() {
    let node = TestNode::start().await;
    node.bucket("list-v1").await;
    for i in 0..7 {
        put(&node, "list-v1", &format!("obj-{i:02}"), vec![i]).await;
    }
    let mut marker: Option<String> = None;
    let mut seen = Vec::new();
    loop {
        let mut request = node.client.list_objects().bucket("list-v1").max_keys(3);
        if let Some(m) = &marker {
            request = request.marker(m);
        }
        let page = request.send().await.unwrap();
        let keys: Vec<String> = page
            .contents()
            .iter()
            .filter_map(|o| o.key().map(str::to_owned))
            .collect();
        seen.extend(keys.clone());
        if page.is_truncated() == Some(true) {
            marker = page
                .next_marker()
                .map(str::to_owned)
                .or(keys.last().cloned());
        } else {
            break;
        }
    }
    assert_eq!(seen.len(), 7);
    assert_eq!(seen[0], "obj-00");
    assert_eq!(seen[6], "obj-06");
}

#[tokio::test]
async fn multipart_upload() {
    let node = TestNode::start().await;
    node.bucket("mpu").await;
    let c = &node.client;
    let part_size = 5 * 1024 * 1024;
    let data = payload(2 * part_size + 777_777, 42);

    let upload = c
        .create_multipart_upload()
        .bucket("mpu")
        .key("video.mp4")
        .content_type("video/mp4")
        .send()
        .await
        .unwrap();
    let upload_id = upload.upload_id().unwrap().to_owned();

    let mut completed = Vec::new();
    for (index, chunk) in data.chunks(part_size).enumerate() {
        let number = index as i32 + 1;
        let part = c
            .upload_part()
            .bucket("mpu")
            .key("video.mp4")
            .upload_id(&upload_id)
            .part_number(number)
            .body(ByteStream::from(chunk.to_vec()))
            .send()
            .await
            .unwrap();
        assert_eq!(
            part.e_tag(),
            Some(format!("\"{}\"", md5_hex(chunk)).as_str())
        );
        completed.push(
            CompletedPart::builder()
                .part_number(number)
                .e_tag(part.e_tag().unwrap())
                .build(),
        );
    }

    let parts = c
        .list_parts()
        .bucket("mpu")
        .key("video.mp4")
        .upload_id(&upload_id)
        .send()
        .await
        .unwrap();
    assert_eq!(parts.parts().len(), 3);
    let uploads = c
        .list_multipart_uploads()
        .bucket("mpu")
        .send()
        .await
        .unwrap();
    assert_eq!(uploads.uploads().len(), 1);

    let done = c
        .complete_multipart_upload()
        .bucket("mpu")
        .key("video.mp4")
        .upload_id(&upload_id)
        .multipart_upload(
            CompletedMultipartUpload::builder()
                .set_parts(Some(completed))
                .build(),
        )
        .send()
        .await
        .unwrap();
    assert!(
        done.e_tag().unwrap().ends_with("-3\""),
        "{:?}",
        done.e_tag()
    );

    let head = c
        .head_object()
        .bucket("mpu")
        .key("video.mp4")
        .send()
        .await
        .unwrap();
    assert_eq!(head.content_length(), Some(data.len() as i64));
    assert_eq!(head.content_type(), Some("video/mp4"));
    let back = get_bytes(&node, "mpu", "video.mp4").await;
    assert_eq!(sha256_hex(&back), sha256_hex(&data));

    // A range spanning the part boundary.
    let out = c
        .get_object()
        .bucket("mpu")
        .key("video.mp4")
        .range(format!("bytes={}-{}", part_size - 10, part_size + 9))
        .send()
        .await
        .unwrap();
    let slice = out.body.collect().await.unwrap().into_bytes();
    assert_eq!(&slice[..], &data[part_size - 10..part_size + 10]);

    assert!(
        c.list_multipart_uploads()
            .bucket("mpu")
            .send()
            .await
            .unwrap()
            .uploads()
            .is_empty()
    );
}

#[tokio::test]
async fn multipart_validation_and_abort() {
    let node = TestNode::start().await;
    node.bucket("mpu").await;
    let c = &node.client;
    let upload_id = c
        .create_multipart_upload()
        .bucket("mpu")
        .key("small")
        .send()
        .await
        .unwrap()
        .upload_id()
        .unwrap()
        .to_owned();
    let mut parts = Vec::new();
    for number in 1..=2 {
        let part = c
            .upload_part()
            .bucket("mpu")
            .key("small")
            .upload_id(&upload_id)
            .part_number(number)
            .body(ByteStream::from(vec![b'x'; 1024]))
            .send()
            .await
            .unwrap();
        parts.push(
            CompletedPart::builder()
                .part_number(number)
                .e_tag(part.e_tag().unwrap())
                .build(),
        );
    }
    let complete = |parts: Vec<CompletedPart>| {
        c.complete_multipart_upload()
            .bucket("mpu")
            .key("small")
            .upload_id(&upload_id)
            .multipart_upload(
                CompletedMultipartUpload::builder()
                    .set_parts(Some(parts))
                    .build(),
            )
            .send()
    };
    // Non-final part below 5 MiB.
    let err = complete(parts.clone()).await.unwrap_err();
    assert_eq!(code_of(&err), "EntityTooSmall");
    // Wrong ETag.
    let bad = vec![
        CompletedPart::builder()
            .part_number(1)
            .e_tag("\"deadbeef\"")
            .build(),
    ];
    assert_eq!(code_of(&complete(bad).await.unwrap_err()), "InvalidPart");
    // Wrong order.
    let reversed: Vec<_> = parts.iter().rev().cloned().collect();
    assert_eq!(
        code_of(&complete(reversed).await.unwrap_err()),
        "InvalidPartOrder"
    );

    c.abort_multipart_upload()
        .bucket("mpu")
        .key("small")
        .upload_id(&upload_id)
        .send()
        .await
        .unwrap();
    let err = complete(parts).await.unwrap_err();
    assert_eq!(code_of(&err), "NoSuchUpload");
}

#[tokio::test]
async fn copy_object_is_independent_of_source() {
    let node = TestNode::start().await;
    node.bucket("src").await;
    node.bucket("dst").await;
    let c = &node.client;
    c.put_object()
        .bucket("src")
        .key("original")
        .body(ByteStream::from_static(b"copy me"))
        .content_type("text/plain")
        .metadata("origin", "src")
        .send()
        .await
        .unwrap();

    let copied = c
        .copy_object()
        .bucket("dst")
        .key("copy")
        .copy_source("src/original")
        .send()
        .await
        .unwrap();
    assert_eq!(
        copied.copy_object_result().and_then(|r| r.e_tag()),
        Some(format!("\"{}\"", md5_hex(b"copy me")).as_str())
    );
    let head = c
        .head_object()
        .bucket("dst")
        .key("copy")
        .send()
        .await
        .unwrap();
    assert_eq!(head.content_type(), Some("text/plain"));
    assert_eq!(
        head.metadata().unwrap().get("origin").map(String::as_str),
        Some("src")
    );

    // Replace metadata on copy.
    c.copy_object()
        .bucket("dst")
        .key("copy2")
        .copy_source("src/original")
        .metadata_directive(MetadataDirective::Replace)
        .content_type("application/x-new")
        .metadata("origin", "replaced")
        .send()
        .await
        .unwrap();
    let head = c
        .head_object()
        .bucket("dst")
        .key("copy2")
        .send()
        .await
        .unwrap();
    assert_eq!(head.content_type(), Some("application/x-new"));
    assert_eq!(
        head.metadata().unwrap().get("origin").map(String::as_str),
        Some("replaced")
    );

    // Deleting the source must not affect the copies (shared blob is ref-counted).
    c.delete_object()
        .bucket("src")
        .key("original")
        .send()
        .await
        .unwrap();
    assert_eq!(get_bytes(&node, "dst", "copy").await, b"copy me");
    assert_eq!(get_bytes(&node, "dst", "copy2").await, b"copy me");

    // Copy onto itself without changes is rejected like in S3.
    let err = c
        .copy_object()
        .bucket("dst")
        .key("copy")
        .copy_source("dst/copy")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "InvalidRequest");
}

#[tokio::test]
async fn versioning() {
    let node = TestNode::start().await;
    node.bucket("ver").await;
    let c = &node.client;
    let status = c
        .get_bucket_versioning()
        .bucket("ver")
        .send()
        .await
        .unwrap();
    assert!(status.status().is_none());
    c.put_bucket_versioning()
        .bucket("ver")
        .versioning_configuration(
            VersioningConfiguration::builder()
                .status(BucketVersioningStatus::Enabled)
                .build(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        c.get_bucket_versioning()
            .bucket("ver")
            .send()
            .await
            .unwrap()
            .status(),
        Some(&BucketVersioningStatus::Enabled)
    );

    let v1 = c
        .put_object()
        .bucket("ver")
        .key("doc")
        .body(ByteStream::from_static(b"first"))
        .send()
        .await
        .unwrap()
        .version_id()
        .unwrap()
        .to_owned();
    let v2 = c
        .put_object()
        .bucket("ver")
        .key("doc")
        .body(ByteStream::from_static(b"second"))
        .send()
        .await
        .unwrap()
        .version_id()
        .unwrap()
        .to_owned();
    assert_ne!(v1, v2);
    assert_eq!(get_bytes(&node, "ver", "doc").await, b"second");
    let old = c
        .get_object()
        .bucket("ver")
        .key("doc")
        .version_id(&v1)
        .send()
        .await
        .unwrap();
    assert_eq!(old.version_id(), Some(v1.as_str()));
    assert_eq!(
        old.body.collect().await.unwrap().into_bytes().as_ref(),
        b"first"
    );

    // Delete creates a marker; the object disappears from normal reads.
    let deleted = c
        .delete_object()
        .bucket("ver")
        .key("doc")
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.delete_marker(), Some(true));
    let marker = deleted.version_id().unwrap().to_owned();
    let err = c
        .get_object()
        .bucket("ver")
        .key("doc")
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 404);

    let versions = c.list_object_versions().bucket("ver").send().await.unwrap();
    assert_eq!(versions.versions().len(), 2);
    assert_eq!(versions.delete_markers().len(), 1);
    assert_eq!(versions.delete_markers()[0].is_latest(), Some(true));

    // Removing the marker restores the object.
    c.delete_object()
        .bucket("ver")
        .key("doc")
        .version_id(&marker)
        .send()
        .await
        .unwrap();
    assert_eq!(get_bytes(&node, "ver", "doc").await, b"second");

    // Permanently delete one version.
    c.delete_object()
        .bucket("ver")
        .key("doc")
        .version_id(&v2)
        .send()
        .await
        .unwrap();
    assert_eq!(get_bytes(&node, "ver", "doc").await, b"first");
}

#[tokio::test]
async fn delete_objects_batch() {
    let node = TestNode::start().await;
    node.bucket("batch").await;
    for i in 0..5 {
        put(&node, "batch", &format!("k{i}"), vec![i]).await;
    }
    let delete = Delete::builder()
        .set_objects(Some(
            (0..5)
                .map(|i| {
                    ObjectIdentifier::builder()
                        .key(format!("k{i}"))
                        .build()
                        .unwrap()
                })
                .chain([ObjectIdentifier::builder().key("missing").build().unwrap()])
                .collect(),
        ))
        .build()
        .unwrap();
    let out = node
        .client
        .delete_objects()
        .bucket("batch")
        .delete(delete)
        .send()
        .await
        .unwrap();
    assert_eq!(out.deleted().len(), 6);
    assert!(out.errors().is_empty());
    let left = node
        .client
        .list_objects_v2()
        .bucket("batch")
        .send()
        .await
        .unwrap();
    assert!(left.contents().is_empty());
}

#[tokio::test]
async fn object_tagging() {
    let node = TestNode::start().await;
    node.bucket("tags").await;
    let c = &node.client;
    c.put_object()
        .bucket("tags")
        .key("t")
        .tagging("env=prod&team=storage")
        .body(ByteStream::from_static(b"tagged"))
        .send()
        .await
        .unwrap();
    let tags = c
        .get_object_tagging()
        .bucket("tags")
        .key("t")
        .send()
        .await
        .unwrap();
    assert_eq!(tags.tag_set().len(), 2);

    c.put_object_tagging()
        .bucket("tags")
        .key("t")
        .tagging(
            Tagging::builder()
                .tag_set(Tag::builder().key("tier").value("hot").build().unwrap())
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    let tags = c
        .get_object_tagging()
        .bucket("tags")
        .key("t")
        .send()
        .await
        .unwrap();
    assert_eq!(tags.tag_set().len(), 1);
    assert_eq!(tags.tag_set()[0].key(), "tier");

    c.delete_object_tagging()
        .bucket("tags")
        .key("t")
        .send()
        .await
        .unwrap();
    let tags = c
        .get_object_tagging()
        .bucket("tags")
        .key("t")
        .send()
        .await
        .unwrap();
    assert!(tags.tag_set().is_empty());
}

#[tokio::test]
async fn checksums_are_verified_and_returned() {
    let node = TestNode::start().await;
    node.bucket("sums").await;
    let c = &node.client;
    for algorithm in [
        ChecksumAlgorithm::Crc32,
        ChecksumAlgorithm::Crc32C,
        ChecksumAlgorithm::Sha256,
        ChecksumAlgorithm::Sha1,
        ChecksumAlgorithm::Crc64Nvme,
    ] {
        let key = format!("obj-{}", algorithm.as_str());
        c.put_object()
            .bucket("sums")
            .key(&key)
            .checksum_algorithm(algorithm.clone())
            .body(ByteStream::from(payload(300_000, 9)))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{algorithm:?}: {e:?}"));
        let out = c
            .get_object()
            .bucket("sums")
            .key(&key)
            .checksum_mode(ChecksumMode::Enabled)
            .send()
            .await
            .unwrap();
        // The SDK validates the returned checksum while reading the body.
        let body = out.body.collect().await.unwrap().into_bytes();
        assert_eq!(body.len(), 300_000);
    }

    // A wrong explicit checksum must be rejected and nothing stored.
    let err = c
        .put_object()
        .bucket("sums")
        .key("bad")
        .checksum_sha256("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        .body(ByteStream::from_static(b"data"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "BadDigest");
    let err = c
        .head_object()
        .bucket("sums")
        .key("bad")
        .send()
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), 404);
}

#[tokio::test]
async fn presigned_urls() {
    let node = TestNode::start().await;
    node.bucket("share").await;
    let http = reqwest::Client::new();
    let presign = PresigningConfig::expires_in(Duration::from_secs(300)).unwrap();

    let upload = node
        .client
        .put_object()
        .bucket("share")
        .key("via-url.txt")
        .presigned(presign.clone())
        .await
        .unwrap();
    let response = http
        .put(upload.uri())
        .body("uploaded with a presigned URL")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());

    let download = node
        .client
        .get_object()
        .bucket("share")
        .key("via-url.txt")
        .presigned(presign)
        .await
        .unwrap();
    let response = http.get(download.uri()).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.text().await.unwrap(),
        "uploaded with a presigned URL"
    );

    // Tampering with the URL invalidates the signature.
    let tampered = download.uri().replace("via-url.txt", "other.txt");
    let response = http.get(tampered).send().await.unwrap();
    assert_eq!(response.status(), 403);
}

#[tokio::test]
async fn authentication_and_authorization() {
    let node = TestNode::start().await;
    node.bucket("secure").await;
    put(&node, "secure", "k", b"secret".to_vec()).await;

    let wrong_secret = client_for(&node.endpoint, ACCESS_KEY, "not-the-right-secret-at-all");
    let err = wrong_secret.list_buckets().send().await.unwrap_err();
    assert_eq!(code_of(&err), "SignatureDoesNotMatch");

    let unknown = client_for(&node.endpoint, "JSUNKNOWNKEY00000000", SECRET_KEY);
    let err = unknown.list_buckets().send().await.unwrap_err();
    assert_eq!(code_of(&err), "InvalidAccessKeyId");

    let anonymous = reqwest::get(format!("{}/secure/k", node.endpoint))
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 403);
    assert!(
        anonymous
            .text()
            .await
            .unwrap()
            .contains("<Code>AccessDenied</Code>")
    );

    // A read-only key scoped to one bucket.
    let issued = node
        .runtime()
        .credentials
        .issue(storage_auth::credentials::NewKeyRequest {
            tenant_id: node.runtime().tenant.clone(),
            user_id: node.runtime().user.clone(),
            role: storage_core::types::Role::ReadOnly,
            bucket_scope: Some(vec!["secure".into()]),
            description: None,
            fixed: None,
        })
        .await
        .unwrap();
    let reader = client_for(&node.endpoint, &issued.key.access_key_id, &issued.secret);
    let body = reader
        .get_object()
        .bucket("secure")
        .key("k")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(body.as_ref(), b"secret");
    let err = reader
        .put_object()
        .bucket("secure")
        .key("k2")
        .body(ByteStream::from_static(b"nope"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
    node.bucket("other").await;
    let err = reader
        .list_objects_v2()
        .bucket("other")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");

    // Disabled keys stop working immediately.
    node.runtime()
        .credentials
        .set_status(
            &issued.key.access_key_id,
            storage_core::types::KeyStatus::Disabled,
        )
        .await
        .unwrap();
    let err = reader
        .get_object()
        .bucket("secure")
        .key("k")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "InvalidAccessKeyId");
}

#[tokio::test]
async fn unconfigured_subresources_answer_like_s3() {
    let node = TestNode::start().await;
    node.bucket("cfg").await;
    let err = node
        .client
        .get_bucket_policy()
        .bucket("cfg")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchBucketPolicy");
    let err = node
        .client
        .get_bucket_cors()
        .bucket("cfg")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchCORSConfiguration");
}

#[tokio::test]
async fn multipart_composite_checksums() {
    use aws_sdk_s3::types::{ChecksumAlgorithm as Algo, CompletedMultipartUpload as Done};
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use sha2::Digest;

    let node = TestNode::start().await;
    node.bucket("cksum").await;
    let c = &node.client;
    let parts: [Vec<u8>; 2] = [vec![b'A'; 5 * 1024 * 1024], vec![b'B'; 1024]];
    let start = |key: &'static str| async move {
        c.create_multipart_upload()
            .bucket("cksum")
            .key(key)
            .checksum_algorithm(Algo::Sha256)
            .send()
            .await
            .unwrap()
            .upload_id()
            .unwrap()
            .to_owned()
    };
    let upload = |key: &'static str, id: String| {
        let parts = parts.clone();
        async move {
            let mut done = Vec::new();
            for (i, body) in parts.into_iter().enumerate() {
                let out = c
                    .upload_part()
                    .bucket("cksum")
                    .key(key)
                    .upload_id(&id)
                    .part_number(i as i32 + 1)
                    .checksum_algorithm(Algo::Sha256)
                    .body(ByteStream::from(body))
                    .send()
                    .await
                    .unwrap();
                done.push(
                    CompletedPart::builder()
                        .part_number(i as i32 + 1)
                        .e_tag(out.e_tag().unwrap())
                        .checksum_sha256(out.checksum_sha256().unwrap())
                        .build(),
                );
            }
            done
        }
    };
    // Expected: SHA-256 over the concatenated binary part digests, plus -2.
    let mut concat = Vec::new();
    for body in &parts {
        concat.extend_from_slice(&sha2::Sha256::digest(body));
    }
    let composite = format!("{}-2", STANDARD.encode(sha2::Sha256::digest(&concat)));

    let id = start("good").await;
    let done = upload("good", id.clone()).await;
    let out = c
        .complete_multipart_upload()
        .bucket("cksum")
        .key("good")
        .upload_id(&id)
        .checksum_sha256(&composite)
        .multipart_upload(Done::builder().set_parts(Some(done)).build())
        .send()
        .await
        .unwrap();
    assert_eq!(out.checksum_sha256(), Some(composite.as_str()));
    let head = c
        .head_object()
        .bucket("cksum")
        .key("good")
        .checksum_mode(aws_sdk_s3::types::ChecksumMode::Enabled)
        .send()
        .await
        .unwrap();
    assert_eq!(head.checksum_sha256(), Some(composite.as_str()));

    // A wrong whole-object claim is refused and the upload stays open.
    let id = start("bad").await;
    let done = upload("bad", id.clone()).await;
    let err = c
        .complete_multipart_upload()
        .bucket("cksum")
        .key("bad")
        .upload_id(&id)
        .checksum_sha256(STANDARD.encode([0u8; 32]))
        .multipart_upload(Done::builder().set_parts(Some(done.clone())).build())
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "BadDigest");
    c.complete_multipart_upload()
        .bucket("cksum")
        .key("bad")
        .upload_id(&id)
        .multipart_upload(Done::builder().set_parts(Some(done)).build())
        .send()
        .await
        .unwrap();
}
