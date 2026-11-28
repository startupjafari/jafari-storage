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

/// Coarse content-type families for the delta metrics (a fixed, small
/// label set: the raw `Content-Type` would be unbounded).
pub const CONTENT_FAMILIES: [&str; 8] = [
    "text", "document", "image", "video", "audio", "archive", "database", "other",
];

/// The family of a `Content-Type` (parameters and case ignored).
pub fn content_family(content_type: Option<&str>) -> &'static str {
    const TEXT: &[&str] = &[
        "json",
        "xml",
        "javascript",
        "ecmascript",
        "x-javascript",
        "yaml",
        "x-yaml",
        "toml",
        "x-toml",
        "x-sh",
        "x-httpd-php",
        "x-ndjson",
        "jsonl",
        "x-subrip",
        "graphql",
        "x-latex",
        "x-tex",
        "rtf",
    ];
    const DOCUMENT: &[&str] = &[
        "pdf",
        "msword",
        "vnd.ms-excel",
        "vnd.ms-powerpoint",
        "epub+zip",
    ];
    const ARCHIVE: &[&str] = &[
        "zip",
        "gzip",
        "x-gzip",
        "x-tar",
        "x-gtar",
        "x-7z-compressed",
        "x-rar-compressed",
        "vnd.rar",
        "x-bzip2",
        "x-xz",
        "zstd",
        "x-zstd",
        "x-lz4",
        "x-compress",
        "java-archive",
        "vnd.android.package-archive",
        "x-apple-diskimage",
        "x-iso9660-image",
        "x-debian-package",
        "x-rpm",
        "x-msdownload",
        "wasm",
    ];
    const DATABASE: &[&str] = &[
        "vnd.sqlite3",
        "x-sqlite3",
        "sql",
        "x-sql",
        "vnd.apache.parquet",
        "x-parquet",
        "vnd.apache.arrow.file",
        "x-hdf5",
        "x-netcdf",
        "vnd.ms-access",
        "x-dbf",
    ];
    let Some(raw) = content_type else {
        return "other";
    };
    let essence = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let Some((kind, sub)) = essence.split_once('/') else {
        return "other";
    };
    match kind {
        "text" => return "text",
        "image" => return "image",
        "video" => return "video",
        "audio" => return "audio",
        "application" => {}
        _ => return "other",
    }
    // Structured-syntax suffixes (`application/ld+json`) count as their base.
    let suffix = sub.rsplit_once('+').map_or(sub, |(_, s)| s);
    if DOCUMENT.contains(&sub)
        || sub.starts_with("vnd.openxmlformats-officedocument.")
        || sub.starts_with("vnd.oasis.opendocument.")
        || sub.starts_with("vnd.apple.")
    {
        "document"
    } else if TEXT.contains(&sub) || TEXT.contains(&suffix) {
        "text"
    } else if ARCHIVE.contains(&sub) || ARCHIVE.contains(&suffix) {
        "archive"
    } else if DATABASE.contains(&sub) {
        "database"
    } else {
        "other"
    }
}

/// What a delta commit reused and what it needed uploaded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeltaStats {
    pub reused_bytes: u64,
    pub reused_chunks: u64,
    pub uploaded_bytes: u64,
    pub uploaded_chunks: u64,
}

impl DeltaStats {
    pub fn add(&mut self, size: u64, reused: bool) {
        if reused {
            self.reused_bytes += size;
            self.reused_chunks += 1;
        } else {
            self.uploaded_bytes += size;
            self.uploaded_chunks += 1;
        }
    }

    /// Share of the object's bytes that did not need uploading (0..=1).
    pub fn reuse_ratio(&self) -> f64 {
        let total = self.reused_bytes + self.uploaded_bytes;
        if total == 0 {
            0.0
        } else {
            self.reused_bytes as f64 / total as f64
        }
    }
}

