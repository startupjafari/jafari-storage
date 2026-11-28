//! Object operations: put, get, head, delete, copy, tagging and listing.

mod conditions;
mod listing;
pub(crate) use listing::no_nul;

use std::sync::{Arc, OnceLock};

use futures::{StreamExt, TryStreamExt};

pub use conditions::{ByteRange, RangeRequest, ReadConditions, etag_matches, normalize_etag};
pub use listing::{
    ListObjectsPage, ListObjectsQuery, ListVersionsPage, ListVersionsQuery, MAX_LIST_KEYS,
    common_prefix, prefix_successor,
};

use crate::errors::{Result, StorageError};
use crate::ports::{
    CommitVersion, DeleteObjectOutcome, DeleteObjectRequest, ReadRange, SegmentSource,
    WritePrecondition,
};
use crate::service::StorageCore;
use crate::types::names::{validate_attributes, validate_object_key, validate_tags};
use crate::types::{
    Bucket, ByteStream, ChecksumAlgorithm, ObjectAttributes, ObjectChecksum, ObjectId,
    ObjectVersion, RequestContext, Segment, Tag, ids,
};

/// What the client promised about the payload, verified after streaming.
#[derive(Debug, Clone, Default)]
pub struct PayloadIntegrity {
    /// `Content-MD5` (decoded).
    pub content_md5: Option<[u8; 16]>,
    /// SigV4 `x-amz-content-sha256` when it is a literal hash.
    pub sha256: Option<[u8; 32]>,
    pub checksum: Option<ChecksumSpec>,
}

#[derive(Debug, Clone)]
pub struct ChecksumSpec {
    pub algorithm: ChecksumAlgorithm,
    pub expected: ExpectedChecksum,
}

#[derive(Debug, Clone)]
pub enum ExpectedChecksum {
    /// Client asked for the checksum to be computed and stored only.
    ComputeOnly,
    /// Value from a request header (base64).
    Value(String),
    /// Value arrives in an `aws-chunked` trailer; filled by the body decoder.
    Trailer(Arc<OnceLock<String>>),
}

// ---------------------------------------------------------------------------
// Inputs / outputs
// ---------------------------------------------------------------------------

pub struct PutObjectInput {
    pub bucket: String,
    pub key: String,
    pub body: ByteStream,
    pub content_length: Option<u64>,
    pub attributes: ObjectAttributes,
    pub tags: Vec<Tag>,
    pub integrity: PayloadIntegrity,
    pub precondition: WritePrecondition,
}

#[derive(Debug, Clone)]
pub struct PutObjectOutput {
    pub object_id: ObjectId,
    pub etag: String,
    pub size: u64,
    /// Present when the bucket has (ever had) versioning enabled.
    pub version_id: Option<String>,
    pub checksum: Option<ObjectChecksum>,
}

#[derive(Debug, Clone, Default)]
pub struct GetObjectInput {
    pub bucket: String,
    pub key: String,
    pub version_id: Option<String>,
    pub range: Option<RangeRequest>,
    pub conditions: ReadConditions,
}

pub struct GetObjectOutput {
    pub bucket: Bucket,
    pub version: ObjectVersion,
    pub range: Option<ByteRange>,
    pub content_length: u64,
    pub body: ByteStream,
    /// Restore of an archived version (`x-amz-restore`).
    pub restore: Option<crate::restore::RestoreState>,
}

#[derive(Debug, Clone)]
pub struct HeadObjectOutput {
    pub bucket: Bucket,
    pub version: ObjectVersion,
    pub range: Option<ByteRange>,
    pub content_length: u64,
    /// Restore of an archived version (`x-amz-restore`).
    pub restore: Option<crate::restore::RestoreState>,
}

#[derive(Debug, Clone)]
pub struct DeleteObjectOutput {
    pub version_id: Option<String>,
    pub delete_marker: bool,
}

#[derive(Debug, Clone)]
pub enum MetadataDirective {
    Copy,
    Replace(Box<ObjectAttributes>),
}

#[derive(Debug, Clone)]
pub enum TaggingDirective {
    Copy,
    Replace(Vec<Tag>),
}

#[derive(Debug, Clone)]
pub struct CopyObjectInput {
    pub source_bucket: String,
    pub source_key: String,
    pub source_version_id: Option<String>,
    pub source_conditions: ReadConditions,
    pub bucket: String,
    pub key: String,
    pub metadata: MetadataDirective,
    pub tagging: TaggingDirective,
    pub precondition: WritePrecondition,
    /// `x-amz-storage-class` of the copy; like S3, `STANDARD` when absent
    /// (whatever the metadata directive).
    pub storage_class: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CopyObjectOutput {
    pub etag: String,
    pub last_modified: chrono::DateTime<chrono::Utc>,
    pub version_id: Option<String>,
    pub source_version_id: Option<String>,
    pub checksum: Option<ObjectChecksum>,
}

pub(crate) fn exposed_version(
    bucket_versioning_exposed: bool,
    version_id: String,
) -> Option<String> {
    bucket_versioning_exposed.then_some(version_id)
}

impl StorageCore {
    // -----------------------------------------------------------------------
    // Put
    // -----------------------------------------------------------------------

