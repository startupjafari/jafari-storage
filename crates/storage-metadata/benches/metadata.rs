//! Metadata write path: the two transactions of every upload (journal the
//! pending blob, then commit the version), and group commit under
//! concurrency.

use std::sync::Arc;

use chrono::Utc;
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use storage_core::ports::{
    CommitVersion, MetadataStore, NewBlob, SegmentSource, WritePrecondition,
};
use storage_core::types::{
    BlobId, Bucket, BucketId, ObjectAttributes, TenantId, UserId, VersioningState,
};
use storage_metadata::{SqliteConfig, SqliteMetadataStore, SqliteSync};

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<SqliteMetadataStore>,
    tenant: TenantId,
    bucket: Bucket,
}

async fn fixture(sync: SqliteSync, journal_batch: usize) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut config = SqliteConfig::new(dir.path().join("meta.db"));
    config.sync = sync;
    config.journal_batch = journal_batch;
    let store = Arc::new(SqliteMetadataStore::open(config).await.unwrap());
    let tenant = TenantId::from_raw("ten_bench");
    let user = UserId::from_raw("usr_bench");
    store.ensure_tenant(&tenant, "bench").await.unwrap();
    store.ensure_user(&user, &tenant, "bench").await.unwrap();
    let bucket = Bucket {
        id: BucketId::generate(),
        tenant_id: tenant.clone(),
        owner_id: user,
        name: "bench".into(),
        region: "us-east-1".into(),
        versioning: VersioningState::Unversioned,
        created_at: Utc::now(),
    };
    store.insert_bucket(&bucket).await.unwrap();
    Fixture {
        _dir: dir,
        store,
        tenant,
        bucket,
    }
}

fn new_blob(tenant: &TenantId) -> NewBlob {
    NewBlob {
        id: BlobId::generate(),
        tenant_id: tenant.clone(),
        size: 1024,
        blake3: "00".repeat(32),
        format: Default::default(),
        key: None,
        stored_size: 1024,
    }
}

/// Journal + commit of one object, sequentially (latency of a lone PUT).
fn put_path(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut group = c.benchmark_group("metadata-put");
    group.sample_size(30);
    for (name, sync) in [
        ("sync-full", SqliteSync::Full),
        ("sync-normal", SqliteSync::Normal),
    ] {
        let f = rt.block_on(fixture(sync, 64));
        let mut n = 0u64;
        group.bench_function(name, |b| {
            b.to_async(&rt).iter(|| {
                n += 1;
                let key = format!("objects/{n:012}");
                let (store, tenant, bucket) = (f.store.clone(), f.tenant.clone(), f.bucket.clone());
                async move {
                    let blob = new_blob(&tenant);
                    store.insert_pending_blob(&blob).await.unwrap();
                    store
                        .commit_version(CommitVersion {
                            tenant_id: tenant,
                            bucket_id: bucket.id.clone(),
                            bucket_name: bucket.name.clone(),
                            key,
                            size: 1024,
                            etag: "etag".into(),
                            content_hash: None,
                            checksum: None,
                            attributes: ObjectAttributes::default(),
                            tags: Vec::new(),
                            segments: vec![SegmentSource::Pending(blob.id)],
                            parts_count: None,
                            precondition: WritePrecondition::default(),
                            completes_upload: None,
                            tier_move: false,
                        })
                        .await
                        .unwrap();
                }
            })
        });
    }
    group.finish();
}

/// 64 uploads journaling at once: one transaction (fsync) each versus
/// group commit.
fn group_commit(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let concurrent = 64;
    let mut group = c.benchmark_group("journal-64-concurrent");
    group.sample_size(20);
    group.throughput(Throughput::Elements(concurrent as u64));
    for batch in [1usize, 64] {
        let f = rt.block_on(fixture(SqliteSync::Full, batch));
        group.bench_with_input(BenchmarkId::new("batch", batch), &batch, |b, _| {
            b.to_async(&rt).iter(|| {
                let (store, tenant) = (f.store.clone(), f.tenant.clone());
                async move {
                    let tasks: Vec<_> = (0..concurrent)
                        .map(|_| {
                            let store = store.clone();
                            let blob = new_blob(&tenant);
                            tokio::spawn(async move { store.insert_pending_blob(&blob).await })
                        })
                        .collect();
                    for task in tasks {
                        task.await.unwrap().unwrap();
                    }
                }
            })
        });
    }
    group.finish();
}

criterion_group!(benches, put_path, group_commit);
criterion_main!(benches);
