//! Admin-plane authentication and authorization.
//!
//! Three kinds of bearer tokens are accepted on `/admin/v1/*`:
//!
//! * the static **admin token** (`admin.token`), the break-glass credential
//!   with every permission (unset it to allow OpenID Connect or admin
//!   accounts only);
//! * an **admin session** opened through OpenID Connect. Its permissions
//!   come from role bindings of the user (`oidc-user`) and of the user's
//!   groups (`oidc-group`), plus the configured group → role mapping, and
//!   are resolved again on every request, so role changes apply at once;
//! * an **admin session** of an admin account, opened with a username and
//!   a password (`POST /admin/v1/auth/login`, see `admin_users.rs`). Its
//!   permissions are the bindings of `admin-user:<username>`, resolved on
//!   every request; the account is re-read too, so a disabled or deleted
//!   account, or a password changed on any node, ends the session.
//!
//! # Sign-in flow (authorization code + PKCE, the admin listener is the client)
//!
//! 1. `GET /admin/v1/auth/oidc/login` creates `state`, `nonce` and a PKCE
//!    verifier (kept in memory for 10 minutes), sets a `SameSite=Lax`
//!    cookie holding the state, and redirects to the provider.
//! 2. `GET /admin/v1/auth/oidc/callback` checks the state against that
//!    cookie (login CSRF), exchanges the code with the verifier over the
//!    back channel, validates the ID token, resolves the roles and
//!    redirects to `/console/?login=<one-time code>` (valid 60 s, single
//!    use; ID and access tokens never reach the browser).
//! 3. `POST /admin/v1/auth/session {"code"}` turns the code into a session
//!    token (256 random bits, kept as a SHA-256 hash, `session_ttl` long).
//!
//! Sessions live in memory on the node that issued them (a restart signs
//! everybody out); `POST /admin/v1/auth/logout` ends one early.

// Handlers return early with a ready response.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{FromRequestParts, MatchedPath, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use storage_auth::oidc::{OidcIdentity, OidcProvider};
use storage_auth::rbac::{AdminAction, Grants};
use storage_core::audit::{Actor, ActorKind, AuditEvent, AuditOutcome, FailureKey, actions};
use storage_core::ports::MAX_PRINCIPALS_PER_LOOKUP;
use storage_core::rbac::{PrincipalKind, PrincipalRef};
use storage_s3::ClientAddr;
use subtle::ConstantTimeEq;

use super::{AdminState, Shared, error};

/// Pending logins (state → verifier and nonce).
const LOGIN_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING_LOGINS: usize = 10_000;
/// One-time codes handed to the console after the callback.
const CODE_TTL: Duration = Duration::from_secs(60);
const MAX_CODES: usize = 1_000;
const MAX_SESSIONS: usize = 10_000;
const STATE_COOKIE: &str = "jafari_oidc_state";
/// Where the console lives on the admin listener.
const CONSOLE_PATH: &str = "/console/";

/// OpenID Connect sign-in for the admin plane.
pub struct OidcLogin {
    pub provider: OidcProvider,
    /// Shown on the sign-in button.
    pub display_name: String,
    /// Group (from the groups claim) → role names.
    pub group_roles: HashMap<String, Vec<String>>,
    pub session_ttl: Duration,
}

/// Someone signed in through OpenID Connect.
#[derive(Debug, Clone)]
pub struct Session {
    pub user: String,
    pub subject: String,
    pub name: String,
    pub groups: Vec<String>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// An admin account's session.
#[derive(Debug, Clone)]
pub struct PasswordSession {
    pub username: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// `password_changed_at` (ms) of the account when the session opened:
    /// a password changed since (on any node) ends the session.
    pub password_epoch: i64,
}

/// What a session token stands for.
#[derive(Debug, Clone)]
pub enum StoredSession {
    Oidc(Session),
    Password(PasswordSession),
}

impl StoredSession {
    fn expires_at(&self) -> chrono::DateTime<chrono::Utc> {
        match self {
            Self::Oidc(s) => s.expires_at,
            Self::Password(s) => s.expires_at,
        }
    }
}

/// An admin account signed in with its password (as of this request).
#[derive(Debug, Clone)]
pub struct PasswordIdentity {
    pub username: String,
    pub display_name: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// Who an admin request comes from.
#[derive(Debug, Clone)]
pub enum AdminIdentity {
    /// The static admin token (every permission).
    Token,
    Oidc(Session),
    Password(PasswordIdentity),
}

struct Pending {
    verifier: String,
    nonce: String,
    created: Instant,
}

#[derive(Default)]
struct SessionsInner {
    pending: HashMap<String, Pending>,
    codes: HashMap<[u8; 32], (Instant, Session)>,
    sessions: HashMap<[u8; 32], StoredSession>,
}

/// In-memory login state and sessions, all bounded.
#[derive(Default)]
pub struct Sessions {
    inner: Mutex<SessionsInner>,
}

pub(super) fn digest(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

/// 256 random bits, base64url.
pub(super) fn random_token() -> Result<String, Response> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            "no randomness available",
        )
    })?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

