//! Conditional request evaluation (RFC 9110 §13 with S3 semantics) and range
//! resolution.

use chrono::{DateTime, Utc};

use crate::errors::{Result, StorageError};

#[derive(Debug, Clone, Default)]
pub struct ReadConditions {
    pub if_match: Option<Vec<String>>,
    pub if_none_match: Option<Vec<String>>,
    pub if_modified_since: Option<DateTime<Utc>>,
    pub if_unmodified_since: Option<DateTime<Utc>>,
}

impl ReadConditions {
    pub fn is_empty(&self) -> bool {
        self.if_match.is_none()
            && self.if_none_match.is_none()
            && self.if_modified_since.is_none()
            && self.if_unmodified_since.is_none()
    }

    /// Evaluate against an existing representation.
    ///
    /// * `If-Match` failure → 412; when present, `If-Unmodified-Since` is ignored.
    /// * `If-None-Match` match → 304; when present, `If-Modified-Since` is ignored.
    pub fn evaluate(&self, etag: &str, last_modified: DateTime<Utc>) -> Result<()> {
        // HTTP dates have second precision.
        let modified = last_modified.timestamp();
        match &self.if_match {
            Some(tags) if !etag_matches(tags, etag) => {
                return Err(StorageError::PreconditionFailed);
            }
            Some(_) => {}
            None => {
                if let Some(since) = self.if_unmodified_since
                    && modified > since.timestamp()
                {
                    return Err(StorageError::PreconditionFailed);
                }
            }
        }
        let not_modified = || StorageError::NotModified {
            etag: etag.to_owned(),
            last_modified,
        };
        match &self.if_none_match {
            Some(tags) if etag_matches(tags, etag) => return Err(not_modified()),
            Some(_) => {}
            None => {
                if let Some(since) = self.if_modified_since
                    && modified <= since.timestamp()
                {
                    return Err(not_modified());
                }
            }
        }
        Ok(())
    }
}

/// Strip quotes and weak-validator prefixes from an entity tag.
pub fn normalize_etag(raw: &str) -> &str {
    let raw = raw.trim();
    let raw = raw.strip_prefix("W/").unwrap_or(raw);
    raw.trim_matches('"')
}

pub fn etag_matches(candidates: &[String], etag: &str) -> bool {
    candidates
        .iter()
        .any(|candidate| candidate.trim() == "*" || normalize_etag(candidate) == etag)
}

/// A `Range: bytes=…` request before it is resolved against an object size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeRequest {
    /// `bytes=first-last` (inclusive).
    Bounded { first: u64, last: u64 },
    /// `bytes=first-`
    From { first: u64 },
    /// `bytes=-length`
    Suffix { length: u64 },
}

/// A resolved, satisfiable byte range: `[start, end]` inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

impl ByteRange {
    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        false
    }
}

impl RangeRequest {
    /// Parse a single-range `bytes=` header value. Returns `None` for syntax S3
    /// ignores (multiple ranges, other units, malformed values) — the full
    /// object is then served, mirroring S3 behaviour.
    pub fn parse(header: &str) -> Option<Self> {
        let spec = header.trim().strip_prefix("bytes=")?.trim();
        if spec.contains(',') {
            return None;
        }
        let (first, last) = spec.split_once('-')?;
        let (first, last) = (first.trim(), last.trim());
        match (first.is_empty(), last.is_empty()) {
            (true, false) => Some(Self::Suffix {
                length: last.parse().ok()?,
            }),
            (false, true) => Some(Self::From {
                first: first.parse().ok()?,
            }),
            (false, false) => {
                let (first, last) = (first.parse().ok()?, last.parse().ok()?);
                (first <= last).then_some(Self::Bounded { first, last })
            }
            (true, true) => None,
        }
    }

    pub fn resolve(self, size: u64) -> Result<ByteRange> {
        let invalid = || StorageError::InvalidRange { object_size: size };
        if size == 0 {
            return Err(invalid());
        }
        let range = match self {
            Self::Bounded { first, last } => {
                if first >= size {
                    return Err(invalid());
                }
                ByteRange {
                    start: first,
                    end: last.min(size - 1),
                }
            }
            Self::From { first } => {
                if first >= size {
                    return Err(invalid());
                }
                ByteRange {
                    start: first,
                    end: size - 1,
                }
            }
            Self::Suffix { length } => {
                if length == 0 {
                    return Err(invalid());
                }
                ByteRange {
                    start: size.saturating_sub(length),
                    end: size - 1,
                }
            }
        };
        Ok(range)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parses_ranges() {
        assert_eq!(
            RangeRequest::parse("bytes=0-9"),
            Some(RangeRequest::Bounded { first: 0, last: 9 })
        );
        assert_eq!(
            RangeRequest::parse("bytes=5-"),
            Some(RangeRequest::From { first: 5 })
        );
        assert_eq!(
            RangeRequest::parse("bytes=-3"),
            Some(RangeRequest::Suffix { length: 3 })
        );
        assert_eq!(RangeRequest::parse("bytes=0-1,4-5"), None);
        assert_eq!(RangeRequest::parse("items=0-1"), None);
        assert_eq!(RangeRequest::parse("bytes=9-0"), None);
    }

    #[test]
    fn resolves_ranges() {
        let r = RangeRequest::Bounded {
            first: 2,
            last: 100,
        }
        .resolve(10)
        .unwrap();
        assert_eq!((r.start, r.end, r.len()), (2, 9, 8));
        let r = RangeRequest::Suffix { length: 20 }.resolve(10).unwrap();
        assert_eq!((r.start, r.end), (0, 9));
        assert!(RangeRequest::From { first: 10 }.resolve(10).is_err());
        assert!(RangeRequest::From { first: 0 }.resolve(0).is_err());
    }

    #[test]
    fn conditional_semantics() {
        let lm = Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap();
        let etag = "abc";
        let cond = ReadConditions {
            if_match: Some(vec!["\"abc\"".into()]),
            if_unmodified_since: Some(lm - chrono::Duration::days(1)),
            ..Default::default()
        };
        // If-Match true wins over If-Unmodified-Since false (S3 rule).
        cond.evaluate(etag, lm).unwrap();

        let cond = ReadConditions {
            if_none_match: Some(vec!["\"abc\"".into()]),
            ..Default::default()
        };
        assert!(matches!(
            cond.evaluate(etag, lm),
            Err(StorageError::NotModified { .. })
        ));

        let cond = ReadConditions {
            if_modified_since: Some(lm),
            ..Default::default()
        };
        assert!(matches!(
            cond.evaluate(etag, lm),
            Err(StorageError::NotModified { .. })
        ));

        let cond = ReadConditions {
            if_match: Some(vec!["\"zzz\"".into()]),
            ..Default::default()
        };
        assert!(matches!(
            cond.evaluate(etag, lm),
            Err(StorageError::PreconditionFailed)
        ));
    }
}
