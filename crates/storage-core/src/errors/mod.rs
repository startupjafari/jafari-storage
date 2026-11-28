//! Error model shared by every layer of the storage stack.
//!
//! Variants describe *what went wrong* in domain terms. Protocol adapters (S3,
//! JTP) translate them into wire-level codes; the core never speaks HTTP.

use chrono::{DateTime, Utc};
use thiserror::Error;

pub type Result<T, E = StorageError> = std::result::Result<T, E>;

#[derive(Debug, Error)]
pub enum StorageError {
    // ---- addressing -------------------------------------------------------
    #[error("the specified bucket does not exist")]
    NoSuchBucket { bucket: String },

    #[error("the specified key does not exist")]
    NoSuchKey {
        bucket: String,
        key: String,
        /// Set when the latest version of the key is a delete marker.
        delete_marker_version: Option<String>,
    },

    #[error("the specified version does not exist")]
    NoSuchVersion {
        bucket: String,
        key: String,
        version_id: String,
    },

    #[error("the specified multipart upload does not exist")]
    NoSuchUpload { upload_id: String },

    #[error("the requested method is not allowed against this resource")]
    MethodNotAllowed {
        /// A delete marker was addressed directly by version id.
        delete_marker_version: Option<String>,
    },

    // ---- bucket lifecycle -------------------------------------------------
    #[error("the requested bucket name is not available")]
    BucketAlreadyExists { bucket: String },

    #[error("the bucket already exists and is owned by you")]
    BucketAlreadyOwnedByYou { bucket: String },

    #[error("the bucket you tried to delete is not empty")]
    BucketNotEmpty { bucket: String },

    #[error("the specified location constraint is not valid: {0}")]
    InvalidLocationConstraint(String),

    #[error("the specified bucket is not valid: {reason}")]
    InvalidBucketName {
        bucket: String,
        reason: &'static str,
    },

    // ---- request validation ----------------------------------------------
    #[error("your key is too long")]
    KeyTooLong,

    #[error("{0}")]
    InvalidArgument(String),

    #[error("{0}")]
    InvalidRequest(String),

    #[error("the specified version id is not valid")]
    InvalidVersionId,

    #[error("your metadata headers exceed the maximum allowed metadata size")]
    MetadataTooLarge,

    #[error("{0}")]
    InvalidTag(String),

    #[error("the XML you provided was not well-formed or did not validate: {0}")]
    MalformedXml(String),

    /// The storage class is unknown or not configured on this node.
    #[error("the storage class you specified is not valid: {0}")]
    InvalidStorageClass(String),

    /// The operation does not apply to the object in its storage class: an
    /// archived object that is not restored is read, or a restore is asked
    /// for an object that is not archived.
    #[error("{reason}")]
    InvalidObjectState {
        storage_class: String,
        reason: &'static str,
    },

    /// A RestoreObject request while the object's restore is running.
    #[error("object restore is already in progress")]
    RestoreAlreadyInProgress,

    // ---- payload ----------------------------------------------------------
    #[error("your proposed upload exceeds the maximum allowed size")]
    EntityTooLarge { max: u64 },

    #[error("your proposed upload is smaller than the minimum allowed size")]
    EntityTooSmall,

    #[error("you did not provide the number of bytes specified by the Content-Length header")]
    IncompleteBody { expected: u64, received: u64 },

    #[error("the Content-MD5 you specified did not match what was received")]
    BadDigest,

    #[error("the provided 'x-amz-content-sha256' header does not match what was computed")]
    ContentSha256Mismatch,

    #[error("the {algorithm} checksum you specified did not match the calculated checksum")]
    ChecksumMismatch { algorithm: &'static str },

    #[error("the request signature of a payload chunk does not match")]
    PayloadSignatureMismatch,

    #[error("the request body is malformed: {0}")]
    MalformedBody(String),

    #[error("the request body could not be read: {0}")]
    Body(String),

    // ---- multipart --------------------------------------------------------
    #[error("one or more of the specified parts could not be found: {0}")]
    InvalidPart(String),

    #[error("the list of parts was not in ascending order")]
    InvalidPartOrder,

    // ---- conditional ------------------------------------------------------
    #[error("at least one of the preconditions you specified did not hold")]
    PreconditionFailed,

    #[error("not modified")]
    NotModified {
        etag: String,
        last_modified: DateTime<Utc>,
    },

    #[error("the requested range is not satisfiable")]
    InvalidRange { object_size: u64 },

    // ---- security ---------------------------------------------------------
    #[error("access denied: {0}")]
    AccessDenied(String),

    // ---- capacity & availability -----------------------------------------
    #[error("the storage backend does not have enough free space")]
    InsufficientStorage,

    #[error("the {scope} quota does not allow this write ({detail})")]
    QuotaExceeded {
        /// `bucket` or `tenant`.
        scope: &'static str,
        detail: String,
    },

    #[error("the server is overloaded; reduce your request rate")]
    SlowDown,

    #[error("this functionality is not implemented: {0}")]
    NotImplemented(&'static str),

    // ---- integrity & internal --------------------------------------------
    #[error("integrity violation on blob {blob_id}: {detail}")]
    Integrity { blob_id: String, detail: String },

    /// A blob to be referenced is no longer active (claimed by GC).
    #[error("blob {blob_id} is not available for referencing")]
    BlobUnavailable { blob_id: String },

    /// A remote copy (another node, an external backend) could not be
    /// reached; the request may succeed when retried.
    #[error("storage temporarily unavailable: {0}")]
    Unavailable(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("metadata store error: {0}")]
    Metadata(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl StorageError {
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }

    pub fn invalid_argument(msg: impl Into<String>) -> Self {
        Self::InvalidArgument(msg.into())
    }

    /// Whether the error originates from the client (4xx class) rather than the
    /// server. Used for logging levels and metrics.
    pub fn is_client_error(&self) -> bool {
        !matches!(
            self,
            Self::Io(_)
                | Self::BlobUnavailable { .. }
                | Self::Metadata(_)
                | Self::Internal(_)
                | Self::Integrity { .. }
                | Self::InsufficientStorage
                | Self::SlowDown
        )
    }
}

/// Map an [`std::io::Error`] into a domain error, recognising "disk full".
pub fn map_io(err: std::io::Error) -> StorageError {
    if err.kind() == std::io::ErrorKind::StorageFull {
        StorageError::InsufficientStorage
    } else {
        StorageError::Io(err)
    }
}
