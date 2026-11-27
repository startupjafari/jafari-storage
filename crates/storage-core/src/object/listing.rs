//! Listing with prefixes, delimiters and cursor pagination.
//!
//! Backends only provide ordered range scans (`scan_objects`,
//! `scan_versions`); the grouping into common prefixes lives here so every
//! backend behaves identically. Groups are skipped with a single seek to the
//! group's successor key, so a "directory" with a million keys costs one
//! extra query, not a million rows.

use crate::errors::Result;
use crate::ports::{KeyStart, VersionStart};
use crate::service::StorageCore;
use crate::types::{Bucket, ObjectSummary, RequestContext, VersionSummary};

pub const MAX_LIST_KEYS: u32 = 1000;

/// Smallest string that sorts after every string starting with `prefix`
/// (in code-point order, which equals UTF-8 byte order). `None` when no such
/// string exists or the prefix is empty.
pub fn prefix_successor(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next = last as u32 + 1;
        if (0xD800..=0xDFFF).contains(&next) {
            next = 0xE000;
        }
        if let Some(next) = char::from_u32(next) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// The common prefix `key` rolls up into, if any.
pub fn common_prefix<'k>(key: &'k str, prefix: &str, delimiter: Option<&str>) -> Option<&'k str> {
    let delimiter = delimiter.filter(|d| !d.is_empty())?;
    let rest = key.strip_prefix(prefix)?;
    let idx = rest.find(delimiter)?;
    Some(&key[..prefix.len() + idx + delimiter.len()])
}

/// Where to resume a listing after `marker` (exclusive), skipping the whole
/// group when the marker is itself a common prefix.
fn resume_after(marker: &str, prefix: &str, delimiter: Option<&str>) -> KeyStart {
    if marker < prefix {
        return KeyStart {
            key: prefix.to_owned(),
            inclusive: true,
        };
    }
    if common_prefix(marker, prefix, delimiter) == Some(marker)
        && let Some(next) = prefix_successor(marker)
    {
        return KeyStart {
            key: next,
            inclusive: true,
        };
    }
    KeyStart {
        key: marker.to_owned(),
        inclusive: false,
    }
}

