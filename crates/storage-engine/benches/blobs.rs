//! Blob store throughput: staged write + atomic placement (strict = fsync
//! file and directories, relaxed = page cache), and verified reads.

use std::hint::black_box;

use bytes::Bytes;
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use futures::TryStreamExt;
use storage_core::ports::{BlobStore, WriteOptions};
use storage_core::types::{BlobHealthState, ByteStream, Segment};
use storage_engine::{Durability, FsBlobStore, FsBlobStoreConfig};

const CHUNK: usize = 256 * 1024;

fn body(size: usize) -> ByteStream {
    let chunk = Bytes::from(vec![0xa5u8; CHUNK]);
    let lengths: Vec<usize> = (0..size.div_ceil(CHUNK))
        .map(|i| CHUNK.min(size - i * CHUNK))
        .collect();
    Box::pin(futures::stream::iter(
        lengths.into_iter().map(move |len| Ok(chunk.slice(..len))),
    ))
}

fn options(size: usize) -> WriteOptions {
    WriteOptions {
        expected_size: Some(size as u64),
        max_size: u64::MAX,
        compute_md5: true,
        compute_sha256: false,
        checksum: None,
        compressible: false,
        storage_class: None,
    }
}

async fn store(dir: &tempfile::TempDir, durability: Durability) -> FsBlobStore {
    let mut config = FsBlobStoreConfig::new(dir.path());
    config.min_free_bytes = 0;
    config.durability = durability;
    FsBlobStore::open(config).await.unwrap()
}

fn writes(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut group = c.benchmark_group("blob-write");
    group.sample_size(20);
    for size in [64 * 1024, 4 * 1024 * 1024, 32 * 1024 * 1024] {
        group.throughput(Throughput::Bytes(size as u64));
        for (name, durability) in [
            ("strict", Durability::Strict),
            ("relaxed", Durability::Relaxed),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = rt.block_on(store(&dir, durability));
            group.bench_with_input(BenchmarkId::new(name, size), &size, |b, &size| {
                b.to_async(&rt).iter(|| async {
                    let staged = store.stage(body(size), options(size)).await.unwrap();
                    store.place(&staged).await.unwrap();
                    staged
                })
            });
        }
    }
    group.finish();
}

fn reads(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = rt.block_on(store(&dir, Durability::Relaxed));
    let size = 32 * 1024 * 1024;
    let staged = rt.block_on(async {
        let staged = store.stage(body(size), options(size)).await.unwrap();
        store.place(&staged).await.unwrap();
        staged
    });
    let segment = Segment {
        blob_id: staged.blob_id.clone(),
        size: staged.size,
        blake3: staged.blake3.clone(),
        health: BlobHealthState::Healthy,
        format: staged.format,
        key: staged.key.clone(),
    };
    let mut group = c.benchmark_group("blob-read-32MiB");
    group.sample_size(20);
    group.throughput(Throughput::Bytes(size as u64));
    for verify in [false, true] {
        let name = if verify { "verify-blake3" } else { "plain" };
        group.bench_function(name, |b| {
            b.to_async(&rt).iter(|| async {
                let stream = store.open(&segment, None, verify).await.unwrap();
                let total = stream
                    .try_fold(0usize, |n, chunk| async move { Ok(n + chunk.len()) })
                    .await
                    .unwrap();
                black_box(total)
            })
        });
    }
    group.finish();
}

criterion_group!(benches, writes, reads);
criterion_main!(benches);
