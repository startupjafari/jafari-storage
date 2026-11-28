//! HTTP header ⇄ domain conversions.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use http::response::Builder;
use http::{HeaderMap, HeaderValue};
use percent_encoding::percent_decode_str;
use storage_core::object::{ByteRange, RangeRequest, ReadConditions};
use storage_core::ports::WritePrecondition;
use storage_core::types::{Bucket, ObjectAttributes, ObjectVersion, Tag};

use crate::error::S3Error;
use crate::request::Query;
use crate::xml::{http_date, quoted_etag};

/// Request headers that would make us promise something we do not do yet.
/// Refusing them is safer than silently ignoring them.
const UNSUPPORTED_WRITE_HEADERS: &[(&str, &str)] = &[
    ("x-amz-server-side-encryption", "server-side encryption"),
    ("x-amz-server-side-encryption-customer-algorithm", "SSE-C"),
    (
        "x-amz-copy-source-server-side-encryption-customer-algorithm",
        "SSE-C",
    ),
    ("x-amz-object-lock-mode", "object lock"),
    ("x-amz-object-lock-retain-until-date", "object lock"),
    ("x-amz-object-lock-legal-hold", "legal hold"),
    ("x-amz-website-redirect-location", "website redirects"),
];

pub fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn header_lossy(value: &HeaderValue) -> String {
    String::from_utf8_lossy(value.as_bytes()).into_owned()
}

pub fn reject_unsupported_write_headers(headers: &HeaderMap) -> Result<(), S3Error> {
    for (name, feature) in UNSUPPORTED_WRITE_HEADERS {
        if headers.contains_key(*name) {
            return Err(S3Error::not_implemented(feature));
        }
    }
    Ok(())
}

/// Validate a Jafari Intent name (`x-jafari-intent`).
fn validate_intent(intent: &str) -> Result<(), S3Error> {
    let valid = (1..=64).contains(&intent.len())
        && intent
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(S3Error::invalid_argument(
            "x-jafari-intent must be 1-64 characters of [a-z0-9-]",
        ))
    }
}

/// `x-amz-storage-class`, when it names a storage class Jafari knows
/// (whether this node accepts it is the core's decision).
pub fn storage_class(headers: &HeaderMap) -> Result<Option<String>, S3Error> {
    match header_str(headers, "x-amz-storage-class") {
        Some(class) if storage_core::storage_class::is_known(class) => Ok(Some(class.to_owned())),
        Some(_) => Err(S3Error::new(
            http::StatusCode::BAD_REQUEST,
            "InvalidStorageClass",
            "The storage class you specified is not valid",
        )),
        None => Ok(None),
    }
}

/// Collect the attributes persisted with an object from request headers.
pub fn object_attributes(headers: &HeaderMap) -> Result<ObjectAttributes, S3Error> {
    let mut user_metadata = BTreeMap::new();
    for (name, value) in headers {
        if let Some(meta) = name.as_str().strip_prefix("x-amz-meta-") {
            user_metadata.insert(meta.to_owned(), header_lossy(value));
        }
    }
    let content_encoding = header_str(headers, "content-encoding").and_then(|raw| {
        // `aws-chunked` is a transfer detail, not part of the object.
        let kept: Vec<&str> = raw
            .split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("aws-chunked"))
            .collect();
        (!kept.is_empty()).then(|| kept.join(", "))
    });
    let storage_class = storage_class(headers)?;
    let intent = header_str(headers, "x-jafari-intent").map(str::to_owned);
    if let Some(intent) = &intent {
        validate_intent(intent)?;
    }
    let get = |name: &str| headers.get(name).map(header_lossy);
    Ok(ObjectAttributes {
        content_type: get("content-type"),
        content_encoding,
        content_disposition: get("content-disposition"),
        content_language: get("content-language"),
        cache_control: get("cache-control"),
        expires: get("expires"),
        user_metadata,
        storage_class,
        intent,
    })
}

/// `x-amz-optional-object-attributes` of the listings: whether
/// `RestoreStatus` (the only optional attribute S3 defines) is asked for.
pub fn wants_restore_status(headers: &HeaderMap) -> Result<bool, S3Error> {
    let mut wanted = false;
    for value in headers.get_all("x-amz-optional-object-attributes") {
        let value = value
            .to_str()
            .map_err(|_| S3Error::invalid_argument("Invalid optional object attribute"))?;
        for attribute in value.split(',').map(str::trim).filter(|a| !a.is_empty()) {
            if attribute != "RestoreStatus" {
                return Err(S3Error::invalid_argument(format!(
                    "Invalid optional object attribute: {attribute}"
                )));
            }
            wanted = true;
        }
    }
    Ok(wanted)
}

