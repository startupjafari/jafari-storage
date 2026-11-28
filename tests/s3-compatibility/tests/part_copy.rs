//! UploadPartCopy: whole and ranged copies, zero-copy blob sharing,
//! copy-source conditions and versions, part size rules, authorization of
//! the source, and the interplay with compression, encryption and checksums.

mod common;

use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::{
    BucketVersioningStatus, ChecksumAlgorithm, CompletedMultipartUpload, CompletedPart,
    VersioningConfiguration,
};
use common::*;
use serde_json::json;
use storage_core::types::{BlobId, Role};

const KIB: usize = 1024;
/// Parts must be at least this large (except the last); small enough to
/// keep the tests fast.
const MIN_PART: usize = 64 * KIB;

async fn node() -> TestNode {
    let dir = tempfile::tempdir().unwrap();
    TestNode::start_with(dir, |c| c.storage.min_part_size = MIN_PART as u64).await
}

async fn put(node: &TestNode, bucket: &str, key: &str, data: &[u8], content_type: &str) -> String {
    node.client
        .put_object()
        .bucket(bucket)
        .key(key)
        .content_type(content_type)
        .body(ByteStream::from(data.to_vec()))
        .send()
        .await
        .unwrap_or_else(|e| panic!("put {key}: {e:?}"))
        .e_tag()
        .unwrap()
        .to_owned()
}

async fn get(node: &TestNode, bucket: &str, key: &str) -> Vec<u8> {
    node.client
        .get_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .unwrap_or_else(|e| panic!("get {key}: {e:?}"))
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes()
        .to_vec()
}

async fn start_upload(client: &aws_sdk_s3::Client, bucket: &str, key: &str) -> String {
    client
        .create_multipart_upload()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .unwrap()
        .upload_id()
        .unwrap()
        .to_owned()
}

async fn complete(
    client: &aws_sdk_s3::Client,
    bucket: &str,
    key: &str,
    upload_id: &str,
    etags: &[String],
) -> Result<String, String> {
    let parts = etags
        .iter()
        .enumerate()
        .map(|(i, etag)| {
            CompletedPart::builder()
                .part_number(i as i32 + 1)
                .e_tag(etag)
                .build()
        })
        .collect();
    client
        .complete_multipart_upload()
        .bucket(bucket)
        .key(key)
        .upload_id(upload_id)
        .multipart_upload(
            CompletedMultipartUpload::builder()
                .set_parts(Some(parts))
                .build(),
        )
        .send()
        .await
        .map(|out| out.e_tag().unwrap().to_owned())
        .map_err(|e| code_of(&e))
}

/// Blob ids of the current version's segments (below the S3 surface).
async fn segments(node: &TestNode, bucket: &str, key: &str) -> Vec<BlobId> {
    let meta = &node.runtime().metadata;
    let bucket = meta.get_bucket(bucket).await.unwrap().unwrap();
    meta.get_version(&bucket.id, key, None)
        .await
        .unwrap()
        .unwrap()
        .segments
        .into_iter()
        .map(|s| s.blob_id)
        .collect()
}

