//! Multipart uploads.
//!
//! Each part is stored as its own immutable blob. Completing an upload does
//! **not** copy data: the new object version simply references the part blobs
//! as ordered segments, so completion is a metadata-only transaction no matter
//! how large the object is.

use std::collections::HashMap;

use chrono::Utc;
use md5::{Digest, Md5};

use crate::errors::{Result, StorageError};
use crate::object::{
    ByteRange, ChecksumSpec, ExpectedChecksum, PayloadIntegrity, ReadConditions, common_prefix,
    exposed_version, normalize_etag,
};
use crate::ports::{AttachPart, CommitVersion, SegmentSource, WritePrecondition};
use crate::service::StorageCore;
use crate::types::names::{validate_attributes, validate_object_key, validate_tags};
use crate::types::{
    Bucket, ByteStream, ChecksumAlgorithm, MultipartPart, MultipartUpload, ObjectAttributes,
    ObjectChecksum, ObjectVersion, RequestContext, Tag, ids,
};

pub struct CreateUploadInput {
    pub bucket: String,
    pub key: String,
    pub attributes: ObjectAttributes,
    pub tags: Vec<Tag>,
    pub checksum_algorithm: Option<ChecksumAlgorithm>,
}

pub struct UploadPartInput {
    pub bucket: String,
    pub key: String,
    pub upload_id: String,
    pub part_number: u32,
    pub body: ByteStream,
    pub content_length: Option<u64>,
    pub integrity: PayloadIntegrity,
}

#[derive(Debug, Clone)]
pub struct UploadPartOutput {
    pub etag: String,
    pub checksum: Option<ObjectChecksum>,
}

/// UploadPartCopy: a part whose bytes come from (a range of) an existing
/// object version instead of the request body.
#[derive(Debug, Clone)]
pub struct UploadPartCopyInput {
    pub bucket: String,
    pub key: String,
    pub upload_id: String,
    pub part_number: u32,
    pub source_bucket: String,
    pub source_key: String,
    pub source_version_id: Option<String>,
    pub source_conditions: ReadConditions,
    /// `x-amz-copy-source-range` (inclusive offsets); `None` copies the
    /// whole source.
    pub source_range: Option<ByteRange>,
}

#[derive(Debug, Clone)]
pub struct UploadPartCopyOutput {
    pub etag: String,
    pub last_modified: chrono::DateTime<Utc>,
    pub size: u64,
    pub checksum: Option<ObjectChecksum>,
    /// The source version, when its bucket exposes version ids.
    pub source_version_id: Option<String>,
    /// The part references the source's blob instead of a new copy.
    pub zero_copy: bool,
}

#[derive(Debug, Clone)]
pub struct CompletedPart {
    pub part_number: u32,
    pub etag: String,
}

pub struct CompleteUploadInput {
    pub bucket: String,
    pub key: String,
    pub upload_id: String,
    pub parts: Vec<CompletedPart>,
    pub precondition: WritePrecondition,
    /// Whole-object checksum the client claims (`x-amz-checksum-*` on the
    /// completion request), checked against the composite of the parts.
    pub expected_checksum: Option<ObjectChecksum>,
    /// JTP resumable uploads: parts of any size (S3 requires 5 MiB).
    pub allow_small_parts: bool,
}

#[derive(Debug, Clone)]
pub struct CompleteUploadOutput {
    pub bucket: Bucket,
    pub etag: String,
    pub size: u64,
    pub version_id: Option<String>,
    /// Composite checksum (`<base64>-<parts>`) when the parts carry one.
    pub checksum: Option<ObjectChecksum>,
}

