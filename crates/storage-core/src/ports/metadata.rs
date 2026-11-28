//! Metadata persistence port.
//!
//! Every method that mutates state is a *single transaction* in the backing
//! store. Operations are expressed at the domain level ("commit this version",
//! "attach this part") rather than as raw CRUD so that each backend can enforce
//! the invariants atomically — reference counts, versioning semantics and
//! outbox events never get out of step with each other.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::audit::{AuditEvent, AuditQuery, AuditRecord};
use crate::errors::Result;
use crate::events::OutboxEvent;
use crate::types::{
    AccessKey, BlobHealthState, BlobId, BlobRecord, BlobReference, Bucket, BucketId, KeyStatus,
    MultipartPart, MultipartUpload, ObjectAttributes, ObjectChecksum, ObjectId, ObjectSummary,
    ObjectVersion, Tag, TenantId, UserId, VersionSummary, VersioningState,
};

/// Kinds of per-bucket configuration documents.
///
/// Each kind is stored as one opaque document (JSON written by the core);
/// adapters persist it without interpreting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BucketConfigKind {
    Cors,
    /// Bucket policy, stored as the caller's JSON document (validated by the
    /// protocol layer, which owns the policy language).
    Policy,
    Lifecycle,
    /// Residency rules (where copies of the bucket's data may live).
    Residency,
}

impl BucketConfigKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cors => "cors",
            Self::Policy => "policy",
            Self::Lifecycle => "lifecycle",
            Self::Residency => "residency",
        }
    }
}

/// A blob that has been staged and is about to be placed.
#[derive(Debug, Clone)]
pub struct NewBlob {
    pub id: BlobId,
    pub tenant_id: TenantId,
    pub size: u64,
    pub blake3: String,
    pub format: crate::types::BlobFormat,
    pub key: Option<crate::types::WrappedKey>,
    pub stored_size: u64,
}

/// How a new version obtains its bytes.
#[derive(Debug, Clone)]
pub enum SegmentSource {
    /// A freshly placed blob in `pending` state: it is activated with ref_count 1.
    Pending(BlobId),
    /// An existing active blob (copy, multipart completion): ref_count += 1.
    Existing(BlobId),
}

/// Conditions evaluated atomically against the current latest version.
#[derive(Debug, Clone, Default)]
pub struct WritePrecondition {
    /// `If-Match`: the current object must exist with one of these ETags.
    pub if_match: Option<Vec<String>>,
    /// `If-None-Match: *`: the key must not currently exist.
    pub if_none_match_any: bool,
    /// `If-None-Match: <etags>`: the current object (if any) must not have
    /// one of these ETags.
    pub if_none_match: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct CommitVersion {
    pub tenant_id: TenantId,
    pub bucket_id: BucketId,
    pub bucket_name: String,
    pub key: String,
    pub size: u64,
    pub etag: String,
    pub content_hash: Option<String>,
    pub checksum: Option<ObjectChecksum>,
    pub attributes: ObjectAttributes,
    pub tags: Vec<Tag>,
    pub segments: Vec<SegmentSource>,
    pub parts_count: Option<u32>,
    pub precondition: WritePrecondition,
    /// Multipart upload consumed by this commit (its parts are released).
    pub completes_upload: Option<String>,
    /// The storage class keeps its data on an external tier: queue a tier
    /// move for the new version in the same transaction.
    pub tier_move: bool,
}

#[derive(Debug, Clone)]
pub struct CommittedVersion {
    pub object_id: ObjectId,
    pub version_id: String,
    pub last_modified: DateTime<Utc>,
    pub versioning: VersioningState,
}

#[derive(Debug, Clone)]
pub struct DeleteObjectRequest {
    pub tenant_id: TenantId,
    pub bucket_id: BucketId,
    pub bucket_name: String,
    pub key: String,
    pub version_id: Option<String>,
    /// Checked atomically with the deletion; a mismatch fails with
    /// `PreconditionFailed` and changes nothing.
    pub precondition: DeletePrecondition,
}

/// Guards for deletions decided earlier (lifecycle): the state they were
/// decided on must still hold when they run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DeletePrecondition {
    #[default]
    None,
    /// The key's latest version (object or delete marker) still has this seq.
    LatestSeq(i64),
    /// The addressed version (`version_id`) is still not the latest.
    NotLatest,
}