impl Sessions {
    fn lock(&self) -> std::sync::MutexGuard<'_, SessionsInner> {
        self.inner.lock().expect("admin sessions poisoned")
    }

    fn add_pending(&self, state: String, pending: Pending) {
        let mut inner = self.lock();
        inner.pending.retain(|_, p| p.created.elapsed() < LOGIN_TTL);
        if inner.pending.len() >= MAX_PENDING_LOGINS
            && let Some(oldest) = inner
                .pending
                .iter()
                .min_by_key(|(_, p)| p.created)
                .map(|(k, _)| k.clone())
        {
            inner.pending.remove(&oldest);
        }
        inner.pending.insert(state, pending);
    }

    fn take_pending(&self, state: &str) -> Option<Pending> {
        self.lock()
            .pending
            .remove(state)
            .filter(|p| p.created.elapsed() < LOGIN_TTL)
    }

    fn add_code(&self, code: &str, session: Session) -> bool {
        let mut inner = self.lock();
        inner.codes.retain(|_, (at, _)| at.elapsed() < CODE_TTL);
        if inner.codes.len() >= MAX_CODES {
            return false;
        }
        inner.codes.insert(digest(code), (Instant::now(), session));
        true
    }

    fn take_code(&self, code: &str) -> Option<Session> {
        self.lock()
            .codes
            .remove(&digest(code))
            .filter(|(at, _)| at.elapsed() < CODE_TTL)
            .map(|(_, session)| session)
    }

    pub(super) fn add_session(&self, token: &str, session: StoredSession) -> bool {
        let mut inner = self.lock();
        if inner.sessions.len() >= MAX_SESSIONS {
            let now = chrono::Utc::now();
            inner.sessions.retain(|_, s| s.expires_at() > now);
            if inner.sessions.len() >= MAX_SESSIONS {
                return false;
            }
        }
        inner.sessions.insert(digest(token), session);
        true
    }

    pub fn session(&self, token: &str) -> Option<StoredSession> {
        let mut inner = self.lock();
        let key = digest(token);
        match inner.sessions.get(&key) {
            Some(s) if s.expires_at() > chrono::Utc::now() => Some(s.clone()),
            Some(_) => {
                inner.sessions.remove(&key);
                None
            }
            None => None,
        }
    }

    pub(super) fn end(&self, token: &str) -> bool {
        self.lock().sessions.remove(&digest(token)).is_some()
    }

    /// End every session of an admin account except the one whose token
    /// has the digest `keep`. Returns how many ended.
    pub(super) fn end_account_sessions(&self, username: &str, keep: Option<[u8; 32]>) -> usize {
        let mut inner = self.lock();
        let before = inner.sessions.len();
        inner.sessions.retain(|key, s| match s {
            StoredSession::Password(p) => p.username != username || Some(*key) == keep,
            StoredSession::Oidc(_) => true,
        });
        before - inner.sessions.len()
    }

    /// Move an account's session to a new password epoch (it changed the
    /// password itself and stays signed in).
    pub(super) fn renew_epoch(&self, token: &str, epoch: i64) {
        if let Some(StoredSession::Password(p)) = self.lock().sessions.get_mut(&digest(token)) {
            p.password_epoch = epoch;
        }
    }
}

/// The admin caller: address and identity (set by the middleware). Never fails.
pub(super) struct Caller {
    pub(super) ip: Option<IpAddr>,
    pub(super) identity: Option<AdminIdentity>,
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self {
            ip: parts.extensions.get::<ClientAddr>().map(|a| a.0.ip()),
            identity: parts.extensions.get::<AdminIdentity>().cloned(),
        })
    }
}

