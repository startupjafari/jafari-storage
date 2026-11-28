//! Admin accounts: sign-in with a username and a password, the signed-in
//! account (`/admin/v1/account`) and account management
//! (`/admin/v1/users`).
//!
//! * `POST /admin/v1/auth/login` (unauthenticated) opens a session in the
//!   same in-memory store as OpenID Connect sessions (token `jas_…`, kept
//!   as a SHA-256 hash, valid `admin.session_ttl_secs`). Every failure
//!   answers the same `401 InvalidCredentials` — unknown user, wrong
//!   password, disabled account — and takes the same time (unknown users
//!   check a dummy hash). Failures count towards the per-address block and
//!   towards a per-username lockout (10 failures in 15 minutes lock the
//!   name for 15 minutes; in memory, per node), both answered with
//!   `429 TooManyAttempts`.
//! * An account's permissions are its bindings (`admin-user:<username>`),
//!   resolved on every request. Disabling or deleting an account, or
//!   setting its password, ends its sessions (on other nodes at their
//!   next request, which re-reads the account).
//! * Granting roles while creating an account needs `admin:ManageRoles`
//!   besides `admin:ManageUsers`, as a binding would.

// Handlers return early with a ready response.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::Utc;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use storage_auth::passwords::{self, LoginLockout};
use storage_auth::rbac::{AdminAction, Grants};
use storage_core::admin_users::{
    AdminUser, AdminUserCreated, AdminUserDeleted, AdminUserUpdate, MAX_ADMIN_USERS_PER_PAGE,
    MAX_INITIAL_ROLES, normalize_display_name, normalize_username,
};
use storage_core::audit::{Actor, AuditEvent, actions};
use storage_core::rbac::validate_role_name;

use super::auth::{
    self, AdminIdentity, PasswordIdentity, PasswordSession, StoredSession, auth_failure_of, bearer,
    digest, random_token, whoami_json,
};
use super::{AdminState, Caller, Shared, error, internal};

/// The built-in role that must keep at least one enabled account.
const ADMIN_ROLE: &str = "admin";
/// Largest JSON body these endpoints read.
const MAX_BODY: usize = 16 * 1024;
const LOGIN_PATH: &str = "/admin/v1/auth/login";

/// Password sign-in settings of the admin listener.
pub struct PasswordLogin {
    /// Lifetime of a session opened with a password.
    pub session_ttl: Duration,
    /// An account is created from `bootstrap.admin_username` at start-up.
    pub bootstrap: bool,
    /// Failed sign-ins per username.
    pub lockout: LoginLockout,
}

impl Default for PasswordLogin {
    fn default() -> Self {
        Self {
            session_ttl: Duration::from_secs(12 * 3600),
            bootstrap: false,
            lockout: LoginLockout::default(),
        }
    }
}

/// Whether the console should offer password sign-in: an enabled account
/// exists, or one is bootstrapped from configuration.
pub(super) async fn password_login_available(state: &AdminState) -> storage_core::Result<bool> {
    if state.passwords.bootstrap {
        return Ok(true);
    }
    state.core.metadata().admin_users_exist(true).await
}

pub(super) fn sign_in_routes() -> Router<Shared> {
    Router::new().route(LOGIN_PATH, post(login))
}

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/admin/v1/account", get(account).patch(update_account))
        .route("/admin/v1/account/password", post(change_own_password))
        .route("/admin/v1/users", get(list_users).post(create_user))
        .route(
            "/admin/v1/users/{username}",
            axum::routing::patch(update_user).delete(delete_user),
        )
        .route("/admin/v1/users/{username}/password", post(set_password))
}

/// Parse a size-capped JSON body; anything malformed is a 400.
fn parse<T: DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    if body.len() > MAX_BODY {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            format!("the request body is larger than {MAX_BODY} bytes"),
        ));
    }
    serde_json::from_slice(body).map_err(|e| {
        error(
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            format!("malformed JSON body: {e}"),
        )
    })
}

fn too_many_attempts(wait: Duration) -> Response {
    let secs = wait.as_secs().max(1);
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "error": {
            "code": "TooManyAttempts",
            "message": "too many failed sign-in attempts; try again later",
            "retryAfterSecs": secs,
        }})),
    )
        .into_response();
    if let Ok(value) = secs.to_string().parse() {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn invalid_credentials(status: StatusCode) -> Response {
    error(
        status,
        "InvalidCredentials",
        "the username or password is not correct",
    )
}

fn weak_password(e: passwords::WeakPassword) -> Response {
    error(StatusCode::BAD_REQUEST, "WeakPassword", e.to_string())
}

fn not_supported() -> Response {
    error(
        StatusCode::FORBIDDEN,
        "NotSupported",
        "only admin accounts signed in with a password have a profile and a password",
    )
}

fn no_such_user() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "NoSuchUser",
        "admin account not found",
    )
}

