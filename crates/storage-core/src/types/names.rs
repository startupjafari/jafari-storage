//! Naming and limit rules (bucket names, object keys, metadata, tags).

use std::net::Ipv4Addr;

use crate::errors::{Result, StorageError};

use super::model::{ObjectAttributes, Tag};

/// Maximum object key length in bytes (S3 limit).
pub const MAX_KEY_BYTES: usize = 1024;
/// Maximum total size of user metadata (keys + values).
pub const MAX_USER_METADATA_BYTES: usize = 2048;
pub const MAX_TAGS: usize = 10;
pub const MAX_TAG_KEY_CHARS: usize = 128;
pub const MAX_TAG_VALUE_CHARS: usize = 256;

/// Bucket names reserved for Jafari Storage's own path-style endpoints
/// (`/jtp/v1/...`). Creating them would shadow protocol routes.
pub const RESERVED_BUCKET_NAMES: &[&str] = &["jtp", "jafari"];

/// Validate a bucket name against the S3 general-purpose bucket naming rules.
pub fn validate_bucket_name(name: &str) -> Result<()> {
    let fail = |reason: &'static str| {
        Err(StorageError::InvalidBucketName {
            bucket: name.to_owned(),
            reason,
        })
    };
    if !(3..=63).contains(&name.len()) {
        return fail("bucket names must be between 3 and 63 characters long");
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return fail("bucket names may only contain lowercase letters, digits, dots and hyphens");
    }
    let first = name.as_bytes()[0];
    let last = name.as_bytes()[name.len() - 1];
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return fail("bucket names must begin and end with a letter or digit");
    }
    if name.contains("..") {
        return fail("bucket names must not contain two adjacent periods");
    }
    if name.parse::<Ipv4Addr>().is_ok() {
        return fail("bucket names must not be formatted as an IP address");
    }
    for prefix in ["xn--", "sthree-", "amzn-s3-demo-"] {
        if name.starts_with(prefix) {
            return fail("bucket name uses a reserved prefix");
        }
    }
    for suffix in ["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3"] {
        if name.ends_with(suffix) {
            return fail("bucket name uses a reserved suffix");
        }
    }
    if RESERVED_BUCKET_NAMES.contains(&name) {
        return fail("bucket name is reserved by Jafari Storage");
    }
    Ok(())
}

/// Validate an object key. Keys are opaque UTF-8 strings: they are never used
/// as file-system paths, so `..` or `/` carry no special risk here.
pub fn validate_object_key(key: &str) -> Result<()> {
    if key.is_empty() {
        return Err(StorageError::invalid_argument(
            "object key must not be empty",
        ));
    }
    if key.len() > MAX_KEY_BYTES {
        return Err(StorageError::KeyTooLong);
    }
    if key.contains('\0') {
        return Err(StorageError::invalid_argument(
            "object key must not contain NUL characters",
        ));
    }
    Ok(())
}

pub fn validate_attributes(attrs: &ObjectAttributes) -> Result<()> {
    if attrs.user_metadata_size() > MAX_USER_METADATA_BYTES {
        return Err(StorageError::MetadataTooLarge);
    }
    Ok(())
}

pub fn validate_tags(tags: &[Tag]) -> Result<()> {
    if tags.len() > MAX_TAGS {
        return Err(StorageError::InvalidTag(
            "object tags cannot be greater than 10".into(),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for tag in tags {
        if tag.key.is_empty() || tag.key.chars().count() > MAX_TAG_KEY_CHARS {
            return Err(StorageError::InvalidTag(
                "the tag key must be between 1 and 128 characters".into(),
            ));
        }
        if tag.value.chars().count() > MAX_TAG_VALUE_CHARS {
            return Err(StorageError::InvalidTag(
                "the tag value must be at most 256 characters".into(),
            ));
        }
        if !seen.insert(tag.key.as_str()) {
            return Err(StorageError::InvalidTag(
                "cannot provide multiple tags with the same key".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_bucket_names() {
        for name in ["abc", "my-bucket", "my.bucket.2026", "a1b"] {
            validate_bucket_name(name).unwrap();
        }
    }

    #[test]
    fn rejects_invalid_bucket_names() {
        for name in [
            "ab",
            "-abc",
            "abc-",
            "ABC",
            "a..b",
            "192.168.1.1",
            "xn--abc",
            "under_score",
            "jtp",
            &"a".repeat(64),
        ] {
            assert!(
                validate_bucket_name(name).is_err(),
                "{name} should be rejected"
            );
        }
    }

    #[test]
    fn object_keys() {
        validate_object_key("a/b/../../c").unwrap();
        validate_object_key("ключ/файл.txt").unwrap();
        assert!(validate_object_key("").is_err());
        assert!(matches!(
            validate_object_key(&"k".repeat(1025)),
            Err(StorageError::KeyTooLong)
        ));
    }
}
