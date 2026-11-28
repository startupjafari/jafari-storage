//! The storage service: orchestration of the durable write and read paths.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::errors::{Result, StorageError};
use crate::object::{ExpectedChecksum, PayloadIntegrity};
use crate::ports::{
    BlobStore, CommitVersion, CommittedVersion, MetadataStore, NewBlob, SegmentSource, StagedBlob,
    WriteOptions,
};
use crate::types::{BlobId, Bucket, ByteStream, ObjectChecksum, RequestContext, TenantId};

/// Hard limits enforced by the core, independent of the protocol in use.
#[derive(Debug, Clone)]
pub struct CoreLimits {
    pub max_object_size: u64,
    pub max_part_size: u64,
    pub min_part_size: u64,
    pub max_parts: u32,
    /// Verify BLAKE3 while streaming whole blobs to clients.
    pub verify_on_read: bool,
    /// Object-level deduplication: a write whose content already exists in
    /// the tenant references the existing blob.
    pub dedup: bool,
    /// Accepted storage classes and where their data lives.
    pub storage_classes: crate::storage_class::StorageClasses,
}

impl Default for CoreLimits {
    fn default() -> Self {
        Self {
            max_object_size: 5 * 1024 * 1024 * 1024 * 1024,
            max_part_size: 5 * 1024 * 1024 * 1024,
            min_part_size: 5 * 1024 * 1024,
            max_parts: 10_000,
            verify_on_read: true,
            dedup: true,
            storage_classes: Default::default(),
        }
    }
}

/// Jafari Storage Core service. Cheap to share behind an `Arc`.
pub struct StorageCore {
    pub(crate) meta: Arc<dyn MetadataStore>,
    pub(crate) blobs: Arc<dyn BlobStore>,
    pub(crate) limits: CoreLimits,
    pub(crate) region: String,
    /// Runs one job inline (instant renditions); set by the server.
    pub(crate) renderer: std::sync::OnceLock<Arc<dyn crate::intent::Renderer>>,
    /// Search settings (embedder); unset = search disabled.
    pub(crate) search: std::sync::OnceLock<Arc<crate::search::SearchSettings>>,
}

/// Result of the ingest pipeline: a durable, placed, *pending* blob (or none
/// for empty payloads) plus the digests computed on the way.
pub(crate) struct Ingested {
    pub blob: Option<StagedBlob>,
    pub size: u64,
    pub md5: [u8; 16],
    pub blake3: String,
    pub checksum: Option<ObjectChecksum>,
    /// The content already exists in this blob (deduplication); `blob` is
    /// then still in staging, neither journalled nor placed.
    pub duplicate: Option<BlobId>,
}

impl Ingested {
    /// Segment sources for a version made of this payload.
    pub fn sources(&self) -> Vec<SegmentSource> {
        match (&self.duplicate, &self.blob) {
            (Some(existing), _) => vec![SegmentSource::Existing(existing.clone())],
            (None, Some(blob)) => vec![SegmentSource::Pending(blob.blob_id.clone())],
            (None, None) => Vec::new(),
        }
    }
}

/// Write-side hints for the ingest pipeline.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IngestHints<'a> {
    pub content_type: Option<&'a str>,
    /// Look for an identical blob in the tenant.
    pub dedup: bool,
    /// S3 storage class (placement maps it to a durability policy).
    pub storage_class: Option<&'a str>,
}

/// Whether content of this type is worth compressing. Media and archives
/// are already compressed; unknown types are tried (the engine gives up on
/// the first block when it does not pay).
pub fn compressible_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return true;
    };
    let essence = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let (major, minor) = essence.split_once('/').unwrap_or((essence.as_str(), ""));
    match major {
        "image" => matches!(
            minor,
            "svg+xml" | "bmp" | "x-ms-bmp" | "tiff" | "x-icon" | "vnd.microsoft.icon"
        ),
        "video" | "audio" | "font" => false,
        "application" => {
            !matches!(
                minor,
                "zip"
                    | "gzip"
                    | "x-gzip"
                    | "x-7z-compressed"
                    | "x-rar-compressed"
                    | "vnd.rar"
                    | "x-bzip2"
                    | "x-xz"
                    | "zstd"
                    | "x-zstd"
                    | "java-archive"
                    | "epub+zip"
                    | "vnd.android.package-archive"
                    | "x-apple-diskimage"
            ) && !minor.ends_with("+zip")
        }
        _ => true,
    }
}

impl StorageCore {
    pub fn new(
        meta: Arc<dyn MetadataStore>,
        blobs: Arc<dyn BlobStore>,
        limits: CoreLimits,
        region: impl Into<String>,
    ) -> Self {
        Self {
            meta,
            blobs,
            limits,
            region: region.into(),
            renderer: std::sync::OnceLock::new(),
            search: std::sync::OnceLock::new(),
        }
    }