#[derive(Debug, Clone)]
pub struct PartsPage {
    pub bucket: Bucket,
    pub upload: MultipartUpload,
    pub parts: Vec<MultipartPart>,
    pub is_truncated: bool,
    pub next_part_number_marker: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct ListUploadsQuery {
    pub prefix: String,
    pub delimiter: Option<String>,
    pub key_marker: Option<String>,
    pub upload_id_marker: Option<String>,
    pub max_uploads: u32,
}

#[derive(Debug, Clone, Default)]
pub struct UploadsPage {
    pub uploads: Vec<MultipartUpload>,
    pub common_prefixes: Vec<String>,
    pub is_truncated: bool,
    pub next_key_marker: Option<String>,
    pub next_upload_id_marker: Option<String>,
}

/// S3 multipart ETag: MD5 over the concatenated binary part MD5s, plus `-N`.
pub fn multipart_etag(part_etags: &[&str]) -> Result<String> {
    let mut hasher = Md5::new();
    for etag in part_etags {
        let raw = hex::decode(etag)
            .map_err(|_| StorageError::internal(format!("stored part etag {etag} is not hex")))?;
        hasher.update(&raw);
    }
    Ok(format!(
        "{}-{}",
        hex::encode(hasher.finalize()),
        part_etags.len()
    ))
}

/// S3 composite checksum: the algorithm applied to the concatenated binary
/// part checksums, base64, plus `-N`. CRC64NVME has no composite form (S3
/// only offers full-object CRC64NVME), so it yields `None`.
pub fn composite_checksum(
    algorithm: ChecksumAlgorithm,
    part_checksums: &[&str],
) -> Result<Option<String>> {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    let mut raw = Vec::with_capacity(part_checksums.len() * algorithm.digest_len());
    for value in part_checksums {
        let decoded = STANDARD
            .decode(value)
            .map_err(|_| StorageError::internal("stored part checksum is not base64"))?;
        raw.extend_from_slice(&decoded);
    }
    let digest: Vec<u8> = match algorithm {
        ChecksumAlgorithm::Crc32 => crc32fast::hash(&raw).to_be_bytes().to_vec(),
        ChecksumAlgorithm::Crc32c => crc32c::crc32c(&raw).to_be_bytes().to_vec(),
        ChecksumAlgorithm::Sha1 => sha1::Sha1::digest(&raw).to_vec(),
        ChecksumAlgorithm::Sha256 => sha2::Sha256::digest(&raw).to_vec(),
        ChecksumAlgorithm::Crc64Nvme => return Ok(None),
    };
    Ok(Some(format!(
        "{}-{}",
        STANDARD.encode(digest),
        part_checksums.len()
    )))
}

impl StorageCore {
    async fn upload_for(
        &self,
        ctx: &RequestContext,
        bucket: &Bucket,
        key: &str,
        upload_id: &str,
    ) -> Result<MultipartUpload> {
        let no_such_upload = || StorageError::NoSuchUpload {
            upload_id: upload_id.to_owned(),
        };
        let upload = self
            .meta
            .get_upload(upload_id)
            .await?
            .ok_or_else(no_such_upload)?;
        if upload.bucket_id != bucket.id || upload.key != key || upload.tenant_id != ctx.tenant_id {
            return Err(no_such_upload());
        }
        Ok(upload)
    }

    pub async fn create_multipart_upload(
        &self,
        ctx: &RequestContext,
        input: CreateUploadInput,
    ) -> Result<(Bucket, MultipartUpload)> {
        validate_object_key(&input.key)?;
        validate_attributes(&input.attributes)?;
        self.check_storage_class(&input.attributes)?;
        validate_tags(&input.tags)?;
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        self.admit_intent(&ctx.tenant_id, &input.attributes, None)
            .await?;
        let upload = MultipartUpload {
            upload_id: ids::new_upload_id(),
            tenant_id: ctx.tenant_id.clone(),
            bucket_id: bucket.id.clone(),
            owner_id: ctx.user_id.clone(),
            key: input.key,
            attributes: input.attributes,
            tags: input.tags,
            checksum_algorithm: input.checksum_algorithm,
            initiated: Utc::now(),
        };
        self.meta.insert_upload(&upload).await?;
        Ok((bucket, upload))
    }

    fn check_part_number(&self, part_number: u32) -> Result<()> {
        if part_number == 0 || part_number > self.limits.max_parts {
            return Err(StorageError::invalid_argument(format!(
                "Part number must be an integer between 1 and {}, inclusive",
                self.limits.max_parts
            )));
        }
        Ok(())
    }