impl Caller {
    pub(super) fn actor(&self) -> Actor {
        let ip = self.ip.map(|ip| ip.to_string());
        match &self.identity {
            Some(AdminIdentity::Oidc(session)) => Actor::oidc_user(&session.user, ip),
            Some(AdminIdentity::Password(account)) => Actor::admin_user(&account.username, ip),
            _ => Actor::admin_token(ip),
        }
    }

    /// Stable name of the caller for `created_by` fields.
    pub(super) fn name(&self) -> String {
        match &self.identity {
            Some(AdminIdentity::Oidc(session)) => format!("oidc-user:{}", session.user),
            Some(AdminIdentity::Password(account)) => format!("admin-user:{}", account.username),
            _ => "admin-token".to_owned(),
        }
    }

    /// The admin account making the request, if it is one.
    pub(super) fn username(&self) -> Option<&str> {
        match &self.identity {
            Some(AdminIdentity::Password(account)) => Some(&account.username),
            _ => None,
        }
    }
}

/// What a route needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Required {
    /// Any signed-in caller (`whoami`, `logout`, the own account).
    Authenticated,
    Action(AdminAction),
    /// Routes not listed below: only `*` / `admin:*` (fail closed).
    AllAdmin,
}

/// The permission an admin route needs (`route` is the matched pattern).
pub fn required(method: &Method, route: &str) -> Required {
    use AdminAction as A;
    if matches!(
        route,
        "/admin/v1/auth/whoami"
            | "/admin/v1/auth/logout"
            | "/admin/v1/account"
            | "/admin/v1/account/password"
    ) {
        return Required::Authenticated;
    }
    if method == Method::GET || method == Method::HEAD {
        return Required::Action(if route == "/admin/v1/audit" {
            A::ReadAudit
        } else {
            A::Read
        });
    }
    let action = if route.starts_with("/admin/v1/access-keys") {
        A::ManageAccessKeys
    } else if route.starts_with("/admin/v1/roles") || route.starts_with("/admin/v1/bindings") {
        A::ManageRoles
    } else if route.ends_with("/quota") {
        A::ManageQuotas
    } else if route.starts_with("/admin/v1/intents/") || route == "/admin/v1/jobs/{id}/retry" {
        A::ManageIntents
    } else if route.starts_with("/admin/v1/encryption/") {
        A::ManageEncryption
    } else if route.starts_with("/admin/v1/cluster/")
        || route.starts_with("/admin/v1/backends")
        || route.starts_with("/admin/v1/migrations")
        || route.ends_with("/residency")
        || route == "/admin/v1/cache/purge"
        || route == "/admin/v1/search/reindex"
    {
        A::ManageCluster
    } else if route.ends_with("/lifecycle/run") || route == "/admin/v1/reconcile" {
        A::RunMaintenance
    } else if route.starts_with("/admin/v1/sts/") {
        A::ManageStsSessions
    } else if route == "/admin/v1/users" || route.starts_with("/admin/v1/users/") {
        A::ManageUsers
    } else {
        return Required::AllAdmin;
    };
    Required::Action(action)
}

