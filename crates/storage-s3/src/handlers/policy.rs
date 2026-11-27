//! Get/Put/DeleteBucketPolicy.

use axum::body::Body;
use axum::response::Response;
use http::StatusCode;
use storage_auth::bucket_policy::{BucketPolicy, MAX_POLICY_BYTES};

use super::{Call, empty_response};
use crate::auth::{prepare_payload, read_small_body};
use crate::error::S3Error;

pub async fn get_bucket_policy(call: Call<'_>) -> Result<Response, S3Error> {
    let document = call
        .ctx
        .core()
        .get_bucket_policy(call.rc, call.ctx.target.bucket())
        .await?
        .ok_or_else(|| {
            S3Error::new(
                StatusCode::NOT_FOUND,
                "NoSuchBucketPolicy",
                "The bucket policy does not exist",
            )
        })?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(document))
        .expect("valid response"))
}

pub async fn put_bucket_policy(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let bucket = call.ctx.target.bucket();
    let payload = prepare_payload(body, call.ctx.headers(), call.auth)?;
    let body = read_small_body(payload, MAX_POLICY_BYTES + 1).await?;
    let document =
        std::str::from_utf8(&body).map_err(|_| malformed("Policies must be valid UTF-8 JSON"))?;
    BucketPolicy::parse(bucket, document).map_err(|err| malformed(&err.0))?;
    call.ctx
        .core()
        .put_bucket_policy(call.rc, bucket, document)
        .await?;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

pub async fn delete_bucket_policy(call: Call<'_>) -> Result<Response, S3Error> {
    call.ctx
        .core()
        .delete_bucket_policy(call.rc, call.ctx.target.bucket())
        .await?;
    Ok(empty_response(StatusCode::NO_CONTENT))
}

fn malformed(message: &str) -> S3Error {
    S3Error::new(StatusCode::BAD_REQUEST, "MalformedPolicy", message)
}