#[tokio::test]
async fn whole_and_ranged_copies_assemble_an_object() {
    let node = node().await;
    node.bucket("src").await;
    node.bucket("dst").await;
    let c = &node.client;

    let small = payload(100 * KIB, 1);
    let small_etag = put(
        &node,
        "src",
        "small.bin",
        &small,
        "application/octet-stream",
    )
    .await;
    // A multipart source (two segments) cannot be shared as one part.
    let big_parts = [payload(MIN_PART, 2), payload(40 * KIB, 3)];
    let big: Vec<u8> = big_parts.concat();
    let id = start_upload(c, "src", "big.bin").await;
    let mut etags = Vec::new();
    for (i, body) in big_parts.iter().enumerate() {
        let out = c
            .upload_part()
            .bucket("src")
            .key("big.bin")
            .upload_id(&id)
            .part_number(i as i32 + 1)
            .body(ByteStream::from(body.clone()))
            .send()
            .await
            .unwrap();
        etags.push(out.e_tag().unwrap().to_owned());
    }
    complete(c, "src", "big.bin", &id, &etags).await.unwrap();

    let id = start_upload(c, "dst", "joined.bin").await;
    let copy = |part: i32, source: &str| {
        c.upload_part_copy()
            .bucket("dst")
            .key("joined.bin")
            .upload_id(&id)
            .part_number(part)
            .copy_source(source)
    };
    // 1: the whole single-blob object, shared instead of copied.
    let p1 = copy(1, "src/small.bin").send().await.unwrap();
    let r1 = p1.copy_part_result().unwrap();
    assert_eq!(r1.e_tag(), Some(small_etag.as_str()));
    assert!(r1.last_modified().is_some());
    assert_eq!(p1.copy_source_version_id(), None, "unversioned source");
    // 2: a range across the source's two segments.
    let p2 = copy(2, "/src/big.bin")
        .copy_source_range(format!("bytes=1000-{}", MIN_PART + 4999))
        .send()
        .await
        .unwrap();
    let range2 = &big[1000..MIN_PART + 5000];
    assert_eq!(
        p2.copy_part_result().unwrap().e_tag(),
        Some(format!("\"{}\"", md5_hex(range2)).as_str())
    );
    // 3: the whole multipart object (streamed into a new blob); its part
    // ETag is the MD5 of the bytes, not the source's `-2` ETag.
    let p3 = copy(3, "src/big.bin").send().await.unwrap();
    assert_eq!(
        p3.copy_part_result().unwrap().e_tag(),
        Some(format!("\"{}\"", md5_hex(&big)).as_str())
    );
    // 4: a one-byte range, as the last part.
    let p4 = copy(4, "src/small.bin")
        .copy_source_range("bytes=7-7")
        .send()
        .await
        .unwrap();

    let parts = c
        .list_parts()
        .bucket("dst")
        .key("joined.bin")
        .upload_id(&id)
        .send()
        .await
        .unwrap();
    let sizes: Vec<i64> = parts.parts().iter().map(|p| p.size().unwrap()).collect();
    assert_eq!(
        sizes,
        [small.len(), range2.len(), big.len(), 1].map(|n| n as i64)
    );

    let etags: Vec<String> = [&p1, &p2, &p3, &p4]
        .iter()
        .map(|p| p.copy_part_result().unwrap().e_tag().unwrap().to_owned())
        .collect();
    let etag = complete(c, "dst", "joined.bin", &id, &etags).await.unwrap();
    assert!(etag.ends_with("-4\""), "{etag}");
    let expected = [&small[..], range2, &big[..], &small[7..8]].concat();
    assert_eq!(get(&node, "dst", "joined.bin").await, expected);

    // The first part references the source's blob; the others are new.
    let source_blob = segments(&node, "src", "small.bin").await;
    let joined = segments(&node, "dst", "joined.bin").await;
    assert_eq!(joined[0], source_blob[0]);
    assert!(!source_blob.contains(&joined[1]) && !source_blob.contains(&joined[3]));
    // Deleting the source leaves the shared blob to the new object.
    c.delete_object()
        .bucket("src")
        .key("small.bin")
        .send()
        .await
        .unwrap();
    assert_eq!(get(&node, "dst", "joined.bin").await, expected);
}

#[tokio::test]
async fn copy_source_versions_and_conditions() {
    let node = node().await;
    node.bucket("ver").await;
    let c = &node.client;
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
    let v1_data = payload(MIN_PART, 10);
    let v1_etag = put(&node, "ver", "doc", &v1_data, "text/plain").await;
    let v1 = c
        .head_object()
        .bucket("ver")
        .key("doc")
        .send()
        .await
        .unwrap()
        .version_id()
        .unwrap()
        .to_owned();
    let v2_data = payload(2 * KIB, 11);
    put(&node, "ver", "doc", &v2_data, "text/plain").await;

    let id = start_upload(c, "ver", "assembled").await;
    let copy = |part: i32| {
        c.upload_part_copy()
            .bucket("ver")
            .key("assembled")
            .upload_id(&id)
            .part_number(part)
    };
    let old = copy(1)
        .copy_source(format!("ver/doc?versionId={v1}"))
        .copy_source_if_match(&v1_etag)
        .copy_source_if_unmodified_since(DateTime::from_secs(4_000_000_000))
        .send()
        .await
        .unwrap();
    assert_eq!(old.copy_source_version_id(), Some(v1.as_str()));
    assert_eq!(
        old.copy_part_result().unwrap().e_tag(),
        Some(v1_etag.as_str())
    );
    let latest = copy(2).copy_source("ver/doc").send().await.unwrap();
    let latest_version = latest.copy_source_version_id().unwrap();
    assert_ne!(latest_version, v1);

    // Every failed source condition is 412, never 304.
    let failed = [
        copy(3)
            .copy_source("ver/doc")
            .copy_source_if_match("\"0000\""),
        copy(3)
            .copy_source(format!("ver/doc?versionId={v1}"))
            .copy_source_if_none_match(&v1_etag),
        copy(3)
            .copy_source("ver/doc")
            .copy_source_if_modified_since(DateTime::from_secs(4_000_000_000)),
        copy(3)
            .copy_source("ver/doc")
            .copy_source_if_unmodified_since(DateTime::from_secs(1_000_000_000)),
    ];
    for request in failed {
        let err = request.send().await.unwrap_err();
        assert_eq!(code_of(&err), "PreconditionFailed");
        assert_eq!(http_status(&err), 412);
    }

    // A delete marker is not a source.
    c.delete_object()
        .bucket("ver")
        .key("doc")
        .send()
        .await
        .unwrap();
    let err = copy(3).copy_source("ver/doc").send().await.unwrap_err();
    assert_eq!(code_of(&err), "NoSuchKey");
    // The old version still is.
    let etags = [
        old.copy_part_result().unwrap().e_tag().unwrap().to_owned(),
        latest
            .copy_part_result()
            .unwrap()
            .e_tag()
            .unwrap()
            .to_owned(),
    ];
    complete(c, "ver", "assembled", &id, &etags).await.unwrap();
    assert_eq!(
        get(&node, "ver", "assembled").await,
        [v1_data, v2_data].concat()
    );
}

