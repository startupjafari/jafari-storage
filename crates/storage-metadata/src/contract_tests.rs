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
    NewBlob, SegmentSource, VariantRecord, VersionStart, WritePrecondition,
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

impl Raw {
    /// Force a blob's state (below the trait).
    async fn set_blob_state(&self, blob: &BlobId, state: &str) {
        match self {
            Raw::Sqlite { writer, .. } => {
                sqlx::query("UPDATE blobs SET state = ? WHERE id = ?")
                    .bind(state)
                    .bind(blob.as_str())
                    .execute(writer)
                    .await
                    .unwrap();
            }
            Raw::Postgres(db) => {
                sqlx::query("UPDATE blobs SET state = $1 WHERE id = $2")
                    .bind(state)
                    .bind(blob.as_str())
                    .execute(db.pool.as_ref().unwrap())
                    .await
                    .unwrap();
            }
        }
    }

    /// Whether the full-text index folds Latin diacritics (always on
    /// SQLite; on PostgreSQL when the unaccent extension is installed).
    async fn folds_latin_diacritics(&self) -> bool {
        match self {
            Raw::Sqlite { .. } => true,
            Raw::Postgres(db) => sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM pg_extension WHERE extname = 'unaccent'",
            )
            .fetch_optional(db.pool.as_ref().unwrap())
            .await
            .unwrap()
            .is_some(),
        }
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
        tier_move: false,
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
    part_copies_share_blobs,
    bucket_delete_requires_empty_bucket,
    bucket_configs_are_upserted_and_removed_with_the_bucket,
    outbox_records_events_transactionally,
    audit_log_records_aggregates_filters_and_prunes,
    delete_preconditions_are_atomic,
    health_passports_drive_the_scrub_order,
    version_health_aggregates_segments_and_copies,
    journal_inserts_are_group_committed_and_isolated,
    usage_counters_never_drift,
    reconciliation_fixes_counts_and_merges_duplicates,
    listing_uses_byte_order,
    concurrent_writers_keep_invariants,
    placement_registry,
    erasure_registry,
    layout_switches_are_atomic,
    leases_have_one_holder_under_contention,
    full_text_and_vectors,
    vector_index_follows_the_store,
    variants_keep_their_own_format,
    tier_moves_follow_storage_classes,
    rbac_roles_bindings_and_lookups,
);

// Further suites in their own files (they use the macro above).
mod restore;

