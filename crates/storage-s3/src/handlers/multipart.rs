//! Multipart upload operations.

use axum::body::Body;
use axum::response::Response;
use http::StatusCode;
use storage_core::governor::TransferClass;
use storage_core::multipart::{
    CompleteUploadInput, CompletedPart, CreateUploadInput, UploadPartCopyInput, UploadPartInput,
};
use storage_core::types::{ChecksumAlgorithm, ObjectChecksum};

use super::{Call, empty_response, xml_response};
use crate::auth::{prepare_payload, read_small_body};
use crate::error::S3Error;
use crate::headers::{
    copy_source_conditions, copy_source_range, header_str, object_attributes,
    reject_unsupported_write_headers, tagging_header, write_precondition,
};
use crate::xml::{self, CompleteMultipartUpload, XmlWriter, iso8601, quoted_etag};

fn upload_id(call: &Call<'_>) -> Result<String, S3Error> {
    call.ctx
        .query()
        .get("uploadId")
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| S3Error::invalid_argument("uploadId must be specified"))
}

pub async fn create(call: Call<'_>) -> Result<Response, S3Error> {
    let headers = call.ctx.headers();
    reject_unsupported_write_headers(headers)?;
    let checksum_algorithm = header_str(headers, "x-amz-checksum-algorithm")
        .map(|raw| {
            ChecksumAlgorithm::parse(raw).ok_or_else(|| {
                S3Error::invalid_argument(format!("unsupported checksum algorithm '{raw}'"))
            })
        })
        .transpose()?;
    let (bucket, upload) = call
        .ctx
        .core()
        .create_multipart_upload(
            call.rc,
            CreateUploadInput {
                bucket: call.ctx.target.bucket().to_owned(),
                key: call.ctx.target.key().to_owned(),
                attributes: object_attributes(headers)?,
                tags: tagging_header(headers)?,
                checksum_algorithm,
            },
        )
        .await?;
    let mut out = XmlWriter::new();
    out.root("InitiateMultipartUploadResult");
    out.element("Bucket", &bucket.name);
    out.element("Key", &upload.key);
    out.element("UploadId", &upload.upload_id);
    out.close("InitiateMultipartUploadResult");
    let mut response = xml_response(StatusCode::OK, out.finish());
    if let Some(algorithm) = checksum_algorithm {
        response.headers_mut().insert(
            "x-amz-checksum-algorithm",
            http::HeaderValue::from_static(algorithm.as_str()),
        );
    }
    Ok(response)
}

pub async fn upload_part(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let upload_id = upload_id(&call)?;
    let part_number = part_number(&call)?;
    let headers = call.ctx.headers();
    let payload = prepare_payload(body, headers, call.auth)?;
    if payload.length.is_none() {
        return Err(S3Error::new(
            StatusCode::LENGTH_REQUIRED,
            "MissingContentLength",
            "You must provide the Content-Length HTTP header.",
        ));
    }
    let _permit = call.ctx.state.governor.admit(TransferClass::Upload).await?;
    let output = call
        .ctx
        .core()
        .upload_part(
            call.rc,
            UploadPartInput {
                bucket: call.ctx.target.bucket().to_owned(),
                key: call.ctx.target.key().to_owned(),
                upload_id,
                part_number,
                body: payload.stream,
                content_length: payload.length,
                integrity: payload.integrity,
            },
        )
        .await?;
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header("etag", quoted_etag(&output.etag));
    if let Some(checksum) = &output.checksum {
        response = response.header(checksum.algorithm.header_name(), &checksum.value);
    }
    Ok(response.body(Body::empty()).expect("valid response"))
}

fn part_number(call: &Call<'_>) -> Result<u32, S3Error> {
    call.ctx
        .query()
        .number("partNumber")?
        .ok_or_else(|| S3Error::invalid_argument("partNumber must be specified"))
}

/// UploadPartCopy: `PUT ?partNumber&uploadId` with `x-amz-copy-source`.
/// Writing the destination was authorized as `s3:PutObject`; reading the
/// source is authorized here, per key, exactly as for CopyObject.
pub async fn upload_part_copy(call: Call<'_>) -> Result<Response, S3Error> {
    let upload_id = upload_id(&call)?;
    let part_number = part_number(&call)?;
    let headers = call.ctx.headers();
    reject_unsupported_write_headers(headers)?;
    let source_range = copy_source_range(headers)?;
    let source = super::object::authorized_copy_source(&call).await?;
    // A copy that cannot share the source blob reads and writes the bytes.
    let _permit = call.ctx.state.governor.admit(TransferClass::Upload).await?;
    let output = call
        .ctx
        .core()
        .upload_part_copy(
            call.rc,
            UploadPartCopyInput {
                bucket: call.ctx.target.bucket().to_owned(),
                key: call.ctx.target.key().to_owned(),
                upload_id,
                part_number,
                source_bucket: source.bucket,
                source_key: source.key,
                source_version_id: source.version_id,
                source_conditions: copy_source_conditions(headers),
                source_range,
            },
        )
        .await?;
    if !output.zero_copy {
        metrics::counter!("jafari_bytes_received_total").increment(output.size);
    }
    let mut out = XmlWriter::new();
    out.root("CopyPartResult");
    out.element("LastModified", &iso8601(output.last_modified));
    out.element("ETag", &quoted_etag(&output.etag));
    if let Some(checksum) = &output.checksum {
        out.element(checksum_element(checksum.algorithm), &checksum.value);
    }
    out.close("CopyPartResult");
    let mut response = xml_response(StatusCode::OK, out.finish());
    if let Some(version) = &output.source_version_id
        && let Ok(value) = version.parse()
    {
        response
            .headers_mut()
            .insert("x-amz-copy-source-version-id", value);
    }
    Ok(response)
}