#[derive(Debug, Clone, Default)]
pub struct DeleteObjectOutcome {
    /// Version id that was removed or created (delete marker).
    pub version_id: Option<String>,
    /// The removed version was a delete marker, or a delete marker was created.
    pub delete_marker: bool,
}

/// Lower bound for key-ordered scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStart {
    pub key: String,
    pub inclusive: bool,
}

/// Lower bound for version scans: continue *after* `(key, seq)` in
/// (key ASC, seq DESC) order, or at `key` (inclusive) when `seq` is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionStart {
    pub key: String,
    pub after_seq: Option<i64>,
    pub inclusive_key: bool,
}

#[derive(Debug, Clone)]
pub struct AttachPart {
    pub upload_id: String,
    pub part_number: u32,
    /// The part's bytes: a freshly placed blob (UploadPart, or a ranged
    /// UploadPartCopy) or an existing active blob shared with the copy
    /// source (zero-copy UploadPartCopy). `None` for an empty part.
    pub blob: Option<SegmentSource>,
    pub size: u64,
    pub etag: String,
    pub blake3: String,
    pub checksum: Option<ObjectChecksum>,
}

#[derive(Debug, Clone, Default)]
pub struct StoreStats {
    /// Bytes on disk after compression and encryption.
    pub stored_bytes: u64,
    pub buckets: u64,
    pub object_versions: u64,
    pub blobs: u64,
    pub blob_bytes: u64,
    pub pending_blobs: u64,
    pub garbage_blobs: u64,
    pub multipart_uploads: u64,
    pub outbox_backlog: u64,
}

/// Logical usage of a bucket or tenant (all versions count).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Versions that are not delete markers.
    pub objects: u64,
    pub bytes: u64,
    pub delete_markers: u64,
}

/// Limits; `None` = unlimited in that dimension.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    pub max_bytes: Option<u64>,
    pub max_objects: Option<u64>,
}

impl Quota {
    pub fn is_unlimited(&self) -> bool {
        self.max_bytes.is_none() && self.max_objects.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuotaScope {
    Tenant(TenantId),
    Bucket(BucketId),
}

impl QuotaScope {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Tenant(_) => "tenant",
            Self::Bucket(_) => "bucket",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Tenant(id) => id.as_str(),
            Self::Bucket(id) => id.as_str(),
        }
    }
}

/// A quota that applies to a write, with the scope's current usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaState {
    /// `bucket` or `tenant`.
    pub scope: &'static str,
    pub quota: Quota,
    pub usage: Usage,
}

/// Usage and quota of one scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeUsage {
    pub scope: QuotaScope,
    /// Bucket name for bucket scopes.
    pub name: Option<String>,
    /// Owning tenant for bucket scopes.
    pub tenant_id: Option<TenantId>,
    pub usage: Usage,
    pub quota: Option<Quota>,
}

/// One end of a relation (by bucket id and key).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NodeRef {
    pub bucket_id: BucketId,
    pub key: String,
}

/// A stored relation edge `source --relation--> target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationRecord {
    pub id: i64,
    pub tenant_id: TenantId,
    pub source: NodeRef,
    pub relation: String,
    pub target: NodeRef,
    pub metadata: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeDirection {
    /// Edges whose source is the node.
    Outgoing,
    /// Edges whose target is the node.
    Incoming,
}

/// A stored intent policy version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPolicy {
    pub intent: String,
    pub version: u32,
    pub document: String,
    pub created_at: DateTime<Utc>,
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

