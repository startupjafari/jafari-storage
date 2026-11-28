//! Admin API for RBAC: the action vocabulary, roles and role bindings.

// Handlers return early with a ready response.
#![allow(clippy::result_large_err)]

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use serde_json::json;
use storage_auth::S3Action;
use storage_auth::rbac::{AdminAction, COMMON_PATTERNS, validate_permissions};
use storage_core::admin_users::normalize_username;
use storage_core::audit::{AuditEvent, actions};
use storage_core::rbac::{
    BindingCreated, BindingFilter, Permission, PrincipalKind, PrincipalRef, RoleBinding,
    RoleChange, RoleRecord, validate_role_name,
};

use super::{Caller, Shared, error, internal};

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/admin/v1/rbac/actions", get(vocabulary))
        .route("/admin/v1/roles", get(list_roles).post(create_role))
        .route(
            "/admin/v1/roles/{name}",
            get(get_role).put(update_role).delete(delete_role),
        )
        .route(
            "/admin/v1/bindings",
            get(list_bindings).post(create_binding),
        )
        .route(
            "/admin/v1/bindings/{id}",
            axum::routing::delete(delete_binding),
        )
}

fn role_json(role: &RoleRecord) -> serde_json::Value {
    json!({
        "name": role.name,
        "description": role.description,
        "builtin": role.builtin,
        "permissions": role.permissions.iter().map(|p| json!({
            "action": p.action,
            "bucket": p.bucket,
            "prefix": p.prefix,
        })).collect::<Vec<_>>(),
        "createdAt": role.created_at.to_rfc3339(),
        "updatedAt": role.updated_at.to_rfc3339(),
    })
}

fn binding_json(binding: &RoleBinding) -> serde_json::Value {
    json!({
        "id": binding.id,
        "role": binding.role,
        "principalKind": binding.principal.kind.as_str(),
        "principalId": binding.principal.id,
        "createdAt": binding.created_at.to_rfc3339(),
        "createdBy": binding.created_by,
    })
}

fn bad_request(message: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, "InvalidArgument", message)
}

fn no_such_role() -> Response {
    error(StatusCode::NOT_FOUND, "NoSuchRole", "role not found")
}

