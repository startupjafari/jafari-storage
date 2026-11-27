//! Physical blob storage port.

use async_trait::async_trait;

use crate::errors::Result;
use crate::types::{BlobId, ByteStream, ChecksumAlgorithm, ObjectChecksum, Segment};

/// What to compute and enforce while staging a blob.
#[derive(Debug, Clone)]
pub struct WriteOptions {
    /// Exact number of bytes the client announced. A mismatch fails the write.
    pub expected_size: Option<u64>,
    /// Hard upper bound; exceeding it aborts the write early.
    pub max_size: u64,
    /// Compute MD5 (S3 ETag / Content-MD5 compatibility).
    pub compute_md5: bool,
    /// Compute SHA-256 (SigV4 payload hash verification).
    pub compute_sha256: bool,
    /// Compute a client-facing checksum.
    pub checksum: Option<ChecksumAlgorithm>,
}

/// A blob whose bytes are durable in the staging area but not yet placed.
#[derive(Debug, Clone)]
pub struct StagedBlob {
    pub blob_id: BlobId,
    pub size: u64,
    /// BLAKE3 of the content, lowercase hex. Always computed.
    pub blake3: String,
    pub md5: Option<[u8; 16]>,
    pub sha256: Option<[u8; 32]>,
    pub checksum: Option<ObjectChecksum>,
}

/// A byte range inside a single blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadRange {
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobHealth {
    Healthy,
    Missing,
    SizeMismatch { actual: u64 },
    Corrupted { actual_blake3: String },
}

#[derive(Debug, Clone, Copy)]
pub struct CapacityReport {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

/// Physical storage of immutable blobs.
///
/// The write protocol is deliberately split in two steps so that the core can
/// journal the blob in the metadata store *between* them:
///
/// 1. [`BlobStore::stage`] streams bytes into a private staging area, hashing
///    as it goes, and makes them durable.
/// 2. [`BlobStore::place`] atomically moves the staged bytes to their final
///    location.
///
/// Blobs are immutable once placed; "updates" always create new blobs.
#[async_trait]
pub trait BlobStore: Send + Sync + 'static {
    fn backend_name(&self) -> &'static str;

    async fn stage(&self, body: ByteStream, options: WriteOptions) -> Result<StagedBlob>;

    async fn place(&self, staged: &StagedBlob) -> Result<()>;

    /// Remove a staged (not yet placed) blob. Idempotent.
    async fn discard_staged(&self, blob_id: &BlobId) -> Result<()>;

    /// Stream a blob (or a range of it). When `verify` is set and the whole blob
    /// is read, the content hash is checked and a mismatch fails the stream.
    async fn open(
        &self,
        segment: &Segment,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream>;

    /// Remove a placed blob (and any staged copy). Idempotent.
    async fn delete(&self, blob_id: &BlobId) -> Result<()>;

    async fn exists(&self, blob_id: &BlobId) -> Result<bool>;

    /// Re-read a blob end to end and compare it with the recorded digest.
    async fn verify(
        &self,
        blob_id: &BlobId,
        size: u64,
        expected_blake3: &str,
    ) -> Result<BlobHealth>;

    /// Move a damaged blob out of the serving tree into quarantine, keeping
    /// the bytes for investigation. Returns false if there was no file.
    async fn quarantine(&self, blob_id: &BlobId) -> Result<bool>;

    /// Remove every leftover staging file. Only safe while no writes are in
    /// flight (i.e. during start-up recovery). Returns the number removed.
    async fn recover_staging(&self) -> Result<u64>;

    async fn capacity(&self) -> Result<CapacityReport>;
}