impl Required {
    pub(super) fn allowed_by(self, grants: &Grants) -> bool {
        match self {
            Self::Authenticated => true,
            Self::Action(action) => grants.allows_admin(action),
            Self::AllAdmin => grants.allows_all_admin(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Authenticated => "authenticated",
            Self::Action(action) => action.as_str(),
            Self::AllAdmin => "admin:*",
        }
    }
}

/// Permissions of an OIDC user: bindings of the user and the groups, and
/// the configured group → role mapping.
pub async fn oidc_grants(
    state: &AdminState,
    user: &str,
    groups: &[String],
) -> storage_core::Result<Grants> {
    let mut principals = vec![PrincipalRef::new(PrincipalKind::OidcUser, user)];
    principals.extend(
        groups
            .iter()
            .take(MAX_PRINCIPALS_PER_LOOKUP - 1)
            .map(|g| PrincipalRef::new(PrincipalKind::OidcGroup, g)),
    );
    let meta = state.core.metadata();
    let mut rows = meta.permissions_for(&principals).await?;
    if let Some(oidc) = &state.oidc {
        let mut mapped: Vec<String> = groups
            .iter()
            .filter_map(|g| oidc.group_roles.get(g))
            .flatten()
            .cloned()
            .collect();
        mapped.sort();
        mapped.dedup();
        mapped.truncate(MAX_PRINCIPALS_PER_LOOKUP);
        rows.extend(meta.role_permissions(&mapped).await?);
    }
    Ok(Grants::from_rows(rows))
}

pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

fn too_many(wait: Duration) -> Response {
    let mut response = error(
        StatusCode::TOO_MANY_REQUESTS,
        "TooManyFailedAttempts",
        "too many failed authentication attempts from your address; try again later",
    );
    if let Ok(value) = wait.as_secs().max(1).to_string().parse() {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// Count an authentication failure (audit, per-address block).
fn auth_failure(state: &AdminState, ip: Option<IpAddr>, reason: &str, resource: Option<String>) {
    auth_failure_of(
        state,
        Actor {
            kind: ActorKind::Anonymous,
            id: None,
            source_ip: ip.map(|ip| ip.to_string()),
        },
        ip,
        reason,
        resource,
    );
}

/// Count an authentication failure of a known actor (an admin account
/// whose password was wrong).
pub(super) fn auth_failure_of(
    state: &AdminState,
    actor: Actor,
    ip: Option<IpAddr>,
    reason: &str,
    resource: Option<String>,
) {
    if let Some(ip) = ip {
        state.limits.auth_failures.record_failure(ip);
    }
    state.audit.record_failure(
        FailureKey {
            action: actions::ADMIN_AUTH,
            outcome: AuditOutcome::Failure,
            actor,
            reason: reason.to_owned(),
        },
        None,
        resource,
    );
}

/// Permissions of an admin account: the bindings of `admin-user:<name>`.
pub async fn account_grants(state: &AdminState, username: &str) -> storage_core::Result<Grants> {
    let rows = state
        .core
        .metadata()
        .permissions_for(&[PrincipalRef::new(PrincipalKind::AdminUser, username)])
        .await?;
    Ok(Grants::from_rows(rows))
}

/// Resolve an account session: the account must still exist, be enabled
/// and have the password the session was opened with.
async fn account_identity(
    state: &AdminState,
    token: &str,
    session: &PasswordSession,
) -> storage_core::Result<Option<PasswordIdentity>> {
    let account = state
        .core
        .metadata()
        .get_admin_user(&session.username)
        .await?;
    match account {
        Some(account)
            if !account.disabled
                && account.password_changed_at.timestamp_millis() == session.password_epoch =>
        {
            Ok(Some(PasswordIdentity {
                username: account.username,
                display_name: account.display_name,
                expires_at: session.expires_at,
            }))
        }
        _ => {
            state.sessions.end(token);
            Ok(None)
        }
    }
}

/// Authenticate `/admin/v1/*` and check the route's permission.
pub(super) async fn require_auth(
    State(state): State<Shared>,
    mut request: Request,
    next: Next,
) -> Response {
    let ip = request.extensions().get::<ClientAddr>().map(|a| a.0.ip());
    if let Some(wait) = ip.and_then(|ip| state.limits.auth_failures.blocked(ip)) {
        return too_many(wait);
    }
    let provided = bearer(request.headers());
    let token_ok = match (provided, state.token_hash) {
        (Some(token), Some(expected)) => bool::from(AdminState::hash_token(token).ct_eq(&expected)),
        _ => false,
    };
    let session = if token_ok {
        None
    } else {
        provided.and_then(|t| state.sessions.session(t).map(|s| (t, s)))
    };
    let identity = match session {
        _ if token_ok => Some(AdminIdentity::Token),
        Some((_, StoredSession::Oidc(session))) => Some(AdminIdentity::Oidc(session)),
        Some((token, StoredSession::Password(session))) => {
            match account_identity(&state, token, &session).await {
                Ok(identity) => identity.map(AdminIdentity::Password),
                Err(e) => return super::internal(e),
            }
        }
        None => None,
    };
    let Some(identity) = identity else {
        if state.token_hash.is_none() && state.oidc.is_none() {
            match super::users::password_login_available(&state).await {
                Ok(true) => {}
                Ok(false) => {
                    return error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "AdminApiDisabled",
                        "the admin API is disabled; set JAFARI_ADMIN__TOKEN, configure \
                         admin.oidc or create an admin account",
                    );
                }
                Err(e) => return super::internal(e),
            }
        }
        tracing::warn!(path = %request.uri().path(), "admin API authentication failed");
        auth_failure(
            &state,
            ip,
            if provided.is_some() {
                "InvalidToken"
            } else {
                "MissingToken"
            },
            Some(request.uri().path().to_owned()),
        );
        return error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized",
            "invalid, expired or missing bearer token",
        );
    };
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let needed = required(request.method(), &route);
    let grants = match &identity {
        AdminIdentity::Token => None,
        AdminIdentity::Oidc(session) => {
            match oidc_grants(&state, &session.user, &session.groups).await {
                Ok(grants) => Some(grants),
                Err(e) => return super::internal(e),
            }
        }
        AdminIdentity::Password(account) => match account_grants(&state, &account.username).await {
            Ok(grants) => Some(grants),
            Err(e) => return super::internal(e),
        },
    };
    if let Some(grants) = &grants
        && !needed.allowed_by(grants)
    {
        let source = ip.map(|ip| ip.to_string());
        let actor = match &identity {
            AdminIdentity::Oidc(session) => Actor::oidc_user(&session.user, source),
            AdminIdentity::Password(account) => Actor::admin_user(&account.username, source),
            AdminIdentity::Token => Actor::admin_token(source),
        };
        state.audit.record_failure(
            FailureKey {
                action: actions::ADMIN_ACCESS,
                outcome: AuditOutcome::Denied,
                actor,
                reason: needed.name().to_owned(),
            },
            None,
            Some(route),
        );
        return error(
            StatusCode::FORBIDDEN,
            "AccessDenied",
            format!("your roles do not grant {}", needed.name()),
        );
    }
    request
        .extensions_mut()
        .insert(Arc::new(grants.unwrap_or_default()));
    request.extensions_mut().insert(identity);
    next.run(request).await
}

/// Sign-in options for the console (unauthenticated).
pub(super) async fn auth_config(State(state): State<Shared>) -> Response {
    let password_login = match super::users::password_login_available(&state).await {
        Ok(available) => available,
        Err(e) => return super::internal(e),
    };
    Json(json!({
        "tokenLogin": state.token_hash.is_some(),
        "passwordLogin": password_login,
        "oidc": state.oidc.as_ref().map(|o| json!({
            "displayName": o.display_name,
            "loginUrl": "/admin/v1/auth/oidc/login",
        })),
    }))
    .into_response()
}

fn redirect(location: &str) -> Response {
    let mut response = StatusCode::FOUND.into_response();
    if let Ok(value) = HeaderValue::from_str(location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn login_error(reason: &str) -> Response {
    let mut response = redirect(&format!("{CONSOLE_PATH}?loginError={reason}"));
    clear_state_cookie(&mut response);
    response
}

fn secure_cookie(oidc: &OidcLogin) -> &'static str {
    if oidc
        .provider
        .settings()
        .redirect_url
        .starts_with("https://")
    {
        "; Secure"
    } else {
        ""
    }
}

fn clear_state_cookie(response: &mut Response) {
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "jafari_oidc_state=; Path=/admin/v1/auth/oidc; Max-Age=0; HttpOnly; SameSite=Lax",
        ),
    );
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

fn not_configured() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "OidcDisabled",
        "OpenID Connect sign-in is not configured on this node (admin.oidc)",
    )
}

