//! Stage 5 admin API: cluster, external backends, migrations, residency,
//! Smart Cache, search, and object browsing for the console.

// Handlers return early with a ready response.
#![allow(clippy::result_large_err)]

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::json;
use storage_cluster::backends::{client_for, seal_aad};
use storage_cluster::residency::{ResidencyRule, valid_label};
use storage_core::audit::{AuditEvent, actions};
use storage_core::object::ListObjectsQuery;
use storage_core::ports::{
    BackendRecord, BucketConfigKind, Location, LocationState, MigrationMode, MigrationRecord,
    MigrationState, NodeState, SearchFilter,
};
use storage_core::search::SearchMode;
use storage_core::types::{Bucket, RequestContext, TenantId};

use super::{Caller, Shared, error, internal};

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/admin/v1/cluster", get(cluster))
        .route("/admin/v1/cluster/nodes/{id}/state", post(node_state))
        .route("/admin/v1/cluster/transcoding", get(transcoding))
        .route(
            "/admin/v1/backends",
            get(list_backends).post(create_backend),
        )
        .route(
            "/admin/v1/backends/{id}",
            get(get_backend)
                .patch(update_backend)
                .delete(delete_backend),
        )
        .route("/admin/v1/backends/{id}/check", post(check_backend))
        .route(
            "/admin/v1/migrations",
            get(list_migrations).post(start_migration),
        )
        .route("/admin/v1/migrations/{id}", get(get_migration))
        .route(
            "/admin/v1/migrations/{id}/{action}",
            post(control_migration),
        )
        .route(
            "/admin/v1/buckets/{bucket}/residency",
            get(get_residency)
                .put(put_residency)
                .delete(delete_residency),
        )
        .route("/admin/v1/buckets/{bucket}/objects", get(list_objects))
        .route("/admin/v1/buckets/{bucket}/object", get(object_detail))
        .route("/admin/v1/cache", get(cache))
        .route("/admin/v1/cache/purge", post(purge_cache))
        .route("/admin/v1/search", get(search_status))
        .route("/admin/v1/search/reindex", post(reindex))
        .route("/admin/v1/search/query", get(search_query))
}

fn storage_error(e: storage_core::errors::StorageError) -> Response {
    use storage_core::errors::StorageError as E;
    match &e {
        E::InvalidArgument(_) => error(StatusCode::BAD_REQUEST, "InvalidArgument", e.to_string()),
        E::NoSuchBucket { .. } => error(StatusCode::NOT_FOUND, "NoSuchBucket", e.to_string()),
        E::NoSuchKey { .. } | E::NoSuchVersion { .. } => {
            error(StatusCode::NOT_FOUND, "NoSuchKey", e.to_string())
        }
        E::Unavailable(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Unavailable",
            e.to_string(),
        ),
        E::NotImplemented(_) => error(StatusCode::NOT_IMPLEMENTED, "NotImplemented", e.to_string()),
        _ => internal(e),
    }
}

fn placement(
    state: &Shared,
) -> Result<&std::sync::Arc<storage_cluster::TieredBlobStore>, Response> {
    state.placement.as_ref().ok_or_else(|| {
        error(
            StatusCode::NOT_IMPLEMENTED,
            "NotImplemented",
            "placement is not configured on this node",
        )
    })
}

async fn bucket(state: &Shared, name: &str) -> Result<Bucket, Response> {
    match state.core.metadata().get_bucket(name).await {
        Ok(Some(b)) => Ok(b),
        Ok(None) => Err(error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("no bucket {name}"),
        )),
        Err(e) => Err(internal(e)),
    }
}

// ---- cluster --------------------------------------------------------------

