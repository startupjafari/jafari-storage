//! Contract tests for every `MetadataStore` backend: versioning semantics,
//! reference counting, garbage-collection safety, counters and concurrency.
//!
//! Each test runs against SQLite and against PostgreSQL. The PostgreSQL
//! variants need `JAFARI_TEST_POSTGRES_URL` (a role that may create
//! databases, e.g. `postgres://postgres:jafari@127.0.0.1:15432/postgres`);
//! without it they print "skipping" and pass. Every PostgreSQL test gets a
//! fresh database, dropped when the test ends.

use std::sync::Arc;

use chrono::{Duration, Utc};
use sqlx::Connection;
use storage_core::ports::{
    AttachPart, BucketConfigKind, CommitVersion, DeleteObjectRequest, KeyStart, MetadataStore,
    NewBlob, SegmentSource, VersionStart, WritePrecondition,
};
use storage_core::types::{
    BlobHealthState, BlobId, BlobReference, Bucket, BucketId, MultipartUpload, ObjectAttributes,
    TenantId, UserId, VersioningState,
};

use crate::{PgConfig, PgMetadataStore, SqliteConfig, SqliteMetadataStore};

pub(crate) const POSTGRES_ENV: &str = "JAFARI_TEST_POSTGRES_URL";

pub(crate) enum Backend {
    Sqlite,
    /// Admin URL (used to create and drop the per-test database).
    Postgres(String),
}

impl Backend {
    pub(crate) fn postgres() -> Option<Self> {
        std::env::var(POSTGRES_ENV)
            .ok()
            .filter(|u| !u.is_empty())
            .map(Self::Postgres)
    }
}

/// Raw access for the few checks that must look below the trait.
pub(crate) enum Raw {
    Sqlite {
        _dir: tempfile::TempDir,
        writer: sqlx::SqlitePool,
        reader: sqlx::SqlitePool,
    },
    Postgres(TestDatabase),
}

/// A throw-away PostgreSQL database, dropped (WITH FORCE) on drop.
pub(crate) struct TestDatabase {
    admin_url: String,
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) pool: Option<sqlx::PgPool>,
}

/// `url` with its database replaced by `database`.
pub(crate) fn with_database(url: &str, database: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (url, None),
    };
    let scheme_end = base.find("://").map_or(0, |i| i + 3);
    let authority_end = base[scheme_end..]
        .find('/')
        .map_or(base.len(), |i| scheme_end + i);
    let mut out = format!("{}/{database}", &base[..authority_end]);
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    out
}

fn random_suffix() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    hasher.write_u32(std::process::id());
    format!("{:016x}", hasher.finish())
}

impl TestDatabase {
    pub(crate) async fn create(admin_url: &str) -> Self {
        let name = format!("jafari_test_{}", random_suffix());
        let mut admin = sqlx::PgConnection::connect(admin_url)
            .await
            .expect("connect to JAFARI_TEST_POSTGRES_URL");
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .expect("create test database");
        let _ = admin.close().await;
        Self {
            admin_url: admin_url.to_owned(),
            url: with_database(admin_url, &name),
            name,
            pool: None,
        }
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        let admin_url = self.admin_url.clone();
        let name = self.name.clone();
        // Drop may run inside a runtime: use a thread with its own.
        let _ = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                if let Ok(mut admin) = sqlx::PgConnection::connect(&admin_url).await {
                    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
                        "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
                    )))
                    .execute(&mut admin)
                    .await;
                    let _ = admin.close().await;
                }
            });
        })
        .join();
    }
}

pub(crate) struct Fixture {
    pub(crate) store: Arc<dyn MetadataStore>,
    pub(crate) raw: Raw,
    pub(crate) tenant: TenantId,
    pub(crate) bucket: Bucket,
}

/// A fresh, empty store of the backend.
pub(crate) async fn open_store(backend: &Backend) -> (Arc<dyn MetadataStore>, Raw) {
    match backend {
        Backend::Sqlite => {
            let dir = tempfile::tempdir().unwrap();
            let store = SqliteMetadataStore::open(SqliteConfig::new(dir.path().join("meta.db")))
                .await
                .unwrap();
            let raw = Raw::Sqlite {
                _dir: dir,
                writer: store.writer.clone(),
                reader: store.reader.clone(),
            };
            (Arc::new(store), raw)
        }
        Backend::Postgres(admin_url) => {
            let mut database = TestDatabase::create(admin_url).await;
            let mut config = PgConfig::new(database.url.clone());
            config.max_connections = 32;
            let store = PgMetadataStore::open(config).await.unwrap();
            database.pool = Some(store.pool.clone());
            (Arc::new(store), Raw::Postgres(database))
        }
    }
}

pub(crate) async fn fixture(backend: &Backend) -> Fixture {
    let (store, raw) = open_store(backend).await;
    let tenant = TenantId::from_raw("ten_test");
    let user = UserId::from_raw("usr_test");
    store.ensure_tenant(&tenant, "test").await.unwrap();
    store.ensure_user(&user, &tenant, "test").await.unwrap();
    let bucket = Bucket {
        id: BucketId::generate(),
        tenant_id: tenant.clone(),
        owner_id: user,
        name: "bucket".into(),
        region: "us-east-1".into(),
        versioning: VersioningState::Unversioned,
        created_at: Utc::now(),
    };
    store.insert_bucket(&bucket).await.unwrap();
    Fixture {
        store,
        raw,
        tenant,
        bucket,
    }
}

