//! # Jafari Storage — S3-compatible API
//!
//! S3 endpoint on top of [`StorageCore`]: path style (`/{bucket}/{key}`)
//! always, virtual-hosted style (`{bucket}.{domain}/{key}`) for the
//! configured base domains.
//!
//! Request lifecycle:
//!
//! 1. parse the target (bucket, key, sub-resource) from the host and raw URI,
//! 2. identify the S3 operation,
//! 3. authenticate (SigV4 header / presigned / streaming) and authorize,
//! 4. admit the transfer through the resource governor,
//! 5. execute against the core and render the S3 XML response.
//!
//! Every response carries `x-amz-request-id`. Errors use the standard S3 XML
//! error document and status codes.

mod access;
mod auth;
mod cors;
mod error;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
pub mod gateway;
mod handlers;
mod headers;
mod request;
mod security;
mod xml;

use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
use http::{HeaderMap, HeaderValue, Method, Request, Uri};
use storage_auth::CredentialStore;
use storage_core::StorageCore;
use storage_core::audit::AuditLog;
use storage_core::governor::TransferGovernor;

pub use access::PolicyCache;
pub use error::S3Error;
pub use request::{
    Operation, RESERVED_PATH_PREFIXES, normalize_virtual_host_domain, virtual_host_bucket,
};
pub use security::{ClientAddr, RequestLimits, SecureTransport, client_ip};

/// Configuration of the S3 front-end.
#[derive(Debug, Clone)]
pub struct S3Config {
    pub region: String,
    pub max_clock_skew: chrono::Duration,
    /// Maximum size of XML request bodies (DeleteObjects, CompleteMultipartUpload, ...).
    pub max_xml_body: usize,
    /// See `server.trust_forwarded_for`.
    pub trust_forwarded_for: bool,
    /// JTP delivery: how long to wait for an instant rendition (ms; 0 = off).
    pub instant_render_ms: u64,
    /// Base domains for virtual-hosted-style requests (`bucket.<domain>`),
    /// normalized with [`normalize_virtual_host_domain`]. Empty: path style
    /// only.
    pub virtual_host_domains: Vec<String>,
}

impl S3Config {
    /// Whether the request addresses a bucket through its host name. Such
    /// requests belong to S3 whatever their path (a key may start with
    /// `jtp/`), so the data-plane router hands them over before routing.
    pub fn is_virtual_hosted(&self, uri: &Uri, headers: &HeaderMap) -> bool {
        request::request_host(uri, headers)
            .is_some_and(|host| virtual_host_bucket(host, &self.virtual_host_domains).is_some())
    }
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            region: "us-east-1".into(),
            max_clock_skew: chrono::Duration::minutes(15),
            max_xml_body: 4 * 1024 * 1024,
            trust_forwarded_for: false,
            instant_render_ms: 5000,
            virtual_host_domains: Vec::new(),
        }
    }
}

pub struct S3State {
    pub core: Arc<StorageCore>,
    pub credentials: Arc<CredentialStore>,
    pub governor: Arc<TransferGovernor>,
    pub audit: Arc<AuditLog>,
    pub limits: Arc<RequestLimits>,
    /// Parsed bucket policies (see [`access`]).
    pub policies: access::PolicyCache,
    pub config: S3Config,
    /// The STS endpoint (`AssumeRoleWithWebIdentity`), when enabled.
    pub sts: Option<Arc<storage_auth::sts::StsService>>,
}

/// The S3 operation that produced a response (a response extension; the
/// request span is named after it).
#[derive(Debug, Clone, Copy)]
pub struct OperationName(pub &'static str);

/// Build the S3 router. Mount it as the *fallback* of the data-plane router so
/// that protocol prefixes (`/jtp/...`) take precedence.
pub fn router(state: Arc<S3State>) -> Router {
    Router::new().fallback(handle).with_state(state)
}

fn new_request_id() -> String {
    let id = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .to_ascii_uppercase();
    id[..16].to_owned()
}

/// Single entry point for every S3 request.
pub async fn handle(State(state): State<Arc<S3State>>, request: Request<Body>) -> Response {
    let started = Instant::now();
    let request_id = new_request_id();
    let is_head = request.method() == Method::HEAD;
    let (parts, body) = request.into_parts();
    let ip = client_ip(&parts, state.config.trust_forwarded_for);

    let mut cors_bucket = None;
    let mut resource = None;
    let target = request::Target::from_request(
        &parts.uri,
        &parts.headers,
        &state.config.virtual_host_domains,
    );
    let (operation, result) = match target {
        Ok(target) if parts.method == Method::OPTIONS => {
            let resource = target.resource();
            let result = cors::preflight(&state.core, &target, &parts).await;
            (
                "PreflightRequest",
                result.map_err(|e| e.with_resource(resource)),
            )
        }
        Ok(target) => {
            let path = target.resource();
            resource = Some(path.clone());
            cors_bucket = target.bucket.clone();
            match security::check_blocked(&state, ip)
                .and_then(|()| Operation::identify(&parts.method, &target, &parts.headers))
            {
                Ok(operation) => {
                    let ctx = handlers::Ctx {
                        state: &state,
                        target: &target,
                        parts: &parts,
                        request_id: &request_id,
                        client_ip: ip,
                        secure_transport: parts.extensions.get::<SecureTransport>().is_some(),
                    };
                    let result = handlers::dispatch(ctx, operation, body).await;
                    (operation.name(), result.map_err(|e| e.with_resource(path)))
                }
                Err(err) => ("Unknown", Err(err.with_resource(path))),
            }
        }
        Err(err) => ("Unknown", Err(err)),
    };

    // The request span (see storage-api's tracing) learns the operation and
    // the bucket — never the key, which can hold personal data.
    let span = tracing::Span::current();
    if !span.is_disabled() {
        span.record("s3.operation", operation);
        if let Some(bucket) = &cors_bucket {
            span.record("aws.s3.bucket", bucket.as_str());
        }
    }

    let mut response = match result {
        Ok(response) => response,
        Err(err) => {
            security::note_rejection(&state, &parts, ip, resource, &err);
            if err.status.is_server_error() {
                tracing::error!(%request_id, operation, code = err.code, message = %err.message, "S3 request failed");
            } else {
                tracing::debug!(%request_id, operation, code = err.code, "S3 request rejected");
            }
            err.into_response(&request_id, is_head)
        }
    };
    if let Some(bucket) = &cors_bucket {
        cors::decorate(
            &state.core,
            bucket,
            &parts.method,
            &parts.headers,
            &mut response,
        )
        .await;
    }
    response.extensions_mut().insert(OperationName(operation));
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        headers.insert("x-amz-request-id", value.clone());
        headers.insert("x-amz-id-2", value);
    }
    headers.insert(
        http::header::SERVER,
        HeaderValue::from_static("JafariStorage"),
    );

    let status = response.status().as_u16().to_string();
    metrics::counter!("jafari_s3_requests_total", "operation" => operation, "status" => status)
        .increment(1);
    let elapsed = started.elapsed();
    metrics::histogram!("jafari_s3_request_duration_seconds", "operation" => operation)
        .record(elapsed.as_secs_f64());
    // Time to the response head (bodies stream afterwards): the latency
    // signal of the adaptive governor.
    state.governor.adaptive().record_latency(elapsed);
    response
}