/// Every action and pattern a permission may name.
async fn vocabulary() -> Response {
    let mut entries: Vec<serde_json::Value> = COMMON_PATTERNS
        .iter()
        .map(|pattern| {
            let data = pattern.starts_with("s3:");
            json!({
                "name": pattern,
                "plane": if data { "data" } else { "admin" },
                "scopable": data,
            })
        })
        .collect();
    entries.extend(
        AdminAction::ALL
            .iter()
            .map(|a| json!({ "name": a.as_str(), "plane": "admin", "scopable": false })),
    );
    entries.extend(
        S3Action::ALL
            .iter()
            .map(|a| json!({ "name": a.as_str(), "plane": "data", "scopable": true })),
    );
    Json(json!({
        "actions": entries,
        "principalKinds": PrincipalKind::ALL.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct PageParams {
    after: Option<String>,
    limit: Option<u32>,
}

async fn list_roles(State(state): State<Shared>, Query(params): Query<PageParams>) -> Response {
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);
    match state
        .core
        .metadata()
        .list_roles(params.after.as_deref(), limit)
        .await
    {
        Ok(roles) => Json(json!({
            "roles": roles.iter().map(role_json).collect::<Vec<_>>(),
            "next": (roles.len() == limit as usize)
                .then(|| roles.last().map(|r| r.name.clone()))
                .flatten(),
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

async fn get_role(State(state): State<Shared>, Path(name): Path<String>) -> Response {
    match state.core.metadata().get_role(&name).await {
        Ok(Some(role)) => Json(role_json(&role)).into_response(),
        Ok(None) => no_such_role(),
        Err(e) => internal(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRoleBody {
    name: String,
    description: Option<String>,
    #[serde(default)]
    permissions: Vec<Permission>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateRoleBody {
    description: Option<String>,
    #[serde(default)]
    permissions: Vec<Permission>,
}

fn description(raw: Option<String>) -> Option<String> {
    raw.map(|d| d.trim().to_owned()).filter(|d| !d.is_empty())
}

/// Role or binding changes take effect for access keys at once on this
/// node (other nodes after their credential cache TTL).
fn changed(state: &Shared) {
    state.credentials.invalidate_all();
}

async fn create_role(
    State(state): State<Shared>,
    caller: Caller,
    Json(body): Json<CreateRoleBody>,
) -> Response {
    let description = description(body.description);
    if let Err(e) = validate_role_name(&body.name)
        .and_then(|()| validate_permissions(description.as_deref(), &body.permissions))
    {
        return bad_request(e.to_string());
    }
    let meta = state.core.metadata();
    match meta
        .create_role(&body.name, description.as_deref(), &body.permissions)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return error(
                StatusCode::CONFLICT,
                "RoleAlreadyExists",
                format!("a role named '{}' exists", body.name),
            );
        }
        Err(e) => return internal(e),
    }
    changed(&state);
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::ROLE_CREATE, &body.name).detail(json!({
                "description": description,
                "permissions": body.permissions,
            })),
        )
        .await;
    match meta.get_role(&body.name).await {
        Ok(Some(role)) => (StatusCode::CREATED, Json(role_json(&role))).into_response(),
        Ok(None) => no_such_role(),
        Err(e) => internal(e),
    }
}

fn builtin() -> Response {
    error(
        StatusCode::CONFLICT,
        "BuiltinRole",
        "built-in roles cannot be changed or deleted",
    )
}

async fn update_role(
    State(state): State<Shared>,
    caller: Caller,
    Path(name): Path<String>,
    Json(body): Json<UpdateRoleBody>,
) -> Response {
    let description = description(body.description);
    if let Err(e) = validate_permissions(description.as_deref(), &body.permissions) {
        return bad_request(e.to_string());
    }
    let meta = state.core.metadata();
    match meta
        .update_role(&name, description.as_deref(), &body.permissions)
        .await
    {
        Ok(RoleChange::Done) => {}
        Ok(RoleChange::NotFound) => return no_such_role(),
        Ok(RoleChange::Builtin) => return builtin(),
        Ok(RoleChange::InUse(_)) => return internal("unexpected role state"),
        Err(e) => return internal(e),
    }
    changed(&state);
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::ROLE_UPDATE, &name).detail(json!({
                "description": description,
                "permissions": body.permissions,
            })),
        )
        .await;
    match meta.get_role(&name).await {
        Ok(Some(role)) => Json(role_json(&role)).into_response(),
        Ok(None) => no_such_role(),
        Err(e) => internal(e),
    }
}

async fn delete_role(
    State(state): State<Shared>,
    caller: Caller,
    Path(name): Path<String>,
) -> Response {
    match state.core.metadata().delete_role(&name).await {
        Ok(RoleChange::Done) => {
            changed(&state);
            state
                .audit
                .record(AuditEvent::success(
                    caller.actor(),
                    actions::ROLE_DELETE,
                    &name,
                ))
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(RoleChange::NotFound) => no_such_role(),
        Ok(RoleChange::Builtin) => builtin(),
        Ok(RoleChange::InUse(n)) => error(
            StatusCode::CONFLICT,
            "RoleInUse",
            format!("the role is still bound to {n} principal(s); remove the bindings first"),
        ),
        Err(e) => internal(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BindingParams {
    role: Option<String>,
    principal_kind: Option<String>,
    principal_id: Option<String>,
    after: Option<i64>,
    limit: Option<u32>,
}

fn principal_kind(raw: &str) -> Result<PrincipalKind, Response> {
    PrincipalKind::parse(raw).ok_or_else(|| {
        bad_request("principalKind must be access-key, oidc-user, oidc-group or admin-user")
    })
}

/// Admin accounts are named case-insensitively: bindings use the
/// normalized (lowercase) username.
fn principal_id(kind: Option<PrincipalKind>, raw: &str) -> String {
    let raw = raw.trim();
    match kind {
        Some(PrincipalKind::AdminUser) => {
            normalize_username(raw).unwrap_or_else(|_| raw.to_owned())
        }
        _ => raw.to_owned(),
    }
}

async fn list_bindings(
    State(state): State<Shared>,
    Query(params): Query<BindingParams>,
) -> Response {
    let kind = match params.principal_kind.as_deref().map(principal_kind) {
        None => None,
        Some(Ok(kind)) => Some(kind),
        Some(Err(response)) => return response,
    };
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);
    let filter = BindingFilter {
        role: params.role.filter(|r| !r.is_empty()),
        principal_kind: kind,
        principal_id: params
            .principal_id
            .filter(|p| !p.is_empty())
            .map(|p| principal_id(kind, &p)),
        after_id: params.after.unwrap_or(0),
        limit,
    };
    match state.core.metadata().list_bindings(&filter).await {
        Ok(bindings) => Json(json!({
            "bindings": bindings.iter().map(binding_json).collect::<Vec<_>>(),
            "next": (bindings.len() == limit as usize)
                .then(|| bindings.last().map(|b| b.id))
                .flatten(),
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateBindingBody {
    role: String,
    principal_kind: String,
    principal_id: String,
}

async fn create_binding(
    State(state): State<Shared>,
    caller: Caller,
    Json(body): Json<CreateBindingBody>,
) -> Response {
    let kind = match principal_kind(&body.principal_kind) {
        Ok(kind) => kind,
        Err(response) => return response,
    };
    let principal = PrincipalRef::new(kind, principal_id(Some(kind), &body.principal_id));
    if let Err(e) = principal.validate() {
        return bad_request(e.to_string());
    }
    let meta = state.core.metadata();
    if kind == PrincipalKind::AccessKey {
        match meta.get_access_key(&principal.id).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return error(StatusCode::NOT_FOUND, "NoSuchKey", "access key not found");
            }
            Err(e) => return internal(e),
        }
    }
    if kind == PrincipalKind::AdminUser {
        if let Err(e) = normalize_username(&principal.id) {
            return bad_request(e.to_string());
        }
        match meta.get_admin_user(&principal.id).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return error(
                    StatusCode::NOT_FOUND,
                    "NoSuchUser",
                    "admin account not found",
                );
            }
            Err(e) => return internal(e),
        }
    }
    match meta
        .create_binding(&body.role, &principal, Some(&caller.name()))
        .await
    {
        Ok(BindingCreated::Created(binding)) => {
            changed(&state);
            state
                .audit
                .record(
                    AuditEvent::success(
                        caller.actor(),
                        actions::BINDING_CREATE,
                        binding.id.to_string(),
                    )
                    .detail(json!({
                        "role": binding.role,
                        "principalKind": kind.as_str(),
                        "principalId": binding.principal.id,
                    })),
                )
                .await;
            (StatusCode::CREATED, Json(binding_json(&binding))).into_response()
        }
        Ok(BindingCreated::NoSuchRole) => no_such_role(),
        Ok(BindingCreated::Exists) => error(
            StatusCode::CONFLICT,
            "BindingExists",
            "the role is already bound to this principal",
        ),
        Err(e) => internal(e),
    }
}

async fn delete_binding(
    State(state): State<Shared>,
    caller: Caller,
    Path(id): Path<i64>,
) -> Response {
    match state.core.metadata().delete_binding(id).await {
        Ok(Some(binding)) => {
            changed(&state);
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::BINDING_DELETE, id.to_string())
                        .detail(json!({
                            "role": binding.role,
                            "principalKind": binding.principal.kind.as_str(),
                            "principalId": binding.principal.id,
                        })),
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "NoSuchBinding", "binding not found"),
        Err(e) => internal(e),
    }
}
