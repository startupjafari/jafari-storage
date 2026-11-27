//! # External backends (Portable Objects)
//!
//! A backend is an S3-compatible bucket that holds blobs **in stored form**
//! (exactly the bytes of the local file: compressed and/or encrypted), so
//! moving data to a third party never exposes plaintext of encrypted
//! blobs, and the bytes are verified end to end when they come back.
//!
//! Objects are named `<prefix>blobs/<ab>/<blob id>`. One client covers AWS
//! S3, Cloudflare R2, MinIO and another Jafari Storage node (path-style or
//! virtual-hosted addressing).

mod s3;

pub use s3::{S3Backend, S3BackendConfig};

/// Kinds of backend the registry accepts.
pub const KINDS: &[&str] = &["s3", "r2", "minio", "jafari"];