#[tokio::test]
async fn invalid_part_copies_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::start_with(dir, |c| {
        c.storage.min_part_size = MIN_PART as u64;
        c.storage.max_part_size = 256 * KIB as u64;
    })
    .await;
    node.bucket("bkt").await;
    let c = &node.client;
    let data = payload(10, 20);
    put(&node, "bkt", "ten", &data, "text/plain").await;
    put(&node, "bkt", "large", &payload(300 * KIB, 21), "text/plain").await;
    let id = start_upload(c, "bkt", "dest").await;
    let copy = |source: &str| {
        c.upload_part_copy()
            .bucket("bkt")
            .key("dest")
            .upload_id(&id)
            .part_number(1)
            .copy_source(source)
    };

    // The forms Ceph s3-tests checks (test_multipart_copy_improper_range).
    for range in [
        "0-2",
        "bytes=0",
        "bytes=hello-world",
        "bytes=0-bar",
        "bytes=hello-",
        "bytes=0-2,3-5",
        "bytes=-5",
        "bytes=3-1",
    ] {
        let err = copy("bkt/ten")
            .copy_source_range(range)
            .send()
            .await
            .unwrap_err();
        assert_eq!(code_of(&err), "InvalidArgument", "{range}");
    }
    // Beyond the end of the source (test_multipart_copy_invalid_range).
    for range in ["bytes=0-21", "bytes=10-10"] {
        let err = copy("bkt/ten")
            .copy_source_range(range)
            .send()
            .await
            .unwrap_err();
        assert_eq!(code_of(&err), "InvalidRange", "{range}");
        assert_eq!(http_status(&err), 416);
    }
    // Larger than a part may be.
    let err = copy("bkt/large").send().await.unwrap_err();
    assert_eq!(code_of(&err), "InvalidRequest");
    copy("bkt/large")
        .copy_source_range(format!("bytes=0-{}", 256 * KIB - 1))
        .send()
        .await
        .expect("a range within the part size limit");

    for (source, code) in [
        ("bkt/missing", "NoSuchKey"),
        ("nobucket/ten", "NoSuchBucket"),
        ("bkt", "InvalidArgument"),
    ] {
        let err = copy(source).send().await.unwrap_err();
        assert_eq!(code_of(&err), code, "{source}");
    }
    let err = c
        .upload_part_copy()
        .bucket("bkt")
        .key("dest")
        .upload_id("no-such-upload")
        .part_number(1)
        .copy_source("bkt/ten")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NoSuchUpload");
    let err = copy("bkt/ten").part_number(0).send().await.unwrap_err();
    assert_eq!(code_of(&err), "InvalidArgument");
    let err = copy("bkt/ten")
        .sse_customer_algorithm("AES256")
        .send()
        .await
        .unwrap_err();
    assert_eq!(code_of(&err), "NotImplemented");

    // Part size rules apply to copied parts too: a small part that is not
    // the last one is refused at completion.
    let small = copy("bkt/ten").part_number(1).send().await.unwrap();
    let last = copy("bkt/ten").part_number(2).send().await.unwrap();
    let etags = [&small, &last].map(|p| p.copy_part_result().unwrap().e_tag().unwrap().to_owned());
    assert_eq!(
        complete(c, "bkt", "dest", &id, &etags).await.unwrap_err(),
        "EntityTooSmall"
    );
}

/// A new access key of the root user, and a path-style client for it.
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