/// Parse `x-amz-tagging` (URL query encoded `k1=v1&k2=v2`).
pub fn tagging_header(headers: &HeaderMap) -> Result<Vec<Tag>, S3Error> {
    let Some(raw) = header_str(headers, "x-amz-tagging") else {
        return Ok(Vec::new());
    };
    let decode = |s: &str| {
        percent_decode_str(&s.replace('+', " "))
            .decode_utf8()
            .map(|v| v.into_owned())
            .map_err(|_| S3Error::invalid_argument("invalid x-amz-tagging header"))
    };
    raw.split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            Ok(Tag {
                key: decode(k)?,
                value: decode(v)?,
            })
        })
        .collect()
}

fn etag_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn date_header(headers: &HeaderMap, name: &str) -> Option<DateTime<Utc>> {
    header_str(headers, name)
        .and_then(|raw| httpdate::parse_http_date(raw).ok())
        .map(DateTime::<Utc>::from)
}

fn conditions_with_prefix(headers: &HeaderMap, prefix: &str) -> ReadConditions {
    ReadConditions {
        if_match: header_str(headers, &format!("{prefix}if-match")).map(etag_list),
        if_none_match: header_str(headers, &format!("{prefix}if-none-match")).map(etag_list),
        if_modified_since: date_header(headers, &format!("{prefix}if-modified-since")),
        if_unmodified_since: date_header(headers, &format!("{prefix}if-unmodified-since")),
    }
}

pub fn read_conditions(headers: &HeaderMap) -> ReadConditions {
    conditions_with_prefix(headers, "")
}

pub fn copy_source_conditions(headers: &HeaderMap) -> ReadConditions {
    conditions_with_prefix(headers, "x-amz-copy-source-")
}

/// `If-None-Match` (`*` or ETags) and `If-Match` on writes (conditional
/// writes).
pub fn write_precondition(headers: &HeaderMap) -> Result<WritePrecondition, S3Error> {
    let (if_none_match_any, if_none_match) = match header_str(headers, "if-none-match") {
        None => (false, None),
        Some(v) if v.trim() == "*" => (true, None),
        Some(v) => (false, Some(etag_list(v))),
    };
    Ok(WritePrecondition {
        if_match: header_str(headers, "if-match").map(etag_list),
        if_none_match_any,
        if_none_match,
    })
}

/// Multipart composites (`<digest>-<parts>`) are `COMPOSITE`, everything
/// else covers the whole object.
pub fn checksum_type(checksum: &storage_core::types::ObjectChecksum) -> &'static str {
    if checksum.value.contains('-') {
        "COMPOSITE"
    } else {
        "FULL_OBJECT"
    }
}

pub fn range(headers: &HeaderMap) -> Option<RangeRequest> {
    header_str(headers, "range").and_then(RangeRequest::parse)
}

/// `x-amz-copy-source-range: bytes=first-last` (UploadPartCopy). Unlike
/// `Range`, S3 accepts only this one absolute form and refuses anything
/// else instead of ignoring it.
pub fn copy_source_range(headers: &HeaderMap) -> Result<Option<ByteRange>, S3Error> {
    let Some(raw) = headers.get("x-amz-copy-source-range") else {
        return Ok(None);
    };
    let invalid = || {
        S3Error::invalid_argument(
            "The x-amz-copy-source-range value must be of the form bytes=first-last where \
             first and last are the zero-based offsets of the first and last bytes to copy",
        )
    };
    let spec = raw
        .to_str()
        .ok()
        .and_then(|v| v.trim().strip_prefix("bytes="))
        .ok_or_else(invalid)?;
    let (first, last) = spec.split_once('-').ok_or_else(invalid)?;
    let number = |v: &str| {
        (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.parse::<u64>().ok())
            .flatten()
    };
    match (number(first), number(last)) {
        (Some(start), Some(end)) if start <= end => Ok(Some(ByteRange { start, end })),
        _ => Err(invalid()),
    }
}

pub fn version_id(query: &Query) -> Option<String> {
    query.get("versionId").map(str::to_owned)
}

fn set(builder: Builder, name: &str, value: &str) -> Builder {
    match HeaderValue::from_bytes(value.as_bytes()) {
        Ok(value) => builder.header(name, value),
        Err(_) => builder,
    }
}

