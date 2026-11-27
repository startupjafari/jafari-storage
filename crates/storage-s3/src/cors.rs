//! Cross-origin resource sharing for browser clients.
//!
//! * Preflight (`OPTIONS`) requests carry no credentials. They are answered
//!   from the bucket's CORS configuration alone, before any authentication.
//! * Actual requests are processed normally; afterwards the
//!   `Access-Control-*` headers of the first matching rule are added to the
//!   response (also to error responses, so browsers can read S3 errors).
//!
//! CORS only controls what a *browser* lets a page read. It never grants
//! access: every actual request is still authenticated and authorized.

use axum::body::Body;
use axum::response::Response;
use http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ACCESS_CONTROL_MAX_AGE, VARY,
};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use storage_core::StorageCore;
use storage_core::bucket::cors::CorsMatch;

use crate::error::S3Error;
use crate::headers::header_str;
use crate::request::Target;

const VARY_VALUE: &str = "Origin, Access-Control-Request-Headers, Access-Control-Request-Method";

fn forbidden(message: &str) -> S3Error {
    S3Error::new(StatusCode::FORBIDDEN, "AccessForbidden", message)
}

fn not_allowed() -> S3Error {
    forbidden(
        "CORSResponse: This CORS request is not allowed. This is usually because the \
         evaluation of Origin, request method / Access-Control-Request-Method or \
         Access-Control-Request-Headers are not whitelisted by the resource's CORS spec.",
    )
}

/// Parse `Access-Control-Request-Headers` into lower-cased header names.
fn requested_headers(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(http::header::ACCESS_CONTROL_REQUEST_HEADERS)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect()
}

fn insert(headers: &mut HeaderMap, name: http::HeaderName, value: &str) {
    // Rule values are validated as visible ASCII and the origin comes from a
    // valid request header, so this conversion only fails on a broken
    // invariant — in which case the header is simply left out.
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

/// Write the headers of a matched rule. `allow_headers` is set for preflight
/// responses only.
fn apply(headers: &mut HeaderMap, matched: CorsMatch<'_>, origin: &str, allow_headers: &[String]) {
    let rule = matched.rule;
    if matched.any_origin {
        insert(headers, ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    } else {
        insert(headers, ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        insert(headers, ACCESS_CONTROL_ALLOW_CREDENTIALS, "true");
    }
    insert(
        headers,
        ACCESS_CONTROL_ALLOW_METHODS,
        &rule.allowed_methods.join(", "),
    );
    if !allow_headers.is_empty() {
        insert(
            headers,
            ACCESS_CONTROL_ALLOW_HEADERS,
            &allow_headers.join(", "),
        );
    }
    if !rule.expose_headers.is_empty() {
        insert(
            headers,
            ACCESS_CONTROL_EXPOSE_HEADERS,
            &rule.expose_headers.join(", "),
        );
    }
    if let Some(max_age) = rule.max_age_seconds {
        insert(headers, ACCESS_CONTROL_MAX_AGE, &max_age.to_string());
    }
}

/// Answer an `OPTIONS` preflight request.
pub async fn preflight(
    core: &StorageCore,
    target: &Target,
    parts: &Parts,
) -> Result<Response, S3Error> {
    let Some(bucket) = target.bucket.as_deref() else {
        return Err(forbidden("CORSResponse: Bucket not found"));
    };
    let origin = header_str(&parts.headers, "origin").ok_or_else(|| {
        S3Error::new(
            StatusCode::BAD_REQUEST,
            "BadRequest",
            "Insufficient information. Origin request header needed.",
        )
    })?;
    let method = header_str(&parts.headers, "access-control-request-method").ok_or_else(|| {
        S3Error::new(
            StatusCode::BAD_REQUEST,
            "BadRequest",
            "Invalid Access-Control-Request-Method: null",
        )
    })?;
    let request_headers = requested_headers(&parts.headers);
    let config = core
        .cors_for_request(bucket)
        .await?
        .ok_or_else(|| forbidden("CORSResponse: CORS is not enabled for this bucket."))?;
    let matched = config
        .find_rule(origin, method, &request_headers)
        .ok_or_else(not_allowed)?;
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .body(Body::empty())
        .expect("valid response");
    let headers = response.headers_mut();
    apply(headers, matched, origin, &request_headers);
    headers.insert(VARY, HeaderValue::from_static(VARY_VALUE));
    Ok(response)
}

/// Add CORS headers to the response of an actual cross-origin request.
/// Failures are logged and leave the response untouched: the request itself
/// has already been processed.
pub async fn decorate(
    core: &StorageCore,
    bucket: &str,
    method: &Method,
    request_headers: &HeaderMap,
    response: &mut Response,
) {
    let Some(origin) = header_str(request_headers, "origin") else {
        return;
    };
    let config = match core.cors_for_request(bucket).await {
        Ok(Some(config)) => config,
        Ok(None) => return,
        Err(err) => {
            tracing::debug!(bucket, error = %err, "CORS configuration unavailable");
            return;
        }
    };
    let headers = response.headers_mut();
    headers.insert(VARY, HeaderValue::from_static(VARY_VALUE));
    if let Some(matched) = config.find_rule(origin, method.as_str(), &[]) {
        apply(headers, matched, origin, &[]);
    }
}
