//! Core entities of the storage domain.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::checksum::{ChecksumAlgorithm, ObjectChecksum};
use super::ids::{BlobId, BucketId, ObjectId, TenantId, UserId};

/// Who is performing an operation. Every service call carries one, and every
/// resource lookup is checked against its tenant (defence in depth on top of
/// gateway-level authorization).
#[derive(Debug, Clone)]
pub struct RequestContext {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub access_key_id: Option<String>,
    pub request_id: String,
}

impl RequestContext {
    /// Context for internal maintenance tasks acting on behalf of a tenant.
    pub fn system(tenant_id: TenantId, user_id: UserId) -> Self {
        Self {
            tenant_id,
            user_id,
            access_key_id: None,
            request_id: "system".to_owned(),
        }
    }
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

/// Coarse role attached to an access key. Fine-grained bucket policies build
/// on top of this in later releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Full control over the tenant's buckets and objects.
    Owner,
    /// Read and write objects; cannot create/delete buckets or change bucket config.
    ReadWrite,
    /// Read and list only.
    ReadOnly,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::ReadWrite => "read-write",
            Self::ReadOnly => "read-only",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "owner" => Some(Self::Owner),
            "read-write" => Some(Self::ReadWrite),
            "read-only" => Some(Self::ReadOnly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyStatus {
    Active,
    Disabled,
}

impl KeyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

/// An S3 access key. The secret is stored *sealed* (encrypted with the
/// server master key) because SigV4 verification needs the plaintext secret;
/// it can therefore not be stored as a one-way hash.
#[derive(Debug, Clone)]
pub struct AccessKey {
    pub access_key_id: String,
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub sealed_secret: Vec<u8>,
    pub role: Role,
    pub status: KeyStatus,
    /// When set, the key may only touch the listed buckets.
    pub bucket_scope: Option<Vec<String>>,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Buckets
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VersioningState {
    /// Versioning has never been enabled. Objects carry the `null` version id.
    Unversioned,
    Enabled,
    Suspended,
}

impl VersioningState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unversioned => "unversioned",
            Self::Enabled => "enabled",
            Self::Suspended => "suspended",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "unversioned" => Some(Self::Unversioned),
            "enabled" => Some(Self::Enabled),
            "suspended" => Some(Self::Suspended),
            _ => None,
        }
    }

    /// Whether responses should carry `x-amz-version-id`.
    pub fn exposes_version_ids(self) -> bool {
        !matches!(self, Self::Unversioned)
    }
}

#[derive(Debug, Clone)]
pub struct Bucket {
    pub id: BucketId,
    pub tenant_id: TenantId,
    pub owner_id: UserId,
    pub name: String,
    pub region: String,
    pub versioning: VersioningState,
    pub created_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Objects
// ---------------------------------------------------------------------------

/// HTTP-level attributes persisted with a version and replayed on reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectAttributes {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_disposition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    /// `x-amz-meta-*` pairs, keys lower-cased without the prefix.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub user_metadata: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
    /// Jafari Intent declared by the client (resolved by the intent engine).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
}

impl ObjectAttributes {
    pub const DEFAULT_STORAGE_CLASS: &'static str = "STANDARD";

    pub fn storage_class(&self) -> &str {
        self.storage_class
            .as_deref()
            .unwrap_or(Self::DEFAULT_STORAGE_CLASS)
    }

    /// Approximate S3's 2 KiB user-metadata budget (keys + values).
    pub fn user_metadata_size(&self) -> usize {
        self.user_metadata
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub key: String,
    pub value: String,
}

/// How a blob's bytes are laid out on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlobFormat {
    /// The content, byte for byte (zero-copy reads).
    #[default]
    Raw,
    /// Block layout `JSB1`: per-block zstd compression and/or AES-256-GCM,
    /// with a block index for range reads.
    Framed,
}

impl BlobFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Framed => "framed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "raw" => Some(Self::Raw),
            "framed" => Some(Self::Framed),
            _ => None,
        }
    }
}

/// A blob's data key, wrapped by a key-encryption key (envelope
/// encryption). Stored in metadata, so rotating KEKs never rewrites data.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedKey {
    /// Provider and KEK version, e.g. `local:3` or `vault:jafari:v2`.
    pub key_id: String,
    pub wrapped: Vec<u8>,
}

impl std::fmt::Debug for WrappedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WrappedKey")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

/// One physical piece of an object version. A simple upload has one segment,
/// a multipart upload has one per part, an empty object has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub blob_id: BlobId,
    /// Content size (plaintext).
    pub size: u64,
    /// BLAKE3 of the blob (hex), used for verify-on-read and scrubbing.
    pub blake3: String,
    /// Last scrubber verdict; damaged segments are never streamed.
    pub health: BlobHealthState,
    pub format: BlobFormat,
    /// Present for encrypted blobs.
    pub key: Option<WrappedKey>,
}

