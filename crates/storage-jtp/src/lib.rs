//! # Jafari Transfer Protocol (JTP) resources
//!
//! JTP complements S3 with what S3 cannot express (see
//! `docs/protocols/JTP-SPEC.md`). Every resource here authenticates exactly
//! like S3 (SigV4 header or presigned URL, or anonymously where a bucket
//! policy allows it) and authorizes with the matching S3 action, so JTP can
//! never widen access.
//!
//! | Path | Resource |
//! |---|---|
//! | `/jtp/v1/relations/{bucket}/{key}` | object graph edges (GET list, PUT add, DELETE remove) |
//! | `/jtp/v1/graph/{bucket}/{key}` | bounded traversal |
//! | `/jtp/v1/delete-plan/{bucket}/{key}` | safe deletion: GET plan (dry run), POST execute |
//! | `/jtp/v1/intents[/{name}]` | intent registry and policy history |
//! | `/jtp/v1/manifests/{bucket}/{key}` | media manifest: facts, placeholders, renditions |
//! | `/jtp/v1/delivery/{bucket}/{key}` | adaptive delivery of the best rendition |
//! | `/jtp/v1/chunks/…`, `/jtp/v1/delta/…` | delta transfer with content-defined chunks |
//! | `/jtp/v1/uploads[/{id}…]` | resumable uploads |
//! | `/jtp/v1/prefetch` | prefetch budget for the current load |
//! | `/jtp/v1/search` | full-text, semantic and hybrid search (cursor-paginated) |
//! | `/jtp/v1/health/{bucket}/{key}` | object health passport |

mod error;
mod health;
mod media;
mod relations;
mod search;
mod transfer;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::Bytes;
use http::HeaderValue;
use http::request::Parts;
use http_body_util::BodyExt;
use storage_s3::S3State;
use storage_s3::gateway::{Caller, authenticate_caller};

pub use error::{JtpError, JtpResult};

/// Largest JSON request body.
const MAX_JSON_BODY: usize = 64 * 1024;

/// JTP routes, to be nested in the data-plane router.
pub fn router(state: Arc<S3State>) -> Router {
    Router::new()
        .route(
            "/jtp/v1/relations/{bucket}/{*key}",
            get(relations::list)
                .put(relations::add)
                .delete(relations::remove),
        )
        .route("/jtp/v1/graph/{bucket}/{*key}", get(relations::graph))
        .route("/jtp/v1/intents", get(media::intents))
        .route("/jtp/v1/intents/{name}", get(media::intent))
        .route("/jtp/v1/manifests/{bucket}/{*key}", get(media::manifest))
        .route("/jtp/v1/delivery/{bucket}/{*key}", get(media::delivery))
        .route(
            "/jtp/v1/chunks/query",
            axum::routing::post(transfer::query_chunks),
        )
        .route(
            "/jtp/v1/chunks/{hash}",
            get(transfer::get_chunk).put(transfer::put_chunk),
        )
        .route(
            "/jtp/v1/delta/commit",
            axum::routing::post(transfer::commit_delta),
        )
        .route(
            "/jtp/v1/delta/{bucket}/{*key}",
            get(transfer::delta_manifest),
        )
        .route(
            "/jtp/v1/uploads",
            axum::routing::post(transfer::create_upload),
        )
        .route(
            "/jtp/v1/uploads/{id}",
            get(transfer::upload_status).delete(transfer::abort_upload),
        )
        .route(
            "/jtp/v1/uploads/{id}/parts/{n}",
            axum::routing::put(transfer::upload_part),
        )
        .route(
            "/jtp/v1/uploads/{id}/complete",
            axum::routing::post(transfer::complete_upload),
        )
        .route("/jtp/v1/prefetch", get(transfer::prefetch))
        .route("/jtp/v1/search", get(search::search))
        .route("/jtp/v1/health/{bucket}/{*key}", get(health::passport))
        .route(
            "/jtp/v1/delete-plan/{bucket}/{*key}",
            get(relations::plan).post(relations::execute_plan),
        )
        .with_state(state)
}

pub(crate) fn new_request_id() -> String {
    let id = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .to_ascii_uppercase();
    id[..16].to_owned()
}

/// Finish a request: request id on the response and in error bodies.
pub(crate) fn respond(request_id: &str, result: JtpResult<Response>) -> Response {
    let mut response = match result {
        Ok(response) => response,
        Err(err) => {
            if err.status.is_server_error() {
                tracing::error!(request_id, code = err.code, message = %err.message, "JTP request failed");
            }
            err.with_request_id(request_id).into_response()
        }
    };
    if let Ok(value) = HeaderValue::from_str(request_id) {
        response.headers_mut().insert("x-request-id", value);
    }
    response
}

/// Authenticate the request and keep its parts for later authorization.
pub(crate) async fn caller(
    state: &Arc<S3State>,
    request: axum::extract::Request,
    request_id: &str,
) -> JtpResult<(Caller, Body)> {
    let (parts, body): (Parts, Body) = request.into_parts();
    let caller = authenticate_caller(state, &parts, request_id).await?;
    Ok((caller, body))
}

/// Read a small JSON body.
pub(crate) async fn json_body<T: serde::de::DeserializeOwned>(body: Body) -> JtpResult<T> {
    let limited = http_body_util::Limited::new(body, MAX_JSON_BODY);
    let bytes: Bytes = limited
        .collect()
        .await
        .map_err(|_| {
            JtpError::bad_request(format!(
                "request body must be at most {MAX_JSON_BODY} bytes of JSON"
            ))
        })?
        .to_bytes();
    serde_json::from_slice(&bytes)
        .map_err(|e| JtpError::bad_request(format!("invalid JSON body: {e}")))
}

pub(crate) fn json<T: serde::Serialize>(status: http::StatusCode, value: &T) -> Response {
    (status, axum::Json(value)).into_response()
}

pub use transfer::{prefetch_budget, prefetch_header};