impl JobState {
    pub const ALL: [JobState; 5] = [
        Self::Pending,
        Self::Running,
        Self::Done,
        Self::Failed,
        Self::Skipped,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewJob {
    pub tenant_id: TenantId,
    pub bucket_id: BucketId,
    pub key: String,
    pub version_id: String,
    pub version_seq: i64,
    pub intent: String,
    pub policy_version: u32,
    /// Stable action id (`media`, `image:<name>`, `video:<name>`, `expire`).
    pub action: String,
    /// JSON action specification.
    pub spec: String,
    pub not_before: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRecord {
    pub id: i64,
    pub job: NewJob,
    pub state: JobState,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobOutcome {
    Done,
    /// Nothing to do (object gone, superseded, …).
    Skipped(String),
    /// Give up.
    Failed(String),
    /// Try again at the given time.
    Retry {
        error: String,
        at: DateTime<Utc>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct JobFilter {
    pub state: Option<JobState>,
    pub version_seq: Option<i64>,
    pub after_id: i64,
    pub limit: u32,
}

/// What the media engine found out about a version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRecord {
    pub version_seq: i64,
    pub kind: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    pub pages: Option<u32>,
    pub format: Option<String>,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub probed_at: DateTime<Utc>,
}

/// A rendition of a version, stored as its own blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantRecord {
    pub version_seq: i64,
    pub name: String,
    pub content_type: String,
    pub format: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub etag: String,
    pub policy_version: u32,
    pub created_at: DateTime<Utc>,
    /// The blob (size, BLAKE3, health) — read side; on commit only the id
    /// is used.
    pub segment: crate::types::Segment,
}

/// Active blobs per health state (integrity overview).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobHealthSummary {
    pub unverified: u64,
    pub healthy: u64,
    pub corrupted: u64,
    pub missing: u64,
    /// Oldest verification among verified blobs (scrub backlog indicator).
    pub oldest_verification: Option<DateTime<Utc>>,
}

#[async_trait]
pub trait MetadataStore:
    crate::ports::PlacementStore
    + crate::ports::SearchStore
    + crate::ports::RbacStore
    + crate::ports::StsStore
    + crate::ports::RestoreStore
    + crate::ports::AdminUserStore
    + Send
    + Sync
    + 'static
{
    fn backend_name(&self) -> &'static str;

    async fn ping(&self) -> Result<()>;

    async fn stats(&self) -> Result<StoreStats>;

    // ---- identity ---------------------------------------------------------
    async fn ensure_tenant(&self, id: &TenantId, name: &str) -> Result<()>;
    async fn ensure_user(&self, id: &UserId, tenant_id: &TenantId, name: &str) -> Result<()>;
    async fn insert_access_key(&self, key: &AccessKey) -> Result<()>;
    async fn get_access_key(&self, access_key_id: &str) -> Result<Option<AccessKey>>;
    async fn list_access_keys(&self) -> Result<Vec<AccessKey>>;
    async fn set_access_key_status(&self, access_key_id: &str, status: KeyStatus) -> Result<bool>;
    async fn delete_access_key(&self, access_key_id: &str) -> Result<bool>;

    // ---- buckets ----------------------------------------------------------
    /// Fails with `BucketAlreadyExists` / `BucketAlreadyOwnedByYou`.
    async fn insert_bucket(&self, bucket: &Bucket) -> Result<()>;
    async fn get_bucket(&self, name: &str) -> Result<Option<Bucket>>;
    async fn list_buckets(&self, tenant_id: Option<&TenantId>) -> Result<Vec<Bucket>>;
    /// Fails with `BucketNotEmpty` if any version exists. In-progress multipart
    /// uploads are aborted in the same transaction.
    async fn delete_bucket(&self, bucket: &Bucket) -> Result<()>;
    async fn set_bucket_versioning(
        &self,
        bucket_id: &BucketId,
        state: VersioningState,
    ) -> Result<()>;

    // ---- bucket configuration ---------------------------------------------
    async fn get_bucket_config(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
    ) -> Result<Option<String>>;
    /// Insert or replace the document of `kind`.
    async fn put_bucket_config(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
        document: &str,
    ) -> Result<()>;
    /// Returns false if there was nothing to delete.
    async fn delete_bucket_config(
        &self,
        bucket_id: &BucketId,
        kind: BucketConfigKind,
    ) -> Result<bool>;

    // ---- blobs ------------------------------------------------------------
    async fn insert_pending_blob(&self, blob: &NewBlob) -> Result<()>;
    /// Encrypted blobs whose data key is wrapped by another KEK than
    /// `current`, by id after `after` (key rotation).
    async fn blobs_with_other_key(
        &self,
        current: &str,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>>;
    /// Replace a blob's wrapped key if it is still wrapped by `old_key_id`.
    async fn set_blob_key(
        &self,
        id: &BlobId,
        old_key_id: &str,
        key: &crate::types::WrappedKey,
    ) -> Result<bool>;
    /// Blobs and stored bytes per KEK (`None`: not encrypted), with the
    /// logical and stored totals.
    async fn key_usage(&self) -> Result<Vec<(Option<String>, u64, u64)>>;
    /// Active blobs (by id after `after`) with their stored reference count
    /// and the references that actually exist (versions, parts, variants).
    async fn blob_references_count(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<(BlobId, i64, i64)>>;
    /// Set a blob's reference count if it still equals `expected`.
    async fn fix_ref_count(&self, id: &BlobId, expected: i64, actual: i64) -> Result<bool>;
    /// Groups of active, healthy blobs of one tenant with identical content.
    async fn duplicate_blobs(&self, limit: u32) -> Result<Vec<Vec<BlobRecord>>>;
    /// Move every reference from `duplicate` to `keep` (same tenant and
    /// content) in one transaction; `duplicate` is left unreferenced for
    /// GC. Returns the references moved.
    async fn merge_blob(&self, keep: &BlobId, duplicate: &BlobId) -> Result<u64>;
    /// An active, healthy blob of the tenant with this content (dedup).
    async fn find_blob(
        &self,
        tenant_id: &TenantId,
        blake3: &str,
        size: u64,
    ) -> Result<Option<BlobRecord>>;
    /// Make a pending blob active without references (a delta chunk
    /// waiting to be committed; GC reclaims it after the grace period).
    async fn activate_blob(&self, id: &BlobId) -> Result<bool>;
    /// Remove a blob row that is still pending (failed write). Idempotent.
    async fn delete_pending_blob(&self, id: &BlobId) -> Result<()>;
    async fn list_pending_blobs(
        &self,
        created_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>>;
    /// Atomically move unreferenced active blobs whose last change predates
    /// `idle_since` into the `deleting` state and return them.
    async fn claim_garbage_blobs(
        &self,
        idle_since: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>>;
    async fn list_deleting_blobs(&self, limit: u32) -> Result<Vec<BlobRecord>>;
    /// Forget blobs whose physical bytes have been removed.
    async fn purge_blobs(&self, ids: &[BlobId]) -> Result<()>;
    /// Page through every blob (for scrubbing), ordered by id.
    async fn scan_blobs(&self, after: Option<&BlobId>, limit: u32) -> Result<Vec<BlobRecord>>;

    // ---- integrity --------------------------------------------------------
    /// Active blobs never verified or last verified before `verified_before`,
    /// never-verified first, then least recently verified.
    async fn scrub_candidates(
        &self,
        verified_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>>;
    /// Record a scrub verdict. Does not touch `updated_at` (the GC clock).
    async fn set_blob_health(
        &self,
        id: &BlobId,
        health: BlobHealthState,
        verified_at: DateTime<Utc>,
    ) -> Result<()>;
    /// Active blobs whose health is `corrupted` or `missing`, by id.
    async fn list_damaged_blobs(
        &self,
        after: Option<&BlobId>,
        limit: u32,
    ) -> Result<Vec<BlobRecord>>;
    /// Object versions and multipart parts that use the blob.
    async fn blob_references(&self, id: &BlobId, limit: u32) -> Result<Vec<BlobReference>>;
    async fn blob_health_summary(&self) -> Result<BlobHealthSummary>;

    // ---- object graph -----------------------------------------------------
    /// Insert an edge. Returns `None` when the identical edge exists.
    async fn insert_relation(&self, relation: &RelationRecord) -> Result<Option<i64>>;
    async fn delete_relation(
        &self,
        source: &NodeRef,
        relation: &str,
        target: &NodeRef,
    ) -> Result<bool>;
    /// Edges of one node, by id after `after_id`, optionally of one type.
    async fn list_relations(
        &self,
        node: &NodeRef,
        direction: EdgeDirection,
        relation: Option<&str>,
        after_id: i64,
        limit: u32,
    ) -> Result<Vec<RelationRecord>>;
    async fn count_relations(&self, node: &NodeRef, direction: EdgeDirection) -> Result<u64>;
    /// Remove every edge touching the node (both directions).
    async fn delete_relations_of(&self, node: &NodeRef) -> Result<u64>;
    /// Page through all edges by id (maintenance).
    async fn scan_relations(&self, after_id: i64, limit: u32) -> Result<Vec<RelationRecord>>;

    // ---- intents, jobs, media ---------------------------------------------
    /// Store a new policy version (1 + the latest); returns it.
    async fn put_intent_policy(
        &self,
        tenant_id: &TenantId,
        intent: &str,
        document: &str,
        created_by: Option<&str>,
    ) -> Result<u32>;
    /// A version, or the latest when `version` is `None`.
    async fn intent_policy(
        &self,
        tenant_id: &TenantId,
        intent: &str,
        version: Option<u32>,
    ) -> Result<Option<StoredPolicy>>;
    /// Every version of one intent, newest first.
    async fn intent_policy_versions(
        &self,
        tenant_id: &TenantId,
        intent: &str,
    ) -> Result<Vec<StoredPolicy>>;
    /// The latest version of every intent with a stored policy.
    async fn list_intent_policies(&self, tenant_id: &TenantId) -> Result<Vec<StoredPolicy>>;
    /// Insert jobs; existing (version, action, policy version) are kept.
    async fn enqueue_jobs(&self, jobs: &[NewJob]) -> Result<u64>;
    /// Lease due jobs (pending, or running with an expired lease).
    async fn claim_jobs(
        &self,
        now: DateTime<Utc>,
        lease_until: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<JobRecord>>;
    /// Lease one specific job if it is pending (due or not) or its lease
    /// expired (instant rendering).
    async fn claim_job(&self, id: i64, lease_until: DateTime<Utc>) -> Result<Option<JobRecord>>;
    async fn finish_job(&self, id: i64, outcome: &JobOutcome) -> Result<()>;
    async fn list_jobs(&self, filter: &JobFilter) -> Result<Vec<JobRecord>>;
    async fn job_counts(&self) -> Result<Vec<(JobState, u64)>>;
    /// Put a failed or skipped job back in the queue.
    async fn retry_job(&self, id: i64) -> Result<bool>;
    /// Forget finished jobs (done, skipped, failed) updated before `before`.
    async fn prune_jobs(&self, before: DateTime<Utc>) -> Result<u64>;
    /// Returns false when the version no longer exists.
    async fn put_object_media(&self, media: &MediaRecord) -> Result<bool>;
    async fn object_media(&self, version_seq: i64) -> Result<Option<MediaRecord>>;
    /// Activate the pending variant blob and attach it, replacing a variant
    /// of the same name. Returns false (and changes nothing) when the
    /// version no longer exists; the caller then releases the blob.
    async fn commit_variant(&self, variant: &VariantRecord) -> Result<bool>;
    async fn list_variants(&self, version_seq: i64) -> Result<Vec<VariantRecord>>;

    // ---- usage & quotas ---------------------------------------------------
    /// Usage and quota of one tenant or bucket (zero usage if unknown).
    async fn scope_usage(&self, scope: &QuotaScope) -> Result<ScopeUsage>;
    /// Every tenant and bucket, tenants first.
    async fn list_usage(&self) -> Result<Vec<ScopeUsage>>;
    /// Quotas (with usage) that a write into `bucket_id` counts against;
    /// usually empty, and then cheap.
    async fn quotas_for_write(
        &self,
        tenant_id: &TenantId,
        bucket_id: &BucketId,
    ) -> Result<Vec<QuotaState>>;
    /// Set (`Some`) or remove (`None`) a quota.
    async fn set_quota(&self, scope: &QuotaScope, quota: Option<Quota>) -> Result<()>;

    // ---- objects ----------------------------------------------------------
    async fn commit_version(&self, commit: CommitVersion) -> Result<CommittedVersion>;
    /// `version_id = None` resolves the latest version (which may be a delete marker).
    async fn get_version(
        &self,
        bucket_id: &BucketId,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<Option<ObjectVersion>>;
    async fn delete_object(&self, request: DeleteObjectRequest) -> Result<DeleteObjectOutcome>;
    /// Latest, non-deleted objects in key order within `[start, end)`.
    async fn scan_objects(
        &self,
        bucket_id: &BucketId,
        start: &KeyStart,
        end: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ObjectSummary>>;
    /// All versions and delete markers in (key ASC, seq DESC) order.
    async fn scan_versions(
        &self,
        bucket_id: &BucketId,
        start: &VersionStart,
        end: Option<&str>,
        limit: u32,
    ) -> Result<Vec<VersionSummary>>;
    async fn set_version_tags(
        &self,
        bucket_id: &BucketId,
        key: &str,
        version_id: &str,
        tags: &[Tag],
    ) -> Result<()>;

    // ---- multipart --------------------------------------------------------
    async fn insert_upload(&self, upload: &MultipartUpload) -> Result<()>;
    async fn get_upload(&self, upload_id: &str) -> Result<Option<MultipartUpload>>;
    /// Activate (pending) or reference (existing, `ref_count + 1`) the
    /// part's blob and attach it, releasing any blob previously attached
    /// under the same part number. An existing blob that is no longer
    /// active fails with `BlobUnavailable`.
    async fn attach_part(&self, part: AttachPart) -> Result<()>;
    async fn list_parts(
        &self,
        upload_id: &str,
        after_part: u32,
        limit: u32,
    ) -> Result<Vec<MultipartPart>>;
    /// Release all parts and forget the upload. Returns false if it did not exist.
    async fn abort_upload(&self, upload_id: &str) -> Result<bool>;
    /// Uploads ordered by (key, upload_id). With `after_key` only, continues
    /// with keys strictly greater than it; with both, continues after the pair.
    async fn list_uploads(
        &self,
        bucket_id: &BucketId,
        prefix: &str,
        after_key: Option<&str>,
        after_upload_id: Option<&str>,
        limit: u32,
    ) -> Result<Vec<MultipartUpload>>;
    async fn list_stale_uploads(
        &self,
        initiated_before: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<String>>;

    // ---- audit ------------------------------------------------------------
    /// Append entries (one transaction). The log is append-only apart from
    /// retention pruning.
    async fn insert_audit_events(&self, events: &[AuditEvent]) -> Result<()>;
    /// Newest first.
    async fn list_audit_events(&self, query: &AuditQuery) -> Result<Vec<AuditRecord>>;
    async fn prune_audit_events(&self, before: DateTime<Utc>) -> Result<u64>;

    // ---- outbox -----------------------------------------------------------
    async fn fetch_outbox(&self, limit: u32) -> Result<Vec<OutboxEvent>>;
    async fn complete_outbox(&self, ids: &[i64]) -> Result<()>;
    async fn fail_outbox(&self, id: i64, error: &str) -> Result<()>;
    async fn prune_outbox(&self, processed_before: DateTime<Utc>) -> Result<u64>;
}