/// Export the statistics of one delta commit (see `docs/benchmarks.md`,
/// "Re-checking the profile with production statistics"). `update`: the
/// key already had a current version (a re-upload, where reuse is
/// expected), as opposed to a new key.
pub fn record_delta_commit(family: &'static str, update: bool, stats: &DeltaStats) {
    let update = if update { "true" } else { "false" };
    for (kind, bytes, chunks) in [
        ("reused", stats.reused_bytes, stats.reused_chunks),
        ("uploaded", stats.uploaded_bytes, stats.uploaded_chunks),
    ] {
        metrics::counter!("jafari_delta_bytes_total",
            "kind" => kind, "family" => family, "update" => update)
        .increment(bytes);
        metrics::counter!("jafari_delta_commit_chunks_total",
            "kind" => kind, "family" => family, "update" => update)
        .increment(chunks);
    }
    metrics::counter!("jafari_delta_commits_total", "family" => family, "update" => update)
        .increment(1);
    metrics::histogram!("jafari_delta_reuse_ratio", "family" => family, "update" => update)
        .record(stats.reuse_ratio());
    metrics::histogram!("jafari_delta_object_bytes", "family" => family)
        .record((stats.reused_bytes + stats.uploaded_bytes) as f64);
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
        let mut stats = DeltaStats::default();
        let mut seen = std::collections::HashSet::with_capacity(input.chunks.len());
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
            // A chunk that something already references existed before
            // this upload; an unreferenced one was uploaded for it (or is
            // a leftover of an abandoned upload within the GC grace
            // period). Repeats within the object were sent once.
            let first = seen.insert(chunk.hash.as_str());
            stats.add(chunk.size, blob.ref_count > 0 || !first);
            md5::Digest::update(&mut digest, hex::decode(&chunk.hash).unwrap_or_default());
            segments.push(SegmentSource::Existing(blob.id));
        }
        let family = content_family(input.attributes.content_type.as_deref());
        let update = self
            .meta
            .get_version(&bucket.id, &input.key, None)
            .await?
            .is_some_and(|v| !v.is_delete_marker);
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
        record_delta_commit(family, update, &stats);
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use metrics::{
        Counter, Gauge, Histogram, HistogramFn, Key, KeyName, Metadata, Recorder, SharedString,
        Unit,
    };

    use super::*;

    #[derive(Default)]
    struct Samples(Mutex<Vec<f64>>);

    impl HistogramFn for Samples {
        fn record(&self, value: f64) {
            self.0.lock().unwrap().push(value);
        }
    }

    /// Captures counters and histograms as `name{label=value,…}`.
    #[derive(Default)]
    struct Capture {
        counters: Mutex<BTreeMap<String, Arc<AtomicU64>>>,
        histograms: Mutex<BTreeMap<String, Arc<Samples>>>,
    }

    fn render(key: &Key) -> String {
        let mut labels: Vec<String> = key
            .labels()
            .map(|l| format!("{}={}", l.key(), l.value()))
            .collect();
        labels.sort();
        format!("{}{{{}}}", key.name(), labels.join(","))
    }

    impl Capture {
        fn counter(&self, name: &str) -> u64 {
            self.counters
                .lock()
                .unwrap()
                .get(name)
                .map_or(0, |c| c.load(Ordering::Relaxed))
        }

        fn samples(&self, name: &str) -> Vec<f64> {
            self.histograms
                .lock()
                .unwrap()
                .get(name)
                .map(|h| h.0.lock().unwrap().clone())
                .unwrap_or_default()
        }
    }

    impl Recorder for Capture {
        fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}

        fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
            let mut counters = self.counters.lock().unwrap();
            Counter::from_arc(counters.entry(render(key)).or_default().clone())
        }

        fn register_gauge(&self, _: &Key, _: &Metadata<'_>) -> Gauge {
            Gauge::noop()
        }

        fn register_histogram(&self, key: &Key, _: &Metadata<'_>) -> Histogram {
            let mut histograms = self.histograms.lock().unwrap();
            Histogram::from_arc(histograms.entry(render(key)).or_default().clone())
        }
    }

    #[test]
    fn content_families_are_bounded_and_coarse() {
        let cases = [
            (None, "other"),
            (Some("text/markdown; charset=utf-8"), "text"),
            (Some("Application/JSON"), "text"),
            (Some("application/ld+json"), "text"),
            (Some("application/vnd.api+json"), "text"),
            (Some("image/jpeg"), "image"),
            (Some("video/mp4"), "video"),
            (Some("audio/ogg"), "audio"),
            (Some("application/pdf"), "document"),
            (
                Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
                "document",
            ),
            (Some("application/epub+zip"), "document"),
            (Some("application/zip"), "archive"),
            (Some("application/x-tar"), "archive"),
            (Some("application/vnd.sqlite3"), "database"),
            (Some("application/x-parquet"), "database"),
            (Some("application/octet-stream"), "other"),
            (Some("font/woff2"), "other"),
            (Some("nonsense"), "other"),
            (Some(""), "other"),
        ];
        for (content_type, family) in cases {
            assert_eq!(content_family(content_type), family, "{content_type:?}");
            assert!(CONTENT_FAMILIES.contains(&family));
        }
    }

    #[test]
    fn delta_commits_export_reuse_by_family() {
        let mut stats = DeltaStats::default();
        stats.add(1000, true);
        stats.add(3000, true);
        stats.add(1000, false);
        assert_eq!(
            stats,
            DeltaStats {
                reused_bytes: 4000,
                reused_chunks: 2,
                uploaded_bytes: 1000,
                uploaded_chunks: 1,
            }
        );
        assert!((stats.reuse_ratio() - 0.8).abs() < 1e-12);
        assert_eq!(DeltaStats::default().reuse_ratio(), 0.0);

        let capture = Capture::default();
        metrics::with_local_recorder(&capture, || {
            record_delta_commit("database", true, &stats);
            let mut first = DeltaStats::default();
            first.add(500, false);
            record_delta_commit("database", false, &first);
        });
        let c = |name: &str| capture.counter(name);
        let bytes = "jafari_delta_bytes_total{family=database,kind=";
        let chunks = "jafari_delta_commit_chunks_total{family=database,kind=";
        assert_eq!(c(&format!("{bytes}reused,update=true}}")), 4000);
        assert_eq!(c(&format!("{bytes}uploaded,update=true}}")), 1000);
        assert_eq!(c(&format!("{bytes}reused,update=false}}")), 0);
        assert_eq!(c(&format!("{bytes}uploaded,update=false}}")), 500);
        assert_eq!(c(&format!("{chunks}reused,update=true}}")), 2);
        assert_eq!(c(&format!("{chunks}uploaded,update=true}}")), 1);
        assert_eq!(c(&format!("{chunks}uploaded,update=false}}")), 1);
        assert_eq!(
            c("jafari_delta_commits_total{family=database,update=true}"),
            1
        );
        assert_eq!(
            c("jafari_delta_commits_total{family=database,update=false}"),
            1
        );
        let ratios = capture.samples("jafari_delta_reuse_ratio{family=database,update=true}");
        assert_eq!(ratios.len(), 1);
        assert!((ratios[0] - 0.8).abs() < 1e-12);
        assert_eq!(
            capture.samples("jafari_delta_reuse_ratio{family=database,update=false}"),
            [0.0]
        );
        assert_eq!(
            capture.samples("jafari_delta_object_bytes{family=database}"),
            [5000.0, 500.0]
        );
    }
}