#[derive(Debug, Clone, Default)]
pub struct ListObjectsQuery {
    pub prefix: String,
    pub delimiter: Option<String>,
    /// Exclusive start key (`marker` in V1, `start-after` in V2).
    pub start_after: Option<String>,
    /// Opaque cursor from a previous page (takes precedence over `start_after`).
    pub cursor: Option<KeyStart>,
    pub max_keys: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ListObjectsPage {
    pub objects: Vec<ObjectSummary>,
    pub common_prefixes: Vec<String>,
    pub is_truncated: bool,
    /// Cursor for the next page when truncated.
    pub next_cursor: Option<KeyStart>,
    /// Last key or prefix returned (V1 `NextMarker`).
    pub last_returned: Option<String>,
}

impl ListObjectsPage {
    fn len(&self) -> usize {
        self.objects.len() + self.common_prefixes.len()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ListVersionsQuery {
    pub prefix: String,
    pub delimiter: Option<String>,
    pub key_marker: Option<String>,
    pub version_id_marker: Option<String>,
    pub max_keys: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ListVersionsPage {
    pub versions: Vec<VersionSummary>,
    pub common_prefixes: Vec<String>,
    pub is_truncated: bool,
    pub next_key_marker: Option<String>,
    pub next_version_id_marker: Option<String>,
}

impl ListVersionsPage {
    fn len(&self) -> usize {
        self.versions.len() + self.common_prefixes.len()
    }
}

impl StorageCore {
    pub async fn list_objects(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        query: ListObjectsQuery,
    ) -> Result<(Bucket, ListObjectsPage)> {
        no_nul([
            Some(&query.prefix),
            query.delimiter.as_ref(),
            query.start_after.as_ref(),
            query.cursor.as_ref().map(|c| &c.key),
        ])?;
        let bucket = self.bucket_for(ctx, bucket).await?;
        let max_keys = query.max_keys.min(MAX_LIST_KEYS) as usize;
        let prefix = query.prefix.as_str();
        let delimiter = query.delimiter.as_deref().filter(|d| !d.is_empty());
        let end = prefix_successor(prefix);
        let mut cursor = match (&query.cursor, &query.start_after) {
            (Some(cursor), _) => cursor.clone(),
            (None, Some(after)) => resume_after(after, prefix, delimiter),
            (None, None) => KeyStart {
                key: prefix.to_owned(),
                inclusive: true,
            },
        };
        let mut page = ListObjectsPage::default();
        if max_keys == 0 {
            return Ok((bucket, page));
        }
        let batch_size = (max_keys + 1).min(MAX_LIST_KEYS as usize) as u32;

        'scan: loop {
            let batch = self
                .meta
                .scan_objects(&bucket.id, &cursor, end.as_deref(), batch_size)
                .await?;
            let exhausted = batch.len() < batch_size as usize;
            let mut open_group: Option<String> = None;
            for object in batch {
                if !object.key.starts_with(prefix) {
                    break 'scan;
                }
                if let Some(group) = &open_group
                    && object.key.starts_with(group.as_str())
                {
                    continue;
                }
                if page.len() >= max_keys {
                    page.is_truncated = true;
                    break 'scan;
                }
                if let Some(group) = common_prefix(&object.key, prefix, delimiter) {
                    let group = group.to_owned();
                    match prefix_successor(&group) {
                        Some(next) => {
                            cursor = KeyStart {
                                key: next,
                                inclusive: true,
                            }
                        }
                        None => {
                            page.last_returned = Some(group.clone());
                            page.common_prefixes.push(group);
                            break 'scan;
                        }
                    }
                    page.last_returned = Some(group.clone());
                    page.common_prefixes.push(group.clone());
                    open_group = Some(group);
                } else {
                    cursor = KeyStart {
                        key: object.key.clone(),
                        inclusive: false,
                    };
                    page.last_returned = Some(object.key.clone());
                    page.objects.push(object);
                }
            }
            if exhausted {
                break;
            }
        }
        if page.is_truncated {
            page.next_cursor = Some(cursor);
        }
        Ok((bucket, page))
    }

    pub async fn list_object_versions(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        query: ListVersionsQuery,
    ) -> Result<(Bucket, ListVersionsPage)> {
        no_nul([
            Some(&query.prefix),
            query.delimiter.as_ref(),
            query.key_marker.as_ref(),
            query.version_id_marker.as_ref(),
        ])?;
        let bucket = self.bucket_for(ctx, bucket).await?;
        let max_keys = query.max_keys.min(MAX_LIST_KEYS) as usize;
        let prefix = query.prefix.as_str();
        let delimiter = query.delimiter.as_deref().filter(|d| !d.is_empty());
        let end = prefix_successor(prefix);

        let mut cursor = match &query.key_marker {
            None => VersionStart {
                key: prefix.to_owned(),
                after_seq: None,
                inclusive_key: true,
            },
            Some(key_marker) => {
                let after_seq = match &query.version_id_marker {
                    Some(version_id) => self
                        .meta
                        .get_version(&bucket.id, key_marker, Some(version_id))
                        .await?
                        .map(|v| v.seq),
                    None => None,
                };
                match after_seq {
                    Some(seq) => VersionStart {
                        key: key_marker.clone(),
                        after_seq: Some(seq),
                        inclusive_key: true,
                    },
                    None => {
                        let start = resume_after(key_marker, prefix, delimiter);
                        VersionStart {
                            key: start.key,
                            after_seq: None,
                            inclusive_key: start.inclusive,
                        }
                    }
                }
            }
        };

        let mut page = ListVersionsPage::default();
        if max_keys == 0 {
            return Ok((bucket, page));
        }
        let batch_size = (max_keys + 1).min(MAX_LIST_KEYS as usize) as u32;

        'scan: loop {
            let batch = self
                .meta
                .scan_versions(&bucket.id, &cursor, end.as_deref(), batch_size)
                .await?;
            let exhausted = batch.len() < batch_size as usize;
            let mut open_group: Option<String> = None;
            for version in batch {
                if !version.key.starts_with(prefix) {
                    break 'scan;
                }
                if let Some(group) = &open_group
                    && version.key.starts_with(group.as_str())
                {
                    continue;
                }
                if page.len() >= max_keys {
                    page.is_truncated = true;
                    break 'scan;
                }
                if let Some(group) = common_prefix(&version.key, prefix, delimiter) {
                    let group = group.to_owned();
                    page.next_key_marker = Some(group.clone());
                    page.next_version_id_marker = None;
                    match prefix_successor(&group) {
                        Some(next) => {
                            cursor = VersionStart {
                                key: next,
                                after_seq: None,
                                inclusive_key: true,
                            }
                        }
                        None => {
                            page.common_prefixes.push(group);
                            break 'scan;
                        }
                    }
                    page.common_prefixes.push(group.clone());
                    open_group = Some(group);
                } else {
                    cursor = VersionStart {
                        key: version.key.clone(),
                        after_seq: Some(version.seq),
                        inclusive_key: true,
                    };
                    page.next_key_marker = Some(version.key.clone());
                    page.next_version_id_marker = Some(version.version_id.clone());
                    page.versions.push(version);
                }
            }
            if exhausted {
                break;
            }
        }
        if !page.is_truncated {
            page.next_key_marker = None;
            page.next_version_id_marker = None;
        }
        Ok((bucket, page))
    }
}

/// Keys never contain NUL (they are refused on write), so listing
/// parameters with one cannot match anything; refuse them consistently on
/// every metadata backend.
pub(crate) fn no_nul<'a>(values: impl IntoIterator<Item = Option<&'a String>>) -> Result<()> {
    if values.into_iter().flatten().any(|v| v.contains('\0')) {
        return Err(crate::errors::StorageError::invalid_argument(
            "listing parameters must not contain NUL characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successor_skips_whole_prefix_group() {
        assert_eq!(prefix_successor("photos/").as_deref(), Some("photos0"));
        assert_eq!(prefix_successor("a").as_deref(), Some("b"));
        assert_eq!(prefix_successor(""), None);
        assert_eq!(prefix_successor("\u{D7FF}").as_deref(), Some("\u{E000}"));
        assert_eq!(prefix_successor("a\u{10FFFF}").as_deref(), Some("b"));
        // Every key with the prefix sorts strictly before the successor.
        let next = prefix_successor("ключ/").unwrap();
        assert!("ключ/zzz\u{10FFFF}" < next.as_str());
    }

    #[test]
    fn computes_common_prefixes() {
        assert_eq!(common_prefix("a/b/c", "", Some("/")), Some("a/"));
        assert_eq!(common_prefix("a/b/c", "a/", Some("/")), Some("a/b/"));
        assert_eq!(common_prefix("a/b", "a/", Some("/")), None);
        assert_eq!(common_prefix("a/b", "a/", None), None);
        assert_eq!(common_prefix("x--y--z", "", Some("--")), Some("x--"));
    }

    #[test]
    fn markers_that_are_groups_skip_the_group() {
        let start = resume_after("photos/", "", Some("/"));
        assert_eq!(start.key, "photos0");
        assert!(start.inclusive);
        let start = resume_after("photos/a.jpg", "photos/", Some("/"));
        assert_eq!(start.key, "photos/a.jpg");
        assert!(!start.inclusive);
        let start = resume_after("a", "b/", Some("/"));
        assert_eq!(start.key, "b/");
        assert!(start.inclusive);
    }
}
