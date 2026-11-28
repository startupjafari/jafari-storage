//! Row ⇄ domain mapping (PostgreSQL; mirrors `sqlite/rows.rs`).

use chrono::{DateTime, Utc};
use sqlx::Row;
use sqlx::postgres::PgRow;
use storage_core::errors::{Result, StorageError};
use storage_core::events::OutboxEvent;
use storage_core::ports::{
    JobRecord, JobState, MediaRecord, NewJob, NodeRef, RelationRecord, StoredPolicy, VariantRecord,
};
use storage_core::types::{
    AccessKey, BlobFormat, BlobHealthState, BlobId, BlobRecord, BlobState, Bucket, BucketId,
    ChecksumAlgorithm, KeyStatus, MultipartPart, MultipartUpload, ObjectAttributes, ObjectChecksum,
    ObjectId, ObjectSummary, ObjectVersion, Role, Segment, Tag, TenantId, UserId, VersionSummary,
    VersioningState, WrappedKey,
};

use super::db;

pub(super) const ACCESS_KEY_COLUMNS: &str = "access_key_id, tenant_id, user_id, sealed_secret, \
     role, status, bucket_scope, description, created_at";
pub(super) const BUCKET_COLUMNS: &str =
    "id, tenant_id, owner_id, name, region, versioning, created_at";
pub(super) const BLOB_COLUMNS: &str = "id, tenant_id, size, blake3, state, ref_count, created_at, updated_at, health, verified_at, \
     format, key_id, wrapped_key";
pub(super) const VERSION_COLUMNS: &str = "seq, object_id, tenant_id, bucket_id, object_key, \
     version_id, is_latest, is_delete_marker, size, etag, content_hash, checksum_algorithm, \
     checksum_value, attributes, tags, parts_count, storage_class, last_modified";
pub(super) const VERSION_SUMMARY_COLUMNS: &str = "object_key, version_id, seq, is_latest, \
     is_delete_marker, size, etag, last_modified, storage_class";
pub(super) const UPLOAD_COLUMNS: &str = "upload_id, tenant_id, bucket_id, owner_id, object_key, \
     attributes, tags, checksum_algorithm, initiated";
pub(super) const PART_COLUMNS: &str = "upload_id, part_number, blob_id, size, etag, blake3, \
     checksum_algorithm, checksum_value, last_modified";

pub(super) const RELATION_COLUMNS: &str = "id, tenant_id, source_bucket_id, source_key, \
     relation, target_bucket_id, target_key, metadata, created_at, created_by";

pub(super) fn relation_from_row(row: &PgRow) -> Result<RelationRecord> {
    let metadata: Option<String> = get(row, "metadata")?;
    Ok(RelationRecord {
        id: get(row, "id")?,
        tenant_id: TenantId::from_raw(get::<String>(row, "tenant_id")?),
        source: NodeRef {
            bucket_id: BucketId::from_raw(get::<String>(row, "source_bucket_id")?),
            key: get(row, "source_key")?,
        },
        relation: get(row, "relation")?,
        target: NodeRef {
            bucket_id: BucketId::from_raw(get::<String>(row, "target_bucket_id")?),
            key: get(row, "target_key")?,
        },
        metadata: metadata
            .map(|m| serde_json::from_str(&m))
            .transpose()
            .map_err(|_| corrupt("relation metadata"))?,
        created_at: ts(get(row, "created_at")?),
        created_by: get(row, "created_by")?,
    })
}

pub(super) fn policy_from_row(row: &PgRow) -> Result<StoredPolicy> {
    Ok(StoredPolicy {
        intent: get(row, "intent")?,
        version: get::<i64>(row, "version")? as u32,
        document: get(row, "document")?,
        created_at: ts(get(row, "created_at")?),
        created_by: get(row, "created_by")?,
    })
}

pub(super) const JOB_COLUMNS: &str = "id, tenant_id, bucket_id, object_key, version_id, \
     version_seq, intent, policy_version, action, spec, state, attempts, not_before, last_error, \
     created_at, updated_at";