/// Step 1: send the browser to the provider.
pub(super) async fn oidc_login(State(state): State<Shared>) -> Response {
    let Some(oidc) = state.oidc.as_ref() else {
        return not_configured();
    };
    let (login_state, nonce, verifier) = match (random_token(), random_token(), random_token()) {
        (Ok(a), Ok(b), Ok(c)) => (a, b, c),
        _ => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                "no randomness available",
            );
        }
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let url = match oidc
        .provider
        .authorization_url(&login_state, &nonce, &challenge)
        .await
    {
        Ok(url) => url,
        Err(e) => {
            tracing::error!(error = %e, "OIDC provider unavailable");
            return login_error("failed");
        }
    };
    state.sessions.add_pending(
        login_state.clone(),
        Pending {
            verifier,
            nonce,
            created: Instant::now(),
        },
    );
    let mut response = redirect(&url);
    if let Ok(value) = HeaderValue::from_str(&format!(
        "{STATE_COOKIE}={login_state}; Path=/admin/v1/auth/oidc; Max-Age={}; HttpOnly; SameSite=Lax{}",
        LOGIN_TTL.as_secs(),
        secure_cookie(oidc)
    )) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

#[derive(Debug, Deserialize)]
pub(super) struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Step 2: the provider sends the browser back with a code.
pub(super) async fn oidc_callback(
    State(state): State<Shared>,
    caller: Caller,
    headers: HeaderMap,
    Query(params): Query<CallbackParams>,
) -> Response {
    let Some(oidc) = state.oidc.as_ref() else {
        return not_configured();
    };
    if let Some(wait) = caller
        .ip
        .and_then(|ip| state.limits.auth_failures.blocked(ip))
    {
        return too_many(wait);
    }
    const RESOURCE: &str = "/admin/v1/auth/oidc/callback";
    if params.error.is_some() {
        auth_failure(&state, None, "ProviderError", Some(RESOURCE.into()));
        return login_error("idp");
    }
    let (Some(code), Some(login_state)) = (params.code, params.state) else {
        auth_failure(&state, caller.ip, "MissingCode", Some(RESOURCE.into()));
        return login_error("failed");
    };
    let Some(pending) = state.sessions.take_pending(&login_state) else {
        auth_failure(&state, caller.ip, "UnknownState", Some(RESOURCE.into()));
        return login_error("expired");
    };
    let bound = cookie(&headers, STATE_COOKIE)
        .is_some_and(|c| bool::from(c.as_bytes().ct_eq(login_state.as_bytes())));
    if !bound {
        auth_failure(&state, caller.ip, "StateMismatch", Some(RESOURCE.into()));
        return login_error("failed");
    }
    let identity: OidcIdentity = match oidc
        .provider
        .exchange_code(&code, &pending.verifier, &pending.nonce)
        .await
    {
        Ok(identity) => identity,
        Err(e) => {
            tracing::warn!(error = %e, "OIDC sign-in failed");
            auth_failure(&state, caller.ip, e.reason(), Some(RESOURCE.into()));
            return login_error("failed");
        }
    };
    let grants = match oidc_grants(&state, &identity.user, &identity.groups).await {
        Ok(grants) => grants,
        Err(e) => {
            tracing::error!(error = %e, "cannot resolve OIDC roles");
            return login_error("failed");
        }
    };
    let ip = caller.ip.map(|ip| ip.to_string());
    if grants.is_empty() {
        state.audit.record_failure(
            FailureKey {
                action: actions::ADMIN_ACCESS,
                outcome: AuditOutcome::Denied,
                actor: Actor::oidc_user(&identity.user, ip),
                reason: "NoRoles".into(),
            },
            None,
            Some(RESOURCE.into()),
        );
        return login_error("denied");
    }
    let Ok(one_time) = random_token() else {
        return login_error("failed");
    };
    let session = Session {
        user: identity.user.clone(),
        subject: identity.subject.clone(),
        name: identity.name.clone(),
        groups: identity.groups.clone(),
        expires_at: chrono::Utc::now()
            + chrono::Duration::from_std(oidc.session_ttl).unwrap_or(chrono::Duration::hours(1)),
    };
    if !state.sessions.add_code(&one_time, session) {
        return login_error("failed");
    }
    state
        .audit
        .record(
            AuditEvent::success(
                Actor::oidc_user(&identity.user, ip),
                actions::ADMIN_SESSION_CREATE,
                &identity.subject,
            )
            .detail(json!({
                "name": identity.name,
                "groups": identity.groups,
                "roles": grants.roles(),
            })),
        )
        .await;
    let mut response = redirect(&format!("{CONSOLE_PATH}?login={one_time}"));
    clear_state_cookie(&mut response);
    response
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionBody {
    code: String,
}

/// Step 3: the console trades the one-time code for a session token.
pub(super) async fn create_session(
    State(state): State<Shared>,
    caller: Caller,
    Json(body): Json<SessionBody>,
) -> Response {
    if let Some(wait) = caller
        .ip
        .and_then(|ip| state.limits.auth_failures.blocked(ip))
    {
        return too_many(wait);
    }
    let Some(session) = state.sessions.take_code(&body.code) else {
        auth_failure(
            &state,
            caller.ip,
            "InvalidLoginCode",
            Some("/admin/v1/auth/session".into()),
        );
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidLoginCode",
            "the sign-in code is unknown, used or expired; sign in again",
        );
    };
    let token = match random_token() {
        Ok(token) => format!("jas_{token}"),
        Err(response) => return response,
    };
    if !state
        .sessions
        .add_session(&token, StoredSession::Oidc(session.clone()))
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "TooManySessions",
            "too many admin sessions are open on this node",
        );
    }
    let grants = match oidc_grants(&state, &session.user, &session.groups).await {
        Ok(grants) => grants,
        Err(e) => return super::internal(e),
    };
    let identity = whoami_json(&AdminIdentity::Oidc(session.clone()), &grants);
    Json(json!({
        "token": token,
        "expiresAt": session.expires_at.to_rfc3339(),
        "identity": identity,
    }))
    .into_response()
}

