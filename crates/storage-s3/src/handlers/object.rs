//! Object operations.

use axum::body::Body;
use axum::response::Response;
use futures::StreamExt;
use http::StatusCode;
use percent_encoding::percent_decode_str;
use storage_auth::S3Action;
use storage_core::governor::TransferClass;
use storage_core::object::{
    CopyObjectInput, GetObjectInput, MetadataDirective, PutObjectInput, TaggingDirective,
};
use storage_core::restore::{RestoreObjectInput, RestoreOutcome, RestoreState};
use storage_core::types::Tag;

use super::{Call, empty_response, xml_response};
use crate::access;
use crate::auth::{prepare_payload, read_small_body};
use crate::error::S3Error;
use crate::headers::{
    self, copy_source_conditions, header_str, object_attributes, read_conditions,
    reject_unsupported_write_headers, tagging_header, version_id, write_precondition,
};
use crate::xml::{self, Delete, Tagging, XmlWriter, iso8601, quoted_etag};

const MAX_DELETE_OBJECTS: usize = 1000;

fn missing_length() -> S3Error {
    S3Error::new(
        StatusCode::LENGTH_REQUIRED,
        "MissingContentLength",
        "You must provide the Content-Length HTTP header.",
    )
}

pub async fn put_object(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let headers = call.ctx.headers();
    reject_unsupported_write_headers(headers)?;
    let attributes = object_attributes(headers)?;
    let tags = tagging_header(headers)?;
    let precondition = write_precondition(headers)?;
    let payload = prepare_payload(body, headers, call.auth)?;
    if payload.length.is_none() {
        return Err(missing_length());
    }
    let _permit = call.ctx.state.governor.admit(TransferClass::Upload).await?;
    let output = call
        .ctx
        .core()
        .put_object(
            call.rc,
            PutObjectInput {
                bucket: call.ctx.target.bucket().to_owned(),
                key: call.ctx.target.key().to_owned(),
                body: payload.stream,
                content_length: payload.length,
                attributes,
                tags,
                integrity: payload.integrity,
                precondition,
            },
        )
        .await?;
    metrics::counter!("jafari_bytes_received_total").increment(output.size);
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header("etag", quoted_etag(&output.etag));
    if let Some(version) = &output.version_id {
        response = response.header("x-amz-version-id", version);
    }
    if let Some(checksum) = &output.checksum {
        response = response
            .header(checksum.algorithm.header_name(), &checksum.value)
            .header(
                "x-amz-checksum-type",
                crate::headers::checksum_type(checksum),
            );
    }
    Ok(response.body(Body::empty()).expect("valid response"))
}

/// GET and HEAD share everything but the body.
pub async fn get_object(call: Call<'_>, head: bool) -> Result<Response, S3Error> {
    let query = call.ctx.query();
    let headers = call.ctx.headers();
    if query.has("partNumber") {
        return Err(S3Error::not_implemented("GetObject with partNumber"));
    }
    let input = GetObjectInput {
        bucket: call.ctx.target.bucket().to_owned(),
        key: call.ctx.target.key().to_owned(),
        version_id: version_id(query),
        range: headers::range(headers),
        conditions: read_conditions(headers),
    };
    let checksum_mode = header_str(headers, "x-amz-checksum-mode")
        .is_some_and(|m| m.eq_ignore_ascii_case("ENABLED"));
    let core = call.ctx.core();

    let (head_out, body) = if head {
        (core.head_object(call.rc, &input).await?, None)
    } else {
        let permit = call
            .ctx
            .state
            .governor
            .admit(TransferClass::Download)
            .await?;
        let out = core.get_object(call.rc, input).await?;
        let counted = out.content_length;
        // The permit travels with the body: capacity is released only when
        // the last byte has been sent or the client went away.
        let stream = out.body.map(move |chunk| {
            let _hold = &permit;
            chunk
        });
        metrics::counter!("jafari_bytes_sent_total").increment(counted);
        (
            storage_core::object::HeadObjectOutput {
                bucket: out.bucket,
                version: out.version,
                range: out.range,
                content_length: out.content_length,
                restore: out.restore,
            },
            Some(Body::from_stream(stream)),
        )
    };

    let status = if head_out.range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut builder = headers::object_headers(
        Response::builder().status(status),
        &head_out.bucket,
        &head_out.version,
        query,
        checksum_mode,
        head_out.range.is_none(),
    )
    .header(http::header::CONTENT_LENGTH, head_out.content_length);
    if let Some(range) = head_out.range {
        builder = builder.header(
            http::header::CONTENT_RANGE,
            format!(
                "bytes {}-{}/{}",
                range.start, range.end, head_out.version.size
            ),
        );
    }
    if let Some(restore) = &head_out.restore {
        builder = builder.header("x-amz-restore", restore_header(restore));
    }
    Ok(builder
        .body(body.unwrap_or_else(Body::empty))
        .expect("valid response"))
}

