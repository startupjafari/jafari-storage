//! The STS endpoint on the data-plane listener: `AssumeRoleWithWebIdentity`
//! (`POST /` with a form body, or `GET /?Action=…`), unsigned as in AWS.
//!
//! Before any work: the per-address block after failed authentications
//! (shared with S3) and a per-address rate limit, both answered with the
//! STS `Throttling` error. Bodies are size-capped. Refused tokens count as
//! failed authentications; issues, refusals and denials are audited.
//! Tokens and the issued secrets are never logged.

use std::net::IpAddr;

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use http::{HeaderValue, Method, StatusCode};
use serde_json::json;
use storage_auth::sts::{StsError, StsService, parse_request};
use storage_core::audit::{Actor, ActorKind, AuditEvent, AuditOutcome, FailureKey, actions};
use storage_s3::{OperationName, S3State};

const OPERATION: &str = "AssumeRoleWithWebIdentity";

/// Whether a request to `/` is meant for STS rather than S3: any `POST`
/// (S3 has no path-style operation there), and a `GET` whose query names an
/// `Action` (`ListBuckets` has none).
pub(crate) fn is_sts_request(request: &Request) -> bool {
    if request.uri().path() != "/" {
        return false;
    }
    match *request.method() {
        Method::POST => true,
        Method::GET => request.uri().query().is_some_and(|query| {
            query
                .split('&')
                .any(|pair| pair.split('=').next() == Some("Action"))
        }),
        _ => false,
    }
}

fn new_request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn respond(status: StatusCode, body: String, request_id: &str) -> Response {
    let mut response = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "text/xml")
        // The body may hold credentials.
        .header(http::header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .expect("valid response");
    if let Ok(value) = HeaderValue::from_str(request_id) {
        response.headers_mut().insert("x-amzn-requestid", value);
    }
    response.extensions_mut().insert(OperationName(OPERATION));
    response
}

fn error_response(err: &StsError, request_id: &str) -> Response {
    metrics::counter!("jafari_sts_requests_total", "outcome" => err.code).increment(1);
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_REQUEST);
    respond(status, err.to_xml(request_id), request_id)
}

fn throttled(wait: std::time::Duration, request_id: &str) -> Response {
    metrics::counter!("jafari_rate_limited_total", "reason" => "sts").increment(1);
    let mut response = error_response(&StsError::throttling(), request_id);
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    if let Ok(value) = HeaderValue::from_str(&secs.max(1).to_string()) {
        response
            .headers_mut()
            .insert(http::header::RETRY_AFTER, value);
    }
    response
}

/// Serve one STS request.
pub(crate) async fn handle(s3: &S3State, sts: &StsService, request: Request) -> Response {
    let request_id = new_request_id();
    let (parts, body) = request.into_parts();
    let ip = storage_s3::client_ip(&parts, s3.config.trust_forwarded_for);
    if let Some(wait) = ip.and_then(|ip| s3.limits.auth_failures.blocked(ip)) {
        return throttled(wait, &request_id);
    }
    let client = ip.map_or_else(|| "-".to_owned(), |ip| ip.to_string());
    if let Err(wait) = sts.check_rate(&client) {
        return throttled(wait, &request_id);
    }
    let limit = sts.settings().max_request_bytes;
    let form = if parts.method == Method::POST {
        match axum::body::to_bytes(body, limit).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return error_response(
                    &StsError::validation(format!("the request is larger than {limit} bytes")),
                    &request_id,
                );
            }
        }
    } else {
        let query = parts.uri.query().unwrap_or_default();
        if query.len() > limit {
            return error_response(
                &StsError::validation(format!("the request is larger than {limit} bytes")),
                &request_id,
            );
        }
        bytes::Bytes::copy_from_slice(query.as_bytes())
    };
    let request = match parse_request(&form) {
        Ok(request) => request,
        Err(err) => return error_response(&err, &request_id),
    };
    let meta = s3.core.metadata();
    match sts
        .assume_role_with_web_identity(&request, &s3.credentials, meta.as_ref())
        .await
    {
        Ok(assumed) => {
            let session = &assumed.issued.session;
            s3.audit
                .record(
                    AuditEvent::success(
                        Actor::oidc_user(&session.user, ip.map(|ip| ip.to_string())),
                        actions::STS_SESSION_CREATE,
                        &session.access_key_id,
                    )
                    .tenant(&session.tenant_id)
                    .request_id(&request_id)
                    .detail(json!({
                        "role": session.role,
                        "roleArn": assumed.role_arn,
                        "issuer": session.issuer,
                        "subject": session.subject,
                        "sessionName": session.session_name,
                        "expiresAt": session.expires_at.to_rfc3339(),
                    })),
                )
                .await;
            metrics::counter!("jafari_sts_requests_total", "outcome" => "success").increment(1);
            respond(StatusCode::OK, assumed.to_xml(&request_id), &request_id)
        }
        Err((err, identity)) => {
            note_failure(s3, ip, &err, identity.as_deref(), &request.role_arn);
            error_response(&err, &request_id)
        }
    }
}

/// Audit (aggregated) and throttle a refusal.
fn note_failure(
    s3: &S3State,
    ip: Option<IpAddr>,
    err: &StsError,
    user: Option<&str>,
    role_arn: &str,
) {
    let source_ip = ip.map(|ip| ip.to_string());
    let (action, outcome, actor) = if err.is_token_failure() {
        if let Some(ip) = ip
            && s3.limits.auth_failures.record_failure(ip)
        {
            tracing::warn!(%ip, "too many failed authentications; blocking address");
        }
        (
            actions::STS_AUTH,
            AuditOutcome::Failure,
            Actor {
                kind: ActorKind::Anonymous,
                id: None,
                source_ip,
            },
        )
    } else if let (Some(user), "AccessDenied") = (user, err.code) {
        (
            actions::STS_ACCESS,
            AuditOutcome::Denied,
            Actor::oidc_user(user, source_ip),
        )
    } else {
        return;
    };
    let resource: String = role_arn.chars().take(256).collect();
    s3.audit.record_failure(
        FailureKey {
            action,
            outcome,
            actor,
            reason: err.reason.to_owned(),
        },
        None,
        Some(resource),
    );
}
