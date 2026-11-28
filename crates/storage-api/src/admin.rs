//! Control-plane router: health, metrics and the admin API.
//!
//! `/health/*` and `/metrics` are unauthenticated (the listener is meant to be
//! loopback- or cluster-internal); `/admin/v1/*` requires a bearer token.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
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
use storage_core::audit::{
    Actor, ActorKind, AuditEvent, AuditLog, AuditOutcome, AuditQuery, AuditRecord, FailureKey,
    actions,
};
use storage_core::governor::{TransferClass, TransferGovernor};
use storage_core::integrity::reference_json;
use storage_core::ports::{Quota, QuotaScope, ScopeUsage};
use storage_core::types::{BlobId, KeyStatus, Role, TenantId, UserId};
use storage_s3::{ClientAddr, RequestLimits};
use subtle::ConstantTimeEq;

use crate::data::NodeInfo;

#[path = "admin_scale.rs"]
mod scale;

pub struct AdminState {
    pub core: Arc<StorageCore>,
    pub credentials: Arc<CredentialStore>,
    pub governor: Arc<TransferGovernor>,
    pub audit: Arc<AuditLog>,
    /// Shared with the data plane: failed admin logins count towards the
    /// same per-address block.
    pub limits: Arc<RequestLimits>,
    pub node: Arc<NodeInfo>,
    /// SHA-256 of the admin token; `None` disables `/admin/v1`.
    pub token_hash: Option<[u8; 32]>,
    /// Tenant and user that admin-issued keys belong to (standalone mode).
    pub default_tenant: TenantId,
    pub default_user: UserId,
    /// KEK provider, when encryption at rest is configured.
    pub keys: Option<Arc<dyn storage_core::ports::KeyProvider>>,
    /// Encrypt new blobs.
    pub encrypt: bool,
    /// Placement (cluster, backends, Smart Cache) of this node.
    pub placement: Option<Arc<storage_cluster::TieredBlobStore>>,
    /// Built web console served under `/console/` (unauthenticated static
    /// files; the console itself asks for the admin token).
    pub console_dir: Option<std::path::PathBuf>,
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
        .route("/admin/v1/audit", get(audit_events))
        .route("/admin/v1/integrity", get(integrity))
        .route("/admin/v1/usage", get(usage))
        .route("/admin/v1/governor", get(governor))
        .route("/admin/v1/intents", get(intents))
        .route(
            "/admin/v1/intents/{name}",
            get(intent_history).put(put_intent),
        )
        .route("/admin/v1/jobs", get(jobs))
        .route("/admin/v1/encryption", get(encryption))
        .route("/admin/v1/reconcile", axum::routing::post(reconcile))
        .route(
            "/admin/v1/encryption/rotate",
            axum::routing::post(rotate_kek),
        )
        .route("/admin/v1/encryption/rewrap", axum::routing::post(rewrap))
        .route("/admin/v1/jobs/{id}/retry", axum::routing::post(retry_job))
        .route(
            "/admin/v1/buckets/{bucket}/quota",
            axum::routing::put(put_bucket_quota).delete(delete_bucket_quota),
        )
        .route(
            "/admin/v1/tenants/{tenant}/quota",
            axum::routing::put(put_tenant_quota).delete(delete_tenant_quota),
        )
        .route(
            "/admin/v1/buckets/{bucket}/lifecycle/run",
            axum::routing::post(run_lifecycle),
        )
        .route("/admin/v1/access-keys", get(list_keys).post(create_key))
        .route(
            "/admin/v1/access-keys/{id}",
            delete(delete_key).patch(update_key),
        )
        .merge(scale::routes())
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token));
    Router::new()
        .route(
            "/console",
            get(|| async { axum::response::Redirect::permanent("/console/") }),
        )
        .route("/console/", get(console_index))
        .route("/console/{*rest}", get(console_file))
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
        .route("/metrics", get(metrics))
        .merge(api)
        .with_state(state)
}

