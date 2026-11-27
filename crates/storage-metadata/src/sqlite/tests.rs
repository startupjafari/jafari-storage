//! Invariant tests for the SQLite metadata store: versioning semantics,
//! reference counting and garbage-collection safety.

use chrono::{Duration, Utc};
use storage_core::ports::{
    AttachPart, BucketConfigKind, CommitVersion, DeleteObjectRequest, KeyStart, MetadataStore,
    NewBlob, SegmentSource, VersionStart, WritePrecondition,
};
use storage_core::types::{
    BlobHealthState, BlobId, BlobReference, Bucket, BucketId, MultipartUpload, ObjectAttributes,
    TenantId, UserId, VersioningState,
};

use super::{SqliteConfig, SqliteMetadataStore};

struct Fixture {
    _dir: tempfile::TempDir,
    store: SqliteMetadataStore,
    tenant: TenantId,
    bucket: Bucket,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteMetadataStore::open(SqliteConfig::new(dir.path().join("meta.db")))
        .await
        .unwrap();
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
        _dir: dir,
        store,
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
        CommitVersion {
            tenant_id: self.tenant.clone(),
            bucket_id: self.bucket.id.clone(),
            bucket_name: self.bucket.name.clone(),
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
        sqlx::query_scalar("SELECT ref_count FROM blobs WHERE id = ?")
            .bind(blob.as_str())
            .fetch_one(&self.store.reader)
            .await
            .unwrap()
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

#[tokio::test]
async fn overwrite_in_unversioned_bucket_releases_old_blob() {
    let f = fixture().await;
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

#[tokio::test]
async fn versioned_bucket_keeps_history_and_delete_markers() {
    let f = fixture().await;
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

#[tokio::test]
async fn copy_shares_blobs_and_gc_waits_for_last_reference() {
    let f = fixture().await;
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

#[tokio::test]
async fn preconditions_are_atomic() {
    let f = fixture().await;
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

#[tokio::test]
async fn multipart_completion_keeps_chosen_parts_only() {
    let f = fixture().await;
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

#[tokio::test]
async fn bucket_delete_requires_empty_bucket() {
    let f = fixture().await;
    f.put("k").await;
    assert!(matches!(
        f.store.delete_bucket(&f.bucket).await,
        Err(storage_core::StorageError::BucketNotEmpty { .. })
    ));
    f.delete("k", None).await;
    f.store.delete_bucket(&f.bucket).await.unwrap();
    assert!(f.store.get_bucket("bucket").await.unwrap().is_none());
}

#[tokio::test]
async fn bucket_configs_are_upserted_and_removed_with_the_bucket() {
    let f = fixture().await;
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

#[tokio::test]
async fn outbox_records_events_transactionally() {
    let f = fixture().await;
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

#[tokio::test]
async fn audit_log_records_aggregates_filters_and_prunes() {
    use std::sync::Arc;

    use serde_json::json;
    use storage_core::audit::{
        Actor, AuditEvent, AuditLog, AuditOutcome, AuditQuery, FailureKey, actions,
    };

    let f = fixture().await;
    let store: Arc<dyn MetadataStore> = Arc::new(f.store);
    let log = AuditLog::new(store.clone());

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

#[tokio::test]
async fn delete_preconditions_are_atomic() {
    use storage_core::ports::DeletePrecondition;

    let f = fixture().await;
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

#[tokio::test]
async fn health_passports_drive_the_scrub_order() {
    let f = fixture().await;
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

#[tokio::test]
async fn journal_inserts_are_group_committed_and_isolated() {
    let f = fixture().await;
    let store = std::sync::Arc::new(f.store);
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
}

/// Trigger-maintained counters must equal the aggregates they replace.
async fn assert_counters_consistent(store: &SqliteMetadataStore) {
    let drift: i64 = sqlx::query_scalar(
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
    .fetch_one(&store.reader)
    .await
    .unwrap();
    assert_eq!(drift, 0, "usage counters drifted from the data");
}

#[tokio::test]
async fn usage_counters_never_drift() {
    let f = fixture().await;
    assert_counters_consistent(&f.store).await;
    for key in ["a", "b", "a"] {
        let blob = f.pending_blob().await;
        f.store
            .commit_version(f.commit(key, vec![SegmentSource::Pending(blob)]))
            .await
            .unwrap();
    }
    assert_counters_consistent(&f.store).await;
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
    assert_counters_consistent(&f.store).await;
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
    assert_counters_consistent(&f.store).await;
}

#[tokio::test]
async fn reconciliation_fixes_counts_and_merges_duplicates() {
    let f = fixture().await;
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
    let count = |id: &BlobId| {
        refs.iter()
            .find(|(b, ..)| b == id)
            .map(|(_, s, a)| (*s, *a))
            .unwrap()
    };
    assert_eq!(count(keep), (2, 2));
    assert_eq!(count(dup), (0, 0));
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
    sqlx::query("UPDATE blobs SET ref_count = 7 WHERE id = ?")
        .bind(keep.as_str())
        .execute(&f.store.writer)
        .await
        .unwrap();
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