impl Fixture {
    async fn pending_blob(&self) -> BlobId {
        let id = BlobId::generate();
        self.store
            .insert_pending_blob(&NewBlob {
                id: id.clone(),
                tenant_id: self.tenant.clone(),
                size: 10,
                blake3: "00".into(),
                format: Default::default(),
                key: None,
                stored_size: 10,
            })
            .await
            .unwrap();
        id
    }

    fn commit(&self, key: &str, segments: Vec<SegmentSource>) -> CommitVersion {
        commit_in(&self.tenant, &self.bucket, key, segments)
    }

    async fn put(&self, key: &str) -> (BlobId, String) {
        let blob = self.pending_blob().await;
        let committed = self
            .store
            .commit_version(self.commit(key, vec![SegmentSource::Pending(blob.clone())]))
            .await
            .unwrap();
        (blob, committed.version_id)
    }

    async fn ref_count(&self, blob: &BlobId) -> i64 {
        match &self.raw {
            Raw::Sqlite { reader, .. } => {
                sqlx::query_scalar("SELECT ref_count FROM blobs WHERE id = ?")
                    .bind(blob.as_str())
                    .fetch_one(reader)
                    .await
                    .unwrap()
            }
            Raw::Postgres(db) => sqlx::query_scalar("SELECT ref_count FROM blobs WHERE id = $1")
                .bind(blob.as_str())
                .fetch_one(db.pool.as_ref().unwrap())
                .await
                .unwrap(),
        }
    }

    /// Tamper with a reference count (below the trait).
    async fn set_ref_count(&self, blob: &BlobId, value: i64) {
        match &self.raw {
            Raw::Sqlite { writer, .. } => {
                sqlx::query("UPDATE blobs SET ref_count = ? WHERE id = ?")
                    .bind(value)
                    .bind(blob.as_str())
                    .execute(writer)
                    .await
                    .unwrap();
            }
            Raw::Postgres(db) => {
                sqlx::query("UPDATE blobs SET ref_count = $1 WHERE id = $2")
                    .bind(value)
                    .bind(blob.as_str())
                    .execute(db.pool.as_ref().unwrap())
                    .await
                    .unwrap();
            }
        }
    }

    async fn delete(
        &self,
        key: &str,
        version: Option<&str>,
    ) -> storage_core::ports::DeleteObjectOutcome {
        self.store
            .delete_object(DeleteObjectRequest {
                precondition: Default::default(),
                tenant_id: self.tenant.clone(),
                bucket_id: self.bucket.id.clone(),
                bucket_name: self.bucket.name.clone(),
                key: key.into(),
                version_id: version.map(str::to_owned),
            })
            .await
            .unwrap()
    }
}

fn commit_in(
    tenant: &TenantId,
    bucket: &Bucket,
    key: &str,
    segments: Vec<SegmentSource>,
) -> CommitVersion {
    CommitVersion {
        tenant_id: tenant.clone(),
        bucket_id: bucket.id.clone(),
        bucket_name: bucket.name.clone(),
        key: key.into(),
        size: 10 * segments.len() as u64,
        etag: "etag".into(),
        content_hash: None,
        checksum: None,
        attributes: ObjectAttributes::default(),
        tags: Vec::new(),
        segments,
        parts_count: None,
        precondition: WritePrecondition::default(),
        completes_upload: None,
    }
}

/// Run each named test (an `async fn(Backend)`) against both backends.
macro_rules! contract_tests {
    ($($name:ident),* $(,)?) => {
        mod sqlite {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn $name() {
                    super::$name(super::Backend::Sqlite).await;
                }
            )*
        }
        mod postgres {
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn $name() {
                    let Some(backend) = super::Backend::postgres() else {
                        eprintln!("skipping: {} is not set", super::POSTGRES_ENV);
                        return;
                    };
                    super::$name(backend).await;
                }
            )*
        }
    };
}

contract_tests!(
    overwrite_in_unversioned_bucket_releases_old_blob,
    versioned_bucket_keeps_history_and_delete_markers,
    copy_shares_blobs_and_gc_waits_for_last_reference,
    preconditions_are_atomic,
    multipart_completion_keeps_chosen_parts_only,
    bucket_delete_requires_empty_bucket,
    bucket_configs_are_upserted_and_removed_with_the_bucket,
    outbox_records_events_transactionally,
    audit_log_records_aggregates_filters_and_prunes,
    delete_preconditions_are_atomic,
    health_passports_drive_the_scrub_order,
    journal_inserts_are_group_committed_and_isolated,
    usage_counters_never_drift,
    reconciliation_fixes_counts_and_merges_duplicates,
    listing_uses_byte_order,
    concurrent_writers_keep_invariants,
);

