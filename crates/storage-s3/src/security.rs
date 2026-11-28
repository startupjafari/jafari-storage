//! Client addresses, rate limits and the audit trail of the S3 front-end.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use http::request::Parts;
use storage_auth::throttle::{AuthFailureThrottle, KeyRateLimiter};
use storage_core::audit::{Actor, ActorKind, AuditOutcome, FailureKey, actions};

use crate::S3State;
use crate::error::S3Error;
use crate::request::Operation;

/// The TCP peer of a request, inserted as a request extension by the server.
#[derive(Debug, Clone, Copy)]
pub struct ClientAddr(pub SocketAddr);

/// Marks requests that arrived over the node's own TLS listener (as opposed
/// to TLS terminated by a proxy, which `X-Forwarded-Proto` reports).
#[derive(Debug, Clone, Copy)]
pub struct SecureTransport;

/// Rate limits shared by the data and admin planes.
pub struct RequestLimits {
    /// `None` when per-key limiting is disabled.
    pub per_key: Option<KeyRateLimiter>,
    pub auth_failures: AuthFailureThrottle,
}

/// The address a request came from: the last `X-Forwarded-For` entry when
/// the deployment says a trusted proxy sets it, otherwise the TCP peer.
pub fn client_ip(parts: &Parts, trust_forwarded_for: bool) -> Option<IpAddr> {
    if trust_forwarded_for
        && let Some(ip) = parts
            .headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .next_back()
            .and_then(|last| last.trim().parse().ok())
    {
        return Some(ip);
    }
    parts.extensions.get::<ClientAddr>().map(|a| a.0.ip())
}

/// `503 SlowDown` with a `Retry-After` of at least one second.
pub fn slow_down(retry_after: Duration, message: &str) -> S3Error {
    let secs = retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0);
    let mut err = S3Error::new(http::StatusCode::SERVICE_UNAVAILABLE, "SlowDown", message);
    err.headers
        .push((http::header::RETRY_AFTER, secs.max(1).to_string()));
    err
}

/// Apply the per-key rate limit to an authenticated caller.
pub fn check_key_rate(state: &S3State, access_key_id: &str) -> Result<(), S3Error> {
    let Some(limiter) = &state.limits.per_key else {
        return Ok(());
    };
    limiter.check(access_key_id).map_err(|wait| {
        metrics::counter!("jafari_rate_limited_total", "reason" => "key").increment(1);
        slow_down(wait, "Please reduce your request rate.")
    })
}

/// Reject requests from an address that is serving an auth-failure block.
pub fn check_blocked(state: &S3State, ip: Option<IpAddr>) -> Result<(), S3Error> {
    let Some(wait) = ip.and_then(|ip| state.limits.auth_failures.blocked(ip)) else {
        return Ok(());
    };
    metrics::counter!("jafari_rate_limited_total", "reason" => "auth-failures").increment(1);
    Err(slow_down(
        wait,
        "Too many failed authentication attempts from your address; try again later.",
    ))
}

/// Codes that mean "these credentials are wrong" — what credential guessing
/// produces, as opposed to a valid caller lacking permission.
fn is_credential_failure(code: &str) -> bool {
    matches!(
        code,
        "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "InvalidToken"
    )
}

/// Audit and throttle a rejected request.
pub fn note_rejection(
    state: &S3State,
    parts: &Parts,
    ip: Option<IpAddr>,
    resource: Option<String>,
    err: &S3Error,
) {
    let outcome = match err.code {
        "InvalidAccessKeyId"
        | "SignatureDoesNotMatch"
        | "AuthorizationHeaderMalformed"
        | "RequestTimeTooSkewed"
        | "InvalidToken"
        | "ExpiredToken"
        | "InvalidPolicyDocument" => AuditOutcome::Failure,
        "AccessDenied" => AuditOutcome::Denied,
        _ => return,
    };
    if is_credential_failure(err.code)
        && let Some(ip) = ip
        && state.limits.auth_failures.record_failure(ip)
    {
        tracing::warn!(%ip, "too many failed authentications; blocking address");
    }
    // The access key the request *claims*; POST forms carry it in the body,
    // which is gone by now.
    let claimed = storage_auth::sigv4::parse(parts)
        .ok()
        .flatten()
        .map(|signed| signed.access_key_id);
    let reason = match outcome {
        AuditOutcome::Denied => {
            let mut message = err.message.clone();
            message.truncate(160);
            message
        }
        _ => err.code.to_owned(),
    };
    state.audit.record_failure(
        FailureKey {
            action: match outcome {
                AuditOutcome::Denied => actions::S3_ACCESS,
                _ => actions::S3_AUTH,
            },
            outcome,
            actor: Actor {
                kind: if claimed.is_some() {
                    ActorKind::AccessKey
                } else {
                    ActorKind::Anonymous
                },
                id: claimed,
                source_ip: ip.map(|ip| ip.to_string()),
            },
            reason,
        },
        None,
        resource,
    );
}

/// Operations that change bucket administration and are always audited.
pub fn audited_action(operation: Operation) -> Option<&'static str> {
    Some(match operation {
        Operation::CreateBucket => actions::BUCKET_CREATE,
        Operation::DeleteBucket => actions::BUCKET_DELETE,
        Operation::PutBucketVersioning => actions::BUCKET_VERSIONING_PUT,
        Operation::PutBucketCors => actions::BUCKET_CORS_PUT,
        Operation::DeleteBucketCors => actions::BUCKET_CORS_DELETE,
        Operation::PutBucketPolicy => actions::BUCKET_POLICY_PUT,
        Operation::DeleteBucketPolicy => actions::BUCKET_POLICY_DELETE,
        Operation::PutBucketLifecycle => actions::BUCKET_LIFECYCLE_PUT,
        Operation::DeleteBucketLifecycle => actions::BUCKET_LIFECYCLE_DELETE,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(xff: Option<&str>, peer: Option<&str>) -> Parts {
        let mut request = http::Request::builder().uri("/b/k");
        if let Some(xff) = xff {
            request = request.header("x-forwarded-for", xff);
        }
        let (mut parts, ()) = request.body(()).unwrap().into_parts();
        if let Some(peer) = peer {
            parts.extensions.insert(ClientAddr(peer.parse().unwrap()));
        }
        parts
    }

    #[test]
    fn client_address_resolution() {
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        let p = parts(Some("198.51.100.1, 203.0.113.9"), Some("127.0.0.1:5000"));
        assert_eq!(client_ip(&p, false), ip("127.0.0.1"));
        assert_eq!(client_ip(&p, true), ip("203.0.113.9"));
        // Garbage in the header falls back to the peer.
        let p = parts(Some("not-an-ip"), Some("10.0.0.1:1"));
        assert_eq!(client_ip(&p, true), ip("10.0.0.1"));
        assert_eq!(client_ip(&parts(None, None), true), None);
    }

    #[test]
    fn slow_down_rounds_retry_after_up() {
        let err = slow_down(Duration::from_millis(1500), "x");
        assert_eq!(err.status, http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.headers[0].1, "2");
        assert_eq!(slow_down(Duration::ZERO, "x").headers[0].1, "1");
    }
}
