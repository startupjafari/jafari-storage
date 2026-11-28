//! Delta transfer and chunk-level deduplication.
//!
//! Clients split content with the JTP FastCDC profile (content-defined
//! chunks, so an edit only changes the chunks around it) and address chunks
//! by BLAKE3. The tenant's blobs *are* the chunk registry:
//!
//! 1. **query** — which of these chunks (hash, size) does the tenant lack?
//! 2. **upload** — the missing ones; the server hashes every byte and
//!    refuses a chunk whose content does not match its claimed hash. A new
//!    chunk becomes an active blob without references: it survives the GC
//!    grace period, enough to commit.
//! 3. **commit** — a version whose segments are the chunks, in order; each
//!    chunk gains a reference in the commit transaction. Chunks shared by
//!    many objects (or versions) are stored once.
//!
//! Downloads work the other way round: the chunk manifest of a version lets
//! a client that holds an older version fetch only the chunks it lacks.
//! Existence is only ever revealed within the caller's tenant.

use serde::{Deserialize, Serialize};

use crate::StorageCore;
use crate::errors::{Result, StorageError};
use crate::object::{PayloadIntegrity, exposed_version};
use crate::ports::{CommitVersion, SegmentSource, WritePrecondition};
use crate::types::names::{validate_attributes, validate_object_key, validate_tags};
use crate::types::{ByteStream, ObjectAttributes, ObjectVersion, RequestContext, Tag, TenantId};

/// Most chunks per query or commit.
pub const MAX_CHUNKS: usize = 10_000;
/// Largest chunk accepted (the profile's maximum is 4 MiB).
pub const MAX_CHUNK_SIZE: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChunkRef {
    /// BLAKE3, lowercase hex.
    pub hash: String,
    pub size: u64,
}