async fn overwrite_in_unversioned_bucket_releases_old_blob(backend: Backend) {
    let f = fixture(&backend).await;
    let (first, v1) = f.put("k").await;
    assert_eq!(v1, "null");
    let (second, _) = f.put("k").await;
    assert_eq!(f.ref_count(&first).await, 0);
    assert_eq!(f.ref_count(&second).await, 1);

    let latest = f
        .store
        .get_version(&f.bucket.id, "k", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.segments[0].blob_id, second);
    assert_eq!(f.store.stats().await.unwrap().object_versions, 1);
}

async fn versioned_bucket_keeps_history_and_delete_markers(backend: Backend) {
    let f = fixture(&backend).await;
    f.store
        .set_bucket_versioning(&f.bucket.id, VersioningState::Enabled)
        .await
        .unwrap();
    let (b1, v1) = f.put("k").await;
    let (b2, v2) = f.put("k").await;
    assert_ne!(v1, v2);
    assert_eq!(f.ref_count(&b1).await, 1);
    assert_eq!(f.ref_count(&b2).await, 1);

    let marker = f.delete("k", None).await;
    assert!(marker.delete_marker);
    let latest = f
        .store
        .get_version(&f.bucket.id, "k", None)
        .await
        .unwrap()
        .unwrap();
    assert!(latest.is_delete_marker);
    // Listing hides the key, version listing shows everything newest-first.
    let objects = f
        .store
        .scan_objects(
            &f.bucket.id,
            &KeyStart {
                key: String::new(),
                inclusive: true,
            },
            None,
            10,
        )
        .await
        .unwrap();
    assert!(objects.is_empty());
    let versions = f
        .store
        .scan_versions(
            &f.bucket.id,
            &VersionStart {
                key: String::new(),
                after_seq: None,
                inclusive_key: true,
            },
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(versions.len(), 3);
    assert!(versions[0].is_delete_marker && versions[0].is_latest);
    assert_eq!(versions[1].version_id, v2);
    assert_eq!(versions[2].version_id, v1);

    // Removing the marker promotes the previous version back to latest.
    f.delete("k", marker.version_id.as_deref()).await;
    let latest = f
        .store
        .get_version(&f.bucket.id, "k", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.version_id, v2);
    assert!(latest.is_latest);

    // Permanently deleting a version releases its blob.
    f.delete("k", Some(&v1)).await;
    assert_eq!(f.ref_count(&b1).await, 0);
}

async fn copy_shares_blobs_and_gc_waits_for_last_reference(backend: Backend) {
    let f = fixture(&backend).await;
    let (blob, _) = f.put("src").await;
    f.store
        .commit_version(f.commit("dst", vec![SegmentSource::Existing(blob.clone())]))
        .await
        .unwrap();
    assert_eq!(f.ref_count(&blob).await, 2);

    f.delete("src", None).await;
    assert_eq!(f.ref_count(&blob).await, 1);
    let claimed = f
        .store
        .claim_garbage_blobs(Utc::now() + Duration::hours(1), 100)
        .await
        .unwrap();
    assert!(
        claimed.is_empty(),
        "a referenced blob must never be claimed"
    );

    f.delete("dst", None).await;
    // Within the grace period nothing is claimed…
    let claimed = f
        .store
        .claim_garbage_blobs(Utc::now() - Duration::hours(1), 100)
        .await
        .unwrap();
    assert!(claimed.is_empty());
    // …afterwards the blob is claimed exactly once.
    let claimed = f
        .store
        .claim_garbage_blobs(Utc::now() + Duration::hours(1), 100)
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    f.store
        .purge_blobs(std::slice::from_ref(&blob))
        .await
        .unwrap();
    assert_eq!(f.store.stats().await.unwrap().blobs, 0);
}

async fn preconditions_are_atomic(backend: Backend) {
    let f = fixture(&backend).await;
    let mut commit = f.commit("k", vec![]);
    commit.precondition.if_none_match_any = true;
    f.store.commit_version(commit.clone()).await.unwrap();
    assert!(matches!(
        f.store.commit_version(commit).await,
        Err(storage_core::StorageError::PreconditionFailed)
    ));
    let mut commit = f.commit("k", vec![]);
    commit.precondition.if_match = Some(vec!["\"other\"".into()]);
    assert!(matches!(
        f.store.commit_version(commit).await,
        Err(storage_core::StorageError::PreconditionFailed)
    ));
}

async fn multipart_completion_keeps_chosen_parts_only(backend: Backend) {
    let f = fixture(&backend).await;
    let upload = MultipartUpload {
        upload_id: "up1".into(),
        tenant_id: f.tenant.clone(),
        bucket_id: f.bucket.id.clone(),
        owner_id: f.bucket.owner_id.clone(),
        key: "big".into(),
        attributes: ObjectAttributes::default(),
        tags: vec![],
        checksum_algorithm: None,
        initiated: Utc::now(),
    };
    f.store.insert_upload(&upload).await.unwrap();
    let mut blobs = Vec::new();
    for part_number in 1..=3 {
        let blob = f.pending_blob().await;
        f.store
            .attach_part(AttachPart {
                upload_id: "up1".into(),
                part_number,
                blob: Some(blob.clone()),
                size: 10,
                etag: format!("e{part_number}"),
                blake3: "00".into(),
                checksum: None,
            })
            .await
            .unwrap();
        blobs.push(blob);
    }
    // Re-uploading part 2 releases the first attempt.
    let replacement = f.pending_blob().await;
    f.store
        .attach_part(AttachPart {
            upload_id: "up1".into(),
            part_number: 2,
            blob: Some(replacement.clone()),
            size: 10,
            etag: "e2b".into(),
            blake3: "00".into(),
            checksum: None,
        })
        .await
        .unwrap();
    assert_eq!(f.ref_count(&blobs[1]).await, 0);

    let mut commit = f.commit(
        "big",
        vec![
            SegmentSource::Existing(blobs[0].clone()),
            SegmentSource::Existing(replacement.clone()),
        ],
    );
    commit.completes_upload = Some("up1".into());
    f.store.commit_version(commit.clone()).await.unwrap();
    assert_eq!(f.ref_count(&blobs[0]).await, 1);
    assert_eq!(f.ref_count(&replacement).await, 1);
    assert_eq!(f.ref_count(&blobs[2]).await, 0, "unused part is released");
    assert!(f.store.get_upload("up1").await.unwrap().is_none());
    // Completing twice fails cleanly.
    assert!(matches!(
        f.store.commit_version(commit).await,
        Err(storage_core::StorageError::NoSuchUpload { .. })
    ));
}

async fn bucket_delete_requires_empty_bucket(backend: Backend) {
    let f = fixture(&backend).await;
    f.put("k").await;
    assert!(matches!(
        f.store.delete_bucket(&f.bucket).await,
        Err(storage_core::StorageError::BucketNotEmpty { .. })
    ));
    f.delete("k", None).await;
    f.store.delete_bucket(&f.bucket).await.unwrap();
    assert!(f.store.get_bucket("bucket").await.unwrap().is_none());
}

async fn bucket_configs_are_upserted_and_removed_with_the_bucket(backend: Backend) {
    let f = fixture(&backend).await;
    let kind = BucketConfigKind::Cors;
    assert_eq!(
        f.store.get_bucket_config(&f.bucket.id, kind).await.unwrap(),
        None
    );
    f.store
        .put_bucket_config(&f.bucket.id, kind, "{\"v\":1}")
        .await
        .unwrap();
    f.store
        .put_bucket_config(&f.bucket.id, kind, "{\"v\":2}")
        .await
        .unwrap();
    assert_eq!(
        f.store
            .get_bucket_config(&f.bucket.id, kind)
            .await
            .unwrap()
            .as_deref(),
        Some("{\"v\":2}")
    );
    assert!(
        f.store
            .delete_bucket_config(&f.bucket.id, kind)
            .await
            .unwrap()
    );
    assert!(
        !f.store
            .delete_bucket_config(&f.bucket.id, kind)
            .await
            .unwrap()
    );

    // Deleting a bucket drops its configuration (and the foreign key holds).
    f.store
        .put_bucket_config(&f.bucket.id, kind, "{}")
        .await
        .unwrap();
    f.store.delete_bucket(&f.bucket).await.unwrap();
    assert_eq!(
        f.store.get_bucket_config(&f.bucket.id, kind).await.unwrap(),
        None
    );
    // Writing configuration for a bucket that no longer exists fails cleanly.
    assert!(
        f.store
            .put_bucket_config(&f.bucket.id, kind, "{}")
            .await
            .is_err()
    );
}

async fn outbox_records_events_transactionally(backend: Backend) {
    let f = fixture(&backend).await;
    f.put("k").await;
    let events = f.store.fetch_outbox(10).await.unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e.event.kind()).collect();
    assert_eq!(kinds, ["BucketCreated", "ObjectCreated"]);
    f.store
        .complete_outbox(&events.iter().map(|e| e.id).collect::<Vec<_>>())
        .await
        .unwrap();
    assert!(f.store.fetch_outbox(10).await.unwrap().is_empty());
}