fn hash_failed(e: passwords::HashError) -> Response {
    tracing::error!(error = %e, "password hashing failed");
    internal("cannot hash the password")
}

fn timestamp(t: Option<chrono::DateTime<Utc>>) -> serde_json::Value {
    t.map_or(serde_json::Value::Null, |t| json!(t.to_rfc3339()))
}

fn user_json(user: &AdminUser) -> serde_json::Value {
    json!({
        "username": user.username,
        "displayName": user.display_name,
        "disabled": user.disabled,
        "createdAt": user.created_at.to_rfc3339(),
        "lastLoginAt": timestamp(user.last_login_at),
        "passwordChangedAt": user.password_changed_at.to_rfc3339(),
        "roles": user.roles,
    })
}

fn account_json(identity: &AdminIdentity, user: Option<&AdminUser>) -> serde_json::Value {
    let kind = match identity {
        AdminIdentity::Token => "admin-token",
        AdminIdentity::Oidc(_) => "oidc",
        AdminIdentity::Password(_) => "password",
    };
    match user {
        Some(user) => json!({
            "kind": kind,
            "username": user.username,
            "displayName": user.display_name,
            "createdAt": user.created_at.to_rfc3339(),
            "lastLoginAt": timestamp(user.last_login_at),
            "passwordChangedAt": user.password_changed_at.to_rfc3339(),
            "canChangePassword": true,
            "canEditProfile": true,
        }),
        None => json!({
            "kind": kind,
            "username": null,
            "displayName": null,
            "createdAt": null,
            "lastLoginAt": null,
            "passwordChangedAt": null,
            "canChangePassword": false,
            "canEditProfile": false,
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginBody {
    username: String,
    password: String,
}

/// The name failures are counted under: the normalized username, or the
/// raw input (lowercased, bounded) when it is not a valid username.
fn lockout_key(raw: &str) -> String {
    normalize_username(raw).unwrap_or_else(|_| {
        raw.trim()
            .to_lowercase()
            .chars()
            .take(storage_core::admin_users::MAX_USERNAME * 2)
            .collect()
    })
}

/// `POST /admin/v1/auth/login {"username","password"}`.
async fn login(State(state): State<Shared>, caller: Caller, body: Bytes) -> Response {
    if let Some(wait) = caller
        .ip
        .and_then(|ip| state.limits.auth_failures.blocked(ip))
    {
        return too_many_attempts(wait);
    }
    let body: LoginBody = match parse(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let key = lockout_key(&body.username);
    if let Some(wait) = state.passwords.lockout.locked(&key) {
        return too_many_attempts(wait);
    }
    let meta = state.core.metadata();
    let account = match normalize_username(&body.username) {
        Ok(name) => match meta.get_admin_user(&name).await {
            Ok(account) => account,
            Err(e) => return internal(e),
        },
        Err(_) => None,
    };
    // Over-long passwords are checked against nothing (but still cost a
    // hash, like everything else that fails).
    let usable = body.password.chars().count() <= passwords::MAX_PASSWORD;
    let hash = account
        .as_ref()
        .filter(|_| usable)
        .map(|a| a.password_hash.as_str());
    let matched = passwords::verify(hash, &body.password).await;
    let account = match account {
        Some(account) if matched && !account.disabled => account,
        found => {
            state.passwords.lockout.record_failure(&key);
            let source = caller.ip.map(|ip| ip.to_string());
            let actor = match &found {
                Some(account) => Actor::admin_user(&account.username, source),
                None => Actor {
                    kind: storage_core::audit::ActorKind::Anonymous,
                    id: None,
                    source_ip: source,
                },
            };
            let reason = match &found {
                Some(account) if account.disabled => "AccountDisabled",
                _ => "InvalidCredentials",
            };
            auth_failure_of(&state, actor, caller.ip, reason, Some(LOGIN_PATH.into()));
            return invalid_credentials(StatusCode::UNAUTHORIZED);
        }
    };
    state.passwords.lockout.record_success(&account.username);
    let token = match random_token() {
        Ok(token) => format!("jas_{token}"),
        Err(response) => return response,
    };
    let now = Utc::now();
    let expires_at = now
        + chrono::Duration::from_std(state.passwords.session_ttl)
            .unwrap_or(chrono::Duration::hours(12));
    let session = PasswordSession {
        username: account.username.clone(),
        expires_at,
        password_epoch: account.password_changed_at.timestamp_millis(),
    };
    if !state
        .sessions
        .add_session(&token, StoredSession::Password(session))
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "TooManySessions",
            "too many admin sessions are open on this node",
        );
    }
    if let Err(e) = meta.record_admin_login(&account.username, now).await {
        tracing::warn!(error = %e, "cannot record the sign-in time");
    }
    let grants = match auth::account_grants(&state, &account.username).await {
        Ok(grants) => grants,
        Err(e) => return internal(e),
    };
    state
        .audit
        .record(
            AuditEvent::success(
                Actor::admin_user(&account.username, caller.ip.map(|ip| ip.to_string())),
                actions::ADMIN_SESSION_CREATE,
                &account.username,
            )
            .detail(json!({
                "method": "password",
                "name": account.display_name,
                "roles": grants.roles(),
            })),
        )
        .await;
    let identity = AdminIdentity::Password(PasswordIdentity {
        username: account.username,
        display_name: account.display_name,
        expires_at,
    });
    Json(json!({
        "token": token,
        "expiresAt": expires_at.to_rfc3339(),
        "identity": whoami_json(&identity, &grants),
    }))
    .into_response()
}

/// The signed-in account, re-read (`None` for the token and OIDC).
async fn own_account(state: &AdminState, caller: &Caller) -> Result<Option<AdminUser>, Response> {
    let Some(username) = caller.username() else {
        return Ok(None);
    };
    match state.core.metadata().get_admin_user(username).await {
        Ok(Some(user)) => Ok(Some(user)),
        Ok(None) => Err(no_such_user()),
        Err(e) => Err(internal(e)),
    }
}

/// `GET /admin/v1/account`.
async fn account(State(state): State<Shared>, caller: Caller) -> Response {
    let identity = caller.identity.clone().unwrap_or(AdminIdentity::Token);
    match own_account(&state, &caller).await {
        Ok(user) => Json(account_json(&identity, user.as_ref())).into_response(),
        Err(response) => response,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AccountBody {
    display_name: String,
}

/// `PATCH /admin/v1/account {"displayName"}`.
async fn update_account(State(state): State<Shared>, caller: Caller, body: Bytes) -> Response {
    let Some(username) = caller.username().map(str::to_owned) else {
        return not_supported();
    };
    let body: AccountBody = match parse(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let display_name = match normalize_display_name(&body.display_name, &username) {
        Ok(name) => name,
        Err(e) => return error(StatusCode::BAD_REQUEST, "InvalidArgument", e.to_string()),
    };
    let update = AdminUserUpdate {
        display_name: Some(display_name.clone()),
        disabled: None,
    };
    let user = match state
        .core
        .metadata()
        .update_admin_user(&username, &update, Utc::now())
        .await
    {
        Ok(Some(user)) => user,
        Ok(None) => return no_such_user(),
        Err(e) => return internal(e),
    };
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::ACCOUNT_UPDATE, &username)
                .detail(json!({ "displayName": display_name })),
        )
        .await;
    let identity = caller.identity.clone().unwrap_or(AdminIdentity::Token);
    Json(account_json(&identity, Some(&user))).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnPasswordBody {
    current_password: String,
    new_password: String,
}

/// Store a new password and end the account's sessions, except the
/// caller's own when it is the account's (it moves to the new password).
async fn replace_password(
    state: &AdminState,
    username: &str,
    password: &str,
    keep: Option<&str>,
) -> Result<(), Response> {
    if let Err(e) = passwords::check_policy(username, password) {
        return Err(weak_password(e));
    }
    let hash = passwords::hash(password).await.map_err(hash_failed)?;
    let at = Utc::now();
    match state
        .core
        .metadata()
        .set_admin_user_password(username, &hash, at)
        .await
    {
        Ok(true) => {}
        Ok(false) => return Err(no_such_user()),
        Err(e) => return Err(internal(e)),
    }
    state
        .sessions
        .end_account_sessions(username, keep.map(digest));
    if let Some(token) = keep {
        state.sessions.renew_epoch(token, at.timestamp_millis());
    }
    Ok(())
}

/// `POST /admin/v1/account/password {"currentPassword","newPassword"}`.
async fn change_own_password(
    State(state): State<Shared>,
    caller: Caller,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(username) = caller.username().map(str::to_owned) else {
        return not_supported();
    };
    let body: OwnPasswordBody = match parse(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    if let Some(wait) = state.passwords.lockout.locked(&username) {
        return too_many_attempts(wait);
    }
    let current = match own_account(&state, &caller).await {
        Ok(Some(user)) => user,
        Ok(None) => return not_supported(),
        Err(response) => return response,
    };
    let usable = body.current_password.chars().count() <= passwords::MAX_PASSWORD;
    let hash = usable.then_some(current.password_hash.as_str());
    if !passwords::verify(hash, &body.current_password).await {
        state.passwords.lockout.record_failure(&username);
        auth_failure_of(
            &state,
            caller.actor(),
            caller.ip,
            "InvalidCredentials",
            Some("/admin/v1/account/password".into()),
        );
        return invalid_credentials(StatusCode::FORBIDDEN);
    }
    if let Err(response) =
        replace_password(&state, &username, &body.new_password, bearer(&headers)).await
    {
        return response;
    }
    state
        .audit
        .record(AuditEvent::success(
            caller.actor(),
            actions::ACCOUNT_PASSWORD,
            &username,
        ))
        .await;
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Debug, Deserialize)]
struct PageParams {
    after: Option<String>,
    limit: Option<u32>,
}

/// `GET /admin/v1/users?after=&limit=`.
async fn list_users(State(state): State<Shared>, Query(params): Query<PageParams>) -> Response {
    let limit = params
        .limit
        .unwrap_or(100)
        .clamp(1, MAX_ADMIN_USERS_PER_PAGE);
    let after = params.after.filter(|a| !a.is_empty());
    match state
        .core
        .metadata()
        .list_admin_users(after.as_deref(), limit)
        .await
    {
        Ok(users) => Json(json!({
            "users": users.iter().map(user_json).collect::<Vec<_>>(),
            "next": (users.len() == limit as usize)
                .then(|| users.last().map(|u| u.username.clone()))
                .flatten(),
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateUserBody {
    username: String,
    #[serde(default)]
    display_name: Option<String>,
    password: String,
    #[serde(default)]
    roles: Vec<String>,
}

fn invalid_username(e: storage_core::StorageError) -> Response {
    error(StatusCode::BAD_REQUEST, "InvalidUsername", e.to_string())
}

/// `POST /admin/v1/users`.
async fn create_user(
    State(state): State<Shared>,
    caller: Caller,
    Extension(grants): Extension<Arc<Grants>>,
    body: Bytes,
) -> Response {
    let body: CreateUserBody = match parse(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let username = match normalize_username(&body.username) {
        Ok(name) => name,
        Err(e) => return invalid_username(e),
    };
    let display_name =
        match normalize_display_name(body.display_name.as_deref().unwrap_or(""), &username) {
            Ok(name) => name,
            Err(e) => return error(StatusCode::BAD_REQUEST, "InvalidArgument", e.to_string()),
        };
    if let Err(e) = passwords::check_policy(&username, &body.password) {
        return weak_password(e);
    }
    let mut roles: Vec<String> = body.roles.iter().map(|r| r.trim().to_owned()).collect();
    roles.sort();
    roles.dedup();
    if roles.len() > MAX_INITIAL_ROLES {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            format!("at most {MAX_INITIAL_ROLES} roles"),
        );
    }
    if let Some(e) = roles.iter().find_map(|r| validate_role_name(r).err()) {
        return error(StatusCode::BAD_REQUEST, "InvalidArgument", e.to_string());
    }
    // Roles are bindings: granting them needs what a binding needs.
    let is_token = matches!(caller.identity, None | Some(AdminIdentity::Token));
    if !roles.is_empty() && !is_token && !grants.allows_admin(AdminAction::ManageRoles) {
        return error(
            StatusCode::FORBIDDEN,
            "AccessDenied",
            "granting roles needs admin:ManageRoles; create the account without roles",
        );
    }
    let hash = match passwords::hash(&body.password).await {
        Ok(hash) => hash,
        Err(e) => return hash_failed(e),
    };
    let now = Utc::now();
    let user = AdminUser {
        username: username.clone(),
        display_name,
        password_hash: hash,
        created_at: now,
        updated_at: now,
        password_changed_at: now,
        last_login_at: None,
        disabled: false,
        roles: Vec::new(),
    };
    let created = match state
        .core
        .metadata()
        .create_admin_user(&user, &roles, Some(&caller.name()))
        .await
    {
        Ok(AdminUserCreated::Created(user)) => user,
        Ok(AdminUserCreated::Exists) => {
            return error(
                StatusCode::CONFLICT,
                "UserExists",
                format!("an admin account named '{username}' exists"),
            );
        }
        Ok(AdminUserCreated::NoSuchRole(role)) => {
            return error(
                StatusCode::BAD_REQUEST,
                "NoSuchRole",
                format!("role '{role}' does not exist"),
            );
        }
        Err(e) => return internal(e),
    };
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::ADMIN_USER_CREATE, &username).detail(
                json!({
                    "displayName": created.display_name,
                    "roles": created.roles,
                }),
            ),
        )
        .await;
    (StatusCode::CREATED, Json(user_json(&created))).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateUserBody {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    disabled: Option<bool>,
}

/// `PATCH /admin/v1/users/{username} {"displayName"?, "disabled"?}`.
async fn update_user(
    State(state): State<Shared>,
    caller: Caller,
    Path(raw): Path<String>,
    body: Bytes,
) -> Response {
    let body: UpdateUserBody = match parse(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(username) = normalize_username(&raw) else {
        return no_such_user();
    };
    if body.disabled == Some(true) && caller.username() == Some(username.as_str()) {
        return error(
            StatusCode::BAD_REQUEST,
            "CannotDisableSelf",
            "you cannot disable the account you are signed in with",
        );
    }
    let display_name = match body
        .display_name
        .as_deref()
        .map(|name| normalize_display_name(name, &username))
        .transpose()
    {
        Ok(name) => name,
        Err(e) => return error(StatusCode::BAD_REQUEST, "InvalidArgument", e.to_string()),
    };
    let update = AdminUserUpdate {
        display_name,
        disabled: body.disabled,
    };
    let user = match state
        .core
        .metadata()
        .update_admin_user(&username, &update, Utc::now())
        .await
    {
        Ok(Some(user)) => user,
        Ok(None) => return no_such_user(),
        Err(e) => return internal(e),
    };
    if user.disabled {
        state.sessions.end_account_sessions(&username, None);
    }
    state
        .audit
        .record(
            AuditEvent::success(caller.actor(), actions::ADMIN_USER_UPDATE, &username).detail(
                json!({
                    "displayName": update.display_name,
                    "disabled": update.disabled,
                }),
            ),
        )
        .await;
    Json(user_json(&user)).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetPasswordBody {
    new_password: String,
}

/// `POST /admin/v1/users/{username}/password {"newPassword"}`.
async fn set_password(
    State(state): State<Shared>,
    caller: Caller,
    headers: HeaderMap,
    Path(raw): Path<String>,
    body: Bytes,
) -> Response {
    let body: SetPasswordBody = match parse(&body) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let Ok(username) = normalize_username(&raw) else {
        return no_such_user();
    };
    // An administrator resetting their own password stays signed in.
    let keep = (caller.username() == Some(username.as_str()))
        .then(|| bearer(&headers))
        .flatten();
    if let Err(response) = replace_password(&state, &username, &body.new_password, keep).await {
        return response;
    }
    state
        .audit
        .record(AuditEvent::success(
            caller.actor(),
            actions::ADMIN_USER_PASSWORD,
            &username,
        ))
        .await;
    StatusCode::NO_CONTENT.into_response()
}

/// `DELETE /admin/v1/users/{username}`.
async fn delete_user(
    State(state): State<Shared>,
    caller: Caller,
    Path(raw): Path<String>,
) -> Response {
    let Ok(username) = normalize_username(&raw) else {
        return no_such_user();
    };
    if caller.username() == Some(username.as_str()) {
        return error(
            StatusCode::BAD_REQUEST,
            "CannotDeleteSelf",
            "you cannot delete the account you are signed in with",
        );
    }
    match state
        .core
        .metadata()
        .delete_admin_user(&username, ADMIN_ROLE)
        .await
    {
        Ok(AdminUserDeleted::Deleted(user)) => {
            state.sessions.end_account_sessions(&username, None);
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::ADMIN_USER_DELETE, &username)
                        .detail(json!({ "roles": user.roles })),
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(AdminUserDeleted::NotFound) => no_such_user(),
        Ok(AdminUserDeleted::LastAdmin) => error(
            StatusCode::CONFLICT,
            "LastAdmin",
            "this is the last enabled account with the admin role; grant it to another account first",
        ),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockout_keys_are_bounded_and_case_insensitive() {
        assert_eq!(lockout_key(" Alice "), "alice");
        assert_eq!(lockout_key("Not A User!").len(), "not a user!".len());
        assert_eq!(lockout_key(&"Ä".repeat(1000)).chars().count(), 128);
    }

    #[test]
    fn account_shapes() {
        let token = account_json(&AdminIdentity::Token, None);
        assert_eq!(token["kind"], "admin-token");
        assert_eq!(token["username"], serde_json::Value::Null);
        assert_eq!(token["canChangePassword"], false);
        assert_eq!(token["canEditProfile"], false);
    }
}