async fn cluster(State(state): State<Shared>) -> Response {
    let store = match placement(&state) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let meta = state.core.metadata();
    let (nodes, usage) = match (meta.list_nodes().await, meta.location_usage().await) {
        (Ok(n), Ok(u)) => (n, u),
        (Err(e), _) | (_, Err(e)) => return internal(e),
    };
    let config = store.config();
    Json(json!({
        "enabled": config.cluster,
        "node": {
            "id": config.node.id,
            "zone": config.node.zone,
            "jurisdiction": config.node.jurisdiction,
            "url": config.node.url,
        },
        "replicas": config.replicas,
        "writeQuorum": config.write_quorum,
        "nodeTimeoutSecs": store.view().timeout().as_secs(),
        "nodes": nodes.iter().map(|n| {
            let mut v = serde_json::to_value(n).unwrap_or_default();
            v["live"] = json!(store.view().is_live(n));
            v
        }).collect::<Vec<_>>(),
        "locations": usage,
    }))
    .into_response()
}

/// Transcoding of existing blobs on this node: the policies in force, the
/// blobs whose layout differs from them (by from → to layout, counted by
/// the last complete sweep and the one in progress; with
/// `cluster.transcode_paused` this is a dry run) and the work done.
async fn transcoding(State(state): State<Shared>) -> Response {
    let store = match placement(&state) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let config = store.config();
    let erasure = &config.erasure;
    let mut classes: Vec<(&String, String)> = erasure
        .classes
        .iter()
        .map(|(class, policy)| (class, policy.to_string()))
        .collect();
    classes.sort();
    let status = store.transcoding().snapshot();
    Json(json!({
        "cluster": config.cluster,
        "node": config.node.id,
        "policies": {
            "default": erasure.default.to_string(),
            "classes": classes
                .into_iter()
                .map(|(class, policy)| (class.clone(), json!(policy)))
                .collect::<serde_json::Map<_, _>>(),
            "replicas": config.replicas,
            "minBytes": erasure.min_bytes,
        },
        "status": status,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct NodeStateBody {
    state: String,
}

async fn node_state(
    State(state): State<Shared>,
    caller: Caller,
    Path(id): Path<String>,
    Json(body): Json<NodeStateBody>,
) -> Response {
    let Some(target) = NodeState::parse(&body.state) else {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "state is active, draining or removed",
        );
    };
    match state.core.metadata().set_node_state(&id, target).await {
        Ok(true) => {
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::NODE_STATE, &id)
                        .detail(json!({ "state": target.as_str() })),
                )
                .await;
            Json(json!({ "id": id, "state": target })).into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "NoSuchNode", format!("no node {id}")),
        Err(e) => internal(e),
    }
}

// ---- backends ---------------------------------------------------------------

fn backend_json(b: &BackendRecord) -> serde_json::Value {
    json!({
        "id": b.id,
        "name": b.name,
        "kind": b.kind,
        "endpoint": b.endpoint,
        "region": b.region,
        "bucket": b.bucket,
        "prefix": b.prefix,
        "pathStyle": b.path_style,
        "accessKey": b.access_key,
        "jurisdiction": b.jurisdiction,
        "enabled": b.enabled,
        "createdAt": b.created_at.to_rfc3339(),
    })
}

async fn list_backends(State(state): State<Shared>) -> Response {
    match state.core.metadata().list_backends().await {
        Ok(list) => Json(json!({ "backends": list.iter().map(backend_json).collect::<Vec<_>>() }))
            .into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NewBackend {
    name: String,
    kind: String,
    endpoint: String,
    #[serde(default = "default_region")]
    region: String,
    bucket: String,
    #[serde(default)]
    prefix: String,
    #[serde(default = "default_true")]
    path_style: bool,
    access_key: String,
    secret_key: String,
    jurisdiction: String,
    /// Skip the connectivity check (e.g. the backend is not reachable yet).
    #[serde(default)]
    skip_check: bool,
}

fn default_region() -> String {
    "us-east-1".into()
}
fn default_true() -> bool {
    true
}

async fn create_backend(
    State(state): State<Shared>,
    caller: Caller,
    Json(body): Json<NewBackend>,
) -> Response {
    let store = match placement(&state) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if !valid_label(&body.name) {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "name: 1-32 of [a-z0-9-]",
        );
    }
    if !storage_backends::KINDS.contains(&body.kind.as_str()) {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            format!("kind is one of {}", storage_backends::KINDS.join(", ")),
        );
    }
    if !valid_label(&body.jurisdiction) {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "jurisdiction: 1-32 of [a-z0-9-]",
        );
    }
    if body.bucket.is_empty() || body.access_key.is_empty() || body.secret_key.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "bucket, accessKey and secretKey are required",
        );
    }
    let id = format!("bk{}", &uuid::Uuid::new_v4().simple().to_string()[..14]);
    let sealed = match store
        .backends()
        .sealer()
        .seal(&seal_aad(&id), &body.secret_key)
    {
        Ok(s) => s,
        Err(e) => return internal(e),
    };
    let record = BackendRecord {
        id: id.clone(),
        name: body.name.clone(),
        kind: body.kind,
        endpoint: body.endpoint,
        region: body.region,
        bucket: body.bucket,
        prefix: body.prefix,
        path_style: body.path_style,
        access_key: body.access_key,
        sealed_secret: sealed,
        jurisdiction: body.jurisdiction,
        enabled: true,
        created_at: chrono::Utc::now(),
    };
    if !body.skip_check {
        let check = match client_for(&record, body.secret_key) {
            Ok(client) => client.check().await,
            Err(e) => Err(e),
        };
        if let Err(e) = check {
            return error(StatusCode::BAD_GATEWAY, "BackendUnreachable", e.to_string());
        }
    }
    if let Err(e) = state.core.metadata().insert_backend(&record).await {
        return storage_error(e);
    }
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::BACKEND_CREATE, &record.name).detail(
                json!({ "id": id, "kind": record.kind, "endpoint": record.endpoint,
                                "jurisdiction": record.jurisdiction }),
            ),
        )
        .await;
    (StatusCode::CREATED, Json(backend_json(&record))).into_response()
}