#[derive(Debug, Clone)]
pub struct ObjectVersion {
    pub object_id: ObjectId,
    pub tenant_id: TenantId,
    pub bucket_id: BucketId,
    pub key: String,
    pub version_id: String,
    /// Monotonic write sequence; orders versions of a key (newest = highest).
    pub seq: i64,
    pub is_latest: bool,
    pub is_delete_marker: bool,
    pub size: u64,
    /// Entity tag *without* surrounding quotes.
    pub etag: String,
    pub last_modified: DateTime<Utc>,
    pub attributes: ObjectAttributes,
    /// BLAKE3 of the full content when known (single-part uploads).
    pub content_hash: Option<String>,
    pub checksum: Option<ObjectChecksum>,
    pub parts_count: Option<u32>,
    pub tags: Vec<Tag>,
    pub segments: Vec<Segment>,
}

/// Row returned by latest-object listings.
#[derive(Debug, Clone)]
pub struct ObjectSummary {
    pub key: String,
    pub size: u64,
    pub etag: String,
    pub last_modified: DateTime<Utc>,
    pub storage_class: String,
}

/// Row returned by version listings (objects and delete markers).
#[derive(Debug, Clone)]
pub struct VersionSummary {
    pub key: String,
    pub version_id: String,
    pub seq: i64,
    pub is_latest: bool,
    pub is_delete_marker: bool,
    pub size: u64,
    pub etag: String,
    pub last_modified: DateTime<Utc>,
    pub storage_class: String,
}

// ---------------------------------------------------------------------------
// Blobs
// ---------------------------------------------------------------------------

/// Life cycle of a physical blob.
///
/// ```text
///  stage ─► pending ─(commit)─► active ─(ref_count = 0 + grace)─► deleting ─► purged
///              │                                                     ▲
///              └────────────(crash / failed commit: recovery)───────┘
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlobState {
    /// Bytes are durable (or being placed) but nothing references them yet.
    Pending,
    /// Referenced (or recently dereferenced and within the GC grace period).
    Active,
    /// Claimed by the garbage collector; physical removal in progress.
    Deleting,
}

impl BlobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Deleting => "deleting",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "active" => Some(Self::Active),
            "deleting" => Some(Self::Deleting),
            _ => None,
        }
    }
}

/// Integrity verdict of a blob ("health passport"), maintained by the
/// scrubber. Independent of [`BlobState`]: a damaged blob stays referenced
/// (and visible to operators) until its objects are repaired or deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlobHealthState {
    /// Never verified end to end: blobs written before health tracking.
    /// New blobs start `Healthy`, since they are hashed on the way in.
    Unverified,
    Healthy,
    /// Content or size did not match; the file was moved to `quarantine/`.
    Corrupted,
    /// The file is gone.
    Missing,
}

impl BlobHealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::Healthy => "healthy",
            Self::Corrupted => "corrupted",
            Self::Missing => "missing",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "unverified" => Some(Self::Unverified),
            "healthy" => Some(Self::Healthy),
            "corrupted" => Some(Self::Corrupted),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }

    pub fn is_damaged(self) -> bool {
        matches!(self, Self::Corrupted | Self::Missing)
    }
}

#[derive(Debug, Clone)]
pub struct BlobRecord {
    pub id: BlobId,
    pub tenant_id: TenantId,
    pub size: u64,
    pub blake3: String,
    pub state: BlobState,
    pub ref_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub health: BlobHealthState,
    /// When the scrubber last read the blob end to end.
    pub verified_at: Option<DateTime<Utc>>,
    pub format: BlobFormat,
    pub key: Option<WrappedKey>,
}

impl BlobRecord {
    /// The blob as a readable segment.
    pub fn segment(&self) -> Segment {
        Segment {
            blob_id: self.id.clone(),
            size: self.size,
            blake3: self.blake3.clone(),
            health: self.health,
            format: self.format,
            key: self.key.clone(),
        }
    }
}

/// Something that references a blob (for damage reports).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobReference {
    Version {
        bucket: String,
        key: String,
        version_id: String,
        is_latest: bool,
    },
    Part {
        bucket: String,
        key: String,
        upload_id: String,
        part_number: u32,
    },
    /// A rendition (intent media variant) of a version.
    Variant {
        bucket: String,
        key: String,
        version_id: String,
        name: String,
    },
}

// ---------------------------------------------------------------------------
// Multipart uploads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MultipartUpload {
    pub upload_id: String,
    pub tenant_id: TenantId,
    pub bucket_id: BucketId,
    pub owner_id: UserId,
    pub key: String,
    pub attributes: ObjectAttributes,
    pub tags: Vec<Tag>,
    pub checksum_algorithm: Option<ChecksumAlgorithm>,
    pub initiated: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct MultipartPart {
    pub upload_id: String,
    pub part_number: u32,
    pub blob_id: Option<BlobId>,
    pub size: u64,
    pub etag: String,
    pub blake3: String,
    pub checksum: Option<ObjectChecksum>,
    pub last_modified: DateTime<Utc>,
}