async fn tier_moves_follow_storage_classes(backend: Backend) {
    use storage_core::ports::TransitionVersion;
    let f = fixture(&backend).await;
    let now = Utc::now();
    let class_of = async |key: &str| {
        f.store
            .get_version(&f.bucket.id, key, None)
            .await
            .unwrap()
            .unwrap()
            .attributes
            .storage_class
    };

    // A write in a tiered class queues its move in the commit.
    let cold_blob = f.pending_blob().await;
    let mut cold = f.commit("cold", vec![SegmentSource::Pending(cold_blob.clone())]);
    cold.attributes.storage_class = Some("GLACIER".into());
    cold.tier_move = true;
    let cold_version = f.store.commit_version(cold).await.unwrap().version_id;
    let due = f.store.due_tier_moves(Utc::now(), 10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(
        (due[0].key.as_str(), due[0].version_id.as_str()),
        ("cold", cold_version.as_str())
    );
    assert_eq!(due[0].storage_class, "GLACIER");
    assert_eq!(due[0].attempts, 0);
    assert_eq!(class_of("cold").await.as_deref(), Some("GLACIER"));

    // Transitions are atomic compare-and-set on the class.
    let (warm_blob, warm_version) = f.put("warm").await;
    let transition = |from: &str, to: &str, tier_move: bool| TransitionVersion {
        bucket_id: f.bucket.id.clone(),
        key: "warm".into(),
        version_id: warm_version.clone(),
        from_class: from.into(),
        to_class: to.into(),
        tier_move,
    };
    assert!(
        f.store
            .transition_version(&transition("STANDARD", "STANDARD_IA", false))
            .await
            .unwrap()
    );
    assert_eq!(class_of("warm").await.as_deref(), Some("STANDARD_IA"));
    let listed = f
        .store
        .scan_versions(
            &f.bucket.id,
            &VersionStart {
                key: "warm".into(),
                after_seq: None,
                inclusive_key: true,
            },
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(listed[0].storage_class, "STANDARD_IA");
    assert!(
        !f.store
            .transition_version(&transition("STANDARD", "GLACIER", true))
            .await
            .unwrap(),
        "the class changed since planning"
    );
    assert_eq!(f.store.tier_backlog().await.unwrap(), 1);
    assert!(
        f.store
            .transition_version(&transition("STANDARD_IA", "GLACIER", true))
            .await
            .unwrap()
    );
    assert_eq!(f.store.tier_backlog().await.unwrap(), 2);
    let warm_seq = f
        .store
        .due_tier_moves(Utc::now(), 10)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.key == "warm")
        .unwrap()
        .version_seq;

    // Failed attempts wait for their retry time.
    f.store
        .retry_tier_move(
            warm_seq,
            "GLACIER",
            "backend down",
            Utc::now() + Duration::hours(1),
        )
        .await
        .unwrap();
    let due = f.store.due_tier_moves(Utc::now(), 10).await.unwrap();
    assert!(due.iter().all(|m| m.key != "warm"));
    let later = f
        .store
        .due_tier_moves(Utc::now() + Duration::hours(2), 10)
        .await
        .unwrap();
    let retried = later.iter().find(|m| m.key == "warm").unwrap();
    assert_eq!(retried.attempts, 1);
    assert_eq!(retried.last_error.as_deref(), Some("backend down"));
    // A later transition re-targets the queued move and resets it.
    assert!(
        f.store
            .transition_version(&transition("GLACIER", "DEEP_ARCHIVE", true))
            .await
            .unwrap()
    );
    let due = f.store.due_tier_moves(Utc::now(), 10).await.unwrap();
    let retargeted = due.iter().find(|m| m.key == "warm").unwrap();
    assert_eq!(
        (retargeted.storage_class.as_str(), retargeted.attempts),
        ("DEEP_ARCHIVE", 0)
    );
    // Finishing only removes the move for the class it was done for.
    assert!(!f.store.finish_tier_move(warm_seq, "GLACIER").await.unwrap());
    assert!(
        f.store
            .finish_tier_move(warm_seq, "DEEP_ARCHIVE")
            .await
            .unwrap()
    );
    assert_eq!(f.store.tier_backlog().await.unwrap(), 1);

    // What uses a blob decides whether its node copies may go.
    let refs = f.store.blob_tier_refs(&cold_blob).await.unwrap();
    assert_eq!(refs.classes, ["GLACIER"]);
    assert!(!refs.other);
    f.store
        .commit_version(f.commit("copy", vec![SegmentSource::Existing(cold_blob.clone())]))
        .await
        .unwrap();
    let refs = f.store.blob_tier_refs(&cold_blob).await.unwrap();
    assert_eq!(refs.classes, ["GLACIER", "STANDARD"]);
    let refs = f.store.blob_tier_refs(&warm_blob).await.unwrap();
    assert_eq!(refs.classes, ["DEEP_ARCHIVE"]);

    // Queued moves go with their version.
    f.delete("cold", None).await;
    assert_eq!(f.store.tier_backlog().await.unwrap(), 0);
    assert!(
        f.store
            .due_tier_moves(now + Duration::days(1), 10)
            .await
            .unwrap()
            .is_empty()
    );
}

async fn rbac_roles_bindings_and_lookups(backend: Backend) {
    use storage_core::audit::{Actor, ActorKind, AuditEvent, AuditQuery};
    use storage_core::rbac::{
        BindingCreated, BindingFilter, Permission, PrincipalKind, PrincipalRef, RoleChange,
    };
    use storage_core::types::{AccessKey, KeyStatus, Role};

    let f = fixture(&backend).await;
    let store = &f.store;
    let names = |roles: &[storage_core::rbac::RoleRecord]| {
        roles.iter().map(|r| r.name.clone()).collect::<Vec<_>>()
    };

    // Built-in roles are seeded, listed in byte order and paginated.
    let all = store.list_roles(None, 100).await.unwrap();
    assert_eq!(
        names(&all),
        [
            "admin",
            "auditor",
            "operator",
            "owner",
            "read-only",
            "read-write",
            "viewer"
        ]
    );
    assert!(all.iter().all(|r| r.builtin));
    let first = store.list_roles(None, 3).await.unwrap();
    assert_eq!(names(&first), ["admin", "auditor", "operator"]);
    let second = store.list_roles(Some("operator"), 3).await.unwrap();
    assert_eq!(names(&second), ["owner", "read-only", "read-write"]);
    let owner = store.get_role("owner").await.unwrap().unwrap();
    assert_eq!(owner.permissions, vec![Permission::action("s3:*")]);
    let read_write = store.get_role("read-write").await.unwrap().unwrap();
    assert_eq!(
        read_write.permissions.len(),
        9,
        "0013 seeds 8, 0018 adds s3:RestoreObject"
    );
    assert_eq!(read_write.permissions[0].action, "s3:Get*");

    // Built-in roles are immutable.
    assert_eq!(
        store.update_role("admin", None, &[]).await.unwrap(),
        RoleChange::Builtin
    );
    assert_eq!(
        store.delete_role("viewer").await.unwrap(),
        RoleChange::Builtin
    );

    // Custom roles keep their permissions in order.
    let scoped = Permission {
        action: "s3:GetObject".into(),
        bucket: Some("media".into()),
        prefix: Some("public/".into()),
    };
    assert!(
        store
            .create_role(
                "media",
                Some("media team"),
                &[scoped.clone(), Permission::action("admin:Read")]
            )
            .await
            .unwrap()
    );
    assert!(!store.create_role("media", None, &[]).await.unwrap());
    let media = store.get_role("media").await.unwrap().unwrap();
    assert!(!media.builtin);
    assert_eq!(media.description.as_deref(), Some("media team"));
    assert_eq!(
        media.permissions,
        vec![scoped, Permission::action("admin:Read")]
    );
    assert_eq!(
        store
            .update_role("media", None, &[Permission::action("s3:PutObject")])
            .await
            .unwrap(),
        RoleChange::Done
    );
    let media = store.get_role("media").await.unwrap().unwrap();
    assert_eq!(media.description, None);
    assert_eq!(media.permissions, vec![Permission::action("s3:PutObject")]);
    assert_eq!(
        store.update_role("missing", None, &[]).await.unwrap(),
        RoleChange::NotFound
    );
    assert_eq!(
        store.delete_role("missing").await.unwrap(),
        RoleChange::NotFound
    );

    // Bindings.
    let key = PrincipalRef::new(PrincipalKind::AccessKey, "JSRBACKEY0000000001");
    let group = PrincipalRef::new(PrincipalKind::OidcGroup, "ops");
    let created = |outcome: BindingCreated| match outcome {
        BindingCreated::Created(binding) => binding,
        other => panic!("expected a binding, got {other:?}"),
    };
    let b1 = created(
        store
            .create_binding("media", &key, Some("admin-token"))
            .await
            .unwrap(),
    );
    assert_eq!(b1.created_by.as_deref(), Some("admin-token"));
    assert_eq!(
        store.create_binding("media", &key, None).await.unwrap(),
        BindingCreated::Exists
    );
    assert_eq!(
        store.create_binding("nope", &key, None).await.unwrap(),
        BindingCreated::NoSuchRole
    );
    let b2 = created(store.create_binding("viewer", &group, None).await.unwrap());
    let b3 = created(store.create_binding("media", &group, None).await.unwrap());
    assert!(b1.id < b2.id && b2.id < b3.id);
    assert_eq!(
        store.delete_role("media").await.unwrap(),
        RoleChange::InUse(2)
    );

    let by_role = store
        .list_bindings(&BindingFilter {
            role: Some("media".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_role, vec![b1.clone(), b3.clone()]);
    let page = store
        .list_bindings(&BindingFilter {
            limit: 1,
            after_id: b1.id,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page, vec![b2.clone()]);
    let of_group = store
        .list_bindings(&BindingFilter {
            principal_kind: Some(PrincipalKind::OidcGroup),
            principal_id: Some("ops".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(of_group, vec![b2.clone(), b3.clone()]);

    // Lookups: each role's permissions once, however many principals hold it.
    let granted = store
        .permissions_for(&[key.clone(), group.clone()])
        .await
        .unwrap();
    assert_eq!(
        granted,
        vec![
            ("media".to_owned(), Permission::action("s3:PutObject")),
            ("viewer".to_owned(), Permission::action("admin:Read")),
        ]
    );
    assert!(store.permissions_for(&[]).await.unwrap().is_empty());
    let configured = store
        .role_permissions(&["auditor".to_owned(), "unknown".to_owned()])
        .await
        .unwrap();
    assert_eq!(
        configured,
        vec![
            ("auditor".to_owned(), Permission::action("admin:Read")),
            ("auditor".to_owned(), Permission::action("admin:ReadAudit")),
        ]
    );

    assert_eq!(store.delete_binding(b1.id).await.unwrap(), Some(b1.clone()));
    assert_eq!(store.delete_binding(b1.id).await.unwrap(), None);
    assert_eq!(store.delete_binding(b3.id).await.unwrap(), Some(b3));
    assert_eq!(store.delete_role("media").await.unwrap(), RoleChange::Done);
    assert!(store.get_role("media").await.unwrap().is_none());

    // Deleting an access key removes its bindings in the same transaction.
    let access_key = AccessKey {
        access_key_id: "JSRBACKEY0000000002".into(),
        tenant_id: f.tenant.clone(),
        user_id: storage_core::types::UserId::from_raw("usr_test"),
        sealed_secret: vec![1, 2, 3],
        role: Role::ReadOnly,
        status: KeyStatus::Active,
        bucket_scope: None,
        description: None,
        created_at: Utc::now(),
    };
    store.insert_access_key(&access_key).await.unwrap();
    let bound = PrincipalRef::new(PrincipalKind::AccessKey, &access_key.access_key_id);
    created(store.create_binding("auditor", &bound, None).await.unwrap());
    assert!(
        store
            .delete_access_key(&access_key.access_key_id)
            .await
            .unwrap()
    );
    assert!(store.permissions_for(&[bound]).await.unwrap().is_empty());

    // People signed in through OIDC can be audit actors.
    store
        .insert_audit_events(&[AuditEvent::success(
            Actor::oidc_user("alice", Some("127.0.0.1".into())),
            "rbac.role.create",
            "media",
        )])
        .await
        .unwrap();
    let events = store
        .list_audit_events(&AuditQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(events[0].event.actor.kind, ActorKind::OidcUser);
    assert_eq!(events[0].event.actor.id.as_deref(), Some("alice"));
}

async fn variants_keep_their_own_format(backend: Backend) {
    let f = fixture(&backend).await;
    f.put("photo.jpg").await;
    let version = f
        .store
        .get_version(&f.bucket.id, "photo.jpg", None)
        .await
        .unwrap()
        .unwrap();
    let blob = f.pending_blob().await;
    let variant = VariantRecord {
        version_seq: version.seq,
        name: "w320".into(),
        content_type: "image/webp".into(),
        format: "webp".into(),
        width: Some(320),
        height: Some(240),
        etag: "e".into(),
        policy_version: 0,
        created_at: chrono::Utc::now(),
        segment: storage_core::types::Segment {
            blob_id: blob,
            size: 10,
            blake3: "00".into(),
            health: storage_core::types::BlobHealthState::Unverified,
            format: Default::default(),
            key: None,
        },
    };
    assert!(f.store.commit_variant(&variant).await.unwrap());
    let listed = f.store.list_variants(version.seq).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].format, "webp",
        "the rendition's format, not the blob layout"
    );
    assert_eq!(
        listed[0].segment.format,
        storage_core::types::BlobFormat::Raw
    );
}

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
                blob: Some(SegmentSource::Pending(blob.clone())),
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
            blob: Some(SegmentSource::Pending(replacement.clone())),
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

/// A zero-copy UploadPartCopy attaches the source's blob as a part: one
/// more reference per part, released on abort, kept on completion, and
/// refused once the blob is no longer active.
async fn part_copies_share_blobs(backend: Backend) {
    let f = fixture(&backend).await;
    let (source, _) = f.put("source").await;
    let upload = |id: &str| MultipartUpload {
        upload_id: id.into(),
        tenant_id: f.tenant.clone(),
        bucket_id: f.bucket.id.clone(),
        owner_id: f.bucket.owner_id.clone(),
        key: "copy".into(),
        attributes: ObjectAttributes::default(),
        tags: vec![],
        checksum_algorithm: None,
        initiated: Utc::now(),
    };
    let part = |upload_id: &str, part_number: u32, blob: SegmentSource| AttachPart {
        upload_id: upload_id.into(),
        part_number,
        blob: Some(blob),
        size: 10,
        etag: "e".into(),
        blake3: "00".into(),
        checksum: None,
    };
    let existing = || SegmentSource::Existing(source.clone());

    // Aborted: every shared reference is returned.
    f.store.insert_upload(&upload("up1")).await.unwrap();
    f.store
        .attach_part(part("up1", 1, existing()))
        .await
        .unwrap();
    f.store
        .attach_part(part("up1", 2, existing()))
        .await
        .unwrap();
    assert_eq!(f.ref_count(&source).await, 3);
    // Re-attaching the same blob under the same number changes nothing.
    f.store
        .attach_part(part("up1", 2, existing()))
        .await
        .unwrap();
    assert_eq!(f.ref_count(&source).await, 3);
    assert!(f.store.abort_upload("up1").await.unwrap());
    assert_eq!(f.ref_count(&source).await, 1);

    // Completed: the new version keeps one reference per segment, the
    // parts' go.
    f.store.insert_upload(&upload("up2")).await.unwrap();
    f.store
        .attach_part(part("up2", 1, existing()))
        .await
        .unwrap();
    f.store
        .attach_part(part("up2", 2, existing()))
        .await
        .unwrap();
    let mut commit = f.commit("copy", vec![existing(), existing()]);
    commit.completes_upload = Some("up2".into());
    f.store.commit_version(commit).await.unwrap();
    assert_eq!(f.ref_count(&source).await, 3);
    f.delete("source", None).await;
    assert_eq!(f.ref_count(&source).await, 2, "the copy keeps the blob");
    f.delete("copy", None).await;
    assert_eq!(f.ref_count(&source).await, 0);

    // A blob that GC has claimed cannot be shared any more.
    f.store.insert_upload(&upload("up3")).await.unwrap();
    f.raw.set_blob_state(&source, "deleting").await;
    assert!(matches!(
        f.store.attach_part(part("up3", 1, existing())).await,
        Err(storage_core::StorageError::BlobUnavailable { .. })
    ));
    assert!(f.store.list_parts("up3", 0, 10).await.unwrap().is_empty());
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

async fn version_health_aggregates_segments_and_copies(backend: Backend) {
    use storage_core::ports::{Location, LocationState};

    let f = fixture(&backend).await;
    let a = f.pending_blob().await;
    let b = f.pending_blob().await;
    f.store
        .commit_version(f.commit(
            "multi",
            vec![
                SegmentSource::Pending(a.clone()),
                SegmentSource::Pending(b.clone()),
            ],
        ))
        .await
        .unwrap();
    let seq = f
        .store
        .get_version(&f.bucket.id, "multi", None)
        .await
        .unwrap()
        .unwrap()
        .seq;

    // No copy recorded yet (a standalone node before adoption).
    let facts = f.store.version_health(seq).await.unwrap();
    assert_eq!((facts.blobs, facts.never_verified), (2, 0));
    assert!(facts.oldest_verified.is_some(), "verified on write");
    assert_eq!((facts.min_ok_copies, facts.max_copies), (0, 0));
    assert!(facts.locations.is_empty());

    let n1 = Location::Node("n1".into());
    let n2 = Location::Node("n2".into());
    let archive = Location::Backend("bk1".into());
    for (blob, location, state) in [
        (&a, &n1, LocationState::Ok),
        (&b, &n1, LocationState::Ok),
        (&a, &n2, LocationState::Damaged),
        (&a, &archive, LocationState::Ok),
    ] {
        f.store.put_location(blob, location, state).await.unwrap();
    }
    let long_ago = Utc::now() - Duration::days(30);
    f.store
        .set_blob_health(&b, BlobHealthState::Healthy, long_ago)
        .await
        .unwrap();
    f.store
        .mark_location_verified(&b, &n1, LocationState::Ok, long_ago)
        .await
        .unwrap();

    let facts = f.store.version_health(seq).await.unwrap();
    assert_eq!(facts.blobs, 2);
    assert_eq!(
        facts.oldest_verified.map(|t| t.timestamp()),
        Some(long_ago.timestamp())
    );
    // `a`: two good copies (n1, archive) and a damaged one; `b`: one.
    assert_eq!((facts.min_ok_copies, facts.max_copies), (1, 3));
    let at = |l: &Location| {
        facts
            .locations
            .iter()
            .find(|h| &h.location == l)
            .cloned()
            .unwrap()
    };
    assert_eq!(facts.locations.len(), 3);
    assert_eq!((at(&n1).blobs, at(&n1).damaged), (2, 0));
    assert_eq!(
        at(&n1).oldest_verified.map(|t| t.timestamp()),
        Some(long_ago.timestamp())
    );
    assert_eq!((at(&n2).blobs, at(&n2).damaged), (1, 1));
    assert_eq!((at(&archive).blobs, at(&archive).damaged), (1, 0));

    // An unknown version has no facts.
    let none = f.store.version_health(i64::MAX).await.unwrap();
    assert_eq!(none, storage_core::ports::VersionHealthFacts::default());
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

// ---- placement registry ------------------------------------------------------

async fn active_blob(store: &dyn MetadataStore, size: u64) -> BlobId {
    let id = BlobId::generate();
    store
        .insert_pending_blob(&NewBlob {
            id: id.clone(),
            tenant_id: TenantId::from_raw("ten_p"),
            size,
            blake3: format!("{size:064x}"),
            format: storage_core::types::BlobFormat::Raw,
            key: None,
            stored_size: size,
        })
        .await
        .unwrap();
    assert!(store.activate_blob(&id).await.unwrap());
    id
}

async fn placement_registry(backend: Backend) {
    use std::time::Duration;

    use storage_core::StorageError;
    use storage_core::ports::{
        BackendRecord, Location, LocationState, MigrationMode, MigrationProgress, MigrationRecord,
        MigrationState, NodeInfo, NodeState,
    };

    let (store, raw) = open_store(&backend).await;
    let store = store.as_ref();
    let a = active_blob(store, 10).await;
    let _b = active_blob(store, 20).await;
    let here = Location::Node("n1".into());
    let there = Location::Node("n2".into());
    let archive = Location::Backend("bk1".into());

    // Legacy blobs are adopted by the node that holds them.
    assert_eq!(store.adopt_unlocated_blobs(&here).await.unwrap(), 2);
    assert_eq!(store.adopt_unlocated_blobs(&here).await.unwrap(), 0);
    store
        .put_location(&a, &there, LocationState::Ok)
        .await
        .unwrap();
    store
        .put_location(&a, &archive, LocationState::Ok)
        .await
        .unwrap();
    let located = store.located_blobs(None, 10).await.unwrap();
    assert_eq!(located.len(), 2);
    let la = located.iter().find(|l| l.blob.id == a).unwrap();
    assert_eq!(la.locations.len(), 3);

    // Verification order: oldest verification first; recent ones wait.
    store
        .mark_location_verified(
            &a,
            &here,
            LocationState::Ok,
            Utc::now() - chrono::Duration::days(10),
        )
        .await
        .unwrap();
    let due = store
        .verify_candidates(&here, Utc::now() + chrono::Duration::seconds(1), 10)
        .await
        .unwrap();
    assert_eq!(due.len(), 2);
    let due = store
        .verify_candidates(&here, Utc::now() - chrono::Duration::days(1), 10)
        .await
        .unwrap();
    assert_eq!(due.iter().map(|l| &l.blob.id).collect::<Vec<_>>(), vec![&a]);

    let usage = store.location_usage().await.unwrap();
    assert_eq!(usage.len(), 3);
    assert!(store.remove_location(&a, &there).await.unwrap());
    assert_eq!(store.blob_locations(&a).await.unwrap().len(), 2);

    // A copy of an unknown blob is refused.
    let err = store
        .put_location(&BlobId::generate(), &here, LocationState::Ok)
        .await
        .unwrap_err();
    assert!(matches!(err, StorageError::BlobUnavailable { .. }));

    // Leases.
    assert!(
        store
            .try_lease("gc", "n1", Duration::from_secs(30))
            .await
            .unwrap()
    );
    assert!(
        !store
            .try_lease("gc", "n2", Duration::from_secs(30))
            .await
            .unwrap()
    );
    assert!(
        store
            .try_lease("gc", "n1", Duration::from_secs(30))
            .await
            .unwrap()
    );
    assert!(store.try_lease("gc2", "n2", Duration::ZERO).await.unwrap());
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert!(
        store
            .try_lease("gc2", "n1", Duration::from_secs(1))
            .await
            .unwrap(),
        "expired"
    );

    // Nodes keep their administrative state across heartbeats.
    let mut node = NodeInfo {
        id: "n1".into(),
        url: "http://n1".into(),
        zone: "z1".into(),
        jurisdiction: "kz".into(),
        weight: 100,
        state: NodeState::Active,
        capacity_total: Some(100),
        capacity_available: Some(50),
        version: "0.1.0".into(),
        started_at: Utc::now(),
        heartbeat_at: Utc::now(),
    };
    store.heartbeat_node(&node).await.unwrap();
    assert!(
        store
            .set_node_state("n1", NodeState::Draining)
            .await
            .unwrap()
    );
    node.capacity_available = Some(40);
    store.heartbeat_node(&node).await.unwrap();
    let nodes = store.list_nodes().await.unwrap();
    assert_eq!(nodes[0].state, NodeState::Draining);
    assert_eq!(nodes[0].capacity_available, Some(40));

    // Backends cannot be deleted while they hold copies.
    let backend_record = BackendRecord {
        id: "bk1".into(),
        name: "archive".into(),
        kind: "s3".into(),
        endpoint: "https://s3".into(),
        region: "us-east-1".into(),
        bucket: "b".into(),
        prefix: String::new(),
        path_style: true,
        access_key: "AK".into(),
        sealed_secret: vec![1, 2],
        jurisdiction: "eu".into(),
        enabled: true,
        created_at: Utc::now(),
    };
    store.insert_backend(&backend_record).await.unwrap();
    assert!(store.insert_backend(&backend_record).await.is_err());
    assert_eq!(
        store.get_backend("archive").await.unwrap().unwrap().id,
        "bk1"
    );
    assert!(!store.delete_backend("bk1").await.unwrap());
    store.remove_location(&a, &archive).await.unwrap();

    // Migrations: CAS state changes and progress.
    let m = MigrationRecord {
        id: "mig1".into(),
        tenant_id: TenantId::from_raw("ten_p"),
        bucket_id: BucketId::from_raw("bkt_x"),
        bucket: "x".into(),
        prefix: String::new(),
        backend_id: "bk1".into(),
        mode: MigrationMode::Move,
        state: MigrationState::Running,
        cursor: 0,
        objects: 0,
        blobs: 0,
        bytes: 0,
        skipped: 0,
        error: None,
        created_by: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    store.insert_migration(&m).await.unwrap();
    let p = MigrationProgress {
        cursor: 7,
        objects: 2,
        blobs: 3,
        bytes: 30,
        skipped: 1,
    };
    assert!(
        store
            .advance_migration("mig1", MigrationState::Running, &p)
            .await
            .unwrap()
    );
    assert!(
        !store
            .advance_migration("mig1", MigrationState::Paused, &p)
            .await
            .unwrap()
    );
    assert!(
        store
            .set_migration_state(
                "mig1",
                &[MigrationState::Running],
                MigrationState::Paused,
                None
            )
            .await
            .unwrap()
    );
    assert!(
        !store.delete_backend("bk1").await.unwrap(),
        "a paused migration uses it"
    );
    let got = store.get_migration("mig1").await.unwrap().unwrap();
    assert_eq!(
        (got.cursor, got.blobs, got.state),
        (7, 3, MigrationState::Paused)
    );
    store
        .set_migration_state(
            "mig1",
            &[MigrationState::Paused],
            MigrationState::Cancelled,
            None,
        )
        .await
        .unwrap();
    assert!(store.delete_backend("bk1").await.unwrap());

    // Copies go with their blob.
    store.delete_pending_blob(&a).await.unwrap(); // active: no-op
    raw.set_blob_state(&a, "deleting").await;
    store.purge_blobs(std::slice::from_ref(&a)).await.unwrap();
    assert!(store.blob_locations(&a).await.unwrap().is_empty());
}

/// Erasure-coded blobs: layout, shard locations, verification order,
/// paging, adoption and cascade on purge (migration 0014).
async fn erasure_registry(backend: Backend) {
    use storage_core::StorageError;
    use storage_core::ports::{ErasureLayout, Location, LocationState};

    let (store, raw) = open_store(&backend).await;
    let store = store.as_ref();
    let coded = active_blob(store, 3000).await;
    let plain = active_blob(store, 10).await;
    let layout = ErasureLayout {
        data_shards: 4,
        parity_shards: 2,
        cell_size: 1024,
        stored_size: 3000,
    };
    assert_eq!(layout.stripes(), 1);
    assert_eq!(store.erasure_layout(&coded).await.unwrap(), None);
    // A shard needs its layout first.
    let n1 = Location::Node("n1".into());
    let n2 = Location::Node("n2".into());
    let err = store
        .put_shard(&coded, 0, &n1, LocationState::Ok)
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::BlobUnavailable { .. }),
        "{err:?}"
    );
    store.put_erasure_layout(&coded, &layout).await.unwrap();
    store.put_erasure_layout(&coded, &layout).await.unwrap(); // idempotent
    let other = ErasureLayout {
        parity_shards: 3,
        ..layout
    };
    assert!(store.put_erasure_layout(&coded, &other).await.is_err());
    assert_eq!(store.erasure_layout(&coded).await.unwrap(), Some(layout));
    let err = store
        .put_erasure_layout(&BlobId::generate(), &layout)
        .await
        .unwrap_err();
    assert!(
        matches!(err, StorageError::BlobUnavailable { .. }),
        "{err:?}"
    );

    for shard in 0..6u16 {
        let at = if shard % 2 == 0 { &n1 } else { &n2 };
        store
            .put_shard(&coded, shard, at, LocationState::Ok)
            .await
            .unwrap();
    }
    // A shard moving: briefly on two nodes; re-recording keeps one row.
    store
        .put_shard(&coded, 0, &n2, LocationState::Ok)
        .await
        .unwrap();
    store
        .put_shard(&coded, 0, &n2, LocationState::Damaged)
        .await
        .unwrap();
    let shards = store.blob_shards(&coded).await.unwrap();
    assert_eq!(shards.len(), 7);
    assert_eq!((shards[0].shard, &shards[0].location), (0, &n1));
    assert_eq!(shards[1].state, LocationState::Damaged);
    assert!(store.remove_shard(&coded, 0, &n2).await.unwrap());
    assert!(!store.remove_shard(&coded, 0, &n2).await.unwrap());

    // Verification order per location: never verified first.
    store
        .mark_shard_verified(&coded, 0, &n1, LocationState::Ok, Utc::now())
        .await
        .unwrap();
    let due = store
        .shard_verify_candidates(&n1, Utc::now() - Duration::hours(1), 10)
        .await
        .unwrap();
    let mut due_shards: Vec<u16> = due.iter().map(|c| c.shard).collect();
    due_shards.sort();
    assert_eq!(due_shards, vec![2, 4]);
    assert_eq!(due[0].layout, layout);
    assert_eq!(due[0].blob.id, coded);
    let due = store
        .shard_verify_candidates(&n1, Utc::now() + Duration::seconds(1), 10)
        .await
        .unwrap();
    assert_eq!(due.len(), 3);
    assert_eq!(due.last().unwrap().shard, 0, "verified last");

    // Paging over erasure-coded blobs only.
    let page = store.erasure_blobs(None, 10).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].blob.id, coded);
    assert_eq!(page[0].shards.len(), 6);
    assert!(
        store
            .erasure_blobs(Some(&coded), 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Start-up adoption never gives a coded blob a full copy.
    assert_eq!(store.adopt_unlocated_blobs(&n1).await.unwrap(), 1);
    assert!(store.blob_locations(&coded).await.unwrap().is_empty());
    assert_eq!(store.blob_locations(&plain).await.unwrap().len(), 1);

    // Layout and shards go with their blob.
    raw.set_blob_state(&coded, "deleting").await;
    store
        .purge_blobs(std::slice::from_ref(&coded))
        .await
        .unwrap();
    assert!(store.blob_shards(&coded).await.unwrap().is_empty());
    assert_eq!(store.erasure_layout(&coded).await.unwrap(), None);
}

/// The transcoder's view of blobs (who uses them, in which class) and its
/// two layout switches, each all or nothing.
async fn layout_switches_are_atomic(backend: Backend) {
    use std::time::Duration as StdDuration;
    use storage_core::ports::{ErasureLayout, LayoutCandidate, Location, LocationState};

    let f = fixture(&backend).await;
    let store = f.store.as_ref();

    // A blob shared by a STANDARD and a STANDARD_IA version (dedup), a
    // multipart part of a GLACIER_IR upload, a rendition.
    let (shared, _) = f.put("plain").await;
    let mut ia = f.commit("ia", vec![SegmentSource::Existing(shared.clone())]);
    ia.attributes.storage_class = Some("STANDARD_IA".into());
    f.store.commit_version(ia).await.unwrap();
    let upload = MultipartUpload {
        upload_id: "up-t".into(),
        tenant_id: f.tenant.clone(),
        bucket_id: f.bucket.id.clone(),
        owner_id: f.bucket.owner_id.clone(),
        key: "big".into(),
        attributes: ObjectAttributes {
            storage_class: Some("GLACIER_IR".into()),
            ..ObjectAttributes::default()
        },
        tags: vec![],
        checksum_algorithm: None,
        initiated: Utc::now(),
    };
    f.store.insert_upload(&upload).await.unwrap();
    let part = f.pending_blob().await;
    f.store
        .attach_part(AttachPart {
            upload_id: "up-t".into(),
            part_number: 1,
            blob: Some(SegmentSource::Pending(part.clone())),
            size: 10,
            etag: "e1".into(),
            blake3: "00".into(),
            checksum: None,
        })
        .await
        .unwrap();
    let (photo, _) = f.put("photo").await;
    let version = f
        .store
        .get_version(&f.bucket.id, "photo", None)
        .await
        .unwrap()
        .unwrap();
    let rendition = f.pending_blob().await;
    let variant = VariantRecord {
        version_seq: version.seq,
        name: "w320".into(),
        content_type: "image/webp".into(),
        format: "webp".into(),
        width: Some(320),
        height: Some(240),
        etag: "e".into(),
        policy_version: 0,
        created_at: Utc::now(),
        segment: storage_core::types::Segment {
            blob_id: rendition.clone(),
            size: 10,
            blake3: "00".into(),
            health: BlobHealthState::Unverified,
            format: Default::default(),
            key: None,
        },
    };
    assert!(f.store.commit_variant(&variant).await.unwrap());

    let all = store.layout_candidates(None, 100).await.unwrap();
    let find =
        |id: &BlobId| -> LayoutCandidate { all.iter().find(|c| &c.blob.id == id).unwrap().clone() };
    let c = find(&shared);
    assert_eq!(c.classes, ["STANDARD", "STANDARD_IA"]);
    assert!(!c.renditions);
    assert_eq!((c.layout, c.node_copies, c.stored_size), (None, 0, 10));
    assert_eq!(find(&part).classes, ["GLACIER_IR"]);
    assert_eq!(find(&photo).classes, ["STANDARD"]);
    let r = find(&rendition);
    assert!(r.classes.is_empty() && r.renditions);
    // Paged by id.
    let first = store.layout_candidates(None, 2).await.unwrap();
    assert_eq!(first.len(), 2);
    let rest = store
        .layout_candidates(Some(&first[1].blob.id), 100)
        .await
        .unwrap();
    assert_eq!(first.len() + rest.len(), all.len());
    assert!(all.windows(2).all(|w| w[0].blob.id < w[1].blob.id));

    // Copies → shards: only with the layout recorded and every shard
    // healthy on a node.
    let (n1, n2, n3) = (
        Location::Node("n1".into()),
        Location::Node("n2".into()),
        Location::Node("n3".into()),
    );
    let archive = Location::Backend("bk1".into());
    for l in [&n1, &n2, &archive] {
        store
            .put_location(&shared, l, LocationState::Ok)
            .await
            .unwrap();
    }
    let layout = ErasureLayout {
        data_shards: 2,
        parity_shards: 1,
        cell_size: 1024,
        stored_size: 10,
    };
    assert_eq!(
        store.switch_to_shards(&shared, &layout).await.unwrap(),
        None
    );
    store.put_erasure_layout(&shared, &layout).await.unwrap();
    for (shard, at, state) in [
        (0, &n1, LocationState::Ok),
        (1, &n2, LocationState::Ok),
        (2, &n3, LocationState::Damaged),
    ] {
        store.put_shard(&shared, shard, at, state).await.unwrap();
    }
    let c = store
        .layout_candidates(None, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.blob.id == shared)
        .unwrap();
    assert_eq!((c.layout, c.node_copies), (Some(layout), 2), "hybrid");
    assert_eq!(
        store.switch_to_shards(&shared, &layout).await.unwrap(),
        None,
        "shard 2 is damaged"
    );
    store
        .put_shard(&shared, 2, &n3, LocationState::Ok)
        .await
        .unwrap();
    let other = ErasureLayout {
        parity_shards: 2,
        ..layout
    };
    assert_eq!(store.switch_to_shards(&shared, &other).await.unwrap(), None);
    assert_eq!(store.blob_locations(&shared).await.unwrap().len(), 3);
    let mut removed = store
        .switch_to_shards(&shared, &layout)
        .await
        .unwrap()
        .unwrap();
    removed.sort();
    assert_eq!(removed, [n1.clone(), n2.clone()]);
    let left: Vec<Location> = store
        .blob_locations(&shared)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.location)
        .collect();
    assert_eq!(left, std::slice::from_ref(&archive), "backend copies stay");
    assert_eq!(
        store.switch_to_shards(&shared, &layout).await.unwrap(),
        Some(vec![]),
        "idempotent"
    );

    // Shards → copies: only with enough healthy node copies.
    assert!(
        store
            .switch_to_copies(&shared, &layout, 1)
            .await
            .unwrap()
            .is_none()
    );
    store
        .put_location(&shared, &n1, LocationState::Ok)
        .await
        .unwrap();
    store
        .put_location(&shared, &n2, LocationState::Damaged)
        .await
        .unwrap();
    assert!(
        store
            .switch_to_copies(&shared, &layout, 2)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .switch_to_copies(&shared, &other, 1)
            .await
            .unwrap()
            .is_none(),
        "another layout"
    );
    assert_eq!(store.blob_shards(&shared).await.unwrap().len(), 3);
    store
        .put_location(&shared, &n2, LocationState::Ok)
        .await
        .unwrap();
    let dropped = store
        .switch_to_copies(&shared, &layout, 2)
        .await
        .unwrap()
        .unwrap();
    let mut held: Vec<(u16, Location)> =
        dropped.into_iter().map(|s| (s.shard, s.location)).collect();
    held.sort();
    assert_eq!(held, [(0, n1.clone()), (1, n2.clone()), (2, n3.clone())]);
    assert_eq!(store.erasure_layout(&shared).await.unwrap(), None);
    assert!(store.blob_shards(&shared).await.unwrap().is_empty());
    assert_eq!(store.blob_locations(&shared).await.unwrap().len(), 3);
    assert!(
        store
            .switch_to_copies(&shared, &layout, 1)
            .await
            .unwrap()
            .is_none()
    );

    // Per-blob leases are given back, so they do not accumulate.
    let ttl = StdDuration::from_secs(60);
    assert!(store.try_lease("transcode:x", "a", ttl).await.unwrap());
    assert!(!store.try_lease("transcode:x", "b", ttl).await.unwrap());
    assert!(!store.release_lease("transcode:x", "b").await.unwrap());
    assert!(store.release_lease("transcode:x", "a").await.unwrap());
    assert!(!store.release_lease("transcode:x", "a").await.unwrap());
    assert!(store.try_lease("transcode:x", "b", ttl).await.unwrap());
}

/// Nodes racing for one lease: exactly one holds it.
async fn leases_have_one_holder_under_contention(backend: Backend) {
    let (store, _raw) = open_store(&backend).await;
    for round in 0..5 {
        let name = format!("lease-{round}");
        let mut tasks = Vec::new();
        for node in 0..16 {
            let store = store.clone();
            let name = name.clone();
            tasks.push(tokio::spawn(async move {
                store
                    .try_lease(
                        &name,
                        &format!("n{node}"),
                        std::time::Duration::from_secs(60),
                    )
                    .await
            }));
        }
        let mut holders = 0;
        for task in tasks {
            match task.await.unwrap() {
                Ok(true) => holders += 1,
                Ok(false) => {}
                Err(storage_core::StorageError::Metadata(m)) => {
                    assert!(m.contains("conflicting"), "{m}");
                }
                Err(other) => panic!("{other:?}"),
            }
        }
        assert_eq!(holders, 1, "round {round}");
    }
}

// ---- search index ------------------------------------------------------------

fn search_doc(
    bucket: &str,
    key: &str,
    seq: i64,
    body: &str,
) -> storage_core::ports::SearchDocument {
    storage_core::ports::SearchDocument {
        tenant_id: TenantId::from_raw("ten_s"),
        bucket_id: BucketId::from_raw(bucket),
        key: key.into(),
        version_id: format!("v{seq}"),
        version_seq: seq,
        content_type: Some("text/plain".into()),
        intent: None,
        size: body.len() as u64,
        last_modified: Utc::now(),
        title: storage_core::search::key_words(key),
        body: body.into(),
    }
}

fn filter(buckets: &[&str]) -> storage_core::ports::SearchFilter {
    storage_core::ports::SearchFilter {
        tenant_id: TenantId::from_raw("ten_s"),
        buckets: buckets.iter().map(|b| BucketId::from_raw(*b)).collect(),
        prefix: None,
        content_type: None,
        intent: None,
    }
}

fn words(q: &str) -> Vec<String> {
    storage_core::search::terms(q, 16)
}

async fn full_text_and_vectors(backend: Backend) {
    let (store, raw) = open_store(&backend).await;
    store
        .upsert_search_document(
            &search_doc("b1", "reports/q3-budget.txt", 1, "Marketing budget for Q3"),
            Some(("m", &[1.0, 0.0])),
        )
        .await
        .unwrap();
    store
        .upsert_search_document(
            &search_doc("b1", "notes/отчёт.md", 2, "Квартальный отчёт о продажах"),
            Some(("m", &[0.0, 1.0])),
        )
        .await
        .unwrap();
    store
        .upsert_search_document(
            &search_doc("b2", "other/budget.txt", 3, "budget elsewhere"),
            None,
        )
        .await
        .unwrap();

    let hits = store
        .search_text(&filter(&["b1"]), &words("budg"), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "prefix match, bucket filter");
    assert_eq!(hits[0].key, "reports/q3-budget.txt");
    assert!(hits[0].snippet.as_deref().unwrap().contains("[budget]"));
    let hits = store
        .search_text(&filter(&["b1", "b2"]), &words("budget"), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 2);
    let hits = store
        .search_text(&filter(&["b1"]), &words("отчет"), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "ё folded, cyrillic tokenised");
    assert!(
        store
            .search_text(&filter(&["b1"]), &words("budget продаж"), 10)
            .await
            .unwrap()
            .is_empty(),
        "AND"
    );
    let mut f = filter(&["b1", "b2"]);
    f.prefix = Some("other/".into());
    assert_eq!(
        store
            .search_text(&f, &words("budget"), 10)
            .await
            .unwrap()
            .len(),
        1
    );
    // Query syntax in raw terms is inert.
    let raw_terms = vec!["budget".to_owned(), "(x".to_owned(), "!y:*".to_owned()];
    assert!(
        store
            .search_text(&filter(&["b1", "b2"]), &raw_terms, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Title (key words) outweighs body.
    store
        .upsert_search_document(&search_doc("b3", "forecast/plan.txt", 10, "notes"), None)
        .await
        .unwrap();
    store
        .upsert_search_document(
            &search_doc("b3", "misc/notes.txt", 11, "the forecast"),
            None,
        )
        .await
        .unwrap();
    let hits = store
        .search_text(&filter(&["b3"]), &words("forecast"), 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].key, "forecast/plan.txt", "{hits:?}");
    assert!(hits[0].score >= hits[1].score);

    // Latin diacritics fold (SQLite: unicode61 remove_diacritics; PostgreSQL:
    // unaccent, when the extension could be installed).
    let folds = raw.folds_latin_diacritics().await;
    if folds {
        store
            .upsert_search_document(
                &search_doc("b3", "menu/drinks.txt", 12, "Café crème brûlée"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .search_text(&filter(&["b3"]), &words("creme brulee"), 10)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .search_text(&filter(&["b3"]), &words("café"), 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    // Older versions never replace newer ones; updates re-index.
    store
        .upsert_search_document(
            &search_doc("b1", "reports/q3-budget.txt", 0, "stale words"),
            None,
        )
        .await
        .unwrap();
    assert!(
        store
            .search_text(&filter(&["b1"]), &words("stale"), 10)
            .await
            .unwrap()
            .is_empty()
    );
    store
        .upsert_search_document(
            &search_doc("b1", "reports/q3-budget.txt", 5, "revised forecast"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .search_text(&filter(&["b1"]), &words("forecast"), 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .search_text(&filter(&["b1"]), &words("marketing"), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .search_document_state(&BucketId::from_raw("b1"), "reports/q3-budget.txt")
            .await
            .unwrap(),
        Some((5, None))
    );

    let vectors = store
        .vector_candidates(&filter(&["b1", "b2"]), "m", 10)
        .await
        .unwrap();
    assert_eq!(vectors.len(), 1);
    assert_eq!(vectors[0].vector, vec![0.0, 1.0]);

    store
        .delete_search_document(&BucketId::from_raw("b1"), "notes/отчёт.md")
        .await
        .unwrap();
    assert!(
        store
            .search_text(&filter(&["b1"]), &words("отчет"), 10)
            .await
            .unwrap()
            .is_empty()
    );
    let stats = store.search_index_stats(None).await.unwrap();
    assert_eq!(stats.embedded, 0);
    assert_eq!(stats.documents, 4 + u64::from(folds));
}

/// Deterministic vectors around a few centres (16 dimensions).
fn test_vector(seed: u64) -> Vec<f32> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut next = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    };
    let centre = seed % 8;
    let mut v: Vec<f32> = (0..16)
        .map(|i| if i as u64 % 8 == centre { 2.0 } else { 0.0 } + next())
        .collect();
    storage_core::search::normalize(&mut v);
    v
}

fn vector_doc(
    tenant: &str,
    bucket: &str,
    key: &str,
    seq: i64,
) -> storage_core::ports::SearchDocument {
    let mut doc = search_doc(bucket, key, seq, "text");
    doc.tenant_id = TenantId::from_raw(tenant);
    doc
}

fn vector_filter(tenant: &str, buckets: &[&str]) -> storage_core::ports::SearchFilter {
    let mut f = filter(buckets);
    f.tenant_id = TenantId::from_raw(tenant);
    f
}

/// Exact top `k` keys of a filter (the reference for the graph).
async fn exact_keys(
    store: &Arc<dyn MetadataStore>,
    f: &storage_core::ports::SearchFilter,
    q: &[f32],
    k: usize,
) -> Vec<String> {
    let mut scored: Vec<(f32, String)> = store
        .vector_candidates(f, "m", 100_000)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (storage_core::search::cosine(q, &c.vector), c.hit.key))
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().take(k).map(|(_, key)| key).collect()
}

async fn vector_index_follows_the_store(backend: Backend) {
    use storage_core::ann::{AnnConfig, VectorIndexes};
    let (store, _raw) = open_store(&backend).await;
    // Tenant A: 240 vectors in two buckets and 10 in a small one; tenant B
    // holds the very same vectors under its own buckets.
    for (tenant, prefix) in [("ten_a", "a"), ("ten_b", "b")] {
        for i in 0..250u64 {
            let bucket = match i {
                0..120 => format!("{prefix}1"),
                120..240 => format!("{prefix}2"),
                _ => format!("{prefix}3"),
            };
            store
                .upsert_search_document(
                    &vector_doc(tenant, &bucket, &format!("k/{i:03}"), 1),
                    Some(("m", &test_vector(i))),
                )
                .await
                .unwrap();
        }
    }
    let config = AnnConfig {
        threshold: 100,
        check_interval: std::time::Duration::ZERO,
        ..AnnConfig::default()
    };
    let ann = VectorIndexes::new(config.clone(), store.clone());
    let fa = vector_filter("ten_a", &["a1", "a2", "a3"]);
    let q = test_vector(1_000_003);

    // The first query schedules the build and is answered exactly.
    assert!(ann.search(&fa, "m", &q, 10).await.unwrap().is_none());
    ann.settle().await;
    let hits = ann.search(&fa, "m", &q, 10).await.unwrap().expect("graph");
    let keys: Vec<String> = hits.iter().map(|h| h.key.clone()).collect();
    let exact = exact_keys(&store, &fa, &q, 10).await;
    let overlap = keys.iter().filter(|k| exact.contains(k)).count();
    assert!(overlap >= 9, "{keys:?} vs {exact:?}");
    assert!(hits.windows(2).all(|w| w[0].score >= w[1].score));
    assert!(
        hits.iter()
            .all(|h| ["a1", "a2", "a3"].contains(&h.bucket_id.as_str()))
    );

    // Tenant isolation: tenant B's graph never proposes A's documents, even
    // for a filter naming A's buckets (no graph match → exact → nothing).
    let fb = vector_filter("ten_b", &["b1", "b2"]);
    ann.search(&fb, "m", &q, 10).await.unwrap();
    ann.settle().await;
    let hits = ann.search(&fb, "m", &q, 10).await.unwrap().expect("graph");
    assert_eq!(hits.len(), 10);
    assert!(
        hits.iter()
            .all(|h| ["b1", "b2"].contains(&h.bucket_id.as_str()))
    );
    let foreign = vector_filter("ten_b", &["a1", "a2"]);
    assert!(ann.search(&foreign, "m", &q, 10).await.unwrap().is_none());
    assert!(
        store
            .vector_candidates(&foreign, "m", 100)
            .await
            .unwrap()
            .is_empty()
    );

    // Bucket filter inside the graph; prefix filter on the re-read rows.
    let a2 = vector_filter("ten_a", &["a2"]);
    let hits = ann.search(&a2, "m", &q, 10).await.unwrap().expect("graph");
    assert_eq!(hits.len(), 10);
    assert!(hits.iter().all(|h| h.bucket_id.as_str() == "a2"));
    let mut prefixed = fa.clone();
    prefixed.prefix = Some("k/2".into());
    let hits = ann
        .search(&prefixed, "m", &q, 10)
        .await
        .unwrap()
        .expect("graph");
    assert!(!hits.is_empty() && hits.iter().all(|h| h.key.starts_with("k/2")));

    // Threshold switching: the small bucket (10 vectors) is searched exactly.
    let a3 = vector_filter("ten_a", &["a3"]);
    assert!(ann.search(&a3, "m", &q, 10).await.unwrap().is_none());

    // Deletes are never returned; new and re-embedded documents are found.
    let top = ann.search(&fa, "m", &q, 3).await.unwrap().expect("graph");
    for hit in &top {
        store
            .delete_search_document(&hit.bucket_id, &hit.key)
            .await
            .unwrap();
    }
    let hits = ann.search(&fa, "m", &q, 10).await.unwrap().expect("graph");
    assert_eq!(hits.len(), 10);
    assert!(hits.iter().all(|h| top.iter().all(|t| t.key != h.key)));
    store
        .upsert_search_document(&vector_doc("ten_a", "a1", "new", 1), Some(("m", &q)))
        .await
        .unwrap();
    store
        .upsert_search_document(&vector_doc("ten_a", "a2", "k/200", 2), Some(("m", &q)))
        .await
        .unwrap();
    let hits = ann.search(&fa, "m", &q, 10).await.unwrap().expect("graph");
    let first: Vec<&str> = hits[..2].iter().map(|h| h.key.as_str()).collect();
    assert!(
        first.contains(&"new") && first.contains(&"k/200"),
        "{first:?}"
    );
    assert!((hits[0].score - 1.0).abs() < 1e-5);

    // A restart rebuilds the graph from the stored vectors.
    ann.settle().await;
    let restarted = VectorIndexes::new(config.clone(), store.clone());
    assert_eq!(restarted.warm("m").await.unwrap(), 2);
    let again = restarted
        .search(&fa, "m", &q, 10)
        .await
        .unwrap()
        .expect("graph");
    let before: Vec<&str> = hits.iter().map(|h| h.key.as_str()).collect();
    let after: Vec<&str> = again.iter().map(|h| h.key.as_str()).collect();
    assert!(
        after.iter().filter(|k| before.contains(k)).count() >= 9,
        "{before:?} vs {after:?}"
    );
    let stats = restarted.stats();
    assert_eq!(stats.len(), 2);
    assert!(stats.iter().all(|s| s.state == "ready" && s.vectors >= 240));
    assert!(restarted.used_bytes() > 0);

    // Shrinking well below the threshold drops the graph (exact search).
    for i in 0..250u64 {
        let bucket = match i {
            0..120 => "a1",
            120..240 => "a2",
            _ => "a3",
        };
        store
            .delete_search_document(&BucketId::from_raw(bucket), &format!("k/{i:03}"))
            .await
            .unwrap();
    }
    assert!(restarted.search(&fa, "m", &q, 10).await.unwrap().is_none());
    restarted.settle().await;
    assert!(restarted.search(&fa, "m", &q, 10).await.unwrap().is_none());
    assert_eq!(
        store
            .vector_count(&TenantId::from_raw("ten_a"), "m")
            .await
            .unwrap(),
        1
    );
}

mod admin_users;
mod sts;
