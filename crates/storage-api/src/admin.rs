//! Control-plane router: health, metrics and the admin API.
//!
//! `/health/*` and `/metrics` are unauthenticated (the listener is meant to be
//! loopback- or cluster-internal); `/admin/v1/*` requires a bearer token.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use storage_auth::CredentialStore;
use storage_auth::credentials::NewKeyRequest;
use storage_core::StorageCore;
use storage_core::governor::{TransferClass, TransferGovernor};
use storage_core::types::{KeyStatus, Role, TenantId, UserId};
use subtle::ConstantTimeEq;

use crate::data::NodeInfo;

pub struct AdminState {
    pub core: Arc<StorageCore>,
    pub credentials: Arc<CredentialStore>,
    pub governor: Arc<TransferGovernor>,
    pub node: Arc<NodeInfo>,
    /// SHA-256 of the admin token; `None` disables `/admin/v1`.
    pub token_hash: Option<[u8; 32]>,
    /// Tenant and user that admin-issued keys belong to (standalone mode).
    pub default_tenant: TenantId,
    pub default_user: UserId,
}

impl AdminState {
    pub fn hash_token(token: &str) -> [u8; 32] {
        Sha256::digest(token.as_bytes()).into()
    }
}

type Shared = Arc<AdminState>;

pub fn admin_router(state: Shared) -> Router {
    let api = Router::new()
        .route("/admin/v1/info", get(info))
        .route("/admin/v1/buckets", get(buckets))
        .route("/admin/v1/access-keys", get(list_keys).post(create_key))
        .route(
            "/admin/v1/access-keys/{id}",
            delete(delete_key).patch(update_key),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token));
    Router::new()
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
        .route("/metrics", get(metrics))
        .merge(api)
        .with_state(state)
}

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message.into() } })),
    )
        .into_response()
}

async fn require_token(State(state): State<Shared>, request: Request, next: Next) -> Response {
    let Some(expected) = state.token_hash else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "AdminApiDisabled",
            "the admin API is disabled; set JAFARI_ADMIN__TOKEN to enable it",
        );
    };
    let provided = bearer(request.headers()).map(AdminState::hash_token);
    let authorized = provided.is_some_and(|hash| bool::from(hash.ct_eq(&expected)));
    if !authorized {
        tracing::warn!(path = %request.uri().path(), "admin API authentication failed");
        return error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized",
            "invalid or missing bearer token",
        );
    }
    next.run(request).await
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn live() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

async fn ready(State(state): State<Shared>) -> Response {
    let metadata = state.core.metadata().ping().await;
    let capacity = state.core.blob_store().capacity().await;
    let ok = metadata.is_ok() && capacity.is_ok();
    let body = json!({
        "status": if ok { "ready" } else { "unavailable" },
        "checks": {
            "metadata": metadata.map(|_| "ok".to_owned()).unwrap_or_else(|e| e.to_string()),
            "storage": match capacity {
                Ok(c) => json!({ "availableBytes": c.available_bytes, "totalBytes": c.total_bytes }),
                Err(e) => json!(e.to_string()),
            },
        }
    });
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(body)).into_response()
}

async fn metrics() -> Response {
    match crate::metrics_exporter::metrics_handle() {
        Some(handle) => (
            [("content-type", "text/plain; version=0.0.4")],
            handle.render(),
        )
            .into_response(),
        None => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "MetricsDisabled",
            "metrics are not enabled",
        ),
    }
}

async fn info(State(state): State<Shared>) -> Response {
    let stats = match state.core.metadata().stats().await {
        Ok(stats) => stats,
        Err(e) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                e.to_string(),
            );
        }
    };
    let capacity = state.core.blob_store().capacity().await.ok();
    Json(json!({
        "product": "Jafari Storage",
        "version": state.node.version,
        "mode": state.node.mode,
        "region": state.node.region,
        "startedAt": state.node.started_at.to_rfc3339(),
        "uptimeSeconds": (chrono::Utc::now() - state.node.started_at).num_seconds(),
        "backends": {
            "metadata": state.core.metadata().backend_name(),
            "blobs": state.core.blob_store().backend_name(),
        },
        "store": {
            "buckets": stats.buckets,
            "objectVersions": stats.object_versions,
            "blobs": stats.blobs,
            "blobBytes": stats.blob_bytes,
            "pendingBlobs": stats.pending_blobs,
            "garbageBlobs": stats.garbage_blobs,
            "multipartUploads": stats.multipart_uploads,
            "outboxBacklog": stats.outbox_backlog,
        },
        "capacity": capacity.map(|c| json!({
            "availableBytes": c.available_bytes,
            "totalBytes": c.total_bytes,
        })),
        "governor": {
            "uploadsInFlight": state.governor.in_flight(TransferClass::Upload),
            "downloadsInFlight": state.governor.in_flight(TransferClass::Download),
            "maxConcurrentUploads": state.governor.limits().max_concurrent_uploads,
            "maxConcurrentDownloads": state.governor.limits().max_concurrent_downloads,
        }
    }))
    .into_response()
}

async fn buckets(State(state): State<Shared>) -> Response {
    match state.core.metadata().list_buckets(None).await {
        Ok(buckets) => Json(json!({
            "buckets": buckets.iter().map(|b| json!({
                "name": b.name,
                "tenantId": b.tenant_id.as_str(),
                "region": b.region,
                "versioning": b.versioning.as_str(),
                "createdAt": b.created_at.to_rfc3339(),
            })).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}

async fn list_keys(State(state): State<Shared>) -> Response {
    match state.credentials.list().await {
        Ok(keys) => Json(json!({
            "accessKeys": keys.iter().map(|k| json!({
                "accessKeyId": k.access_key_id,
                "tenantId": k.tenant_id.as_str(),
                "userId": k.user_id.as_str(),
                "role": k.role.as_str(),
                "status": k.status.as_str(),
                "bucketScope": k.bucket_scope,
                "description": k.description,
                "createdAt": k.created_at.to_rfc3339(),
            })).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateKeyBody {
    role: Option<String>,
    description: Option<String>,
    bucket_scope: Option<Vec<String>>,
}

async fn create_key(State(state): State<Shared>, Json(body): Json<CreateKeyBody>) -> Response {
    let role = match body.role.as_deref().map(Role::parse) {
        None => Role::ReadWrite,
        Some(Some(role)) => role,
        Some(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                "role must be owner, read-write or read-only",
            );
        }
    };
    let issued = state
        .credentials
        .issue(NewKeyRequest {
            tenant_id: state.default_tenant.clone(),
            user_id: state.default_user.clone(),
            role,
            bucket_scope: body.bucket_scope,
            description: body.description,
            fixed: None,
        })
        .await;
    match issued {
        Ok(issued) => (
            StatusCode::CREATED,
            Json(json!({
                "accessKeyId": issued.key.access_key_id,
                "secretAccessKey": issued.secret,
                "role": issued.key.role.as_str(),
                "note": "the secret is shown only once; store it securely",
            })),
        )
            .into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, "InvalidArgument", e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateKeyBody {
    status: String,
}

async fn update_key(
    State(state): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<UpdateKeyBody>,
) -> Response {
    let Some(status) = KeyStatus::parse(&body.status) else {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "status must be active or disabled",
        );
    };
    match state.credentials.set_status(&id, status).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "NoSuchKey", "access key not found"),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}

async fn delete_key(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    match state.credentials.revoke(&id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "NoSuchKey", "access key not found"),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}
