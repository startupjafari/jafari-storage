//! Listing operations: ListObjects (V1/V2), ListObjectVersions, ListMultipartUploads.

use std::collections::HashMap;

use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::StatusCode;
use storage_core::multipart::ListUploadsQuery;
use storage_core::object::{ListObjectsQuery, ListVersionsQuery, MAX_LIST_KEYS};
use storage_core::ports::KeyStart;
use storage_core::restore::RestoreState;
use storage_core::types::{Bucket, ObjectSummary};

use super::{Call, encode_if, url_encoding, xml_response};
use crate::error::S3Error;
use crate::request::Query;
use crate::xml::{XmlWriter, iso8601, quoted_etag};

fn write_restore_status(out: &mut XmlWriter, restore: Option<&RestoreState>) {
    let Some(restore) = restore else {
        return;
    };
    out.open("RestoreStatus");
    out.element(
        "IsRestoreInProgress",
        if restore.ongoing { "true" } else { "false" },
    );
    if let Some(expiry) = restore.expires_at.filter(|_| !restore.ongoing) {
        out.element("RestoreExpiryDate", &iso8601(expiry));
    }
    out.close("RestoreStatus");
}

/// Restore states of the page's archived objects, when asked for.
async fn object_restores(
    call: &Call<'_>,
    wanted: bool,
    bucket: &Bucket,
    objects: &[ObjectSummary],
) -> Result<HashMap<String, RestoreState>, S3Error> {
    if !wanted {
        return Ok(HashMap::new());
    }
    Ok(call
        .ctx
        .core()
        .restore_states_of_objects(bucket, objects)
        .await?)
}

fn max_keys(query: &Query, name: &str) -> Result<u32, S3Error> {
    match query.get(name) {
        None => Ok(MAX_LIST_KEYS),
        Some(raw) => raw
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .map(|n| n.min(i64::from(MAX_LIST_KEYS)) as u32)
            .ok_or_else(|| {
                S3Error::invalid_argument(format!("{name} must be a non-negative integer"))
            }),
    }
}

fn delimiter(query: &Query) -> Option<String> {
    query
        .get("delimiter")
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
}

fn encode_token(cursor: &KeyStart) -> String {
    let marker = if cursor.inclusive { 'i' } else { 'x' };
    URL_SAFE_NO_PAD.encode(format!("{marker}{}", cursor.key))
}

fn decode_token(token: &str) -> Result<KeyStart, S3Error> {
    let invalid = || S3Error::invalid_argument("The continuation token provided is incorrect");
    let raw = URL_SAFE_NO_PAD.decode(token).map_err(|_| invalid())?;
    let text = String::from_utf8(raw).map_err(|_| invalid())?;
    let mut chars = text.chars();
    let inclusive = match chars.next() {
        Some('i') => true,
        Some('x') => false,
        _ => return Err(invalid()),
    };
    Ok(KeyStart {
        key: chars.as_str().to_owned(),
        inclusive,
    })
}

fn write_owner(out: &mut XmlWriter, bucket: &Bucket) {
    out.open("Owner");
    out.element("ID", bucket.owner_id.as_str());
    out.element("DisplayName", bucket.owner_id.as_str());
    out.close("Owner");
}

fn write_contents(
    out: &mut XmlWriter,
    object: &ObjectSummary,
    url: bool,
    owner: Option<&Bucket>,
    restore: Option<&RestoreState>,
) {
    out.open("Contents");
    out.element("Key", &encode_if(&object.key, url));
    out.element("LastModified", &iso8601(object.last_modified));
    out.element("ETag", &quoted_etag(&object.etag));
    out.element("Size", &object.size.to_string());
    out.element("StorageClass", &object.storage_class);
    if let Some(bucket) = owner {
        write_owner(out, bucket);
    }
    write_restore_status(out, restore);
    out.close("Contents");
}

fn write_prefixes(out: &mut XmlWriter, prefixes: &[String], url: bool) {
    for prefix in prefixes {
        out.open("CommonPrefixes");
        out.element("Prefix", &encode_if(prefix, url));
        out.close("CommonPrefixes");
    }
}