pub(super) fn job_from_row(row: &PgRow) -> Result<JobRecord> {
    Ok(JobRecord {
        id: get(row, "id")?,
        job: NewJob {
            tenant_id: TenantId::from_raw(get::<String>(row, "tenant_id")?),
            bucket_id: BucketId::from_raw(get::<String>(row, "bucket_id")?),
            key: get(row, "object_key")?,
            version_id: get(row, "version_id")?,
            version_seq: get(row, "version_seq")?,
            intent: get(row, "intent")?,
            policy_version: get::<i64>(row, "policy_version")? as u32,
            action: get(row, "action")?,
            spec: get(row, "spec")?,
            not_before: ts(get(row, "not_before")?),
        },
        state: JobState::parse(&get::<String>(row, "state")?)
            .ok_or_else(|| corrupt("job state"))?,
        attempts: get::<i64>(row, "attempts")? as u32,
        last_error: get(row, "last_error")?,
        created_at: ts(get(row, "created_at")?),
        updated_at: ts(get(row, "updated_at")?),
    })
}

pub(super) fn media_from_row(row: &PgRow) -> Result<MediaRecord> {
    let opt_u32 = |name: &str| -> Result<Option<u32>> {
        Ok(get::<Option<i64>>(row, name)?.map(|v| v as u32))
    };
    Ok(MediaRecord {
        version_seq: get(row, "version_seq")?,
        kind: get(row, "kind")?,
        width: opt_u32("width")?,
        height: opt_u32("height")?,
        duration_ms: get::<Option<i64>>(row, "duration_ms")?.map(|v| v as u64),
        pages: opt_u32("pages")?,
        format: get(row, "format")?,
        blurhash: get(row, "blurhash")?,
        thumbhash: get(row, "thumbhash")?,
        probed_at: ts(get(row, "probed_at")?),
    })
}

pub(super) fn variant_from_row(row: &PgRow) -> Result<VariantRecord> {
    let opt_u32 = |name: &str| -> Result<Option<u32>> {
        Ok(get::<Option<i64>>(row, name)?.map(|v| v as u32))
    };
    Ok(VariantRecord {
        version_seq: get(row, "version_seq")?,
        name: get(row, "name")?,
        content_type: get(row, "content_type")?,
        format: get(row, "format")?,
        width: opt_u32("width")?,
        height: opt_u32("height")?,
        etag: get(row, "etag")?,
        policy_version: get::<i64>(row, "policy_version")? as u32,
        created_at: ts(get(row, "created_at")?),
        segment: Segment {
            blob_id: BlobId::parse(&get::<String>(row, "blob_id")?)
                .ok_or_else(|| corrupt("variant blob id"))?,
            size: get::<i64>(row, "size")? as u64,
            blake3: get(row, "blake3")?,
            health: BlobHealthState::parse(&get::<String>(row, "health")?)
                .ok_or_else(|| corrupt("blob health"))?,
            format: blob_format(row, "blob_format")?,
            key: wrapped_key(row, "key_id", "wrapped_key")?,
        },
    })
}

pub(super) fn ts(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

fn corrupt(what: &str) -> StorageError {
    StorageError::Metadata(format!("corrupt metadata: invalid {what}"))
}

fn get<'r, T>(row: &'r PgRow, column: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.try_get(column).map_err(db)
}

/// A 0/1 flag column (BIGINT, as in the SQLite schema).
pub(super) fn flag(row: &PgRow, column: &str) -> Result<bool> {
    Ok(get::<i64>(row, column)? != 0)
}

fn json<T: serde::de::DeserializeOwned>(raw: &str, what: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(|_| corrupt(what))
}

fn checksum(algorithm: Option<String>, value: Option<String>) -> Result<Option<ObjectChecksum>> {
    match (algorithm, value) {
        (Some(algorithm), Some(value)) => Ok(Some(ObjectChecksum {
            algorithm: ChecksumAlgorithm::parse(&algorithm).ok_or_else(|| corrupt("checksum"))?,
            value,
        })),
        _ => Ok(None),
    }
}

