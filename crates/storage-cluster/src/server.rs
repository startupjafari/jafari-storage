//! The internal API other nodes call (separate listener, HMAC-signed
//! requests; see [`crate::auth`]). It only ever serves this node's own
//! copies, so requests cannot bounce between nodes.
//!
//! | Endpoint | Purpose |
//! |---|---|
//! | `GET /internal/v1/health` | node id |
//! | `GET /internal/v1/blobs/{id}/stored` | stored bytes of the local copy |
//! | `GET /internal/v1/blobs/{id}?offset=&length=&verify=` | plaintext (range) of the local copy |
//! | `PUT /internal/v1/blobs/{id}` | receive a copy in stored form: verify, place, record |
//! | `DELETE /internal/v1/blobs/{id}` | drop the local copy and its record |

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::TryStreamExt;
use http::StatusCode;
use serde::Deserialize;
use storage_core::errors::StorageError;
use storage_core::ports::{BlobStore, LocationState, ReadRange};
use storage_core::types::{BlobId, BlobState};

use crate::auth;
use crate::tiered::TieredBlobStore;

#[derive(Clone)]
pub struct InternalState {
    pub store: Arc<TieredBlobStore>,
    pub secret: Arc<Vec<u8>>,
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, message.into()).into_response()
}

fn storage_error(err: &StorageError) -> Response {
    match err {
        StorageError::Integrity { .. } => error(StatusCode::UNPROCESSABLE_ENTITY, err.to_string()),
        StorageError::InsufficientStorage => {
            error(StatusCode::INSUFFICIENT_STORAGE, err.to_string())
        }
        _ => error(StatusCode::SERVICE_UNAVAILABLE, err.to_string()),
    }
}

async fn authenticate(
    State(state): State<InternalState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let header = request
        .headers()
        .get(auth::HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    match auth::verify(&state.secret, header, request.method().as_str(), &path) {
        Some(_) => next.run(request).await,
        None => {
            metrics::counter!("jafari_cluster_auth_failures_total").increment(1);
            error(StatusCode::UNAUTHORIZED, "cluster authentication failed")
        }
    }
}

pub fn router(state: InternalState) -> Router {
    Router::new()
        .route("/internal/v1/health", get(health))
        .route("/internal/v1/blobs/{id}/stored", get(get_stored))
        .route(
            "/internal/v1/blobs/{id}",
            get(read).put(receive).delete(drop_copy),
        )
        .layer(middleware::from_fn_with_state(state.clone(), authenticate))
        .with_state(state)
}

// The error is the handler's response itself.
#[allow(clippy::result_large_err)]
fn blob_id(raw: &str) -> Result<BlobId, Response> {
    BlobId::parse(raw).ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid blob id"))
}

async fn health(State(state): State<InternalState>) -> Response {
    axum::Json(serde_json::json!({ "node": state.store.config().node.id })).into_response()
}

async fn get_stored(State(state): State<InternalState>, Path(id): Path<String>) -> Response {
    let id = match blob_id(&id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    match state.store.local().stored(&id).await {
        Ok(Some((len, stream))) => Response::builder()
            .header("content-length", len)
            .header("content-type", "application/octet-stream")
            .body(Body::from_stream(stream))
            .expect("valid response"),
        Ok(None) => error(StatusCode::NOT_FOUND, "no local copy"),
        Err(err) => storage_error(&err),
    }
}

#[derive(Deserialize)]
struct ReadQuery {
    offset: Option<u64>,
    length: Option<u64>,
    #[serde(default)]
    verify: bool,
}

async fn read(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Query(q): Query<ReadQuery>,
) -> Response {
    let id = match blob_id(&id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let blob = match state.store.meta().get_blob(&id).await {
        Ok(Some(blob)) => blob,
        Ok(None) => return error(StatusCode::NOT_FOUND, "unknown blob"),
        Err(err) => return storage_error(&err),
    };
    match state.store.local().exists(&id).await {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::NOT_FOUND, "no local copy"),
        Err(err) => return storage_error(&err),
    }
    let range = match (q.offset, q.length) {
        (Some(offset), Some(length)) => Some(ReadRange { offset, length }),
        _ => None,
    };
    match state
        .store
        .local()
        .open(&blob.segment(), range, q.verify)
        .await
    {
        Ok(stream) => Response::builder()
            .header("content-type", "application/octet-stream")
            .body(Body::from_stream(stream))
            .expect("valid response"),
        Err(err) => storage_error(&err),
    }
}

async fn receive(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let id = match blob_id(&id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let blob = match state.store.meta().get_blob(&id).await {
        Ok(Some(blob)) if blob.state != BlobState::Deleting => blob,
        Ok(_) => return error(StatusCode::CONFLICT, "blob is unknown or being deleted"),
        Err(err) => return storage_error(&err),
    };
    let stream = Box::pin(
        body.into_data_stream()
            .map_err(|e| StorageError::Body(e.to_string())),
    );
    let stored = match state.store.local().import(&blob.segment(), stream).await {
        Ok(n) => n,
        Err(err) => return storage_error(&err),
    };
    let me = state.store.me().clone();
    let meta = state.store.meta();
    if let Err(err) = meta.put_location(&id, &me, LocationState::Ok).await {
        // The blob went away meanwhile: do not keep an orphan.
        let _ = state.store.local().delete(&id).await;
        return storage_error(&err);
    }
    let _ = meta
        .mark_location_verified(&id, &me, LocationState::Ok, chrono::Utc::now())
        .await;
    axum::Json(serde_json::json!({ "storedSize": stored })).into_response()
}

async fn drop_copy(State(state): State<InternalState>, Path(id): Path<String>) -> Response {
    let id = match blob_id(&id) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let me = state.store.me().clone();
    if let Err(err) = state.store.meta().remove_location(&id, &me).await {
        return storage_error(&err);
    }
    state.store.l1().remove(&id);
    state.store.l2().remove(&id);
    match state.store.local().delete(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => storage_error(&err),
    }
}