impl ChunkRef {
    fn validate(&self) -> Result<()> {
        if self.hash.len() != 64
            || !self
                .hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(StorageError::invalid_argument(
                "chunk hashes are 64 lowercase hex characters (BLAKE3)",
            ));
        }
        if self.size == 0 || self.size > MAX_CHUNK_SIZE {
            return Err(StorageError::invalid_argument(format!(
                "chunk sizes are 1..={MAX_CHUNK_SIZE} bytes"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChunkOutcome {
    Stored,
    /// The tenant already had it.
    Existing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestChunk {
    pub hash: String,
    pub size: u64,
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub struct DeltaCommit {
    pub bucket: String,
    pub key: String,
    pub chunks: Vec<ChunkRef>,
    pub attributes: ObjectAttributes,
    pub tags: Vec<Tag>,
    pub precondition: WritePrecondition,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeltaCommitted {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    pub etag: String,
    pub size: u64,
    pub chunks: usize,
}

fn check_count(n: usize) -> Result<()> {
    if n == 0 || n > MAX_CHUNKS {
        return Err(StorageError::invalid_argument(format!(
            "between 1 and {MAX_CHUNKS} chunks per request"
        )));
    }
    Ok(())
}

impl StorageCore {
    /// Indices of the chunks the tenant does not have.
    pub async fn missing_chunks(
        &self,
        tenant: &TenantId,
        chunks: &[ChunkRef],
    ) -> Result<Vec<usize>> {
        check_count(chunks.len())?;
        let mut missing = Vec::new();
        for (i, chunk) in chunks.iter().enumerate() {
            chunk.validate()?;
            if self
                .meta
                .find_blob(tenant, &chunk.hash, chunk.size)
                .await?
                .is_none()
            {
                missing.push(i);
            }
        }
        Ok(missing)
    }

    /// Store one chunk, verifying that its content hashes to `hash`.
    pub async fn store_chunk(
        &self,
        ctx: &RequestContext,
        hash: &str,
        body: ByteStream,
        content_length: Option<u64>,
        integrity: &PayloadIntegrity,
    ) -> Result<ChunkOutcome> {
        let claimed = ChunkRef {
            hash: hash.to_owned(),
            size: content_length.unwrap_or(1),
        };
        claimed.validate()?;
        let ingested = self
            .ingest(
                &ctx.tenant_id,
                body,
                content_length,
                MAX_CHUNK_SIZE,
                integrity,
                crate::service::IngestHints {
                    content_type: None,
                    dedup: true,
                    storage_class: None,
                },
            )
            .await?;
        let Some(staged) = &ingested.blob else {
            return Err(StorageError::invalid_argument("empty chunk"));
        };
        if ingested.blake3 != hash {
            // Never keep bytes under a hash they do not have.
            if ingested.duplicate.is_some() {
                self.discard_staged(&staged.blob_id).await;
            } else {
                self.release_pending(&staged.blob_id).await;
            }
            return Err(StorageError::ChecksumMismatch {
                algorithm: "BLAKE3",
            });
        }
        if ingested.duplicate.is_some() {
            self.discard_staged(&staged.blob_id).await;
            metrics::counter!("jafari_delta_chunks_total", "outcome" => "existing").increment(1);
            return Ok(ChunkOutcome::Existing);
        }
        if !self.meta.activate_blob(&staged.blob_id).await? {
            return Err(StorageError::internal(
                "chunk blob vanished before activation",
            ));
        }
        metrics::counter!("jafari_delta_chunks_total", "outcome" => "stored").increment(1);
        Ok(ChunkOutcome::Stored)
    }

    /// Commit a version made of chunks the tenant holds, in order.
    pub async fn commit_chunks(
        &self,
        ctx: &RequestContext,
        input: DeltaCommit,
    ) -> Result<DeltaCommitted> {
        check_count(input.chunks.len())?;
        validate_object_key(&input.key)?;
        validate_attributes(&input.attributes)?;
        self.check_storage_class(&input.attributes)?;
        validate_tags(&input.tags)?;
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        let tier_move = self.needs_tier_move(&input.attributes);
        let size: u64 = input.chunks.iter().map(|c| c.size).sum();
        self.admit_intent(&ctx.tenant_id, &input.attributes, Some(size))
            .await?;
        if size > self.limits.max_object_size {
            return Err(StorageError::EntityTooLarge {
                max: self.limits.max_object_size,
            });
        }
        let mut segments = Vec::with_capacity(input.chunks.len());
        let mut digest = <md5::Md5 as md5::Digest>::new();
        for chunk in &input.chunks {
            chunk.validate()?;
            let blob = self
                .meta
                .find_blob(&ctx.tenant_id, &chunk.hash, chunk.size)
                .await?
                .ok_or_else(|| {
                    StorageError::InvalidPart(format!(
                        "chunk {} is not stored; upload it first",
                        chunk.hash
                    ))
                })?;
            md5::Digest::update(&mut digest, hex::decode(&chunk.hash).unwrap_or_default());
            segments.push(SegmentSource::Existing(blob.id));
        }
        // Like multipart ETags: a digest of the parts' digests, plus `-N`.
        let etag = format!(
            "{}-{}",
            hex::encode(md5::Digest::finalize(digest)),
            input.chunks.len()
        );
        let committed = self
            .meta
            .commit_version(CommitVersion {
                tenant_id: ctx.tenant_id.clone(),
                bucket_id: bucket.id.clone(),
                bucket_name: bucket.name.clone(),
                key: input.key.clone(),
                size,
                etag: etag.clone(),
                content_hash: None,
                checksum: None,
                attributes: input.attributes,
                tags: input.tags,
                segments,
                parts_count: Some(input.chunks.len() as u32),
                precondition: input.precondition,
                completes_upload: None,
                tier_move,
            })
            .await
            .map_err(|e| match e {
                StorageError::BlobUnavailable { blob_id } => StorageError::InvalidPart(format!(
                    "a chunk expired before the commit ({blob_id}); query and upload again"
                )),
                other => other,
            })?;
        metrics::counter!("jafari_delta_commits_total").increment(1);
        Ok(DeltaCommitted {
            key: input.key,
            version_id: exposed_version(
                committed.versioning.exposes_version_ids(),
                committed.version_id,
            ),
            etag,
            size,
            chunks: input.chunks.len(),
        })
    }

    /// The chunks (segments) of a version, with offsets.
    pub fn chunk_manifest(version: &ObjectVersion) -> Vec<ManifestChunk> {
        let mut offset = 0;
        version
            .segments
            .iter()
            .map(|s| {
                let chunk = ManifestChunk {
                    hash: s.blake3.clone(),
                    size: s.size,
                    offset,
                };
                offset += s.size;
                chunk
            })
            .collect()
    }

    /// Stream one chunk of a version (only chunks of that version).
    pub fn open_chunk(&self, version: &ObjectVersion, hash: &str) -> Result<(u64, ByteStream)> {
        let segment = version
            .segments
            .iter()
            .find(|s| s.blake3 == hash)
            .ok_or_else(|| StorageError::invalid_argument("this version has no such chunk"))?;
        if segment.health.is_damaged() {
            return Err(StorageError::Integrity {
                blob_id: segment.blob_id.to_string(),
                detail: "chunk is damaged".into(),
            });
        }
        let store = self.blobs.clone();
        let seg = segment.clone();
        let verify = self.limits.verify_on_read;
        let stream = futures::stream::once(async move { store.open(&seg, None, verify).await });
        Ok((
            segment.size,
            Box::pin(futures::TryStreamExt::try_flatten(stream)),
        ))
    }
}