fn tags(raw: Option<String>) -> Result<Vec<Tag>> {
    raw.map(|t| json(&t, "tags"))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn access_key_from_row(row: &PgRow) -> Result<AccessKey> {
    let scope: Option<String> = get(row, "bucket_scope")?;
    Ok(AccessKey {
        access_key_id: get(row, "access_key_id")?,
        tenant_id: TenantId::from_raw(get::<String>(row, "tenant_id")?),
        user_id: UserId::from_raw(get::<String>(row, "user_id")?),
        sealed_secret: get(row, "sealed_secret")?,
        role: Role::parse(&get::<String>(row, "role")?).ok_or_else(|| corrupt("role"))?,
        status: KeyStatus::parse(&get::<String>(row, "status")?)
            .ok_or_else(|| corrupt("key status"))?,
        bucket_scope: scope.map(|s| json(&s, "bucket scope")).transpose()?,
        description: get(row, "description")?,
        created_at: ts(get(row, "created_at")?),
    })
}

pub(super) fn bucket_from_row(row: &PgRow) -> Result<Bucket> {
    Ok(Bucket {
        id: BucketId::from_raw(get::<String>(row, "id")?),
        tenant_id: TenantId::from_raw(get::<String>(row, "tenant_id")?),
        owner_id: UserId::from_raw(get::<String>(row, "owner_id")?),
        name: get(row, "name")?,
        region: get(row, "region")?,
        versioning: VersioningState::parse(&get::<String>(row, "versioning")?)
            .ok_or_else(|| corrupt("versioning"))?,
        created_at: ts(get(row, "created_at")?),
    })
}

pub(super) fn blob_from_row(row: &PgRow) -> Result<BlobRecord> {
    Ok(BlobRecord {
        id: BlobId::parse(&get::<String>(row, "id")?).ok_or_else(|| corrupt("blob id"))?,
        tenant_id: TenantId::from_raw(get::<String>(row, "tenant_id")?),
        size: get::<i64>(row, "size")? as u64,
        blake3: get(row, "blake3")?,
        state: BlobState::parse(&get::<String>(row, "state")?)
            .ok_or_else(|| corrupt("blob state"))?,
        ref_count: get(row, "ref_count")?,
        created_at: ts(get(row, "created_at")?),
        updated_at: ts(get(row, "updated_at")?),
        health: BlobHealthState::parse(&get::<String>(row, "health")?)
            .ok_or_else(|| corrupt("blob health"))?,
        verified_at: get::<Option<i64>>(row, "verified_at")?.map(ts),
        format: blob_format(row, "format")?,
        key: wrapped_key(row, "key_id", "wrapped_key")?,
    })
}

pub(super) fn blob_format(row: &PgRow, column: &str) -> Result<BlobFormat> {
    BlobFormat::parse(&get::<String>(row, column)?).ok_or_else(|| corrupt("blob format"))
}

pub(super) fn wrapped_key(row: &PgRow, id: &str, wrapped: &str) -> Result<Option<WrappedKey>> {
    match (
        get::<Option<String>>(row, id)?,
        get::<Option<Vec<u8>>>(row, wrapped)?,
    ) {
        (Some(key_id), Some(wrapped)) => Ok(Some(WrappedKey { key_id, wrapped })),
        (None, None) => Ok(None),
        _ => Err(corrupt("blob key")),
    }
}

pub(super) fn version_from_row(row: &PgRow) -> Result<ObjectVersion> {
    let mut attributes: ObjectAttributes = json(&get::<String>(row, "attributes")?, "attributes")?;
    // The column is authoritative: lifecycle transitions change it.
    let class: String = get(row, "storage_class")?;
    attributes.storage_class = (class != ObjectAttributes::DEFAULT_STORAGE_CLASS).then_some(class);
    Ok(ObjectVersion {
        object_id: ObjectId::from_raw(get::<String>(row, "object_id")?),
        tenant_id: TenantId::from_raw(get::<String>(row, "tenant_id")?),
        bucket_id: BucketId::from_raw(get::<String>(row, "bucket_id")?),
        key: get(row, "object_key")?,
        version_id: get(row, "version_id")?,
        seq: get(row, "seq")?,
        is_latest: flag(row, "is_latest")?,
        is_delete_marker: flag(row, "is_delete_marker")?,
        size: get::<i64>(row, "size")? as u64,
        etag: get(row, "etag")?,
        last_modified: ts(get(row, "last_modified")?),
        attributes,
        content_hash: get(row, "content_hash")?,
        checksum: checksum(get(row, "checksum_algorithm")?, get(row, "checksum_value")?)?,
        parts_count: get::<Option<i64>>(row, "parts_count")?.map(|n| n as u32),
        tags: tags(get(row, "tags")?)?,
        segments: Vec::new(),
    })
}

pub(super) fn object_summary_from_row(row: &PgRow) -> Result<ObjectSummary> {
    Ok(ObjectSummary {
        key: get(row, "object_key")?,
        size: get::<i64>(row, "size")? as u64,
        etag: get(row, "etag")?,
        last_modified: ts(get(row, "last_modified")?),
        storage_class: get(row, "storage_class")?,
    })
}

pub(super) fn version_summary_from_row(row: &PgRow) -> Result<VersionSummary> {
    Ok(VersionSummary {
        key: get(row, "object_key")?,
        version_id: get(row, "version_id")?,
        seq: get(row, "seq")?,
        is_latest: flag(row, "is_latest")?,
        is_delete_marker: flag(row, "is_delete_marker")?,
        size: get::<i64>(row, "size")? as u64,
        etag: get(row, "etag")?,
        last_modified: ts(get(row, "last_modified")?),
        storage_class: get(row, "storage_class")?,
    })
}

pub(super) fn upload_from_row(row: &PgRow) -> Result<MultipartUpload> {
    let algorithm: Option<String> = get(row, "checksum_algorithm")?;
    Ok(MultipartUpload {
        upload_id: get(row, "upload_id")?,
        tenant_id: TenantId::from_raw(get::<String>(row, "tenant_id")?),
        bucket_id: BucketId::from_raw(get::<String>(row, "bucket_id")?),
        owner_id: UserId::from_raw(get::<String>(row, "owner_id")?),
        key: get(row, "object_key")?,
        attributes: json(&get::<String>(row, "attributes")?, "attributes")?,
        tags: tags(get(row, "tags")?)?,
        checksum_algorithm: algorithm
            .map(|a| ChecksumAlgorithm::parse(&a).ok_or_else(|| corrupt("checksum algorithm")))
            .transpose()?,
        initiated: ts(get(row, "initiated")?),
    })
}

pub(super) fn part_from_row(row: &PgRow) -> Result<MultipartPart> {
    let blob: Option<String> = get(row, "blob_id")?;
    Ok(MultipartPart {
        upload_id: get(row, "upload_id")?,
        part_number: get::<i64>(row, "part_number")? as u32,
        blob_id: blob
            .map(|b| BlobId::parse(&b).ok_or_else(|| corrupt("blob id")))
            .transpose()?,
        size: get::<i64>(row, "size")? as u64,
        etag: get(row, "etag")?,
        blake3: get(row, "blake3")?,
        checksum: checksum(get(row, "checksum_algorithm")?, get(row, "checksum_value")?)?,
        last_modified: ts(get(row, "last_modified")?),
    })
}

pub(super) fn outbox_from_row(row: &PgRow) -> Result<OutboxEvent> {
    Ok(OutboxEvent {
        id: get(row, "id")?,
        event: json(&get::<String>(row, "payload")?, "event payload")?,
        created_at: ts(get(row, "created_at")?),
        attempts: get::<i64>(row, "attempts")? as u32,
    })
}