async fn get_backend(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let meta = state.core.metadata();
    match meta.get_backend(&id).await {
        Ok(Some(b)) => {
            let loc = Location::Backend(b.id.clone()).to_string();
            let usage = meta
                .location_usage()
                .await
                .ok()
                .and_then(|u| u.into_iter().find(|l| l.location == loc));
            let mut v = backend_json(&b);
            v["usage"] = json!(usage);
            Json(v).into_response()
        }
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "NoSuchBackend",
            format!("no backend {id}"),
        ),
        Err(e) => internal(e),
    }
}

async fn check_backend(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let store = match placement(&state) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let resolved = match state.core.metadata().get_backend(&id).await {
        Ok(Some(b)) => b.id,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "NoSuchBackend",
                format!("no backend {id}"),
            );
        }
        Err(e) => return internal(e),
    };
    store.backends().invalidate(&resolved);
    match store.backends().get(&resolved).await {
        Ok((client, _)) => match client.check().await {
            Ok(()) => Json(json!({ "id": resolved, "reachable": true })).into_response(),
            Err(e) => Json(json!({ "id": resolved, "reachable": false, "error": e.to_string() }))
                .into_response(),
        },
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct BackendPatch {
    enabled: bool,
}

async fn update_backend(
    State(state): State<Shared>,
    caller: Caller,
    Path(id): Path<String>,
    Json(body): Json<BackendPatch>,
) -> Response {
    let meta = state.core.metadata();
    let Ok(Some(b)) = meta.get_backend(&id).await else {
        return error(
            StatusCode::NOT_FOUND,
            "NoSuchBackend",
            format!("no backend {id}"),
        );
    };
    match meta.set_backend_enabled(&b.id, body.enabled).await {
        Ok(_) => {
            if let Some(store) = &state.placement {
                store.backends().invalidate(&b.id);
            }
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::BACKEND_UPDATE, &b.name)
                        .detail(json!({ "enabled": body.enabled })),
                )
                .await;
            Json(json!({ "id": b.id, "enabled": body.enabled })).into_response()
        }
        Err(e) => internal(e),
    }
}