    pub async fn put_object(
        &self,
        ctx: &RequestContext,
        input: PutObjectInput,
    ) -> Result<PutObjectOutput> {
        validate_object_key(&input.key)?;
        validate_attributes(&input.attributes)?;
        self.check_storage_class(&input.attributes)?;
        validate_tags(&input.tags)?;
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        let tier_move = self.needs_tier_move(&input.attributes);
        let intent_max = self
            .admit_intent(&ctx.tenant_id, &input.attributes, input.content_length)
            .await?;
        self.precheck_quota(
            &bucket,
            input.content_length,
            bucket.versioning != crate::types::VersioningState::Enabled,
        )
        .await?;

        let ingested = self
            .ingest(
                &ctx.tenant_id,
                input.body,
                input.content_length,
                intent_max.map_or(self.limits.max_object_size, |m| {
                    m.min(self.limits.max_object_size)
                }),
                &input.integrity,
                crate::service::IngestHints {
                    content_type: input.attributes.content_type.as_deref(),
                    dedup: true,
                    storage_class: input.attributes.storage_class.as_deref(),
                },
            )
            .await?;
        let etag = hex::encode(ingested.md5);
        let committed = self
            .commit_ingested(&ctx.tenant_id, &ingested, |segments| CommitVersion {
                tenant_id: ctx.tenant_id.clone(),
                bucket_id: bucket.id.clone(),
                bucket_name: bucket.name.clone(),
                key: input.key.clone(),
                size: ingested.size,
                etag: etag.clone(),
                content_hash: Some(ingested.blake3.clone()),
                checksum: ingested.checksum.clone(),
                attributes: input.attributes.clone(),
                tags: input.tags.clone(),
                segments,
                parts_count: None,
                precondition: input.precondition.clone(),
                completes_upload: None,
                tier_move,
            })
            .await?;
        Ok(PutObjectOutput {
            object_id: committed.object_id,
            etag,
            size: ingested.size,
            version_id: exposed_version(
                committed.versioning.exposes_version_ids(),
                committed.version_id,
            ),
            checksum: ingested.checksum,
        })
    }

    // -----------------------------------------------------------------------
    // Read
    // -----------------------------------------------------------------------