fn sorted_permissions(grants: &Grants) -> Vec<&str> {
    let mut permissions: Vec<&str> = grants
        .permissions()
        .iter()
        .map(|p| p.action.as_str())
        .collect();
    permissions.sort_unstable();
    permissions.dedup();
    permissions
}

pub(super) fn whoami_json(identity: &AdminIdentity, grants: &Grants) -> serde_json::Value {
    match identity {
        AdminIdentity::Token => json!({
            "kind": "admin-token",
            "id": null,
            "name": null,
            "groups": [],
            "roles": [],
            "permissions": ["*"],
            "expiresAt": null,
        }),
        AdminIdentity::Oidc(session) => json!({
            "kind": "oidc",
            "id": session.user,
            "name": session.name,
            "groups": session.groups,
            "roles": grants.roles(),
            "permissions": sorted_permissions(grants),
            "expiresAt": session.expires_at.to_rfc3339(),
        }),
        AdminIdentity::Password(account) => json!({
            "kind": "password",
            "id": account.username,
            "name": account.display_name,
            "groups": [],
            "roles": grants.roles(),
            "permissions": sorted_permissions(grants),
            "expiresAt": account.expires_at.to_rfc3339(),
        }),
    }
}

pub(super) async fn whoami(request: Request) -> Response {
    let identity = request
        .extensions()
        .get::<AdminIdentity>()
        .cloned()
        .unwrap_or(AdminIdentity::Token);
    let grants = request
        .extensions()
        .get::<Arc<Grants>>()
        .cloned()
        .unwrap_or_default();
    Json(whoami_json(&identity, &grants)).into_response()
}