async fn audit_log_records_aggregates_filters_and_prunes(backend: Backend) {
    use serde_json::json;
    use storage_core::audit::{
        Actor, AuditEvent, AuditLog, AuditOutcome, AuditQuery, FailureKey, actions,
    };

    let f = fixture(&backend).await;
    let log = AuditLog::new(f.store.clone());

    log.record(
        AuditEvent::success(
            Actor::cli(Some("ops".into())),
            actions::ACCESS_KEY_CREATE,
            "JSKEY1",
        )
        .tenant(&f.tenant)
        .detail(json!({ "role": "owner" })),
    )
    .await;
    log.record(
        AuditEvent::success(
            Actor::access_key("JSKEY1", Some("10.0.0.7".into())),
            actions::BUCKET_CORS_PUT,
            "bucket",
        )
        .request_id("REQ1"),
    )
    .await;

    // 50 failures from one source collapse into one entry; another reason
    // gets its own.
    let attacker = Actor {
        kind: storage_core::audit::ActorKind::Anonymous,
        id: Some("JSGUESS".into()),
        source_ip: Some("203.0.113.9".into()),
    };
    for _ in 0..50 {
        log.record_failure(
            FailureKey {
                action: actions::S3_AUTH,
                outcome: AuditOutcome::Failure,
                actor: attacker.clone(),
                reason: "InvalidAccessKeyId".into(),
            },
            None,
            Some("/bucket/k".into()),
        );
    }
    log.record_failure(
        FailureKey {
            action: actions::S3_AUTH,
            outcome: AuditOutcome::Failure,
            actor: attacker.clone(),
            reason: "SignatureDoesNotMatch".into(),
        },
        None,
        None,
    );
    assert_eq!(log.flush().await.unwrap(), 2);
    assert_eq!(log.flush().await.unwrap(), 0);

    let all = log
        .query(&AuditQuery {
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 4);
    assert!(all.windows(2).all(|w| w[0].id > w[1].id), "newest first");

    let failures = log
        .query(&AuditQuery {
            outcome: Some(AuditOutcome::Failure),
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    let counted = failures
        .iter()
        .find(|r| r.event.detail.as_ref().unwrap()["reason"] == "InvalidAccessKeyId")
        .unwrap();
    assert_eq!(counted.event.detail.as_ref().unwrap()["count"], 50);
    assert_eq!(
        counted.event.actor.source_ip.as_deref(),
        Some("203.0.113.9")
    );
    assert_eq!(counted.event.resource.as_deref(), Some("/bucket/k"));

    let by_area = |action: &str| AuditQuery {
        action: Some(action.into()),
        limit: 100,
        ..Default::default()
    };
    assert_eq!(log.query(&by_area("access-key.")).await.unwrap().len(), 1);
    assert_eq!(log.query(&by_area("bucket.*")).await.unwrap().len(), 1);
    assert_eq!(log.query(&by_area("bucket")).await.unwrap().len(), 0);
    // LIKE wildcards in the filter are literal.
    assert_eq!(log.query(&by_area("%.")).await.unwrap().len(), 0);
    let cors = log.query(&by_area(actions::BUCKET_CORS_PUT)).await.unwrap();
    assert_eq!(cors[0].event.request_id.as_deref(), Some("REQ1"));
    assert_eq!(
        log.query(&AuditQuery {
            actor_id: Some("JSKEY1".into()),
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap()
        .len(),
        1
    );

    // Pagination.
    let page = log
        .query(&AuditQuery {
            limit: 2,
            ..Default::default()
        })
        .await
        .unwrap();
    let rest = log
        .query(&AuditQuery {
            before_id: Some(page[1].id),
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.len() + rest.len(), 4);

    assert_eq!(
        log.prune(Utc::now() + Duration::seconds(1)).await.unwrap(),
        4
    );
    assert!(
        log.query(&AuditQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty()
    );
}

async fn delete_preconditions_are_atomic(backend: Backend) {
    use storage_core::ports::DeletePrecondition;

    let f = fixture(&backend).await;
    f.store
        .set_bucket_versioning(&f.bucket.id, VersioningState::Enabled)
        .await
        .unwrap();
    f.put("k").await;
    let first = f
        .store
        .get_version(&f.bucket.id, "k", None)
        .await
        .unwrap()
        .unwrap();
    f.put("k").await;
    let second = f
        .store
        .get_version(&f.bucket.id, "k", None)
        .await
        .unwrap()
        .unwrap();
    let request = |version_id: Option<String>, precondition| DeleteObjectRequest {
        tenant_id: f.tenant.clone(),
        bucket_id: f.bucket.id.clone(),
        bucket_name: f.bucket.name.clone(),
        key: "k".into(),
        version_id,
        precondition,
    };

    // Planned against the first version, which is no longer the latest.
    assert!(matches!(
        f.store
            .delete_object(request(None, DeletePrecondition::LatestSeq(first.seq)))
            .await,
        Err(storage_core::StorageError::PreconditionFailed)
    ));
    // The latest version may not be removed as "noncurrent".
    assert!(matches!(
        f.store
            .delete_object(request(
                Some(second.version_id.clone()),
                DeletePrecondition::NotLatest
            ))
            .await,
        Err(storage_core::StorageError::PreconditionFailed)
    ));
    // Nothing changed.
    assert_eq!(
        f.store
            .get_version(&f.bucket.id, "k", None)
            .await
            .unwrap()
            .unwrap()
            .seq,
        second.seq
    );
    // Matching preconditions go through.
    f.store
        .delete_object(request(
            Some(first.version_id.clone()),
            DeletePrecondition::NotLatest,
        ))
        .await
        .unwrap();
    let marker = f
        .store
        .delete_object(request(None, DeletePrecondition::LatestSeq(second.seq)))
        .await
        .unwrap();
    assert!(marker.delete_marker);
}

async fn health_passports_drive_the_scrub_order(backend: Backend) {
    let f = fixture(&backend).await;
    let old = f.pending_blob().await;
    let new = f.pending_blob().await;
    for (key, blob) in [("old", &old), ("new", &new)] {
        f.store
            .commit_version(f.commit(key, vec![SegmentSource::Pending(blob.clone())]))
            .await
            .unwrap();
    }
    let blob = |id: &BlobId| {
        let id = id.clone();
        let store = &f.store;
        async move {
            store
                .scan_blobs(None, 10)
                .await
                .unwrap()
                .into_iter()
                .find(|b| b.id == id)
                .unwrap()
        }
    };
    // New blobs are verified on write.
    assert_eq!(blob(&new).await.health, BlobHealthState::Healthy);
    assert!(blob(&new).await.verified_at.is_some());
    assert!(
        f.store
            .scrub_candidates(Utc::now() - Duration::hours(1), 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Least recently verified first; verdicts leave the GC clock alone.
    let updated_at = blob(&old).await.updated_at;
    let long_ago = Utc::now() - Duration::days(30);
    f.store
        .set_blob_health(&old, BlobHealthState::Corrupted, long_ago)
        .await
        .unwrap();
    let due = f
        .store
        .scrub_candidates(Utc::now() + Duration::seconds(1), 10)
        .await
        .unwrap();
    assert_eq!(
        due.iter().map(|b| b.id.clone()).collect::<Vec<_>>(),
        vec![old.clone(), new.clone()]
    );
    assert_eq!(blob(&old).await.updated_at, updated_at);

    let summary = f.store.blob_health_summary().await.unwrap();
    assert_eq!((summary.healthy, summary.corrupted), (1, 1));
    let damaged = f.store.list_damaged_blobs(None, 10).await.unwrap();
    assert_eq!(damaged.len(), 1);
    assert_eq!(
        f.store.blob_references(&old, 10).await.unwrap(),
        vec![BlobReference::Version {
            bucket: "bucket".into(),
            key: "old".into(),
            version_id: "null".into(),
            is_latest: true,
        }]
    );
}

async fn journal_inserts_are_group_committed_and_isolated(backend: Backend) {
    let f = fixture(&backend).await;
    let store = f.store.clone();
    let tenant = f.tenant.clone();
    let blob = |id: BlobId| NewBlob {
        id,
        tenant_id: tenant.clone(),
        size: 1,
        blake3: "00".into(),
        format: Default::default(),
        key: None,
        stored_size: 1,
    };
    // A burst of concurrent inserts, one of them a duplicate: it fails
    // alone, every other row is durable.
    let duplicate = BlobId::generate();
    store
        .insert_pending_blob(&blob(duplicate.clone()))
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for i in 0..200 {
        let store = store.clone();
        let id = if i == 100 {
            duplicate.clone()
        } else {
            BlobId::generate()
        };
        let request = blob(id);
        tasks.push(tokio::spawn(async move {
            store.insert_pending_blob(&request).await
        }));
    }
    let mut failures = 0;
    for task in tasks {
        failures += usize::from(task.await.unwrap().is_err());
    }
    assert_eq!(failures, 1);
    assert_eq!(store.scan_blobs(None, 1000).await.unwrap().len(), 200);
    assert_counters_consistent(&f).await;
}

/// Trigger-maintained counters must equal the aggregates they replace.
async fn assert_counters_consistent(f: &Fixture) {
    let drift: i64 = match &f.raw {
        Raw::Sqlite { reader, .. } => sqlx::query_scalar(
            "SELECT
                (SELECT COUNT(*) FROM buckets b
                 LEFT JOIN bucket_usage u ON u.bucket_id = b.id
                 WHERE COALESCE(u.objects, -1) != (SELECT COUNT(*) FROM object_versions v
                                                   WHERE v.bucket_id = b.id AND v.is_delete_marker = 0)
                    OR COALESCE(u.bytes, -1) != (SELECT COALESCE(SUM(size), 0) FROM object_versions v
                                                 WHERE v.bucket_id = b.id AND v.is_delete_marker = 0)
                    OR COALESCE(u.delete_markers, -1) != (SELECT COUNT(*) FROM object_versions v
                                                          WHERE v.bucket_id = b.id AND v.is_delete_marker = 1))
              + (SELECT COUNT(*) FROM tenant_usage u
                 WHERE u.objects != (SELECT COUNT(*) FROM object_versions v
                                     WHERE v.tenant_id = u.tenant_id AND v.is_delete_marker = 0)
                    OR u.bytes != (SELECT COALESCE(SUM(size), 0) FROM object_versions v
                                   WHERE v.tenant_id = u.tenant_id AND v.is_delete_marker = 0))
              + (SELECT value FROM store_counters WHERE name = 'blobs') - (SELECT COUNT(*) FROM blobs)
              + (SELECT value FROM store_counters WHERE name = 'blob_bytes')
                - (SELECT COALESCE(SUM(size), 0) FROM blobs)",
        )
        .fetch_one(reader)
        .await
        .unwrap(),
        // Same check over the summed shards.
        Raw::Postgres(db) => sqlx::query_scalar(
            "WITH bu AS (SELECT bucket_id, SUM(objects) AS objects, SUM(bytes) AS bytes,
                                SUM(delete_markers) AS delete_markers
                         FROM bucket_usage GROUP BY bucket_id),
                  tu AS (SELECT tenant_id, SUM(objects) AS objects, SUM(bytes) AS bytes
                         FROM tenant_usage GROUP BY tenant_id),
                  sc AS (SELECT name, SUM(value) AS value FROM store_counters GROUP BY name)
             SELECT (
                (SELECT COUNT(*) FROM buckets b
                 LEFT JOIN bu u ON u.bucket_id = b.id
                 WHERE COALESCE(u.objects, -1) != (SELECT COUNT(*) FROM object_versions v
                                                   WHERE v.bucket_id = b.id AND v.is_delete_marker = 0)
                    OR COALESCE(u.bytes, -1) != (SELECT COALESCE(SUM(size), 0) FROM object_versions v
                                                 WHERE v.bucket_id = b.id AND v.is_delete_marker = 0)
                    OR COALESCE(u.delete_markers, -1) != (SELECT COUNT(*) FROM object_versions v
                                                          WHERE v.bucket_id = b.id AND v.is_delete_marker = 1))
              + (SELECT COUNT(*) FROM tu u
                 WHERE u.objects != (SELECT COUNT(*) FROM object_versions v
                                     WHERE v.tenant_id = u.tenant_id AND v.is_delete_marker = 0)
                    OR u.bytes != (SELECT COALESCE(SUM(size), 0) FROM object_versions v
                                   WHERE v.tenant_id = u.tenant_id AND v.is_delete_marker = 0))
              + (SELECT value FROM sc WHERE name = 'blobs') - (SELECT COUNT(*) FROM blobs)
              + (SELECT value FROM sc WHERE name = 'blob_bytes')
                - (SELECT COALESCE(SUM(size), 0) FROM blobs)
              + (SELECT value FROM sc WHERE name = 'stored_bytes')
                - (SELECT COALESCE(SUM(COALESCE(stored_size, size)), 0) FROM blobs)
             )::BIGINT",
        )
        .fetch_one(db.pool.as_ref().unwrap())
        .await
        .unwrap(),
    };
    assert_eq!(drift, 0, "usage counters drifted from the data");
}

async fn usage_counters_never_drift(backend: Backend) {
    let f = fixture(&backend).await;
    assert_counters_consistent(&f).await;
    for key in ["a", "b", "a"] {
        let blob = f.pending_blob().await;
        f.store
            .commit_version(f.commit(key, vec![SegmentSource::Pending(blob)]))
            .await
            .unwrap();
    }
    assert_counters_consistent(&f).await;
    f.store
        .set_bucket_versioning(&f.bucket.id, VersioningState::Enabled)
        .await
        .unwrap();
    for _ in 0..2 {
        let blob = f.pending_blob().await;
        f.store
            .commit_version(f.commit("v", vec![SegmentSource::Pending(blob)]))
            .await
            .unwrap();
    }
    for key in ["v", "a"] {
        f.store
            .delete_object(DeleteObjectRequest {
                tenant_id: f.tenant.clone(),
                bucket_id: f.bucket.id.clone(),
                bucket_name: f.bucket.name.clone(),
                key: key.into(),
                version_id: None,
                precondition: Default::default(),
            })
            .await
            .unwrap();
    }
    assert_counters_consistent(&f).await;
    let usage = f
        .store
        .scope_usage(&storage_core::ports::QuotaScope::Bucket(
            f.bucket.id.clone(),
        ))
        .await
        .unwrap()
        .usage;
    assert_eq!(
        (usage.objects, usage.bytes, usage.delete_markers),
        (4, 40, 2)
    );

    // GC purges blobs: physical counters follow.
    let garbage = f
        .store
        .claim_garbage_blobs(Utc::now() + Duration::hours(1), 100)
        .await
        .unwrap();
    assert_eq!(garbage.len(), 1, "only the overwritten null version of `a`");
    f.store
        .purge_blobs(&garbage.iter().map(|b| b.id.clone()).collect::<Vec<_>>())
        .await
        .unwrap();
    assert_counters_consistent(&f).await;
}

async fn reconciliation_fixes_counts_and_merges_duplicates(backend: Backend) {
    let f = fixture(&backend).await;
    // Two keys with identical content stored as two blobs ("00", size 10).
    let a = f.pending_blob().await;
    let b = f.pending_blob().await;
    for (key, blob) in [("a", &a), ("b", &b)] {
        f.store
            .commit_version(f.commit(key, vec![SegmentSource::Pending(blob.clone())]))
            .await
            .unwrap();
    }
    let groups = f.store.duplicate_blobs(10).await.unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].len(), 2);
    let (keep, dup) = (&groups[0][0].id, &groups[0][1].id);
    assert_eq!(f.store.merge_blob(keep, dup).await.unwrap(), 1);
    let refs = f.store.blob_references_count(None, 10).await.unwrap();
    assert_eq!(count_of(&refs, keep), (2, 2));
    assert_eq!(count_of(&refs, dup), (0, 0));
    // Both keys now read the kept blob.
    for key in ["a", "b"] {
        let v = f
            .store
            .get_version(&f.bucket.id, key, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&v.segments[0].blob_id, keep);
    }
    // A tampered count is detected and corrected (compare-and-set).
    f.set_ref_count(keep, 7).await;
    let refs = f.store.blob_references_count(None, 10).await.unwrap();
    assert_eq!(count_of(&refs, keep), (7, 2));
    assert!(
        !f.store.fix_ref_count(keep, 6, 2).await.unwrap(),
        "stale expectation"
    );
    assert!(f.store.fix_ref_count(keep, 7, 2).await.unwrap());
}

fn count_of(refs: &[(BlobId, i64, i64)], id: &BlobId) -> (i64, i64) {
    refs.iter()
        .find(|(b, ..)| b == id)
        .map(|(_, s, a)| (*s, *a))
        .unwrap()
}

/// S3 lists keys in byte order (UTF-8 binary), whatever the database's
/// default collation.
async fn listing_uses_byte_order(backend: Backend) {
    let f = fixture(&backend).await;
    let keys = ["a", "B", "_x", "a/b", "a-b", "ä", "Z", "z", "0", "~", "é"];
    for key in keys {
        f.store.commit_version(f.commit(key, vec![])).await.unwrap();
    }
    let mut expected: Vec<&str> = keys.to_vec();
    expected.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let start = KeyStart {
        key: String::new(),
        inclusive: true,
    };
    let listed = f
        .store
        .scan_objects(&f.bucket.id, &start, None, 100)
        .await
        .unwrap();
    assert_eq!(
        listed.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(),
        expected
    );
    // Range bounds compare bytewise too: [a, b) holds "a", "a-b", "a/b".
    let ranged = f
        .store
        .scan_objects(&f.bucket.id, &start_at("a"), Some("b"), 100)
        .await
        .unwrap();
    assert_eq!(
        ranged.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(),
        ["a", "a-b", "a/b"]
    );
    let versions = f
        .store
        .scan_versions(
            &f.bucket.id,
            &VersionStart {
                key: String::new(),
                after_seq: None,
                inclusive_key: true,
            },
            None,
            100,
        )
        .await
        .unwrap();
    assert_eq!(
        versions.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
        expected
    );
}

fn start_at(key: &str) -> KeyStart {
    KeyStart {
        key: key.into(),
        inclusive: true,
    }
}

/// Many writers at once (several nodes sharing PostgreSQL behave the same):
/// every commit succeeds or fails cleanly, each key keeps exactly one latest
/// version, and counters and reference counts match a recount.
async fn concurrent_writers_keep_invariants(backend: Backend) {
    let f = fixture(&backend).await;
    let versioned = Bucket {
        id: BucketId::generate(),
        name: "versioned".into(),
        versioning: VersioningState::Enabled,
        ..f.bucket.clone()
    };
    f.store.insert_bucket(&versioned).await.unwrap();

    let mut tasks = Vec::new();
    for i in 0..96 {
        let store = f.store.clone();
        let tenant = f.tenant.clone();
        let (bucket, key) = match i % 4 {
            0 => (f.bucket.clone(), "hot".to_owned()),
            1 => (versioned.clone(), "hot".to_owned()),
            2 => (f.bucket.clone(), format!("key-{i}")),
            _ => (versioned.clone(), format!("key-{}", i % 7)),
        };
        tasks.push(tokio::spawn(async move {
            let blob = BlobId::generate();
            store
                .insert_pending_blob(&NewBlob {
                    id: blob.clone(),
                    tenant_id: tenant.clone(),
                    size: 10,
                    blake3: format!("{i:02x}"),
                    format: Default::default(),
                    key: None,
                    stored_size: 10,
                })
                .await?;
            store
                .commit_version(commit_in(
                    &tenant,
                    &bucket,
                    &key,
                    vec![SegmentSource::Pending(blob)],
                ))
                .await
        }));
    }
    let mut committed = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(_) => committed += 1,
            // A clean failure: the conflict budget ran out.
            Err(storage_core::StorageError::Metadata(message)) => {
                assert!(message.contains("conflicting"), "{message}");
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    // Retries absorb the conflicts; running out of attempts is allowed but
    // must stay the exception even on these deliberately hot keys.
    assert!(committed >= 48, "only {committed} of 96 commits succeeded");

    // Exactly one latest version per key; listings agree with get_version.
    for bucket in [&f.bucket, &versioned] {
        let versions = f
            .store
            .scan_versions(
                &bucket.id,
                &VersionStart {
                    key: String::new(),
                    after_seq: None,
                    inclusive_key: true,
                },
                None,
                1000,
            )
            .await
            .unwrap();
        let mut keys: Vec<&str> = versions.iter().map(|v| v.key.as_str()).collect();
        keys.dedup();
        for key in keys {
            let latest: Vec<_> = versions
                .iter()
                .filter(|v| v.key == key && v.is_latest)
                .collect();
            assert_eq!(latest.len(), 1, "{}/{key}", bucket.name);
            let newest = versions.iter().find(|v| v.key == key).unwrap();
            assert!(newest.is_latest, "newest version of {key} is the latest");
            let got = f
                .store
                .get_version(&bucket.id, key, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(got.version_id, latest[0].version_id);
            if bucket.versioning != VersioningState::Enabled {
                assert_eq!(
                    versions.iter().filter(|v| v.key == key).count(),
                    1,
                    "unversioned keys keep one version"
                );
            }
        }
    }

    // Reference counts and counters match a recount.
    let refs = f.store.blob_references_count(None, 1000).await.unwrap();
    for (blob, stored, actual) in &refs {
        assert_eq!(stored, actual, "ref count of {blob}");
    }
    assert_counters_consistent(&f).await;
    let stats = f.store.stats().await.unwrap();
    let total = f
        .store
        .scope_usage(&storage_core::ports::QuotaScope::Tenant(f.tenant.clone()))
        .await
        .unwrap()
        .usage;
    assert_eq!(stats.object_versions, total.objects + total.delete_markers);
}