async fn console_index(State(state): State<Shared>) -> Response {
    console_file(State(state), Path(String::new())).await
}

async fn console_file(State(state): State<Shared>, Path(rest): Path<String>) -> Response {
    match &state.console_dir {
        Some(dir) => crate::console::serve(dir, &rest).await,
        None => error(
            StatusCode::NOT_FOUND,
            "ConsoleDisabled",
            "the web console is not enabled on this node (admin.console_dir)",
        ),
    }
}

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message.into() } })),
    )
        .into_response()
}

/// The admin caller's address (the admin listener is private, so the TCP
/// peer is used as is). Never fails.
struct Caller(Option<std::net::IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<ClientAddr>().map(|a| a.0.ip())))
    }
}

impl Caller {
    fn actor(&self) -> Actor {
        Actor::admin_token(self.0.map(|ip| ip.to_string()))
    }
}

async fn require_token(State(state): State<Shared>, request: Request, next: Next) -> Response {
    let ip = request.extensions().get::<ClientAddr>().map(|a| a.0.ip());
    if let Some(wait) = ip.and_then(|ip| state.limits.auth_failures.blocked(ip)) {
        let mut response = error(
            StatusCode::TOO_MANY_REQUESTS,
            "TooManyFailedAttempts",
            "too many failed authentication attempts from your address; try again later",
        );
        if let Ok(value) = wait.as_secs().max(1).to_string().parse() {
            response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, value);
        }
        return response;
    }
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
        if let Some(ip) = ip {
            state.limits.auth_failures.record_failure(ip);
        }
        state.audit.record_failure(
            FailureKey {
                action: actions::ADMIN_AUTH,
                outcome: AuditOutcome::Failure,
                actor: Actor {
                    kind: ActorKind::Anonymous,
                    id: None,
                    source_ip: ip.map(|ip| ip.to_string()),
                },
                reason: if bearer(request.headers()).is_some() {
                    "InvalidToken".into()
                } else {
                    "MissingToken".into()
                },
            },
            None,
            Some(request.uri().path().to_owned()),
        );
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
    // The KEK provider gates readiness only while new blobs are encrypted
    // (without it, every write fails); otherwise it is reported.
    let kms = match &state.keys {
        Some(keys) => Some((keys.name(), keys.health().await)),
        None => None,
    };
    let kms_ok = !state.encrypt || kms.as_ref().is_none_or(|(_, r)| r.is_ok());
    let ok = metadata.is_ok() && capacity.is_ok() && kms_ok;
    let mut checks = json!({
        "metadata": metadata.map(|_| "ok".to_owned()).unwrap_or_else(|e| e.to_string()),
        "storage": match capacity {
            Ok(c) => json!({ "availableBytes": c.available_bytes, "totalBytes": c.total_bytes }),
            Err(e) => json!(e.to_string()),
        },
    });
    if let Some((provider, result)) = kms {
        checks["kms"] = json!({
            "provider": provider,
            "status": result.map(|_| "ok".to_owned()).unwrap_or_else(|e| e.to_string()),
        });
    }
    let body = json!({
        "status": if ok { "ready" } else { "unavailable" },
        "checks": checks,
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

#[derive(Debug, Deserialize)]
struct IntegrityParams {
    /// Continue after this blob id.
    after: Option<String>,
    limit: Option<u32>,
}

/// Health passports overview: counts per state and the damaged blobs with
/// the objects they affect.
async fn integrity(State(state): State<Shared>, Query(params): Query<IntegrityParams>) -> Response {
    let after = match params.after.as_deref().map(BlobId::parse) {
        None => None,
        Some(Some(id)) => Some(id),
        Some(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                "after must be a blob id",
            );
        }
    };
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);
    let result = async {
        let summary = state.core.metadata().blob_health_summary().await?;
        let damaged = state.core.damaged_blobs(after.as_ref(), limit).await?;
        Ok::<_, storage_core::StorageError>((summary, damaged))
    }
    .await;
    match result {
        Ok((summary, damaged)) => Json(json!({
            "summary": summary,
            "damaged": damaged.iter().map(|d| json!({
                "blobId": d.blob.id.as_str(),
                "health": d.blob.health.as_str(),
                "size": d.blob.size,
                "verifiedAt": d.blob.verified_at.map(|t| t.to_rfc3339()),
                "affects": d.references.iter().map(reference_json).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "next": (damaged.len() == limit as usize)
                .then(|| damaged.last().map(|d| d.blob.id.as_str().to_owned()))
                .flatten(),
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

async fn create_key(
    State(state): State<Shared>,
    caller: Caller,
    Json(body): Json<CreateKeyBody>,
) -> Response {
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
        Ok(issued) => {
            state
                .audit
                .record(
                    AuditEvent::success(
                        caller.actor(),
                        actions::ACCESS_KEY_CREATE,
                        &issued.key.access_key_id,
                    )
                    .tenant(&issued.key.tenant_id)
                    .detail(json!({
                        "role": issued.key.role.as_str(),
                        "bucketScope": issued.key.bucket_scope,
                        "description": issued.key.description,
                    })),
                )
                .await;
            (
                StatusCode::CREATED,
                Json(json!({
                    "accessKeyId": issued.key.access_key_id,
                    "secretAccessKey": issued.secret,
                    "role": issued.key.role.as_str(),
                    "note": "the secret is shown only once; store it securely",
                })),
            )
                .into_response()
        }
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
    caller: Caller,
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
        Ok(true) => {
            let action = match status {
                KeyStatus::Active => actions::ACCESS_KEY_ENABLE,
                KeyStatus::Disabled => actions::ACCESS_KEY_DISABLE,
            };
            state
                .audit
                .record(AuditEvent::success(caller.actor(), action, &id))
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "NoSuchKey", "access key not found"),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}

async fn delete_key(
    State(state): State<Shared>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    match state.credentials.revoke(&id).await {
        Ok(true) => {
            state
                .audit
                .record(AuditEvent::success(
                    caller.actor(),
                    actions::ACCESS_KEY_DELETE,
                    &id,
                ))
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "NoSuchKey", "access key not found"),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AuditParams {
    /// RFC 3339 timestamp.
    since: Option<String>,
    /// Exact action or an area prefix (`access-key.` / `access-key.*`).
    action: Option<String>,
    actor_id: Option<String>,
    outcome: Option<String>,
    limit: Option<u32>,
    /// Pagination cursor: `nextBefore` of the previous page.
    before: Option<i64>,
}

pub fn audit_record_json(record: &AuditRecord) -> serde_json::Value {
    let event = &record.event;
    json!({
        "id": record.id,
        "occurredAt": event.occurred_at.to_rfc3339(),
        "actor": {
            "kind": event.actor.kind.as_str(),
            "id": event.actor.id,
            "sourceIp": event.actor.source_ip,
        },
        "tenantId": event.tenant_id.as_ref().map(|t| t.as_str()),
        "action": event.action,
        "resource": event.resource,
        "outcome": event.outcome.as_str(),
        "detail": event.detail,
        "requestId": event.request_id,
    })
}

async fn audit_events(State(state): State<Shared>, Query(params): Query<AuditParams>) -> Response {
    let since = match params
        .since
        .as_deref()
        .map(chrono::DateTime::parse_from_rfc3339)
    {
        None => None,
        Some(Ok(t)) => Some(t.with_timezone(&chrono::Utc)),
        Some(Err(_)) => {
            return error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                "since must be an RFC 3339 timestamp",
            );
        }
    };
    let outcome = match params.outcome.as_deref().map(AuditOutcome::parse) {
        None => None,
        Some(Some(o)) => Some(o),
        Some(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                "outcome must be success, failure or denied",
            );
        }
    };
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);
    // Include failures still being counted in memory.
    if let Err(e) = state.audit.flush().await {
        tracing::warn!(error = %e, "could not flush pending audit failures");
    }
    let query = AuditQuery {
        before_id: params.before,
        since,
        action: params.action,
        actor_id: params.actor_id,
        outcome,
        limit,
    };
    match state.audit.query(&query).await {
        Ok(records) => {
            let next = (records.len() == limit as usize)
                .then(|| records.last().map(|r| r.id))
                .flatten();
            Json(json!({
                "events": records.iter().map(audit_record_json).collect::<Vec<_>>(),
                "nextBefore": next,
            }))
            .into_response()
        }
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LifecycleParams {
    /// Defaults to true: nothing changes unless asked explicitly.
    dry_run: Option<bool>,
    /// Evaluate as of this RFC 3339 time (dry runs only).
    at: Option<String>,
    max_actions: Option<usize>,
}

/// Preview (default) or apply one bucket's lifecycle rules now.
async fn run_lifecycle(
    State(state): State<Shared>,
    caller: Caller,
    Path(bucket): Path<String>,
    Query(params): Query<LifecycleParams>,
) -> Response {
    let dry_run = params.dry_run.unwrap_or(true);
    let now = match params.at.as_deref() {
        None => chrono::Utc::now(),
        Some(_) if !dry_run => {
            return error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                "at is only allowed for dry runs",
            );
        }
        Some(raw) => match chrono::DateTime::parse_from_rfc3339(raw) {
            Ok(t) => t.with_timezone(&chrono::Utc),
            Err(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "InvalidArgument",
                    "at must be an RFC 3339 timestamp",
                );
            }
        },
    };
    let found = match state.core.metadata().get_bucket(&bucket).await {
        Ok(Some(found)) => found,
        Ok(None) => return error(StatusCode::NOT_FOUND, "NoSuchBucket", "bucket not found"),
        Err(e) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                e.to_string(),
            );
        }
    };
    let max = params.max_actions.unwrap_or(1000).clamp(1, 100_000);
    match state.core.run_lifecycle(&found, now, dry_run, max).await {
        Ok(report) => {
            if !dry_run {
                state
                    .audit
                    .record(
                        AuditEvent::success(caller.actor(), actions::LIFECYCLE_RUN, &bucket)
                            .tenant(&found.tenant_id)
                            .detail(serde_json::to_value(&report).unwrap_or_default()),
                    )
                    .await;
            }
            Json(report).into_response()
        }
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            e.to_string(),
        ),
    }
}

fn internal(e: impl std::fmt::Display) -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "InternalError",
        e.to_string(),
    )
}

/// JSON form of a usage row (admin API and CLI).
pub fn usage_json(entry: &ScopeUsage) -> serde_json::Value {
    let mut value = json!({
        "scope": entry.scope.kind(),
        "id": entry.scope.id(),
        "objects": entry.usage.objects,
        "bytes": entry.usage.bytes,
        "deleteMarkers": entry.usage.delete_markers,
        "quota": entry.quota,
    });
    if let Some(name) = &entry.name {
        value["name"] = json!(name);
    }
    if let Some(tenant) = &entry.tenant_id {
        value["tenantId"] = json!(tenant.as_str());
    }
    value
}

/// Logical usage per tenant and bucket, from incremental counters.
async fn usage(State(state): State<Shared>) -> Response {
    match state.core.metadata().list_usage().await {
        Ok(all) => {
            let (tenants, buckets): (Vec<_>, Vec<_>) = all
                .iter()
                .partition(|u| matches!(u.scope, QuotaScope::Tenant(_)));
            Json(json!({
                "tenants": tenants.into_iter().map(usage_json).collect::<Vec<_>>(),
                "buckets": buckets.into_iter().map(usage_json).collect::<Vec<_>>(),
            }))
            .into_response()
        }
        Err(e) => internal(e),
    }
}

async fn bucket_scope(
    state: &AdminState,
    bucket: &str,
) -> Result<(QuotaScope, TenantId), Box<Response>> {
    match state.core.metadata().get_bucket(bucket).await {
        Ok(Some(found)) => Ok((QuotaScope::Bucket(found.id), found.tenant_id)),
        Ok(None) => Err(Box::new(error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            "bucket not found",
        ))),
        Err(e) => Err(Box::new(internal(e))),
    }
}

async fn change_quota(
    state: &AdminState,
    caller: &Caller,
    scope: QuotaScope,
    tenant: TenantId,
    resource: String,
    quota: Option<Quota>,
) -> Response {
    if let Err(e) = state.core.metadata().set_quota(&scope, quota).await {
        return internal(e);
    }
    let action = if quota.is_some() {
        actions::QUOTA_PUT
    } else {
        actions::QUOTA_DELETE
    };
    let mut event = AuditEvent::success(caller.actor(), action, resource).tenant(&tenant);
    if let Some(quota) = quota {
        event = event.detail(serde_json::to_value(quota).unwrap_or_default());
    }
    state.audit.record(event).await;
    match state.core.metadata().scope_usage(&scope).await {
        Ok(entry) if quota.is_some() => Json(usage_json(&entry)).into_response(),
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => internal(e),
    }
}

fn valid_quota(quota: Quota) -> Result<Quota, Box<Response>> {
    if quota.is_unlimited() {
        return Err(Box::new(error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "set maxBytes and/or maxObjects (DELETE removes the quota)",
        )));
    }
    Ok(quota)
}