pub(super) async fn logout(State(state): State<Shared>, headers: HeaderMap) -> Response {
    if let Some(token) = bearer(&headers) {
        state.sessions.end(token);
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_map_to_permissions() {
        use AdminAction as A;
        let get = Method::GET;
        let post = Method::POST;
        let cases = [
            (&get, "/admin/v1/info", Required::Action(A::Read)),
            (&get, "/admin/v1/roles", Required::Action(A::Read)),
            (&get, "/admin/v1/audit", Required::Action(A::ReadAudit)),
            (&get, "/admin/v1/auth/whoami", Required::Authenticated),
            (&post, "/admin/v1/auth/logout", Required::Authenticated),
            (
                &post,
                "/admin/v1/access-keys",
                Required::Action(A::ManageAccessKeys),
            ),
            (
                &Method::DELETE,
                "/admin/v1/access-keys/{id}",
                Required::Action(A::ManageAccessKeys),
            ),
            (&post, "/admin/v1/roles", Required::Action(A::ManageRoles)),
            (
                &Method::DELETE,
                "/admin/v1/bindings/{id}",
                Required::Action(A::ManageRoles),
            ),
            (
                &Method::PUT,
                "/admin/v1/buckets/{bucket}/quota",
                Required::Action(A::ManageQuotas),
            ),
            (
                &Method::PUT,
                "/admin/v1/tenants/{tenant}/quota",
                Required::Action(A::ManageQuotas),
            ),
            (
                &Method::PUT,
                "/admin/v1/intents/{name}",
                Required::Action(A::ManageIntents),
            ),
            (
                &post,
                "/admin/v1/jobs/{id}/retry",
                Required::Action(A::ManageIntents),
            ),
            (
                &post,
                "/admin/v1/encryption/rotate",
                Required::Action(A::ManageEncryption),
            ),
            (
                &post,
                "/admin/v1/cluster/nodes/{id}/state",
                Required::Action(A::ManageCluster),
            ),
            (
                &Method::PATCH,
                "/admin/v1/backends/{id}",
                Required::Action(A::ManageCluster),
            ),
            (
                &post,
                "/admin/v1/migrations/{id}/{action}",
                Required::Action(A::ManageCluster),
            ),
            (
                &Method::PUT,
                "/admin/v1/buckets/{bucket}/residency",
                Required::Action(A::ManageCluster),
            ),
            (
                &post,
                "/admin/v1/cache/purge",
                Required::Action(A::ManageCluster),
            ),
            (
                &post,
                "/admin/v1/search/reindex",
                Required::Action(A::ManageCluster),
            ),
            (
                &post,
                "/admin/v1/buckets/{bucket}/lifecycle/run",
                Required::Action(A::RunMaintenance),
            ),
            (
                &post,
                "/admin/v1/reconcile",
                Required::Action(A::RunMaintenance),
            ),
            (
                &Method::GET,
                "/admin/v1/sts/sessions",
                Required::Action(A::Read),
            ),
            (
                &Method::DELETE,
                "/admin/v1/sts/sessions/{id}",
                Required::Action(A::ManageStsSessions),
            ),
            (
                &post,
                "/admin/v1/sts/sessions/revoke",
                Required::Action(A::ManageStsSessions),
            ),
            (&get, "/admin/v1/account", Required::Authenticated),
            (&Method::PATCH, "/admin/v1/account", Required::Authenticated),
            (&post, "/admin/v1/account/password", Required::Authenticated),
            (&get, "/admin/v1/users", Required::Action(A::Read)),
            (&post, "/admin/v1/users", Required::Action(A::ManageUsers)),
            (
                &Method::PATCH,
                "/admin/v1/users/{username}",
                Required::Action(A::ManageUsers),
            ),
            (
                &Method::DELETE,
                "/admin/v1/users/{username}",
                Required::Action(A::ManageUsers),
            ),
            (
                &post,
                "/admin/v1/users/{username}/password",
                Required::Action(A::ManageUsers),
            ),
            (&post, "/admin/v1/something-new", Required::AllAdmin),
        ];
        for (method, route, expected) in cases {
            assert_eq!(required(method, route), expected, "{method} {route}");
        }
    }

    #[test]
    fn one_time_codes_and_sessions() {
        let sessions = Sessions::default();
        let session = Session {
            user: "u".into(),
            subject: "u".into(),
            name: "U".into(),
            groups: vec![],
            expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
        };
        assert!(sessions.add_code("code", session.clone()));
        assert!(sessions.take_code("code").is_some());
        assert!(sessions.take_code("code").is_none(), "single use");
        assert!(sessions.add_session("tok", StoredSession::Oidc(session.clone())));
        assert!(sessions.session("tok").is_some());
        assert!(sessions.end("tok"));
        assert!(sessions.session("tok").is_none());
        let expired = Session {
            expires_at: chrono::Utc::now() - chrono::Duration::seconds(1),
            ..session.clone()
        };
        assert!(sessions.add_session("old", StoredSession::Oidc(expired)));
        assert!(sessions.session("old").is_none());

        // Account sessions end together, except the one kept.
        let account = |name: &str| {
            StoredSession::Password(PasswordSession {
                username: name.into(),
                expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
                password_epoch: 1,
            })
        };
        assert!(sessions.add_session("a1", account("alice")));
        assert!(sessions.add_session("a2", account("alice")));
        assert!(sessions.add_session("a3", account("alice")));
        assert!(sessions.add_session("b1", account("bob")));
        assert!(sessions.add_session("o1", StoredSession::Oidc(session)));
        sessions.renew_epoch("a1", 7);
        assert!(matches!(
            sessions.session("a1"),
            Some(StoredSession::Password(p)) if p.password_epoch == 7
        ));
        assert_eq!(
            sessions.end_account_sessions("alice", Some(digest("a1"))),
            2
        );
        assert!(sessions.session("a1").is_some());
        assert!(sessions.session("a2").is_none());
        assert!(sessions.session("b1").is_some());
        assert!(sessions.session("o1").is_some());
        assert_eq!(sessions.end_account_sessions("alice", None), 1);
        assert!(sessions.session("a1").is_none());
    }

    #[test]
    fn cookies() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; jafari_oidc_state=xyz; b=2"),
        );
        assert_eq!(cookie(&headers, STATE_COOKIE), Some("xyz"));
        assert_eq!(cookie(&headers, "c"), None);
    }
}