#[tokio::test]
async fn reading_the_source_is_authorized_separately() {
    let node = node().await;
    for bucket in ["public", "private", "target"] {
        node.bucket(bucket).await;
    }
    let c = &node.client;
    let data = payload(2 * KIB, 30);
    for bucket in ["public", "private"] {
        put(&node, bucket, "file", &data, "text/plain").await;
        put(&node, bucket, "secret", &data, "text/plain").await;
    }
    // Scoped to the target and "public": the private bucket is out of reach.
    let (scoped_id, scoped) = issue(&node, Role::ReadWrite, Some(vec!["target", "public"])).await;
    // A policy denies this key one key of the public bucket.
    c.put_bucket_policy()
        .bucket("public")
        .policy(
            json!({
                "Version": "2012-10-17",
                "Statement": [{
                    "Effect": "Deny",
                    "Principal": {"AWS": [scoped_id]},
                    "Action": "s3:GetObject",
                    "Resource": "arn:aws:s3:::public/secret"
                }]
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    let id = start_upload(&scoped, "target", "copy").await;
    let copy = |client: &aws_sdk_s3::Client, source: &str| {
        client
            .upload_part_copy()
            .bucket("target")
            .key("copy")
            .upload_id(&id)
            .part_number(1)
            .copy_source(source)
    };
    copy(&scoped, "public/file").send().await.unwrap();
    for source in ["private/file", "public/secret"] {
        let err = copy(&scoped, source).send().await.unwrap_err();
        assert_eq!(code_of(&err), "AccessDenied", "{source}");
    }
    // Reading the source is not enough: the destination needs a write.
    let (_, reader) = issue(&node, Role::ReadOnly, None).await;
    let err = copy(&reader, "public/file").send().await.unwrap_err();
    assert_eq!(code_of(&err), "AccessDenied");
}

#[tokio::test]
async fn copies_through_compression_encryption_and_checksums() {
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::start_with(dir, |c| {
        c.storage.min_part_size = MIN_PART as u64;
        c.encryption.enabled = true;
    })
    .await;
    node.bucket("vault").await;
    let c = &node.client;
    // Compressible text, stored compressed and encrypted.
    let text: Vec<u8> = (0..20_000)
        .flat_map(|i| format!("{{\"line\":{i},\"user\":\"student-{}\"}}\n", i % 97).into_bytes())
        .collect();
    put(&node, "vault", "log.jsonl", &text, "application/x-ndjson").await;
    let stats = node.runtime().metadata.stats().await.unwrap();
    assert!(stats.stored_bytes < stats.blob_bytes, "{stats:?}");

    let id = c
        .create_multipart_upload()
        .bucket("vault")
        .key("excerpt.jsonl")
        .content_type("application/x-ndjson")
        .checksum_algorithm(ChecksumAlgorithm::Crc32)
        .send()
        .await
        .unwrap()
        .upload_id()
        .unwrap()
        .to_owned();
    let ranges = [(100_000usize, 300_000usize), (5, 70_000)];
    let mut parts = Vec::new();
    for (i, (first, last)) in ranges.iter().enumerate() {
        let out = c
            .upload_part_copy()
            .bucket("vault")
            .key("excerpt.jsonl")
            .upload_id(&id)
            .part_number(i as i32 + 1)
            .copy_source("vault/log.jsonl")
            .copy_source_range(format!("bytes={first}-{last}"))
            .send()
            .await
            .unwrap();
        let result = out.copy_part_result().unwrap();
        let expected = &text[*first..=*last];
        assert_eq!(
            result.e_tag(),
            Some(format!("\"{}\"", md5_hex(expected)).as_str())
        );
        let crc = crc32(expected);
        assert_eq!(result.checksum_crc32(), Some(crc.as_str()));
        parts.push(
            CompletedPart::builder()
                .part_number(i as i32 + 1)
                .e_tag(result.e_tag().unwrap())
                .checksum_crc32(crc)
                .build(),
        );
    }
    let done = c
        .complete_multipart_upload()
        .bucket("vault")
        .key("excerpt.jsonl")
        .upload_id(&id)
        .multipart_upload(
            CompletedMultipartUpload::builder()
                .set_parts(Some(parts))
                .build(),
        )
        .send()
        .await
        .unwrap();
    assert!(done.checksum_crc32().unwrap().ends_with("-2"));
    let expected = [&text[100_000..=300_000], &text[5..=70_000]].concat();
    assert_eq!(get(&node, "vault", "excerpt.jsonl").await, expected);
}

fn crc32(data: &[u8]) -> String {
    storage_checksum::checksum_base64(storage_core::types::ChecksumAlgorithm::Crc32, data)
}
