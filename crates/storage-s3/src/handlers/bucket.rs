//! Bucket-level operations.

use axum::body::Body;
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::StatusCode;
use storage_core::types::VersioningState;

use super::{Call, empty_response, xml_response};
use crate::auth::{prepare_payload, read_small_body};
use crate::error::S3Error;
use crate::headers::header_str;
use crate::xml::{self, CreateBucketConfiguration, VersioningConfiguration, XmlWriter};

pub async fn list_buckets(call: Call<'_>) -> Result<Response, S3Error> {
    let query = call.ctx.query();
    let prefix = query.get("prefix").unwrap_or("");
    let max = query
        .number::<usize>("max-buckets")?
        .unwrap_or(10_000)
        .clamp(1, 10_000);
    let after = query
        .get("continuation-token")
        .map(|token| {
            URL_SAFE_NO_PAD
                .decode(token)
                .ok()
                .and_then(|raw| String::from_utf8(raw).ok())
                .ok_or_else(|| {
                    S3Error::invalid_argument("The continuation token provided is incorrect")
                })
        })
        .transpose()?;
    let scope = call
        .auth
        .principal
        .as_ref()
        .and_then(|p| p.bucket_scope.as_ref());
    let mut buckets: Vec<_> = call
        .ctx
        .core()
        .list_buckets(call.rc)
        .await?
        .into_iter()
        .filter(|b| b.name.starts_with(prefix))
        .filter(|b| after.as_ref().is_none_or(|a| b.name.as_str() > a.as_str()))
        .filter(|b| scope.is_none_or(|s| s.contains(&b.name)))
        .collect();
    let truncated = buckets.len() > max;
    buckets.truncate(max);

    let mut out = XmlWriter::new();
    out.root("ListAllMyBucketsResult");
    out.open("Owner");
    out.element("ID", call.rc.user_id.as_str());
    out.element("DisplayName", call.rc.user_id.as_str());
    out.close("Owner");
    out.open("Buckets");
    for bucket in &buckets {
        out.open("Bucket");
        out.element("Name", &bucket.name);
        out.element("CreationDate", &xml::iso8601(bucket.created_at));
        out.element("BucketRegion", &bucket.region);
        out.close("Bucket");
    }
    out.close("Buckets");
    if truncated && let Some(last) = buckets.last() {
        out.element("ContinuationToken", &URL_SAFE_NO_PAD.encode(&last.name));
    }
    if !prefix.is_empty() {
        out.element("Prefix", prefix);
    }
    out.close("ListAllMyBucketsResult");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn create_bucket(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let headers = call.ctx.headers();
    if header_str(headers, "x-amz-bucket-object-lock-enabled")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return Err(S3Error::not_implemented("object lock"));
    }
    let payload = prepare_payload(body, headers, call.auth)?;
    let body = read_small_body(payload, 64 * 1024).await?;
    let location = if body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        xml::parse::<CreateBucketConfiguration>(&body)?.location_constraint
    };
    let bucket = call
        .ctx
        .core()
        .create_bucket(call.rc, call.ctx.target.bucket(), location.as_deref())
        .await?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(http::header::LOCATION, format!("/{}", bucket.name))
        .body(Body::empty())
        .expect("valid response"))
}

pub async fn delete_bucket(call: Call<'_>) -> Result<Response, S3Error> {
    call.ctx
        .core()
        .delete_bucket(call.rc, call.ctx.target.bucket())
        .await?;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

pub async fn head_bucket(call: Call<'_>) -> Result<Response, S3Error> {
    let bucket = call
        .ctx
        .core()
        .head_bucket(call.rc, call.ctx.target.bucket())
        .await?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("x-amz-bucket-region", bucket.region)
        .body(Body::empty())
        .expect("valid response"))
}

pub async fn get_bucket_location(call: Call<'_>) -> Result<Response, S3Error> {
    let bucket = call
        .ctx
        .core()
        .head_bucket(call.rc, call.ctx.target.bucket())
        .await?;
    let mut out = XmlWriter::new();
    out.root("LocationConstraint");
    // S3 reports us-east-1 as an empty constraint.
    if bucket.region != "us-east-1" {
        out.text(&bucket.region);
    }
    out.close("LocationConstraint");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn get_bucket_versioning(call: Call<'_>) -> Result<Response, S3Error> {
    let bucket = call
        .ctx
        .core()
        .head_bucket(call.rc, call.ctx.target.bucket())
        .await?;
    let mut out = XmlWriter::new();
    out.root("VersioningConfiguration");
    match bucket.versioning {
        VersioningState::Unversioned => {}
        VersioningState::Enabled => out.element("Status", "Enabled"),
        VersioningState::Suspended => out.element("Status", "Suspended"),
    }
    out.close("VersioningConfiguration");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn put_bucket_versioning(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let payload = prepare_payload(body, call.ctx.headers(), call.auth)?;
    let body = read_small_body(payload, 64 * 1024).await?;
    let config: VersioningConfiguration = xml::parse(&body)?;
    if config
        .mfa_delete
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("Enabled"))
    {
        return Err(S3Error::not_implemented("MFA delete"));
    }
    let state = match config.status.as_deref() {
        Some("Enabled") => VersioningState::Enabled,
        Some("Suspended") => VersioningState::Suspended,
        _ => {
            return Err(S3Error::malformed_xml(
                "Versioning Status must be Enabled or Suspended",
            ));
        }
    };
    call.ctx
        .core()
        .set_bucket_versioning(call.rc, call.ctx.target.bucket(), state)
        .await?;
    Ok(empty_response(StatusCode::OK))
}