pub async fn list_objects_v2(call: Call<'_>) -> Result<Response, S3Error> {
    let q = call.ctx.query();
    let url = url_encoding(q)?;
    let max = max_keys(q, "max-keys")?;
    let prefix = q.get("prefix").unwrap_or("").to_owned();
    let delimiter = delimiter(q);
    let start_after = q.get("start-after").filter(|s| !s.is_empty());
    let token = q.get("continuation-token");
    // An empty token means "from the start" (it is echoed back as is).
    let cursor = token
        .filter(|t| !t.is_empty())
        .map(decode_token)
        .transpose()?;
    let fetch_owner = q.get("fetch-owner") == Some("true");
    let restore_status = crate::headers::wants_restore_status(call.ctx.headers())?;

    let (bucket, page) = call
        .ctx
        .core()
        .list_objects(
            call.rc,
            call.ctx.target.bucket(),
            ListObjectsQuery {
                prefix: prefix.clone(),
                delimiter: delimiter.clone(),
                start_after: start_after.map(str::to_owned),
                cursor,
                max_keys: max,
            },
        )
        .await?;

    let mut out = XmlWriter::new();
    out.root("ListBucketResult");
    out.element("Name", &bucket.name);
    out.element("Prefix", &encode_if(&prefix, url));
    if let Some(d) = &delimiter {
        out.element("Delimiter", &encode_if(d, url));
    }
    out.element("MaxKeys", &max.to_string());
    if url {
        out.element("EncodingType", "url");
    }
    out.element(
        "KeyCount",
        &(page.objects.len() + page.common_prefixes.len()).to_string(),
    );
    out.element(
        "IsTruncated",
        if page.is_truncated { "true" } else { "false" },
    );
    out.element_opt("ContinuationToken", token);
    if let Some(next) = &page.next_cursor {
        out.element("NextContinuationToken", &encode_token(next));
    }
    if let Some(after) = start_after {
        out.element("StartAfter", &encode_if(after, url));
    }
    let restores = object_restores(&call, restore_status, &bucket, &page.objects).await?;
    for object in &page.objects {
        write_contents(
            &mut out,
            object,
            url,
            fetch_owner.then_some(&bucket),
            restores.get(&object.key),
        );
    }
    write_prefixes(&mut out, &page.common_prefixes, url);
    out.close("ListBucketResult");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn list_objects_v1(call: Call<'_>) -> Result<Response, S3Error> {
    let q = call.ctx.query();
    let url = url_encoding(q)?;
    let max = max_keys(q, "max-keys")?;
    let prefix = q.get("prefix").unwrap_or("").to_owned();
    let delimiter = delimiter(q);
    let marker = q.get("marker").unwrap_or("");
    let restore_status = crate::headers::wants_restore_status(call.ctx.headers())?;

    let (bucket, page) = call
        .ctx
        .core()
        .list_objects(
            call.rc,
            call.ctx.target.bucket(),
            ListObjectsQuery {
                prefix: prefix.clone(),
                delimiter: delimiter.clone(),
                start_after: (!marker.is_empty()).then(|| marker.to_owned()),
                cursor: None,
                max_keys: max,
            },
        )
        .await?;

    let mut out = XmlWriter::new();
    out.root("ListBucketResult");
    out.element("Name", &bucket.name);
    // ListObjects (v1) returns the request prefix verbatim; clients do not
    // URL-decode it (unlike ListObjectsV2).
    out.element("Prefix", &prefix);
    out.element("Marker", &encode_if(marker, url));
    if let Some(d) = &delimiter {
        out.element("Delimiter", &encode_if(d, url));
    }
    out.element("MaxKeys", &max.to_string());
    if url {
        out.element("EncodingType", "url");
    }
    out.element(
        "IsTruncated",
        if page.is_truncated { "true" } else { "false" },
    );
    if page.is_truncated
        && let Some(last) = &page.last_returned
    {
        out.element("NextMarker", &encode_if(last, url));
    }
    let restores = object_restores(&call, restore_status, &bucket, &page.objects).await?;
    for object in &page.objects {
        write_contents(
            &mut out,
            object,
            url,
            Some(&bucket),
            restores.get(&object.key),
        );
    }
    write_prefixes(&mut out, &page.common_prefixes, url);
    out.close("ListBucketResult");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn list_object_versions(call: Call<'_>) -> Result<Response, S3Error> {
    let q = call.ctx.query();
    let url = url_encoding(q)?;
    let max = max_keys(q, "max-keys")?;
    let prefix = q.get("prefix").unwrap_or("").to_owned();
    let delimiter = delimiter(q);
    let key_marker = q.get("key-marker").filter(|s| !s.is_empty());
    let version_marker = q.get("version-id-marker").filter(|s| !s.is_empty());
    if version_marker.is_some() && key_marker.is_none() {
        return Err(S3Error::invalid_argument(
            "A version-id marker cannot be specified without a key marker.",
        ));
    }
    let restore_status = crate::headers::wants_restore_status(call.ctx.headers())?;

    let (bucket, page) = call
        .ctx
        .core()
        .list_object_versions(
            call.rc,
            call.ctx.target.bucket(),
            ListVersionsQuery {
                prefix: prefix.clone(),
                delimiter: delimiter.clone(),
                key_marker: key_marker.map(str::to_owned),
                version_id_marker: version_marker.map(str::to_owned),
                max_keys: max,
            },
        )
        .await?;

    let mut out = XmlWriter::new();
    out.root("ListVersionsResult");
    out.element("Name", &bucket.name);
    out.element("Prefix", &encode_if(&prefix, url));
    out.element("KeyMarker", &encode_if(key_marker.unwrap_or(""), url));
    out.element("VersionIdMarker", version_marker.unwrap_or(""));
    if let Some(next) = &page.next_key_marker {
        out.element("NextKeyMarker", &encode_if(next, url));
    }
    out.element_opt(
        "NextVersionIdMarker",
        page.next_version_id_marker.as_deref(),
    );
    out.element("MaxKeys", &max.to_string());
    if let Some(d) = &delimiter {
        out.element("Delimiter", &encode_if(d, url));
    }
    if url {
        out.element("EncodingType", "url");
    }
    out.element(
        "IsTruncated",
        if page.is_truncated { "true" } else { "false" },
    );
    let restores = if restore_status {
        call.ctx
            .core()
            .restore_states_of_versions(&page.versions)
            .await?
    } else {
        HashMap::new()
    };
    for version in &page.versions {
        let element = if version.is_delete_marker {
            "DeleteMarker"
        } else {
            "Version"
        };
        out.open(element);
        out.element("Key", &encode_if(&version.key, url));
        out.element("VersionId", &version.version_id);
        out.element("IsLatest", if version.is_latest { "true" } else { "false" });
        out.element("LastModified", &iso8601(version.last_modified));
        if !version.is_delete_marker {
            out.element("ETag", &quoted_etag(&version.etag));
            out.element("Size", &version.size.to_string());
            out.element("StorageClass", &version.storage_class);
        }
        write_owner(&mut out, &bucket);
        write_restore_status(&mut out, restores.get(&version.seq));
        out.close(element);
    }
    write_prefixes(&mut out, &page.common_prefixes, url);
    out.close("ListVersionsResult");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn list_multipart_uploads(call: Call<'_>) -> Result<Response, S3Error> {
    let q = call.ctx.query();
    let url = url_encoding(q)?;
    let max = max_keys(q, "max-uploads")?.max(1);
    let prefix = q.get("prefix").unwrap_or("").to_owned();
    let delimiter = delimiter(q);
    let key_marker = q.get("key-marker").filter(|s| !s.is_empty());
    let upload_marker = q.get("upload-id-marker").filter(|s| !s.is_empty());

    let (bucket, page) = call
        .ctx
        .core()
        .list_multipart_uploads(
            call.rc,
            call.ctx.target.bucket(),
            ListUploadsQuery {
                prefix: prefix.clone(),
                delimiter: delimiter.clone(),
                key_marker: key_marker.map(str::to_owned),
                upload_id_marker: upload_marker.map(str::to_owned),
                max_uploads: max,
            },
        )
        .await?;

    let mut out = XmlWriter::new();
    out.root("ListMultipartUploadsResult");
    out.element("Bucket", &bucket.name);
    out.element("KeyMarker", &encode_if(key_marker.unwrap_or(""), url));
    out.element("UploadIdMarker", upload_marker.unwrap_or(""));
    out.element(
        "NextKeyMarker",
        &encode_if(page.next_key_marker.as_deref().unwrap_or(""), url),
    );
    out.element(
        "NextUploadIdMarker",
        page.next_upload_id_marker.as_deref().unwrap_or(""),
    );
    out.element("Prefix", &encode_if(&prefix, url));
    if let Some(d) = &delimiter {
        out.element("Delimiter", &encode_if(d, url));
    }
    out.element("MaxUploads", &max.to_string());
    if url {
        out.element("EncodingType", "url");
    }
    out.element(
        "IsTruncated",
        if page.is_truncated { "true" } else { "false" },
    );
    for upload in &page.uploads {
        out.open("Upload");
        out.element("Key", &encode_if(&upload.key, url));
        out.element("UploadId", &upload.upload_id);
        out.open("Initiator");
        out.element("ID", upload.owner_id.as_str());
        out.element("DisplayName", upload.owner_id.as_str());
        out.close("Initiator");
        write_owner(&mut out, &bucket);
        out.element("StorageClass", upload.attributes.storage_class());
        out.element("Initiated", &iso8601(upload.initiated));
        out.close("Upload");
    }
    write_prefixes(&mut out, &page.common_prefixes, url);
    out.close("ListMultipartUploadsResult");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_tokens_roundtrip() {
        for cursor in [
            KeyStart {
                key: "photos/2026/a.jpg".into(),
                inclusive: false,
            },
            KeyStart {
                key: "ключ0".into(),
                inclusive: true,
            },
        ] {
            assert_eq!(decode_token(&encode_token(&cursor)).unwrap(), cursor);
        }
        assert!(decode_token("not base64!").is_err());
    }
}