pub async fn complete(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let upload_id = upload_id(&call)?;
    let headers = call.ctx.headers();
    let precondition = write_precondition(headers)?;
    // `x-amz-checksum-*` on a completion describes the resulting object (a
    // composite of the part checksums), not the XML body.
    let mut expected_checksum = None;
    let mut body_headers = headers.clone();
    for algorithm in ChecksumAlgorithm::ALL {
        if let Some(value) = body_headers.remove(algorithm.header_name()) {
            let value = value
                .to_str()
                .map_err(|_| S3Error::invalid_argument("invalid checksum header"))?;
            if expected_checksum.is_some() {
                return Err(S3Error::invalid_request(
                    "Expecting a single x-amz-checksum- header.",
                ));
            }
            expected_checksum = Some(ObjectChecksum {
                algorithm,
                value: value.trim().to_owned(),
            });
        }
    }
    let payload = prepare_payload(body, &body_headers, call.auth)?;
    let body = read_small_body(payload, call.ctx.state.config.max_xml_body).await?;
    let document: CompleteMultipartUpload = xml::parse(&body)?;
    let output = call
        .ctx
        .core()
        .complete_multipart_upload(
            call.rc,
            CompleteUploadInput {
                bucket: call.ctx.target.bucket().to_owned(),
                key: call.ctx.target.key().to_owned(),
                upload_id,
                parts: document
                    .parts
                    .into_iter()
                    .map(|p| CompletedPart {
                        part_number: p.part_number,
                        etag: p.etag,
                    })
                    .collect(),
                precondition,
                expected_checksum,
                allow_small_parts: false,
            },
        )
        .await?;
    let key = call.ctx.target.key();
    let mut out = XmlWriter::new();
    out.root("CompleteMultipartUploadResult");
    out.element("Location", &format!("/{}/{key}", output.bucket.name));
    out.element("Bucket", &output.bucket.name);
    out.element("Key", key);
    out.element("ETag", &quoted_etag(&output.etag));
    if let Some(checksum) = &output.checksum {
        out.element(checksum_element(checksum.algorithm), &checksum.value);
        out.element("ChecksumType", "COMPOSITE");
    }
    out.close("CompleteMultipartUploadResult");
    let mut response = xml_response(StatusCode::OK, out.finish());
    if let Some(version) = &output.version_id
        && let Ok(value) = version.parse()
    {
        response.headers_mut().insert("x-amz-version-id", value);
    }
    Ok(response)
}

pub async fn abort(call: Call<'_>) -> Result<Response, S3Error> {
    let upload_id = upload_id(&call)?;
    call.ctx
        .core()
        .abort_multipart_upload(
            call.rc,
            call.ctx.target.bucket(),
            call.ctx.target.key(),
            &upload_id,
        )
        .await?;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

pub async fn list_parts(call: Call<'_>) -> Result<Response, S3Error> {
    let upload_id = upload_id(&call)?;
    let query = call.ctx.query();
    let marker: u32 = query.number("part-number-marker")?.unwrap_or(0);
    let max_parts: u32 = query.number("max-parts")?.unwrap_or(1000);
    let page = call
        .ctx
        .core()
        .list_parts(
            call.rc,
            call.ctx.target.bucket(),
            call.ctx.target.key(),
            &upload_id,
            marker,
            max_parts,
        )
        .await?;

    let mut out = XmlWriter::new();
    out.root("ListPartsResult");
    out.element("Bucket", &page.bucket.name);
    out.element("Key", &page.upload.key);
    out.element("UploadId", &page.upload.upload_id);
    out.open("Initiator");
    out.element("ID", page.upload.owner_id.as_str());
    out.element("DisplayName", page.upload.owner_id.as_str());
    out.close("Initiator");
    out.open("Owner");
    out.element("ID", page.bucket.owner_id.as_str());
    out.element("DisplayName", page.bucket.owner_id.as_str());
    out.close("Owner");
    out.element("StorageClass", page.upload.attributes.storage_class());
    out.element("PartNumberMarker", &marker.to_string());
    if let Some(next) = page.next_part_number_marker {
        out.element("NextPartNumberMarker", &next.to_string());
    }
    out.element("MaxParts", &max_parts.clamp(1, 1000).to_string());
    out.element(
        "IsTruncated",
        if page.is_truncated { "true" } else { "false" },
    );
    if let Some(algorithm) = page.upload.checksum_algorithm {
        out.element("ChecksumAlgorithm", algorithm.as_str());
    }
    for part in &page.parts {
        out.open("Part");
        out.element("PartNumber", &part.part_number.to_string());
        out.element("LastModified", &iso8601(part.last_modified));
        out.element("ETag", &quoted_etag(&part.etag));
        out.element("Size", &part.size.to_string());
        if let Some(checksum) = &part.checksum {
            let element = checksum_element(checksum.algorithm);
            out.element(element, &checksum.value);
        }
        out.close("Part");
    }
    out.close("ListPartsResult");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

fn checksum_element(algorithm: ChecksumAlgorithm) -> &'static str {
    match algorithm {
        ChecksumAlgorithm::Crc32 => "ChecksumCRC32",
        ChecksumAlgorithm::Crc32c => "ChecksumCRC32C",
        ChecksumAlgorithm::Crc64Nvme => "ChecksumCRC64NVME",
        ChecksumAlgorithm::Sha1 => "ChecksumSHA1",
        ChecksumAlgorithm::Sha256 => "ChecksumSHA256",
    }
}