    pub async fn upload_part(
        &self,
        ctx: &RequestContext,
        input: UploadPartInput,
    ) -> Result<UploadPartOutput> {
        self.check_part_number(input.part_number)?;
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        let upload = self
            .upload_for(ctx, &bucket, &input.key, &input.upload_id)
            .await?;
        // Parts count once the upload completes; only a part that can
        // never fit is refused here.
        self.precheck_quota(&bucket, input.content_length, true)
            .await?;

        let ingested = self
            .ingest(
                &ctx.tenant_id,
                input.body,
                input.content_length,
                self.limits.max_part_size,
                &input.integrity,
                crate::service::IngestHints {
                    content_type: upload.attributes.content_type.as_deref(),
                    dedup: false,
                    storage_class: upload.attributes.storage_class.as_deref(),
                },
            )
            .await?;
        self.attach_ingested(input.upload_id, input.part_number, ingested)
            .await
    }

    /// Attach a freshly ingested part, releasing its blob on failure.
    async fn attach_ingested(
        &self,
        upload_id: String,
        part_number: u32,
        ingested: crate::service::Ingested,
    ) -> Result<UploadPartOutput> {
        let etag = hex::encode(ingested.md5);
        let blob_id = ingested.blob.as_ref().map(|b| b.blob_id.clone());
        let attach = AttachPart {
            upload_id,
            part_number,
            blob: blob_id.clone().map(SegmentSource::Pending),
            size: ingested.size,
            etag: etag.clone(),
            blake3: ingested.blake3,
            checksum: ingested.checksum.clone(),
        };
        if let Err(err) = self.meta.attach_part(attach).await {
            if let Some(blob_id) = &blob_id {
                self.release_pending(blob_id).await;
            }
            return Err(err);
        }
        Ok(UploadPartOutput {
            etag,
            checksum: ingested.checksum,
        })
    }

    /// UploadPartCopy. A copy of a whole single-blob object references the
    /// source blob (zero-copy, like CopyObject); anything else — a range, a
    /// multipart source, a checksum the source does not carry — streams the
    /// source's plaintext through the ingest pipeline into a new part blob
    /// (compressed and encrypted like any upload). Nothing is buffered.
    pub async fn upload_part_copy(
        &self,
        ctx: &RequestContext,
        input: UploadPartCopyInput,
    ) -> Result<UploadPartCopyOutput> {
        self.check_part_number(input.part_number)?;
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        let upload = self
            .upload_for(ctx, &bucket, &input.key, &input.upload_id)
            .await?;
        let source_bucket = if input.source_bucket == input.bucket {
            bucket.clone()
        } else {
            self.bucket_for(ctx, &input.source_bucket).await?
        };
        let source = self
            .copy_source(
                &source_bucket,
                &input.source_key,
                input.source_version_id.as_deref(),
                &input.source_conditions,
            )
            .await?;
        let range = match input.source_range {
            None => None,
            Some(range) if range.start <= range.end && range.end < source.size => Some(range),
            Some(_) => {
                return Err(StorageError::InvalidRange {
                    object_size: source.size,
                });
            }
        };
        let length = range.map_or(source.size, |r| r.len());
        if length > self.limits.max_part_size {
            return Err(StorageError::InvalidRequest(format!(
                "The specified copy source is larger than the maximum allowable size for a \
                 copy source: {}",
                self.limits.max_part_size
            )));
        }
        self.precheck_quota(&bucket, Some(length), true).await?;
        let source_version_id = exposed_version(
            source_bucket.versioning.exposes_version_ids(),
            source.version_id.clone(),
        );

        let whole = range.is_none_or(|r| r.start == 0 && r.end + 1 == source.size);
        if whole && let Some(part) = shareable_part(&source, upload.checksum_algorithm) {
            let size = part.size;
            let etag = part.etag.clone();
            let checksum = part.checksum.clone();
            self.meta
                .attach_part(AttachPart {
                    upload_id: input.upload_id,
                    part_number: input.part_number,
                    ..part
                })
                .await?;
            metrics::counter!("jafari_part_copy_zero_copy_total").increment(1);
            return Ok(UploadPartCopyOutput {
                etag,
                last_modified: Utc::now(),
                size,
                checksum,
                source_version_id,
                zero_copy: true,
            });
        }

        let body = self.open_version(&source, range).await?;
        let integrity = PayloadIntegrity {
            checksum: upload.checksum_algorithm.map(|algorithm| ChecksumSpec {
                algorithm,
                expected: ExpectedChecksum::ComputeOnly,
            }),
            ..PayloadIntegrity::default()
        };
        let ingested = self
            .ingest(
                &ctx.tenant_id,
                body,
                Some(length),
                self.limits.max_part_size,
                &integrity,
                crate::service::IngestHints {
                    content_type: upload.attributes.content_type.as_deref(),
                    dedup: false,
                    storage_class: upload.attributes.storage_class.as_deref(),
                },
            )
            .await?;
        let size = ingested.size;
        let output = self
            .attach_ingested(input.upload_id, input.part_number, ingested)
            .await?;
        Ok(UploadPartCopyOutput {
            etag: output.etag,
            last_modified: Utc::now(),
            size,
            checksum: output.checksum,
            source_version_id,
            zero_copy: false,
        })
    }