/// Response headers describing an object version (GET/HEAD).
pub fn object_headers(
    mut builder: Builder,
    bucket: &Bucket,
    version: &ObjectVersion,
    query: &Query,
    checksum_mode: bool,
    full_object: bool,
) -> Builder {
    let attrs = &version.attributes;
    let pick = |param: &str, stored: &Option<String>| {
        query
            .get(param)
            .map(str::to_owned)
            .or_else(|| stored.clone())
    };
    let content_type = pick("response-content-type", &attrs.content_type)
        .unwrap_or_else(|| "binary/octet-stream".to_owned());
    builder = set(builder, "content-type", &content_type);
    for (header, param, stored) in [
        (
            "content-encoding",
            "response-content-encoding",
            &attrs.content_encoding,
        ),
        (
            "content-disposition",
            "response-content-disposition",
            &attrs.content_disposition,
        ),
        (
            "content-language",
            "response-content-language",
            &attrs.content_language,
        ),
        (
            "cache-control",
            "response-cache-control",
            &attrs.cache_control,
        ),
        ("expires", "response-expires", &attrs.expires),
    ] {
        if let Some(value) = pick(param, stored) {
            builder = set(builder, header, &value);
        }
    }
    builder = builder
        .header("etag", quoted_etag(&version.etag))
        .header("last-modified", http_date(version.last_modified))
        .header("accept-ranges", "bytes");
    if bucket.versioning.exposes_version_ids() {
        builder = set(builder, "x-amz-version-id", &version.version_id);
    }
    for (key, value) in &attrs.user_metadata {
        builder = set(builder, &format!("x-amz-meta-{key}"), value);
    }
    if attrs.storage_class() != ObjectAttributes::DEFAULT_STORAGE_CLASS {
        builder = set(builder, "x-amz-storage-class", attrs.storage_class());
    }
    if let Some(intent) = &attrs.intent {
        builder = set(builder, "x-jafari-intent", intent);
    }
    if !version.tags.is_empty() {
        builder = builder.header("x-amz-tagging-count", version.tags.len().to_string());
    }
    if checksum_mode
        && full_object
        && let Some(checksum) = &version.checksum
    {
        builder = set(builder, checksum.algorithm.header_name(), &checksum.value);
        builder = builder.header("x-amz-checksum-type", checksum_type(checksum));
    }
    builder
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_object_attributes() {
        let mut headers = HeaderMap::new();
        assert!(!wants_restore_status(&headers).unwrap());
        headers.insert(
            "x-amz-optional-object-attributes",
            HeaderValue::from_static("RestoreStatus"),
        );
        assert!(wants_restore_status(&headers).unwrap());
        headers.insert(
            "x-amz-optional-object-attributes",
            HeaderValue::from_static("RestoreStatus, Owner"),
        );
        assert_eq!(
            wants_restore_status(&headers).unwrap_err().code,
            "InvalidArgument"
        );
    }

    #[test]
    fn parses_copy_source_ranges_strictly() {
        let parse = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("x-amz-copy-source-range", value.parse().unwrap());
            copy_source_range(&headers)
        };
        assert_eq!(copy_source_range(&HeaderMap::new()).unwrap(), None);
        assert_eq!(
            parse("bytes=0-9").unwrap(),
            Some(ByteRange { start: 0, end: 9 })
        );
        assert_eq!(
            parse("bytes=5-5").unwrap(),
            Some(ByteRange { start: 5, end: 5 })
        );
        // The forms Ceph s3-tests expects to be refused with InvalidArgument.
        for bad in [
            "0-2",
            "bytes=0",
            "bytes=hello-world",
            "bytes=0-bar",
            "bytes=hello-",
            "bytes=0-2,3-5",
            "bytes=-5",
            "bytes=5-",
            "bytes=9-1",
            "bytes=+1-2",
            "bytes=0-99999999999999999999999",
        ] {
            let err = parse(bad).unwrap_err();
            assert_eq!(err.code, "InvalidArgument", "{bad}");
        }
    }

    #[test]
    fn strips_aws_chunked_encoding() {
        let mut headers = HeaderMap::new();
        headers.insert("content-encoding", "aws-chunked,gzip".parse().unwrap());
        headers.insert("x-amz-meta-Author", "Jafari".parse().unwrap());
        let attrs = object_attributes(&headers).unwrap();
        assert_eq!(attrs.content_encoding.as_deref(), Some("gzip"));
        assert_eq!(
            attrs.user_metadata.get("author").map(String::as_str),
            Some("Jafari")
        );
        headers.insert("content-encoding", "aws-chunked".parse().unwrap());
        assert_eq!(object_attributes(&headers).unwrap().content_encoding, None);
    }

    #[test]
    fn parses_tagging_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-amz-tagging",
            "project=student%20hub&tier=hot".parse().unwrap(),
        );
        let tags = tagging_header(&headers).unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].value, "student hub");
    }

    #[test]
    fn rejects_bad_intent_and_storage_class() {
        let mut headers = HeaderMap::new();
        headers.insert("x-jafari-intent", "Social Feed".parse().unwrap());
        assert!(object_attributes(&headers).is_err());
        let mut headers = HeaderMap::new();
        headers.insert("x-amz-storage-class", "COLD".parse().unwrap());
        assert!(object_attributes(&headers).is_err());
    }
}
