//! Admin API for STS sessions (temporary credentials): listing and
//! revocation. Listing needs `admin:Read`, revocation
//! `admin:ManageStsSessions`. Secrets and token hashes are never returned.

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use serde_json::json;
use storage_core::audit::{AuditEvent, actions};
use storage_core::ports::MAX_STS_SESSIONS_PER_PAGE;
use storage_core::sts::{StsSession, StsSessionFilter};

use super::{Caller, Shared, error, internal};

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/admin/v1/sts/sessions", get(list_sessions))
        .route(
            "/admin/v1/sts/sessions/{id}",
            axum::routing::delete(revoke_session),
        )
        .route(
            "/admin/v1/sts/sessions/revoke",
            axum::routing::post(revoke_subject),
        )
}

/// What the API shows of a session.
pub fn session_json(session: &StsSession, now: chrono::DateTime<chrono::Utc>) -> serde_json::Value {
    json!({
        "id": session.id,
        "accessKeyId": session.access_key_id,
        "role": session.role,
        "issuer": session.issuer,
        "subject": session.subject,
        "user": session.user,
        "groups": session.groups,
        "sessionName": session.session_name,
        "createdAt": session.created_at.to_rfc3339(),
        "expiresAt": session.expires_at.to_rfc3339(),
        "revokedAt": session.revoked_at.map(|t| t.to_rfc3339()),
        "active": session.is_active(now),
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListParams {
    subject: Option<String>,
    role: Option<String>,
    /// Only sessions neither revoked nor expired.
    active: Option<bool>,
    after: Option<i64>,
    limit: Option<u32>,
}

async fn list_sessions(State(state): State<Shared>, Query(params): Query<ListParams>) -> Response {
    let now = chrono::Utc::now();
    let limit = params
        .limit
        .unwrap_or(100)
        .clamp(1, MAX_STS_SESSIONS_PER_PAGE);
    let filter = StsSessionFilter {
        subject: params.subject.filter(|s| !s.is_empty()),
        role: params.role.filter(|r| !r.is_empty()),
        active_at: params.active.unwrap_or(false).then_some(now),
        after_id: params.after.unwrap_or(0),
        limit,
    };
    match state.core.metadata().list_sts_sessions(&filter).await {
        Ok(sessions) => Json(json!({
            "sessions": sessions.iter().map(|s| session_json(s, now)).collect::<Vec<_>>(),
            "next": (sessions.len() == limit as usize)
                .then(|| sessions.last().map(|s| s.id))
                .flatten(),
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

async fn revoke_session(
    State(state): State<Shared>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    match state.credentials.revoke_session(&id).await {
        Ok(Some(session)) => {
            state
                .audit
                .record(
                    AuditEvent::success(caller.actor(), actions::STS_SESSION_REVOKE, &id)
                        .tenant(&session.tenant_id)
                        .detail(json!({
                            "role": session.role,
                            "subject": session.subject,
                            "sessionName": session.session_name,
                        })),
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => match state.core.metadata().get_sts_session(&id).await {
            // Revoking twice changes nothing.
            Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
            Ok(None) => error(
                StatusCode::NOT_FOUND,
                "NoSuchSession",
                "no session with this access key id",
            ),
            Err(e) => internal(e),
        },
        Err(e) => internal(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RevokeSubjectBody {
    subject: String,
}

/// Revoke every unexpired session of a subject (`sub` claim).
async fn revoke_subject(
    State(state): State<Shared>,
    caller: Caller,
    Json(body): Json<RevokeSubjectBody>,
) -> Response {
    let subject = body.subject.trim();
    if subject.is_empty() || subject.chars().count() > storage_core::rbac::MAX_PRINCIPAL_ID {
        return error(
            StatusCode::BAD_REQUEST,
            "InvalidArgument",
            "subject must be 1 to 256 characters",
        );
    }
    match state.credentials.revoke_sessions_of(subject).await {
        Ok(revoked) => {
            if revoked > 0 {
                state
                    .audit
                    .record(
                        AuditEvent::success(
                            caller.actor(),
                            actions::STS_SESSION_REVOKE,
                            format!("subject:{subject}"),
                        )
                        .detail(json!({ "revoked": revoked })),
                    )
                    .await;
            }
            Json(json!({ "revoked": revoked })).into_response()
        }
        Err(e) => internal(e),
    }
}
