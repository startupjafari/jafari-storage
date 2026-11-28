//! Temporary credentials issued by the data-plane STS endpoint
//! (`AssumeRoleWithWebIdentity`).
//!
//! A session is an access key id, a secret (sealed at rest like access-key
//! secrets) and a session token (only its SHA-256 hash is stored: the
//! server compares it, it never needs the token itself). It acts with the
//! permissions of one RBAC role, for the identity that presented the web
//! identity token (issuer, subject, user claim and a snapshot of its
//! groups), until it expires or is revoked.
//!
//! This module holds the data model and its shape limits; issuing,
//! validation and the wire protocol live in `storage-auth::sts`.

use chrono::{DateTime, Utc};

use crate::types::{TenantId, UserId};

/// Most groups kept in a session's snapshot.
pub const MAX_SNAPSHOT_GROUPS: usize = 256;
/// Longest `RoleSessionName` (AWS: 2 to 64 characters).
pub const MAX_SESSION_NAME: usize = 64;

/// One set of temporary credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct StsSession {
    /// Assigned by the store (listing cursor); ignored on insert.
    pub id: i64,
    pub access_key_id: String,
    /// The secret access key, sealed with the master key (access key id as
    /// associated data).
    pub sealed_secret: Vec<u8>,
    /// SHA-256 of the session token.
    pub token_hash: [u8; 32],
    pub tenant_id: TenantId,
    pub user_id: UserId,
    /// The assumed RBAC role.
    pub role: String,
    /// `iss` of the web identity token.
    pub issuer: String,
    /// `sub` of the web identity token.
    pub subject: String,
    /// The configured user claim (what `oidc-user` bindings name).
    pub user: String,
    /// The token's groups when the session was issued.
    pub groups: Vec<String>,
    /// `RoleSessionName`.
    pub session_name: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for StsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StsSession")
            .field("id", &self.id)
            .field("access_key_id", &self.access_key_id)
            .field("role", &self.role)
            .field("subject", &self.subject)
            .field("session_name", &self.session_name)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .finish_non_exhaustive()
    }
}

impl StsSession {
    /// Neither revoked nor expired at `now`.
    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        self.revoked_at.is_none() && self.expires_at > now
    }
}

/// Result of storing a new session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StsInsert {
    /// Stored, with this id.
    Inserted(i64),
    /// The subject already holds the maximum number of active sessions.
    TooManySessions,
}

/// Filter for listing sessions, ordered by id (creation order).
#[derive(Debug, Clone, Default)]
pub struct StsSessionFilter {
    pub subject: Option<String>,
    pub role: Option<String>,
    /// Only sessions neither revoked nor expired at `now`.
    pub active_at: Option<DateTime<Utc>>,
    /// Continue after this id (cursor).
    pub after_id: i64,
    pub limit: u32,
}
