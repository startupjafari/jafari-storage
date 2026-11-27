//! Strongly typed identifiers.
//!
//! Logical entities use prefixed, time-ordered ids (`obj_0192…`) so they sort
//! by creation time and are self-describing in logs. Blob ids are fully random
//! because they double as on-disk file names and must shard evenly.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! prefixed_id {
    ($(#[$doc:meta])* $name:ident, $prefix:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub const PREFIX: &'static str = $prefix;

            /// Generate a new, time-ordered identifier.
            pub fn generate() -> Self {
                Self(format!("{}_{}", $prefix, Uuid::now_v7().simple()))
            }

            /// Wrap an identifier that was previously issued (e.g. read from storage).
            pub fn from_raw(raw: impl Into<String>) -> Self {
                Self(raw.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

prefixed_id!(
    /// Isolation boundary: every resource belongs to exactly one tenant.
    TenantId,
    "ten"
);
prefixed_id!(
    /// A principal inside a tenant.
    UserId,
    "usr"
);
prefixed_id!(
    /// Internal bucket identity (bucket *names* are the S3-visible handle).
    BucketId,
    "bkt"
);
prefixed_id!(
    /// Stable object identity, independent of key, version and physical placement.
    ObjectId,
    "obj"
);

/// Identity of a physical, immutable blob of bytes.
///
/// 128 random bits rendered as 32 lowercase hex characters. Random (rather than
/// time-ordered) ids keep the on-disk shard directories evenly populated.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BlobId(String);

impl BlobId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4().simple().to_string())
    }

    /// Parse and validate a blob id. Only `[0-9a-f]{32}` is accepted, which
    /// guarantees the id is safe to use as a file name.
    pub fn parse(raw: &str) -> Option<Self> {
        let valid = raw.len() == 32 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        valid.then(|| Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BlobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The literal version id S3 uses for objects written while versioning is
/// not enabled.
pub const NULL_VERSION_ID: &str = "null";

/// Generate an S3 version id for a versioning-enabled bucket.
pub fn new_version_id() -> String {
    Uuid::now_v7().simple().to_string()
}

/// Generate a multipart upload id.
pub fn new_upload_id() -> String {
    format!("{}{}", Uuid::now_v7().simple(), Uuid::new_v4().simple())
}

/// Validate the shape of a client supplied version id before it reaches
/// the metadata store.
pub fn is_valid_version_id(raw: &str) -> bool {
    raw == NULL_VERSION_ID || (raw.len() == 32 && raw.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_ids_are_filename_safe() {
        let id = BlobId::generate();
        assert!(BlobId::parse(id.as_str()).is_some());
        assert!(BlobId::parse("../../etc/passwd").is_none());
        assert!(BlobId::parse("ABCDEF0123456789abcdef0123456789").is_none());
    }

    #[test]
    fn prefixed_ids_sort_by_creation() {
        let a = ObjectId::generate();
        let b = ObjectId::generate();
        assert!(a.as_str().starts_with("obj_"));
        assert!(a < b);
    }

    #[test]
    fn version_ids_validate() {
        assert!(is_valid_version_id("null"));
        assert!(is_valid_version_id(&new_version_id()));
        assert!(!is_valid_version_id("x"));
    }
}
