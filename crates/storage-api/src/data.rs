//! Data-plane router: S3 + JTP.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Instant;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use futures::FutureExt;
use serde_json::json;
use storage_s3::S3State;

/// Static facts about this node, shared by the data and admin surfaces.
#[derive(Debug, Clone)]
pub struct NodeInfo {
    pub version: &'static str,
    pub mode: &'static str,
    pub region: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone)]
struct DataState {
    s3: Arc<S3State>,
    node: Arc<NodeInfo>,
}

/// Build the public data-plane router.
pub fn data_router(s3: Arc<S3State>, node: Arc<NodeInfo>) -> Router {
    let state = DataState {
        s3: s3.clone(),
        node,
    };
    let jtp = Router::new()
        .route("/", any(root))
        .route("/jtp/v1/capabilities", get(capabilities))
        .route(
            "/jtp/v1/health",
            get(|| async { Json(json!({"status": "ok"})) }),
        )
        .route("/jtp/{*rest}", any(jtp_not_found))
        .with_state(state)
        .merge(storage_jtp::router(s3.clone()));
    jtp.merge(storage_s3::router(s3.clone()))
        .layer(middleware::from_fn_with_state(s3, virtual_hosted))
        .layer(middleware::from_fn(access_log))
        .layer(middleware::from_fn(catch_panic))
}

/// `/` is S3 (`ListBuckets`), except for STS requests when the STS
/// endpoint is enabled (see [`crate::sts::is_sts_request`]).
async fn root(State(state): State<DataState>, request: Request) -> Response {
    if let Some(sts) = &state.s3.sts
        && crate::sts::is_sts_request(&request)
    {
        return crate::sts::handle(&state.s3, sts, request).await;
    }
    storage_s3::handle(State(state.s3.clone()), request).await
}

/// Virtual-hosted-style requests (`bucket.<domain>/key`) address a bucket
/// whatever their path: a key such as `jtp/v1/capabilities` is an object,
/// not a protocol endpoint. They go straight to S3; the protocol prefixes
/// apply to path-style requests only.
async fn virtual_hosted(State(s3): State<Arc<S3State>>, request: Request, next: Next) -> Response {
    if s3
        .config
        .is_virtual_hosted(request.uri(), request.headers())
    {
        return storage_s3::handle(State(s3), request).await;
    }
    next.run(request).await
}

/// JTP capability negotiation. Features are reported as available only once
/// they are implemented and tested — clients fall back to S3 otherwise.
async fn capabilities(State(state): State<DataState>) -> Json<serde_json::Value> {
    let limits = state.s3.core.limits();
    let search = state.s3.core.search_settings();
    Json(json!({
        "protocol": "jtp",
        "protocolVersion": "1.0",
        "server": {
            "product": "Jafari Storage",
            "version": state.node.version,
            "mode": state.node.mode,
            "region": state.node.region,
        },
        "features": {
            "s3": true,
            "resumableUpload": true,
            "deltaTransfer": true,
            "adaptiveDelivery": true,
            "intentPolicies": true,
            "intentMetadata": true,
            "objectGraph": true,
            "mediaManifest": true,
            "semanticSearch": search.is_some(),
            "objectHealth": true,
            "http3": false
        },
        "chunking": {
            "algorithm": "jtp-fastcdc-v1",
            "hash": "blake3",
            "minSize": 262_144,
            "avgSize": 1_048_576,
            "maxSize": 4_194_304,
        },
        "prefetch": true,
        "search": search.map(|s| json!({
            "modes": if s.embedder.is_some() { json!(["text", "semantic", "hybrid"]) } else { json!(["text"]) },
            "embedder": s.embedder.as_ref().map(|e| e.model()),
            "maxLimit": storage_core::search::SEARCH_MAX_LIMIT,
            "maxResults": storage_core::search::SEARCH_MAX_RESULTS,
        })),
        "cache": { "etag": true, "immutableVariants": true, "immutableChunks": true },
        "limits": {
            "maxObjectSize": limits.max_object_size,
            "maxPartSize": limits.max_part_size,
            "minPartSize": limits.min_part_size,
            "maxParts": limits.max_parts,
        }
    }))
}

async fn jtp_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": {
                "code": "NotFound",
                "message": "unknown JTP endpoint; see /jtp/v1/capabilities"
            }
        })),
    )
        .into_response()
}

/// Structured access log. Deliberately logs the path only — never the query
/// string, which can carry presigned-URL signatures and credentials.
async fn access_log(request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let request_id = response
        .headers()
        .get("x-amz-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_owned();
    tracing::info!(
        target: "jafari::access",
        %method,
        %path,
        status = response.status().as_u16(),
        latency_ms = started.elapsed().as_secs_f64() * 1000.0,
        %request_id,
        "request"
    );
    response
}

/// Turn a panicking handler into a 500 instead of a dropped connection.
async fn catch_panic(request: Request, next: Next) -> Response {
    match AssertUnwindSafe(next.run(request)).catch_unwind().await {
        Ok(response) => response,
        Err(_) => {
            tracing::error!("request handler panicked");
            metrics::counter!("jafari_handler_panics_total").increment(1);
            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header("content-type", "application/xml")
                .body(Body::from(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Error><Code>InternalError</Code>\
                     <Message>We encountered an internal error. Please try again.</Message></Error>",
                ))
                .expect("valid response")
        }
    }
}