    pub async fn complete_multipart_upload(
        &self,
        ctx: &RequestContext,
        input: CompleteUploadInput,
    ) -> Result<CompleteUploadOutput> {
        let bucket = self.bucket_for(ctx, &input.bucket).await?;
        let upload = self
            .upload_for(ctx, &bucket, &input.key, &input.upload_id)
            .await?;
        if input.parts.is_empty() {
            return Err(StorageError::MalformedXml(
                "you must specify at least one part".into(),
            ));
        }
        if input
            .parts
            .windows(2)
            .any(|w| w[0].part_number >= w[1].part_number)
        {
            return Err(StorageError::InvalidPartOrder);
        }

        let stored = self.all_parts(&input.upload_id).await?;
        let by_number: HashMap<u32, &MultipartPart> =
            stored.iter().map(|p| (p.part_number, p)).collect();

        let mut chosen = Vec::with_capacity(input.parts.len());
        for requested in &input.parts {
            let part = by_number.get(&requested.part_number).ok_or_else(|| {
                StorageError::InvalidPart(format!(
                    "part {} was not uploaded",
                    requested.part_number
                ))
            })?;
            if normalize_etag(&requested.etag) != part.etag {
                return Err(StorageError::InvalidPart(format!(
                    "the ETag of part {} does not match",
                    requested.part_number
                )));
            }
            chosen.push(*part);
        }
        let last = chosen.len() - 1;
        if !input.allow_small_parts
            && chosen[..last]
                .iter()
                .any(|p| p.size < self.limits.min_part_size)
        {
            return Err(StorageError::EntityTooSmall);
        }
        let size: u64 = chosen.iter().map(|p| p.size).sum();
        // The intent's size cap applies to the assembled object.
        self.admit_intent(&ctx.tenant_id, &upload.attributes, Some(size))
            .await?;
        if size > self.limits.max_object_size {
            return Err(StorageError::EntityTooLarge {
                max: self.limits.max_object_size,
            });
        }
        let etags: Vec<&str> = chosen.iter().map(|p| p.etag.as_str()).collect();
        let etag = multipart_etag(&etags)?;

        // Composite checksum over the parts' checksums, when the upload
        // declared an algorithm and every chosen part carries it.
        let checksum = match upload.checksum_algorithm {
            Some(algorithm) => {
                let values: Option<Vec<&str>> = chosen
                    .iter()
                    .map(|p| {
                        p.checksum
                            .as_ref()
                            .filter(|c| c.algorithm == algorithm)
                            .map(|c| c.value.as_str())
                    })
                    .collect();
                match values {
                    Some(values) => composite_checksum(algorithm, &values)?
                        .map(|value| ObjectChecksum { algorithm, value }),
                    None => None,
                }
            }
            None => None,
        };
        if let Some(expected) = &input.expected_checksum {
            match &checksum {
                Some(computed) if computed.algorithm != expected.algorithm => {
                    return Err(StorageError::InvalidRequest(format!(
                        "the upload uses {} checksums, not {}",
                        computed.algorithm.as_str(),
                        expected.algorithm.as_str()
                    )));
                }
                // Clients may send the composite with or without `-N`.
                Some(computed)
                    if computed.value != expected.value
                        && computed.value.split('-').next() != Some(expected.value.as_str()) =>
                {
                    return Err(StorageError::ChecksumMismatch {
                        algorithm: expected.algorithm.as_str(),
                    });
                }
                Some(_) => {}
                // Parts without checksums (or full-object CRC64NVME): a claim
                // we cannot check against stored data.
                None if upload
                    .checksum_algorithm
                    .is_some_and(|a| a != ChecksumAlgorithm::Crc64Nvme) =>
                {
                    return Err(StorageError::ChecksumMismatch {
                        algorithm: expected.algorithm.as_str(),
                    });
                }
                None => {}
            }
        }

        let tier_move = self.needs_tier_move(&upload.attributes);
        let committed = self
            .meta
            .commit_version(CommitVersion {
                tenant_id: ctx.tenant_id.clone(),
                bucket_id: bucket.id.clone(),
                bucket_name: bucket.name.clone(),
                key: input.key,
                size,
                etag: etag.clone(),
                content_hash: None,
                checksum: checksum.clone(),
                attributes: upload.attributes,
                tags: upload.tags,
                segments: chosen
                    .iter()
                    .filter_map(|p| p.blob_id.clone().map(SegmentSource::Existing))
                    .collect(),
                parts_count: Some(chosen.len() as u32),
                precondition: input.precondition,
                completes_upload: Some(input.upload_id),
                tier_move,
            })
            .await?;
        Ok(CompleteUploadOutput {
            etag,
            size,
            version_id: exposed_version(
                committed.versioning.exposes_version_ids(),
                committed.version_id,
            ),
            bucket,
            checksum,
        })
    }