/// `x-amz-restore`: `ongoing-request="true"`, or `ongoing-request="false",
/// expiry-date="<HTTP date>"` once restored.
fn restore_header(restore: &RestoreState) -> String {
    match restore.expires_at.filter(|_| !restore.ongoing) {
        Some(expiry) => format!(
            "ongoing-request=\"false\", expiry-date=\"{}\"",
            xml::http_date(expiry)
        ),
        None => "ongoing-request=\"true\"".to_owned(),
    }
}

/// `RestoreObject`: 202 for a new restore, 200 when the version is
/// already restored (its expiry is extended).
pub async fn restore_object(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let payload = prepare_payload(body, call.ctx.headers(), call.auth)?;
    let body = read_small_body(payload, call.ctx.state.config.max_xml_body).await?;
    let request = xml::parse::<xml::RestoreRequestXml>(&body)?.into_request()?;
    let outcome = call
        .ctx
        .core()
        .restore_object(
            call.rc,
            RestoreObjectInput {
                bucket: call.ctx.target.bucket().to_owned(),
                key: call.ctx.target.key().to_owned(),
                version_id: version_id(call.ctx.query()),
                request,
            },
        )
        .await?;
    Ok(empty_response(match outcome {
        RestoreOutcome::Accepted => StatusCode::ACCEPTED,
        RestoreOutcome::AlreadyRestored => StatusCode::OK,
    }))
}

pub async fn delete_object(call: Call<'_>) -> Result<Response, S3Error> {
    let version = version_id(call.ctx.query());
    let out = call
        .ctx
        .core()
        .delete_object(
            call.rc,
            call.ctx.target.bucket(),
            call.ctx.target.key(),
            version.as_deref(),
        )
        .await?;
    let mut response = Response::builder().status(StatusCode::NO_CONTENT);
    if out.delete_marker {
        response = response.header("x-amz-delete-marker", "true");
    }
    if let Some(version) = &out.version_id {
        response = response.header("x-amz-version-id", version);
    }
    Ok(response.body(Body::empty()).expect("valid response"))
}