    /// Install the job executor used for instant renditions.
    pub fn set_renderer(&self, renderer: Arc<dyn crate::intent::Renderer>) {
        let _ = self.renderer.set(renderer);
    }

    pub fn metadata(&self) -> &Arc<dyn MetadataStore> {
        &self.meta
    }

    pub fn blob_store(&self) -> &Arc<dyn BlobStore> {
        &self.blobs
    }

    pub fn limits(&self) -> &CoreLimits {
        &self.limits
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    /// Resolve a bucket by name and enforce tenant isolation.
    pub async fn bucket_for(&self, ctx: &RequestContext, name: &str) -> Result<Bucket> {
        let bucket =
            self.meta
                .get_bucket(name)
                .await?
                .ok_or_else(|| StorageError::NoSuchBucket {
                    bucket: name.to_owned(),
                })?;
        if bucket.tenant_id != ctx.tenant_id {
            return Err(StorageError::AccessDenied(
                "bucket belongs to another tenant".into(),
            ));
        }
        Ok(bucket)
    }

    /// Fail fast, before any byte is read, when a write of `incoming` bytes
    /// into `bucket` certainly exceeds a quota. `replaces` says the write
    /// may replace an existing version (unversioned buckets), whose size is
    /// unknown here; the commit transaction then decides exactly.
    pub(crate) async fn precheck_quota(
        &self,
        bucket: &Bucket,
        incoming: Option<u64>,
        replaces: bool,
    ) -> Result<()> {
        let Some(incoming) = incoming else {
            return Ok(());
        };
        for state in self
            .meta
            .quotas_for_write(&bucket.tenant_id, &bucket.id)
            .await?
        {
            let Some(max) = state.quota.max_bytes else {
                continue;
            };
            let after = if replaces {
                incoming
            } else {
                state.usage.bytes.saturating_add(incoming)
            };
            if after > max {
                return Err(StorageError::QuotaExceeded {
                    scope: state.scope,
                    detail: format!(
                        "{} bytes stored, {incoming} more requested, limit {max}",
                        state.usage.bytes
                    ),
                });
            }
        }
        Ok(())
    }

    /// The durable ingest pipeline:
    ///
    /// 1. stream the payload into staging while hashing (bounded memory),
    /// 2. verify size and every digest the client committed to,
    /// 3. journal the blob as `pending` in the metadata store,
    /// 4. atomically place it in permanent storage.
    ///
    /// The caller must then reference the blob in a metadata transaction or
    /// call [`StorageCore::release_pending`]. If the process crashes in between,
    /// start-up recovery finds the `pending` journal entry and removes the bytes.
    pub(crate) async fn ingest(
        &self,
        tenant_id: &TenantId,
        body: ByteStream,
        expected_size: Option<u64>,
        max_size: u64,
        integrity: &PayloadIntegrity,
        hints: IngestHints<'_>,
    ) -> Result<Ingested> {
        if let Some(size) = expected_size
            && size > max_size
        {
            return Err(StorageError::EntityTooLarge { max: max_size });
        }
        let options = WriteOptions {
            expected_size,
            max_size,
            compute_md5: true,
            compute_sha256: integrity.sha256.is_some(),
            checksum: integrity.checksum.as_ref().map(|c| c.algorithm),
            compressible: compressible_type(hints.content_type),
            storage_class: hints.storage_class.map(str::to_owned),
        };
        let staged = self.blobs.stage(body, options).await?;

        let verified = verify_integrity(&staged, integrity);
        let checksum = match verified {
            Ok(checksum) => checksum,
            Err(err) => {
                self.discard_staged(&staged.blob_id).await;
                return Err(err);
            }
        };
        let md5 = staged
            .md5
            .ok_or_else(|| StorageError::internal("engine did not compute md5"))?;

        if staged.size == 0 {
            // Empty objects need no physical blob.
            self.discard_staged(&staged.blob_id).await;
            return Ok(Ingested {
                blob: None,
                size: 0,
                md5,
                blake3: staged.blake3,
                checksum,
                duplicate: None,
            });
        }

        if hints.dedup && self.limits.dedup {
            match self
                .meta
                .find_blob(tenant_id, &staged.blake3, staged.size)
                .await
            {
                Ok(Some(existing)) => {
                    metrics::counter!("jafari_dedup_hits_total").increment(1);
                    metrics::counter!("jafari_dedup_bytes_saved_total").increment(staged.size);
                    return Ok(Ingested {
                        size: staged.size,
                        md5,
                        blake3: staged.blake3.clone(),
                        checksum,
                        blob: Some(staged),
                        duplicate: Some(existing.id),
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    self.discard_staged(&staged.blob_id).await;
                    return Err(err);
                }
            }
        }
        self.journal_and_place(tenant_id, &staged).await?;
        Ok(Ingested {
            size: staged.size,
            md5,
            blake3: staged.blake3.clone(),
            checksum,
            blob: Some(staged),
            duplicate: None,
        })
    }

    /// Journal a staged blob as pending and move it into place.
    async fn journal_and_place(&self, tenant_id: &TenantId, staged: &StagedBlob) -> Result<()> {
        let journal = NewBlob {
            id: staged.blob_id.clone(),
            tenant_id: tenant_id.clone(),
            size: staged.size,
            blake3: staged.blake3.clone(),
            format: staged.format,
            key: staged.key.clone(),
            stored_size: staged.stored_size,
        };
        if let Err(err) = self.meta.insert_pending_blob(&journal).await {
            self.discard_staged(&staged.blob_id).await;
            return Err(err);
        }
        if let Err(err) = self.blobs.place(staged).await {
            self.release_pending(&staged.blob_id).await;
            return Err(err);
        }
        Ok(())
    }

    /// Commit a version built from an ingested payload. A deduplicated
    /// payload references the existing blob; should GC have claimed it in
    /// the meantime, the staged copy is placed after all and the commit
    /// retried. On failure every new blob is released.
    pub(crate) async fn commit_ingested(
        &self,
        tenant_id: &TenantId,
        ingested: &Ingested,
        build: impl Fn(Vec<SegmentSource>) -> CommitVersion,
    ) -> Result<CommittedVersion> {
        if let (Some(_), Some(staged)) = (&ingested.duplicate, &ingested.blob) {
            match self.meta.commit_version(build(ingested.sources())).await {
                Ok(committed) => {
                    self.discard_staged(&staged.blob_id).await;
                    return Ok(committed);
                }
                Err(StorageError::BlobUnavailable { .. }) => {
                    self.journal_and_place(tenant_id, staged).await?;
                    return match self
                        .meta
                        .commit_version(build(vec![SegmentSource::Pending(staged.blob_id.clone())]))
                        .await
                    {
                        Ok(committed) => Ok(committed),
                        Err(err) => {
                            self.release_pending(&staged.blob_id).await;
                            Err(err)
                        }
                    };
                }
                Err(err) => {
                    self.discard_staged(&staged.blob_id).await;
                    return Err(err);
                }
            }
        }
        match self.meta.commit_version(build(ingested.sources())).await {
            Ok(committed) => Ok(committed),
            Err(err) => {
                if let Some(blob) = &ingested.blob {
                    self.release_pending(&blob.blob_id).await;
                }
                Err(err)
            }
        }
    }

    pub(crate) async fn discard_staged(&self, blob_id: &BlobId) {
        if let Err(err) = self.blobs.discard_staged(blob_id).await {
            tracing::warn!(%blob_id, error = %err, "failed to discard staged blob; recovery will remove it");
        }
    }

    /// Best-effort cleanup of a pending blob whose commit failed. Anything left
    /// behind is reclaimed by recovery, so failures are only logged.
    pub(crate) async fn release_pending(&self, blob_id: &BlobId) {
        if let Err(err) = self.blobs.delete(blob_id).await {
            tracing::warn!(%blob_id, error = %err, "failed to delete uncommitted blob; recovery will retry");
            return;
        }
        if let Err(err) = self.meta.delete_pending_blob(blob_id).await {
            tracing::warn!(%blob_id, error = %err, "failed to forget uncommitted blob; recovery will retry");
        }
    }
}

/// Compare everything the client committed to against what was computed.
fn verify_integrity(
    staged: &StagedBlob,
    integrity: &PayloadIntegrity,
) -> Result<Option<ObjectChecksum>> {
    if let Some(expected) = integrity.content_md5
        && staged.md5 != Some(expected)
    {
        return Err(StorageError::BadDigest);
    }
    if let Some(expected) = integrity.sha256
        && staged.sha256 != Some(expected)
    {
        return Err(StorageError::ContentSha256Mismatch);
    }
    let Some(spec) = &integrity.checksum else {
        return Ok(None);
    };
    let computed = staged
        .checksum
        .clone()
        .ok_or_else(|| StorageError::internal("engine did not compute requested checksum"))?;
    let expected = match &spec.expected {
        ExpectedChecksum::ComputeOnly => None,
        ExpectedChecksum::Value(value) => Some(value.clone()),
        ExpectedChecksum::Trailer(slot) => Some(slot.get().cloned().ok_or_else(|| {
            StorageError::MalformedBody(format!(
                "the {} trailer was announced but not sent",
                spec.algorithm.header_name()
            ))
        })?),
    };
    if let Some(expected) = expected {
        let expected_raw = BASE64.decode(expected.trim()).map_err(|_| {
            StorageError::InvalidArgument(format!(
                "value for {} is not valid base64",
                spec.algorithm.header_name()
            ))
        })?;
        let computed_raw = BASE64
            .decode(&computed.value)
            .map_err(|_| StorageError::internal("computed checksum is not base64"))?;
        if expected_raw != computed_raw {
            return Err(StorageError::ChecksumMismatch {
                algorithm: spec.algorithm.as_str(),
            });
        }
    }
    Ok(Some(computed))
}