    /// Resolve the version addressed by a read request, applying S3's
    /// delete-marker semantics.
    pub(crate) async fn resolve_version(
        &self,
        bucket: &Bucket,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<ObjectVersion> {
        validate_object_key(key)?;
        if let Some(v) = version_id
            && !ids::is_valid_version_id(v)
        {
            return Err(StorageError::InvalidVersionId);
        }
        let version = self.meta.get_version(&bucket.id, key, version_id).await?;
        match (version, version_id) {
            (None, None) => Err(StorageError::NoSuchKey {
                bucket: bucket.name.clone(),
                key: key.to_owned(),
                delete_marker_version: None,
            }),
            (None, Some(v)) => Err(StorageError::NoSuchVersion {
                bucket: bucket.name.clone(),
                key: key.to_owned(),
                version_id: v.to_owned(),
            }),
            (Some(version), None) if version.is_delete_marker => Err(StorageError::NoSuchKey {
                bucket: bucket.name.clone(),
                key: key.to_owned(),
                delete_marker_version: Some(version.version_id),
            }),
            (Some(version), Some(_)) if version.is_delete_marker => {
                Err(StorageError::MethodNotAllowed {
                    delete_marker_version: Some(version.version_id),
                })
            }
            (Some(version), _) => Ok(version),
        }
    }

    pub async fn head_object(
        &self,
        ctx: &RequestContext,
        input: &GetObjectInput,
    ) -> Result<HeadObjectOutput> {
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        let version = self
            .resolve_version(&bucket, &input.key, input.version_id.as_deref())
            .await?;
        input
            .conditions
            .evaluate(&version.etag, version.last_modified)?;
        let range = input.range.map(|r| r.resolve(version.size)).transpose()?;
        let content_length = range.map_or(version.size, |r| r.len());
        let restore = self.restore_state(&version).await?;
        Ok(HeadObjectOutput {
            bucket,
            version,
            range,
            content_length,
            restore,
        })
    }

    pub async fn get_object(
        &self,
        ctx: &RequestContext,
        input: GetObjectInput,
    ) -> Result<GetObjectOutput> {
        let head = self.head_object(ctx, &input).await?;
        self.check_readable(&head.version, head.restore.as_ref())?;
        let body = self.open_version(&head.version, head.range).await?;
        Ok(GetObjectOutput {
            bucket: head.bucket,
            version: head.version,
            range: head.range,
            content_length: head.content_length,
            body,
            restore: head.restore,
        })
    }

    /// Build a lazy stream over the version's segments, restricted to `range`.
    /// Segment files are opened one at a time as the client consumes data.
    pub async fn open_version(
        &self,
        version: &ObjectVersion,
        range: Option<ByteRange>,
    ) -> Result<ByteStream> {
        let total = version.size;
        let (start, end_exclusive) = match range {
            Some(r) => (r.start, r.end + 1),
            None => (0, total),
        };
        let mut plan: Vec<(Segment, Option<ReadRange>)> = Vec::new();
        let mut offset = 0u64;
        for segment in &version.segments {
            let seg_start = offset;
            let seg_end = offset + segment.size;
            offset = seg_end;
            if seg_end <= start || seg_start >= end_exclusive {
                continue;
            }
            let from = start.max(seg_start) - seg_start;
            let to = end_exclusive.min(seg_end) - seg_start;
            let sub = if from == 0 && to == segment.size {
                None
            } else {
                Some(ReadRange {
                    offset: from,
                    length: to - from,
                })
            };
            // Known-bad bytes are never served; the scrubber has already
            // quarantined them and reported the affected objects.
            if segment.health.is_damaged() {
                return Err(damaged(version, segment));
            }
            plan.push((segment.clone(), sub));
        }
        if offset != total {
            return Err(StorageError::Integrity {
                blob_id: version
                    .segments
                    .first()
                    .map(|s| s.blob_id.to_string())
                    .unwrap_or_default(),
                detail: format!(
                    "segments of {}@{} add up to {offset} bytes, expected {total}",
                    version.key, version.version_id
                ),
            });
        }
        let store = self.blobs.clone();
        let verify = self.limits.verify_on_read;
        let mut plan = plan.into_iter();
        // Open the first segment before the caller answers: a blob with no
        // reachable copy then fails the request (503) instead of a 200 whose
        // body is cut off after the headers. Later segments open lazily.
        let first = match plan.next() {
            Some((segment, sub)) => Some(store.open(&segment, sub, verify).await?),
            None => None,
        };
        let rest = futures::stream::iter(plan)
            .then(move |(segment, sub)| {
                let store = store.clone();
                async move { store.open(&segment, sub, verify).await }
            })
            .try_flatten();
        Ok(Box::pin(futures::stream::iter(first).flatten().chain(rest)))
    }

    // -----------------------------------------------------------------------
    // Delete
    // -----------------------------------------------------------------------

    pub async fn delete_object(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<DeleteObjectOutput> {
        let bucket = self.bucket_for(ctx, bucket).await?;
        self.delete_object_in(ctx, &bucket, key, version_id).await
    }

    pub async fn delete_object_in(
        &self,
        ctx: &RequestContext,
        bucket: &Bucket,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<DeleteObjectOutput> {
        validate_object_key(key)?;
        if let Some(v) = version_id
            && !ids::is_valid_version_id(v)
        {
            return Err(StorageError::InvalidVersionId);
        }
        let DeleteObjectOutcome {
            version_id,
            delete_marker,
        } = self
            .meta
            .delete_object(DeleteObjectRequest {
                tenant_id: ctx.tenant_id.clone(),
                bucket_id: bucket.id.clone(),
                bucket_name: bucket.name.clone(),
                key: key.to_owned(),
                version_id: version_id.map(str::to_owned),
                precondition: crate::ports::DeletePrecondition::None,
            })
            .await?;
        Ok(DeleteObjectOutput {
            version_id,
            delete_marker,
        })
    }

    // -----------------------------------------------------------------------
    // Copy (zero-copy: the new version references the source blobs)
    // -----------------------------------------------------------------------

    /// Resolve the source of a copy (CopyObject, UploadPartCopy) and apply
    /// the `x-amz-copy-source-if-*` conditions: for copies every failed
    /// condition is a 412, never a 304.
    pub(crate) async fn copy_source(
        &self,
        bucket: &Bucket,
        key: &str,
        version_id: Option<&str>,
        conditions: &ReadConditions,
    ) -> Result<ObjectVersion> {
        let source = self.resolve_version(bucket, key, version_id).await?;
        conditions
            .evaluate(&source.etag, source.last_modified)
            .map_err(|err| match err {
                StorageError::NotModified { .. } => StorageError::PreconditionFailed,
                other => other,
            })?;
        // An archived source that must be restored first is not copied
        // (even when only its class would change), as in S3.
        self.ensure_readable(&source).await?;
        Ok(source)
    }

    pub async fn copy_object(
        &self,
        ctx: &RequestContext,
        input: CopyObjectInput,
    ) -> Result<CopyObjectOutput> {
        validate_object_key(&input.key)?;
        let source_bucket = self.bucket_for(ctx, &input.source_bucket).await?;
        let bucket = if input.bucket == input.source_bucket {
            source_bucket.clone()
        } else {
            self.bucket_for(ctx, &input.bucket).await?
        };
        let source = self
            .copy_source(
                &source_bucket,
                &input.source_key,
                input.source_version_id.as_deref(),
                &input.source_conditions,
            )
            .await?;

        let storage_class = input
            .storage_class
            .filter(|c| c != ObjectAttributes::DEFAULT_STORAGE_CLASS);
        let same_object = source_bucket.id == bucket.id && source.key == input.key;
        if same_object
            && storage_class
                .as_deref()
                .unwrap_or(ObjectAttributes::DEFAULT_STORAGE_CLASS)
                == source.attributes.storage_class()
            && matches!(input.metadata, MetadataDirective::Copy)
            && matches!(input.tagging, TaggingDirective::Copy)
            && !bucket.versioning.exposes_version_ids()
        {
            return Err(StorageError::InvalidRequest(
                "This copy request is illegal because it is trying to copy an object to itself \
                 without changing the object's metadata, storage class, website redirect \
                 location or encryption attributes."
                    .into(),
            ));
        }
        let mut attributes = match input.metadata {
            MetadataDirective::Copy => source.attributes.clone(),
            MetadataDirective::Replace(attrs) => {
                validate_attributes(&attrs)?;
                *attrs
            }
        };
        attributes.storage_class = storage_class;
        self.check_storage_class(&attributes)?;
        let tier_move = self.needs_tier_move(&attributes);
        let tags = match input.tagging {
            TaggingDirective::Copy => source.tags.clone(),
            TaggingDirective::Replace(tags) => {
                validate_tags(&tags)?;
                tags
            }
        };
        self.admit_intent(&ctx.tenant_id, &attributes, Some(source.size))
            .await?;
        // A zero-copy copy would spread known damage to a new key.
        if let Some(segment) = source.segments.iter().find(|s| s.health.is_damaged()) {
            return Err(damaged(&source, segment));
        }
        let committed = self
            .meta
            .commit_version(CommitVersion {
                tenant_id: ctx.tenant_id.clone(),
                bucket_id: bucket.id.clone(),
                bucket_name: bucket.name.clone(),
                key: input.key,
                size: source.size,
                etag: source.etag.clone(),
                content_hash: source.content_hash.clone(),
                checksum: source.checksum.clone(),
                attributes,
                tags,
                segments: source
                    .segments
                    .iter()
                    .map(|s| SegmentSource::Existing(s.blob_id.clone()))
                    .collect(),
                parts_count: source.parts_count,
                precondition: input.precondition,
                completes_upload: None,
                tier_move,
            })
            .await?;
        Ok(CopyObjectOutput {
            etag: source.etag,
            last_modified: committed.last_modified,
            version_id: exposed_version(
                committed.versioning.exposes_version_ids(),
                committed.version_id,
            ),
            source_version_id: exposed_version(
                source_bucket.versioning.exposes_version_ids(),
                source.version_id,
            ),
            checksum: source.checksum,
        })
    }

    // -----------------------------------------------------------------------
    // Tagging
    // -----------------------------------------------------------------------

    pub async fn get_object_tags(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<(ObjectVersion, Bucket)> {
        let bucket = self.bucket_for(ctx, bucket).await?;
        let version = self.resolve_version(&bucket, key, version_id).await?;
        Ok((version, bucket))
    }

    pub async fn put_object_tags(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        version_id: Option<&str>,
        tags: Vec<Tag>,
    ) -> Result<(ObjectVersion, Bucket)> {
        validate_tags(&tags)?;
        let bucket = self.bucket_for(ctx, bucket).await?;
        let version = self.resolve_version(&bucket, key, version_id).await?;
        self.meta
            .set_version_tags(&bucket.id, key, &version.version_id, &tags)
            .await?;
        Ok((version, bucket))
    }
}

fn damaged(version: &ObjectVersion, segment: &Segment) -> StorageError {
    StorageError::Integrity {
        blob_id: segment.blob_id.to_string(),
        detail: format!(
            "{}@{} uses a blob marked {} by the scrubber",
            version.key,
            version.version_id,
            segment.health.as_str()
        ),
    }
}