pub async fn delete_objects(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let payload = prepare_payload(body, call.ctx.headers(), call.auth)?;
    let body = read_small_body(payload, call.ctx.state.config.max_xml_body).await?;
    let request: Delete = xml::parse(&body)?;
    if request.objects.len() > MAX_DELETE_OBJECTS {
        return Err(S3Error::malformed_xml(
            "The request must contain no more than 1000 objects.",
        ));
    }
    let core = call.ctx.core();
    let bucket = core.head_bucket(call.rc, call.ctx.target.bucket()).await?;
    let quiet = request.quiet.unwrap_or(false);

    let mut out = XmlWriter::new();
    out.root("DeleteResult");
    for object in &request.objects {
        let action = if object.version_id.is_some() {
            S3Action::DeleteObjectVersion
        } else {
            S3Action::DeleteObject
        };
        let result = access::authorize(
            call.ctx,
            call.auth.principal.as_ref(),
            action,
            Some(&bucket.name),
            Some(&object.key),
        )
        .await
        .map(|_| ());
        let result = match result {
            Ok(()) => core
                .delete_object_in(call.rc, &bucket, &object.key, object.version_id.as_deref())
                .await
                .map_err(S3Error::from),
            Err(err) => Err(err),
        };
        match result {
            Ok(deleted) => {
                if quiet {
                    continue;
                }
                out.open("Deleted");
                out.element("Key", &object.key);
                if let Some(version) = &object.version_id {
                    out.element("VersionId", version);
                }
                if deleted.delete_marker {
                    out.element("DeleteMarker", "true");
                    if object.version_id.is_none()
                        && let Some(marker) = &deleted.version_id
                    {
                        out.element("DeleteMarkerVersionId", marker);
                    }
                }
                out.close("Deleted");
            }
            Err(err) => {
                out.open("Error");
                out.element("Key", &object.key);
                out.element_opt("VersionId", object.version_id.as_deref());
                out.element("Code", err.code);
                out.element("Message", &err.message);
                out.close("Error");
            }
        }
    }
    out.close("DeleteResult");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

/// Parse `x-amz-copy-source`: `[/]bucket/key[?versionId=…]`, URL-encoded.
fn parse_copy_source(raw: &str) -> Result<(String, String, Option<String>), S3Error> {
    let invalid = || {
        S3Error::invalid_argument(
            "Copy Source must mention the source bucket and key: sourcebucket/sourcekey",
        )
    };
    let (path, query) = raw.split_once('?').unwrap_or((raw, ""));
    let path = percent_decode_str(path)
        .decode_utf8()
        .map_err(|_| invalid())?;
    let path = path.strip_prefix('/').unwrap_or(&path);
    let (bucket, key) = path.split_once('/').ok_or_else(invalid)?;
    if bucket.is_empty() || key.is_empty() {
        return Err(invalid());
    }
    let version = query
        .split('&')
        .find_map(|p| p.strip_prefix("versionId="))
        .map(|v| percent_decode_str(v).decode_utf8_lossy().into_owned());
    Ok((bucket.to_owned(), key.to_owned(), version))
}

/// The source of CopyObject / UploadPartCopy, after checking that the
/// caller may read it (key scope, bucket policy, role) — writing the
/// destination was authorized before the handler ran.
pub(super) struct CopySource {
    pub bucket: String,
    pub key: String,
    pub version_id: Option<String>,
}

pub(super) async fn authorized_copy_source(call: &Call<'_>) -> Result<CopySource, S3Error> {
    let raw = header_str(call.ctx.headers(), "x-amz-copy-source")
        .ok_or_else(|| S3Error::invalid_argument("missing x-amz-copy-source"))?;
    let (bucket, key, version_id) = parse_copy_source(raw)?;
    let read_action = if version_id.is_some() {
        S3Action::GetObjectVersion
    } else {
        S3Action::GetObject
    };
    access::authorize(
        call.ctx,
        call.auth.principal.as_ref(),
        read_action,
        Some(&bucket),
        Some(&key),
    )
    .await?;
    Ok(CopySource {
        bucket,
        key,
        version_id,
    })
}

pub async fn copy_object(call: Call<'_>) -> Result<Response, S3Error> {
    let headers = call.ctx.headers();
    reject_unsupported_write_headers(headers)?;
    let source = authorized_copy_source(&call).await?;

    let metadata = match header_str(headers, "x-amz-metadata-directive") {
        None | Some("COPY") => MetadataDirective::Copy,
        Some("REPLACE") => MetadataDirective::Replace(Box::new(object_attributes(headers)?)),
        Some(_) => {
            return Err(S3Error::invalid_argument("Unknown metadata directive."));
        }
    };
    let tagging = match header_str(headers, "x-amz-tagging-directive") {
        None | Some("COPY") => TaggingDirective::Copy,
        Some("REPLACE") => TaggingDirective::Replace(tagging_header(headers)?),
        Some(_) => return Err(S3Error::invalid_argument("Unknown tagging directive.")),
    };
    let output = call
        .ctx
        .core()
        .copy_object(
            call.rc,
            CopyObjectInput {
                source_bucket: source.bucket,
                source_key: source.key,
                source_version_id: source.version_id,
                source_conditions: copy_source_conditions(headers),
                bucket: call.ctx.target.bucket().to_owned(),
                key: call.ctx.target.key().to_owned(),
                metadata,
                tagging,
                precondition: write_precondition(headers)?,
                storage_class: headers::storage_class(headers)?,
            },
        )
        .await?;

    let mut out = XmlWriter::new();
    out.root("CopyObjectResult");
    out.element("LastModified", &iso8601(output.last_modified));
    out.element("ETag", &quoted_etag(&output.etag));
    out.close("CopyObjectResult");
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/xml");
    if let Some(version) = &output.version_id {
        response = response.header("x-amz-version-id", version);
    }
    if let Some(version) = &output.source_version_id {
        response = response.header("x-amz-copy-source-version-id", version);
    }
    Ok(response
        .body(Body::from(out.finish()))
        .expect("valid response"))
}

fn tagging_response(tags: &[Tag], version_id: Option<&str>) -> Response {
    let mut out = XmlWriter::new();
    out.root("Tagging");
    out.open("TagSet");
    for tag in tags {
        out.open("Tag");
        out.element("Key", &tag.key);
        out.element("Value", &tag.value);
        out.close("Tag");
    }
    out.close("TagSet");
    out.close("Tagging");
    let mut response = xml_response(StatusCode::OK, out.finish());
    if let Some(version) = version_id
        && let Ok(value) = version.parse()
    {
        response.headers_mut().insert("x-amz-version-id", value);
    }
    response
}

pub async fn get_object_tagging(call: Call<'_>) -> Result<Response, S3Error> {
    let version = version_id(call.ctx.query());
    let (object, bucket) = call
        .ctx
        .core()
        .get_object_tags(
            call.rc,
            call.ctx.target.bucket(),
            call.ctx.target.key(),
            version.as_deref(),
        )
        .await?;
    let exposed = bucket
        .versioning
        .exposes_version_ids()
        .then_some(object.version_id.as_str());
    Ok(tagging_response(&object.tags, exposed))
}

pub async fn put_object_tagging(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let payload = prepare_payload(body, call.ctx.headers(), call.auth)?;
    let body = read_small_body(payload, 64 * 1024).await?;
    let tagging: Tagging = xml::parse(&body)?;
    let tags = tagging
        .tag_set
        .tags
        .into_iter()
        .map(|t| Tag {
            key: t.key,
            value: t.value,
        })
        .collect();
    let version = version_id(call.ctx.query());
    let (object, bucket) = call
        .ctx
        .core()
        .put_object_tags(
            call.rc,
            call.ctx.target.bucket(),
            call.ctx.target.key(),
            version.as_deref(),
            tags,
        )
        .await?;
    let mut response = empty_response(StatusCode::OK);
    if bucket.versioning.exposes_version_ids()
        && let Ok(value) = object.version_id.parse()
    {
        response.headers_mut().insert("x-amz-version-id", value);
    }
    Ok(response)
}

pub async fn delete_object_tagging(call: Call<'_>) -> Result<Response, S3Error> {
    let version = version_id(call.ctx.query());
    call.ctx
        .core()
        .put_object_tags(
            call.rc,
            call.ctx.target.bucket(),
            call.ctx.target.key(),
            version.as_deref(),
            Vec::new(),
        )
        .await?;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_copy_sources() {
        assert_eq!(
            parse_copy_source("/src/a%20b/c.txt?versionId=v1").unwrap(),
            ("src".into(), "a b/c.txt".into(), Some("v1".into()))
        );
        assert_eq!(
            parse_copy_source("src/key").unwrap(),
            ("src".into(), "key".into(), None)
        );
        assert!(parse_copy_source("/only-bucket").is_err());
    }
}