async fn put_bucket_quota(
    State(state): State<Shared>,
    caller: Caller,
    Path(bucket): Path<String>,
    Json(quota): Json<Quota>,
) -> Response {
    let quota = match valid_quota(quota) {
        Ok(quota) => quota,
        Err(response) => return *response,
    };
    match bucket_scope(&state, &bucket).await {
        Ok((scope, tenant)) => {
            change_quota(
                &state,
                &caller,
                scope,
                tenant,
                format!("bucket:{bucket}"),
                Some(quota),
            )
            .await
        }
        Err(response) => *response,
    }
}

async fn delete_bucket_quota(
    State(state): State<Shared>,
    caller: Caller,
    Path(bucket): Path<String>,
) -> Response {
    match bucket_scope(&state, &bucket).await {
        Ok((scope, tenant)) => {
            change_quota(
                &state,
                &caller,
                scope,
                tenant,
                format!("bucket:{bucket}"),
                None,
            )
            .await
        }
        Err(response) => *response,
    }
}

async fn tenant_exists(state: &AdminState, tenant: &TenantId) -> Result<(), Box<Response>> {
    let known = state
        .core
        .metadata()
        .list_usage()
        .await
        .map_err(|e| Box::new(internal(e)))?
        .iter()
        .any(|u| u.scope == QuotaScope::Tenant(tenant.clone()));
    if known {
        Ok(())
    } else {
        Err(Box::new(error(
            StatusCode::NOT_FOUND,
            "NoSuchTenant",
            "tenant not found",
        )))
    }
}

