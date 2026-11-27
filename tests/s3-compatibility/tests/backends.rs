//! The external-backend client against a live S3 endpoint (a Jafari node,
//! i.e. the "remote node" backend kind; AWS S3, R2 and MinIO speak the
//! same protocol).

mod common;

use bytes::Bytes;
use common::*;
use futures::TryStreamExt;
use storage_backends::{S3Backend, S3BackendConfig};
use storage_core::types::BlobId;
use storage_core::types::stream::once_stream;

async fn collect(stream: storage_core::types::ByteStream) -> Vec<u8> {
    let parts: Vec<Bytes> = stream.try_collect().await.unwrap();
    parts.concat()
}

#[tokio::test]
async fn s3_backend_roundtrip_ranges_multipart_and_listing() {
    let node = TestNode::start().await;
    node.bucket("archive").await;
    let backend = S3Backend::new(S3BackendConfig {
        prefix: "tenant-a".into(),
        multipart_threshold: 6 * 1024 * 1024,
        part_size: 5 * 1024 * 1024,
        ..S3BackendConfig::new(&node.endpoint, "archive", ACCESS_KEY, SECRET_KEY)
    })
    .unwrap();
    backend.check().await.unwrap();

    let small = payload(100_000, 5);
    let a = BlobId::generate();
    let key_a = backend.blob_key(&a);
    backend
        .put(
            &key_a,
            once_stream(Bytes::from(small.clone())),
            small.len() as u64,
        )
        .await
        .unwrap();
    assert_eq!(
        backend.head(&key_a).await.unwrap(),
        Some(small.len() as u64)
    );
    assert_eq!(
        collect(backend.get(&key_a, None).await.unwrap()).await,
        small
    );
    assert_eq!(
        collect(backend.get(&key_a, Some((1000, 500))).await.unwrap()).await,
        &small[1000..1500]
    );

    // Above the threshold: multipart, streamed in arbitrary chunks.
    let big = payload(12 * 1024 * 1024 + 123, 6);
    let b = BlobId::generate();
    let key_b = backend.blob_key(&b);
    let chunks: Vec<storage_core::errors::Result<Bytes>> = big
        .chunks(700_000)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    backend
        .put(
            &key_b,
            Box::pin(futures::stream::iter(chunks)),
            big.len() as u64,
        )
        .await
        .unwrap();
    assert_eq!(collect(backend.get(&key_b, None).await.unwrap()).await, big);

    let (listed, next) = backend.list_blobs(None).await.unwrap();
    assert!(next.is_none());
    let mut keys: Vec<String> = listed.into_iter().map(|(k, _)| k).collect();
    keys.sort();
    let mut expected = vec![key_a.clone(), key_b.clone()];
    expected.sort();
    assert_eq!(keys, expected);

    backend.delete(&key_a).await.unwrap();
    backend.delete(&key_a).await.unwrap(); // idempotent
    assert_eq!(backend.head(&key_a).await.unwrap(), None);

    // Wrong credentials are an error, not "missing".
    let bad = S3Backend::new(S3BackendConfig::new(
        &node.endpoint,
        "archive",
        ACCESS_KEY,
        "wrong",
    ))
    .unwrap();
    assert!(bad.check().await.is_err());
}