    /// A resumable upload session: the upload, its bucket name and every
    /// part received so far.
    pub async fn upload_session(
        &self,
        ctx: &RequestContext,
        upload_id: &str,
    ) -> Result<(Bucket, MultipartUpload, Vec<MultipartPart>)> {
        let upload = self
            .meta
            .get_upload(upload_id)
            .await?
            .filter(|u| u.tenant_id == ctx.tenant_id)
            .ok_or_else(|| StorageError::NoSuchUpload {
                upload_id: upload_id.to_owned(),
            })?;
        let bucket = self
            .meta
            .list_buckets(Some(&ctx.tenant_id))
            .await?
            .into_iter()
            .find(|b| b.id == upload.bucket_id)
            .ok_or_else(|| StorageError::NoSuchUpload {
                upload_id: upload_id.to_owned(),
            })?;
        let parts = self.all_parts(upload_id).await?;
        Ok((bucket, upload, parts))
    }

    async fn all_parts(&self, upload_id: &str) -> Result<Vec<MultipartPart>> {
        let mut parts = Vec::new();
        let mut after = 0;
        loop {
            let page = self.meta.list_parts(upload_id, after, 1000).await?;
            let done = page.len() < 1000;
            if let Some(last) = page.last() {
                after = last.part_number;
            }
            parts.extend(page);
            if done {
                return Ok(parts);
            }
        }
    }