async fn put_tenant_quota(
    State(state): State<Shared>,
    caller: Caller,
    Path(tenant): Path<String>,
    Json(quota): Json<Quota>,
) -> Response {
    let quota = match valid_quota(quota) {
        Ok(quota) => quota,
        Err(response) => return *response,
    };
    let tenant = TenantId::from_raw(tenant);
    if let Err(response) = tenant_exists(&state, &tenant).await {
        return *response;
    }
    let resource = format!("tenant:{tenant}");
    change_quota(
        &state,
        &caller,
        QuotaScope::Tenant(tenant.clone()),
        tenant,
        resource,
        Some(quota),
    )
    .await
}

async fn delete_tenant_quota(
    State(state): State<Shared>,
    caller: Caller,
    Path(tenant): Path<String>,
) -> Response {
    let tenant = TenantId::from_raw(tenant);
    if let Err(response) = tenant_exists(&state, &tenant).await {
        return *response;
    }
    let resource = format!("tenant:{tenant}");
    change_quota(
        &state,
        &caller,
        QuotaScope::Tenant(tenant.clone()),
        tenant,
        resource,
        None,
    )
    .await
}

/// Adaptive governor state: mode, pressure, smoothed signals, background
/// classes, and transfer slots in use.
async fn governor(State(state): State<Shared>) -> Response {
    let snapshot = state.governor.adaptive().snapshot();
    let limits = state.governor.limits();
    Json(json!({
        "mode": snapshot.mode,
        "pressure": snapshot.pressure,
        "signals": snapshot.signals,
        "sinceSecs": snapshot.since_secs,
        "transitions": snapshot.transitions,
        "uploadShare": snapshot.upload_share,
        "background": snapshot.background,
        "transfers": {
            "uploadsInFlight": state.governor.in_flight(TransferClass::Upload),
            "downloadsInFlight": state.governor.in_flight(TransferClass::Download),
            "maxConcurrentUploads": limits.max_concurrent_uploads,
            "maxConcurrentDownloads": limits.max_concurrent_downloads,
        },
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct TenantParam {
    tenant: Option<String>,
}

impl TenantParam {
    fn tenant(&self, state: &AdminState) -> TenantId {
        self.tenant
            .clone()
            .map(TenantId::from_raw)
            .unwrap_or_else(|| state.default_tenant.clone())
    }
}

/// Intent registry of a tenant (default: the standalone tenant).
async fn intents(State(state): State<Shared>, Query(params): Query<TenantParam>) -> Response {
    match state.core.intent_registry(&params.tenant(&state)).await {
        Ok(registry) => Json(json!({ "intents": registry })).into_response(),
        Err(e) => internal(e),
    }
}

async fn intent_history(
    State(state): State<Shared>,
    Path(name): Path<String>,
    Query(params): Query<TenantParam>,
) -> Response {
    match state
        .core
        .intent_history(&params.tenant(&state), &name)
        .await
    {
        Ok(history) if history.is_empty() => error(
            StatusCode::NOT_FOUND,
            "NoSuchIntent",
            "no policy for this intent",
        ),
        Ok(history) => Json(json!({ "current": history[0], "versions": history })).into_response(),
        Err(e) => internal(e),
    }
}

/// Store a new policy version (body: the policy document).
async fn put_intent(
    State(state): State<Shared>,
    caller: Caller,
    Path(name): Path<String>,
    Query(params): Query<TenantParam>,
    body: String,
) -> Response {
    let tenant = params.tenant(&state);
    match state
        .core
        .put_intent_policy(&tenant, &name, &body, Some("admin-token"))
        .await
    {
        Ok(resolved) => {
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::INTENT_POLICY_PUT, &name)
                        .tenant(&tenant)
                        .detail(json!({ "version": resolved.version })),
                )
                .await;
            Json(resolved).into_response()
        }
        Err(storage_core::StorageError::InvalidArgument(message)) => {
            error(StatusCode::BAD_REQUEST, "InvalidPolicy", message)
        }
        Err(e) => internal(e),
    }
}

#[derive(Debug, Deserialize)]
struct JobsParams {
    state: Option<String>,
    after: Option<i64>,
    limit: Option<u32>,
}

/// Intent jobs: counts per state and a page of jobs.
async fn jobs(State(state): State<Shared>, Query(params): Query<JobsParams>) -> Response {
    use storage_core::ports::{JobFilter, JobState};
    let filter_state = match params.state.as_deref().map(JobState::parse) {
        None => None,
        Some(Some(s)) => Some(s),
        Some(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                "state must be pending, running, done, failed or skipped",
            );
        }
    };
    let meta = state.core.metadata();
    let result = async {
        let counts = meta.job_counts().await?;
        let page = meta
            .list_jobs(&JobFilter {
                state: filter_state,
                version_seq: None,
                after_id: params.after.unwrap_or(0),
                limit: params.limit.unwrap_or(100),
            })
            .await?;
        Ok::<_, storage_core::StorageError>((counts, page))
    }
    .await;
    match result {
        Ok((counts, page)) => Json(json!({
            "counts": counts.into_iter().map(|(s, n)| (s.as_str().to_owned(), n)).collect::<std::collections::BTreeMap<_, _>>(),
            "jobs": page.iter().map(|j| json!({
                "id": j.id,
                "intent": j.job.intent,
                "policyVersion": j.job.policy_version,
                "action": j.job.action,
                "key": j.job.key,
                "versionId": j.job.version_id,
                "state": j.state.as_str(),
                "attempts": j.attempts,
                "notBefore": j.job.not_before.to_rfc3339(),
                "lastError": j.last_error,
                "updatedAt": j.updated_at.to_rfc3339(),
            })).collect::<Vec<_>>(),
            "next": page.last().map(|j| j.id),
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

async fn retry_job(State(state): State<Shared>, Path(id): Path<i64>) -> Response {
    match state.core.metadata().retry_job(id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(
            StatusCode::CONFLICT,
            "NotRetryable",
            "only failed or skipped jobs can be retried",
        ),
        Err(e) => internal(e),
    }
}

/// Encryption at rest: provider, current KEK, blobs and bytes per KEK, and
/// compression savings.
async fn encryption(State(state): State<Shared>) -> Response {
    let meta = state.core.metadata();
    let result = async {
        let usage = meta.key_usage().await?;
        let stats = meta.stats().await?;
        let current = match &state.keys {
            Some(keys) => Some(keys.current_key_id().await?),
            None => None,
        };
        Ok::<_, storage_core::StorageError>((usage, stats, current))
    }
    .await;
    match result {
        Ok((usage, stats, current)) => Json(json!({
            "enabled": state.encrypt,
            "provider": state.keys.as_ref().map(|k| k.name()),
            "currentKeyId": current,
            "keys": usage.iter().map(|(key, blobs, bytes)| json!({
                "keyId": key,
                "blobs": blobs,
                "storedBytes": bytes,
                "current": key.is_some() && key == &current,
            })).collect::<Vec<_>>(),
            "logicalBytes": stats.blob_bytes,
            "storedBytes": stats.stored_bytes,
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

/// Create a new KEK version, then re-wrap a first batch of older data keys
/// (the maintenance loop finishes the rest).
async fn rotate_kek(State(state): State<Shared>, caller: Caller) -> Response {
    let Some(keys) = state.keys.clone() else {
        return error(
            StatusCode::CONFLICT,
            "EncryptionDisabled",
            "no key provider is configured",
        );
    };
    let rotated = match keys.rotate().await {
        Ok(id) => id,
        Err(e) => return internal(e),
    };
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::KEK_ROTATE, &rotated)
                .detail(json!({ "provider": keys.name() })),
        )
        .await;
    match state.core.rewrap_keys(keys.as_ref(), 10_000).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Debug, Deserialize)]
struct RewrapParams {
    limit: Option<u64>,
}

async fn rewrap(State(state): State<Shared>, Query(params): Query<RewrapParams>) -> Response {
    let Some(keys) = state.keys.clone() else {
        return error(
            StatusCode::CONFLICT,
            "EncryptionDisabled",
            "no key provider is configured",
        );
    };
    match state
        .core
        .rewrap_keys(
            keys.as_ref(),
            params.limit.unwrap_or(10_000).clamp(1, 1_000_000),
        )
        .await
    {
        Ok(report) => Json(report).into_response(),
        Err(e) => internal(e),
    }
}

/// Run a reconciliation pass now (reference counts, duplicate blobs).
async fn reconcile(State(state): State<Shared>) -> Response {
    match state.core.reconcile(u64::MAX).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => internal(e),
    }
}