async fn delete_backend(
    State(state): State<Shared>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let meta = state.core.metadata();
    let Ok(Some(b)) = meta.get_backend(&id).await else {
        return error(
            StatusCode::NOT_FOUND,
            "NoSuchBackend",
            format!("no backend {id}"),
        );
    };
    match meta.delete_backend(&b.id).await {
        Ok(true) => {
            if let Some(store) = &state.placement {
                store.backends().invalidate(&b.id);
            }
            state
                .audit
                .record(AuditEvent::success(
                    caller.actor(),
                    actions::BACKEND_DELETE,
                    &b.name,
                ))
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => error(
            StatusCode::CONFLICT,
            "BackendInUse",
            "the backend still holds copies or has an unfinished migration; recall the data first",
        ),
        Err(e) => internal(e),
    }
}

// ---- migrations -------------------------------------------------------------

async fn list_migrations(State(state): State<Shared>) -> Response {
    match state.core.metadata().list_migrations(200).await {
        Ok(list) => Json(json!({ "migrations": list })).into_response(),
        Err(e) => internal(e),
    }
}

async fn get_migration(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    match state.core.metadata().get_migration(&id).await {
        Ok(Some(m)) => Json(m).into_response(),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "NoSuchMigration",
            format!("no migration {id}"),
        ),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMigration {
    bucket: String,
    #[serde(default)]
    prefix: String,
    backend: String,
    mode: String,
}

async fn start_migration(
    State(state): State<Shared>,
    caller: Caller,
    Json(body): Json<NewMigration>,
) -> Response {
    if let Err(r) = placement(&state) {
        return r;
    }
    let meta = state.core.metadata();
    let Some(mode) = MigrationMode::parse(&body.mode) else {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "mode is copy, move or recall",
        );
    };
    let bucket = match bucket(&state, &body.bucket).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let backend = match meta.get_backend(&body.backend).await {
        Ok(Some(b)) if b.enabled => b,
        Ok(Some(_)) => {
            return error(
                StatusCode::CONFLICT,
                "BackendDisabled",
                "the backend is disabled",
            );
        }
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "NoSuchBackend",
                format!("no backend {}", body.backend),
            );
        }
        Err(e) => return internal(e),
    };
    if mode != MigrationMode::Recall
        && let Ok(Some(doc)) = meta
            .get_bucket_config(&bucket.id, BucketConfigKind::Residency)
            .await
        && let Ok(rule) = ResidencyRule::parse(&doc)
        && !rule.allows(&backend.jurisdiction)
    {
        return error(
            StatusCode::CONFLICT,
            "ResidencyViolation",
            format!(
                "bucket {} may only keep data in {:?}; backend {} is in {}",
                bucket.name, rule.allowed, backend.name, backend.jurisdiction
            ),
        );
    }
    let now = chrono::Utc::now();
    let record = MigrationRecord {
        id: format!("mig{}", &uuid::Uuid::new_v4().simple().to_string()[..14]),
        tenant_id: bucket.tenant_id.clone(),
        bucket_id: bucket.id.clone(),
        bucket: bucket.name.clone(),
        prefix: body.prefix,
        backend_id: backend.id.clone(),
        mode,
        state: MigrationState::Running,
        cursor: 0,
        objects: 0,
        blobs: 0,
        bytes: 0,
        skipped: 0,
        error: None,
        created_by: caller.actor().id,
        created_at: now,
        updated_at: now,
    };
    if let Err(e) = meta.insert_migration(&record).await {
        return internal(e);
    }
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::MIGRATION_START, &record.id)
                .tenant(&bucket.tenant_id)
                .detail(json!({ "bucket": bucket.name, "prefix": record.prefix,
                                "backend": backend.name, "mode": mode.as_str() })),
        )
        .await;
    (StatusCode::CREATED, Json(record)).into_response()
}