    pub async fn abort_multipart_upload(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> Result<()> {
        let bucket = self.bucket_for(ctx, bucket).await?;
        self.upload_for(ctx, &bucket, key, upload_id).await?;
        if !self.meta.abort_upload(upload_id).await? {
            return Err(StorageError::NoSuchUpload {
                upload_id: upload_id.to_owned(),
            });
        }
        Ok(())
    }

    pub async fn list_parts(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part_number_marker: u32,
        max_parts: u32,
    ) -> Result<PartsPage> {
        let bucket = self.bucket_for(ctx, bucket).await?;
        let upload = self.upload_for(ctx, &bucket, key, upload_id).await?;
        let max_parts = max_parts.clamp(1, 1000);
        let mut parts = self
            .meta
            .list_parts(upload_id, part_number_marker, max_parts + 1)
            .await?;
        let is_truncated = parts.len() > max_parts as usize;
        parts.truncate(max_parts as usize);
        let next_part_number_marker = parts.last().map(|p| p.part_number);
        Ok(PartsPage {
            bucket,
            upload,
            parts,
            is_truncated,
            next_part_number_marker,
        })
    }

    pub async fn list_multipart_uploads(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        query: ListUploadsQuery,
    ) -> Result<(Bucket, UploadsPage)> {
        crate::object::no_nul([
            Some(&query.prefix),
            query.delimiter.as_ref(),
            query.key_marker.as_ref(),
            query.upload_id_marker.as_ref(),
        ])?;
        let bucket = self.bucket_for(ctx, bucket).await?;
        let max = query.max_uploads.clamp(1, 1000) as usize;
        let delimiter = query.delimiter.as_deref().filter(|d| !d.is_empty());
        let mut after_key = query.key_marker.clone();
        let mut after_upload = query
            .key_marker
            .as_ref()
            .and(query.upload_id_marker.clone());
        let mut page = UploadsPage::default();

        'scan: loop {
            let batch = self
                .meta
                .list_uploads(
                    &bucket.id,
                    &query.prefix,
                    after_key.as_deref(),
                    after_upload.as_deref(),
                    1000,
                )
                .await?;
            let exhausted = batch.len() < 1000;
            for upload in batch {
                after_key = Some(upload.key.clone());
                after_upload = Some(upload.upload_id.clone());
                if let Some(group) = common_prefix(&upload.key, &query.prefix, delimiter) {
                    if page.common_prefixes.last().map(String::as_str) == Some(group) {
                        continue;
                    }
                    if page.uploads.len() + page.common_prefixes.len() >= max {
                        page.is_truncated = true;
                        break 'scan;
                    }
                    page.next_key_marker = Some(group.to_owned());
                    page.next_upload_id_marker = None;
                    page.common_prefixes.push(group.to_owned());
                    continue;
                }
                if page.uploads.len() + page.common_prefixes.len() >= max {
                    page.is_truncated = true;
                    break 'scan;
                }
                page.next_key_marker = Some(upload.key.clone());
                page.next_upload_id_marker = Some(upload.upload_id.clone());
                page.uploads.push(upload);
            }
            if exhausted {
                break;
            }
        }
        if !page.is_truncated {
            page.next_key_marker = None;
            page.next_upload_id_marker = None;
        }
        Ok((bucket, page))
    }
}

/// The part a whole-object copy of `source` can attach without copying
/// bytes: only a single-blob object whose ETag is the MD5 of its content
/// (S3 part ETags are content MD5s) and that carries the upload's checksum
/// as a full-object value. Upload id and part number are filled in by the
/// caller.
fn shareable_part(
    source: &ObjectVersion,
    algorithm: Option<ChecksumAlgorithm>,
) -> Option<AttachPart> {
    let [segment] = source.segments.as_slice() else {
        return None;
    };
    let plain_md5 = source.etag.len() == 32 && source.etag.bytes().all(|b| b.is_ascii_hexdigit());
    if source.parts_count.is_some()
        || !plain_md5
        || segment.size != source.size
        || segment.health.is_damaged()
    {
        return None;
    }
    let checksum = match algorithm {
        None => None,
        Some(algorithm) => Some(
            source
                .checksum
                .clone()
                .filter(|c| c.algorithm == algorithm && !c.value.contains('-'))?,
        ),
    };
    Some(AttachPart {
        upload_id: String::new(),
        part_number: 0,
        blob: Some(SegmentSource::Existing(segment.blob_id.clone())),
        size: source.size,
        etag: source.etag.to_ascii_lowercase(),
        blake3: segment.blake3.clone(),
        checksum,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_checksums_match_s3() {
        // Vectors from Ceph s3-tests (three 5 MiB parts of 'A', 'B', 'C').
        let parts = [
            "275VF5loJr1YYawit0XSHREhkFXYkkPKGuoK0x9VKxI=",
            "mrHwOfjTL5Zwfj74F05HOQGLdUb7E5szdCbxgUSq6NM=",
            "Vw7oB/nKQ5xWb3hNgbyfkvDiivl+U+/Dft48nfJfDow=",
        ];
        assert_eq!(
            composite_checksum(ChecksumAlgorithm::Sha256, &parts).unwrap(),
            Some("uWBwpe1dxI4Vw8Gf0X9ynOdw/SS6VBzfWm9giiv1sf4=-3".to_owned())
        );
        assert_eq!(
            composite_checksum(ChecksumAlgorithm::Crc64Nvme, &["AAAAAAAAAAA="]).unwrap(),
            None
        );
    }

    #[test]
    fn multipart_etag_matches_s3_algorithm() {
        // md5("a") and md5("b")
        let parts = [
            "0cc175b9c0f1b6a831c399e269772661",
            "92eb5ffee6ae2fec3ad71c777531578f",
        ];
        let mut concat = hex::decode(parts[0]).unwrap();
        concat.extend(hex::decode(parts[1]).unwrap());
        let expected = format!("{}-2", hex::encode(Md5::digest(&concat)));
        assert_eq!(multipart_etag(&parts).unwrap(), expected);
    }
}