async fn control_migration(
    State(state): State<Shared>,
    caller: Caller,
    Path((id, action)): Path<(String, String)>,
) -> Response {
    use MigrationState as S;
    let meta = state.core.metadata();
    let (from, to): (&[S], S) = match action.as_str() {
        "pause" => (&[S::Running], S::Paused),
        "resume" => (&[S::Paused, S::Failed], S::Running),
        "cancel" => (&[S::Running, S::Paused, S::Failed], S::Cancelled),
        "rollback" => (
            &[S::Running, S::Paused, S::Completed, S::Failed, S::Cancelled],
            S::RollingBack,
        ),
        _ => {
            return error(
                StatusCode::NOT_FOUND,
                "NoSuchAction",
                "pause, resume, cancel or rollback",
            );
        }
    };
    match meta.set_migration_state(&id, from, to, None).await {
        Ok(true) => {
            if to == S::RollingBack
                && let Err(e) = meta.reset_migration_cursor(&id).await
            {
                return internal(e);
            }
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::MIGRATION_CONTROL, &id)
                        .detail(json!({ "action": action })),
                )
                .await;
            match meta.get_migration(&id).await {
                Ok(Some(m)) => Json(m).into_response(),
                _ => StatusCode::NO_CONTENT.into_response(),
            }
        }
        Ok(false) => match meta.get_migration(&id).await {
            Ok(Some(m)) => error(
                StatusCode::CONFLICT,
                "InvalidState",
                format!("cannot {action} a migration that is {}", m.state.as_str()),
            ),
            _ => error(
                StatusCode::NOT_FOUND,
                "NoSuchMigration",
                format!("no migration {id}"),
            ),
        },
        Err(e) => internal(e),
    }
}

// ---- residency --------------------------------------------------------------

async fn get_residency(State(state): State<Shared>, Path(name): Path<String>) -> Response {
    let bucket = match bucket(&state, &name).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    match state
        .core
        .metadata()
        .get_bucket_config(&bucket.id, BucketConfigKind::Residency)
        .await
    {
        Ok(Some(doc)) => match ResidencyRule::parse(&doc) {
            Ok(rule) => Json(rule).into_response(),
            Err(e) => internal(e),
        },
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "NoSuchResidencyRule",
            "the bucket has no residency rule",
        ),
        Err(e) => internal(e),
    }
}

/// Blobs of the bucket with a copy outside the allowed jurisdictions.
async fn violations(
    state: &Shared,
    bucket: &Bucket,
    rule: &ResidencyRule,
) -> storage_core::errors::Result<u64> {
    let meta = state.core.metadata();
    let nodes = meta.list_nodes().await?;
    let backends = meta.list_backends().await?;
    let jurisdiction = |l: &Location| -> Option<String> {
        match l {
            Location::Node(id) => nodes
                .iter()
                .find(|n| &n.id == id)
                .map(|n| n.jurisdiction.clone()),
            Location::Backend(id) => backends
                .iter()
                .find(|b| &b.id == id)
                .map(|b| b.jurisdiction.clone()),
        }
    };
    let mut count = 0;
    let mut cursor = 0;
    loop {
        let batch = meta.migration_batch(&bucket.id, "", cursor, 200).await?;
        let Some(last) = batch.last() else { break };
        cursor = last.seq;
        for v in &batch {
            for b in &v.blobs {
                if b.locations.iter().any(|l| {
                    l.state == LocationState::Ok
                        && jurisdiction(&l.location).is_some_and(|j| !rule.allows(&j))
                }) {
                    count += 1;
                }
            }
        }
    }
    Ok(count)
}

async fn put_residency(
    State(state): State<Shared>,
    caller: Caller,
    Path(name): Path<String>,
    body: String,
) -> Response {
    let bucket = match bucket(&state, &name).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let rule = match ResidencyRule::parse(&body) {
        Ok(r) => r,
        Err(e) => return storage_error(e),
    };
    let doc = serde_json::to_string(&rule).unwrap_or_default();
    if let Err(e) = state
        .core
        .metadata()
        .put_bucket_config(&bucket.id, BucketConfigKind::Residency, &doc)
        .await
    {
        return internal(e);
    }
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::RESIDENCY_PUT, &bucket.name)
                .tenant(&bucket.tenant_id)
                .detail(json!({ "allowed": rule.allowed })),
        )
        .await;
    let found = match violations(&state, &bucket, &rule).await {
        Ok(n) => n,
        Err(e) => return internal(e),
    };
    Json(json!({
        "allowed": rule.allowed,
        "violations": found,
        "hint": if found > 0 {
            "copies outside the allowed jurisdictions remain: node copies move with the next replication passes; recall backend copies with a migration"
        } else { "" },
    }))
    .into_response()
}

async fn delete_residency(
    State(state): State<Shared>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    let bucket = match bucket(&state, &name).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    match state
        .core
        .metadata()
        .delete_bucket_config(&bucket.id, BucketConfigKind::Residency)
        .await
    {
        Ok(_) => {
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::RESIDENCY_DELETE, &bucket.name)
                        .tenant(&bucket.tenant_id),
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => internal(e),
    }
}

// ---- objects (console) ------------------------------------------------------

#[derive(Deserialize)]
struct ListParams {
    #[serde(default)]
    prefix: String,
    delimiter: Option<String>,
    after: Option<String>,
    limit: Option<u32>,
}

async fn list_objects(
    State(state): State<Shared>,
    Path(name): Path<String>,
    Query(p): Query<ListParams>,
) -> Response {
    let bucket = match bucket(&state, &name).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let ctx = RequestContext::system(bucket.tenant_id.clone(), bucket.owner_id.clone());
    let query = ListObjectsQuery {
        prefix: p.prefix,
        delimiter: p.delimiter.filter(|d| !d.is_empty()),
        start_after: p.after.filter(|a| !a.is_empty()),
        cursor: None,
        max_keys: p.limit.unwrap_or(200).clamp(1, 1000),
    };
    match state.core.list_objects(&ctx, &bucket.name, query).await {
        Ok((_, page)) => Json(json!({
            "objects": page.objects.iter().map(|o| json!({
                "key": o.key,
                "size": o.size,
                "etag": o.etag,
                "lastModified": o.last_modified.to_rfc3339(),
                "storageClass": o.storage_class,
            })).collect::<Vec<_>>(),
            "prefixes": page.common_prefixes,
            "truncated": page.is_truncated,
            "next": if page.is_truncated { page.last_returned } else { None },
        }))
        .into_response(),
        Err(e) => storage_error(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObjectParams {
    key: String,
    version_id: Option<String>,
}

async fn object_detail(
    State(state): State<Shared>,
    Path(name): Path<String>,
    Query(p): Query<ObjectParams>,
) -> Response {
    let bucket = match bucket(&state, &name).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let meta = state.core.metadata();
    let version = match meta
        .get_version(&bucket.id, &p.key, p.version_id.as_deref())
        .await
    {
        Ok(Some(v)) => v,
        Ok(None) => {
            return error(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                format!("no key {}", p.key),
            );
        }
        Err(e) => return storage_error(e),
    };
    let mut segments = Vec::new();
    for s in &version.segments {
        let locations = meta.blob_locations(&s.blob_id).await.unwrap_or_default();
        segments.push(json!({
            "blobId": s.blob_id.as_str(),
            "size": s.size,
            "format": s.format,
            "encrypted": s.key.is_some(),
            "health": s.health,
            "locations": locations,
        }));
    }
    let variants = meta.list_variants(version.seq).await.unwrap_or_default();
    Json(json!({
        "bucket": bucket.name,
        "key": version.key,
        "versionId": version.version_id,
        "isLatest": version.is_latest,
        "deleteMarker": version.is_delete_marker,
        "size": version.size,
        "etag": version.etag,
        "lastModified": version.last_modified.to_rfc3339(),
        "attributes": version.attributes,
        "tags": version.tags.iter().map(|t| json!({ "key": t.key, "value": t.value })).collect::<Vec<_>>(),
        "segments": segments,
        "variants": variants.iter().map(|v| json!({
            "name": v.name, "contentType": v.content_type, "width": v.width,
            "height": v.height, "size": v.segment.size,
        })).collect::<Vec<_>>(),
    }))
    .into_response()
}

// ---- cache ------------------------------------------------------------------

async fn cache(State(state): State<Shared>) -> Response {
    let store = match placement(&state) {
        Ok(s) => s,
        Err(r) => return r,
    };
    Json(json!({ "l1": store.l1().stats(), "l2": store.l2().stats() })).into_response()
}

async fn purge_cache(State(state): State<Shared>, caller: Caller) -> Response {
    let store = match placement(&state) {
        Ok(s) => s,
        Err(r) => return r,
    };
    store.l1().clear();
    let removed = store.l2().purge();
    state
        .audit
        .record(AuditEvent::success(
            caller.actor(),
            actions::CACHE_PURGE,
            "cache",
        ))
        .await;
    Json(json!({ "l2Removed": removed })).into_response()
}

// ---- search -----------------------------------------------------------------

async fn search_status(State(state): State<Shared>) -> Response {
    let settings = state.core.search_settings();
    match state.core.metadata().search_index_stats(None).await {
        Ok(stats) => Json(json!({
            "enabled": settings.is_some(),
            "embedder": settings.and_then(|s| s.embedder.as_ref().map(|e| e.model())),
            "index": stats,
            "ann": settings.and_then(|s| s.ann.as_ref()).map(|a| json!({
                "threshold": a.config().threshold,
                "maxBytes": a.config().max_bytes,
                "usedBytes": a.used_bytes(),
                "indexes": a.stats(),
            })),
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct ReindexParams {
    #[serde(default)]
    wait: bool,
}

async fn reindex(
    State(state): State<Shared>,
    caller: Caller,
    Query(p): Query<ReindexParams>,
) -> Response {
    if state.core.search_settings().is_none() {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "NotImplemented",
            "search is disabled",
        );
    }
    state
        .audit
        .record(AuditEvent::success(
            caller.actor(),
            actions::SEARCH_REINDEX,
            "search",
        ))
        .await;
    if p.wait {
        return match state.core.reindex().await {
            Ok(report) => Json(report).into_response(),
            Err(e) => internal(e),
        };
    }
    let core = state.core.clone();
    tokio::spawn(async move {
        match core.reindex().await {
            Ok(report) => tracing::info!(?report, "search reindex finished"),
            Err(err) => tracing::error!(error = %err, "search reindex failed"),
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "started": true }))).into_response()
}

#[derive(Deserialize)]
struct AdminSearch {
    q: String,
    bucket: Option<String>,
    tenant: Option<String>,
    prefix: Option<String>,
    mode: Option<String>,
    limit: Option<u32>,
}

async fn search_query(State(state): State<Shared>, Query(p): Query<AdminSearch>) -> Response {
    let meta = state.core.metadata();
    let buckets: Vec<Bucket> = match &p.bucket {
        Some(name) => match bucket(&state, name).await {
            Ok(b) => vec![b],
            Err(r) => return r,
        },
        None => {
            let tenant = p
                .tenant
                .clone()
                .map(TenantId::from_raw)
                .unwrap_or_else(|| state.default_tenant.clone());
            match meta.list_buckets(Some(&tenant)).await {
                Ok(b) => b,
                Err(e) => return internal(e),
            }
        }
    };
    let Some(first) = buckets.first() else {
        return Json(json!({ "results": [] })).into_response();
    };
    let names: std::collections::HashMap<_, _> = buckets
        .iter()
        .map(|b| (b.id.clone(), b.name.clone()))
        .collect();
    let filter = SearchFilter {
        tenant_id: first.tenant_id.clone(),
        buckets: buckets
            .iter()
            .filter(|b| b.tenant_id == first.tenant_id)
            .map(|b| b.id.clone())
            .collect(),
        prefix: p.prefix.filter(|s| !s.is_empty()),
        content_type: None,
        intent: None,
    };
    let mode = match p.mode.as_deref().map(SearchMode::parse) {
        None => {
            if state
                .core
                .search_settings()
                .is_some_and(|s| s.embedder.is_some())
            {
                SearchMode::Hybrid
            } else {
                SearchMode::Text
            }
        }
        Some(Some(m)) => m,
        Some(None) => {
            return error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                "mode is text, semantic or hybrid",
            );
        }
    };
    match state
        .core
        .search(&filter, &p.q, mode, p.limit.unwrap_or(20))
        .await
    {
        Ok(hits) => Json(json!({
            "results": hits.iter().map(|h| {
                let mut v = serde_json::to_value(h).unwrap_or_default();
                v["bucket"] = json!(names.get(&h.bucket_id));
                v
            }).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(e) => storage_error(e),
    }
}
