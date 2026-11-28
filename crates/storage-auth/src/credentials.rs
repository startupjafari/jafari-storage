//! Credential resolution and access-key lifecycle, for long-term access
//! keys and for the temporary credentials of STS sessions.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use storage_core::errors::Result;
use storage_core::ports::MetadataStore;
use storage_core::rbac::{PrincipalKind, PrincipalRef};
use storage_core::sts::{StsInsert, StsSession};
use storage_core::types::{AccessKey, KeyStatus, Role, TenantId, UserId};

use crate::policy::{AssumedRole, Principal};
use crate::rbac::Grants;
use crate::secrets::{self, SecretSealer};
use crate::sigv4::{AuthError, constant_time_eq_bytes};

/// Resolved credentials: everything needed to verify a signature and
/// authorize the request.
pub struct Credentials {
    pub principal: Principal,
    pub secret: String,
    /// `Disabled` for disabled keys and revoked sessions.
    pub status: KeyStatus,
    /// Set for temporary credentials.
    pub session: Option<SessionCheck>,
}

/// What a request with temporary credentials must prove.
#[derive(Clone)]
pub struct SessionCheck {
    /// SHA-256 of the session token.
    pub token_hash: [u8; 32],
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("principal", &self.principal)
            .field("status", &self.status)
            .field("expires_at", &self.session.as_ref().map(|s| s.expires_at))
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// SHA-256 of a session token (what the store keeps).
pub fn session_token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

impl Credentials {
    /// Check the session token a request carries (`X-Amz-Security-Token`,
    /// or the `x-amz-security-token` field of a POST form) against these
    /// credentials, and the expiry of temporary credentials.
    ///
    /// * long-term keys must not carry a token (`InvalidToken`, as S3);
    /// * temporary credentials without their token are not usable
    ///   (`InvalidAccessKeyId`), with another token `InvalidToken`, and
    ///   past their expiry `ExpiredToken`.
    pub fn check_session(
        &self,
        token: Option<&str>,
        now: DateTime<Utc>,
    ) -> std::result::Result<(), AuthError> {
        match (&self.session, token) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err(AuthError::InvalidToken),
            (Some(_), None) => Err(AuthError::InvalidAccessKeyId),
            (Some(session), Some(token)) => {
                if !constant_time_eq_bytes(&session_token_hash(token), &session.token_hash) {
                    return Err(AuthError::InvalidToken);
                }
                if now >= session.expires_at {
                    return Err(AuthError::ExpiredToken);
                }
                Ok(())
            }
        }
    }
}

/// `arn:jafari:iam::<tenant>:role/<role>`.
pub fn role_arn(tenant: &TenantId, role: &str) -> String {
    format!("arn:jafari:iam::{}:role/{role}", tenant.as_str())
}

/// `arn:jafari:sts::<tenant>:assumed-role/<role>/<session name>`.
pub fn assumed_role_arn(tenant: &TenantId, role: &str, session_name: &str) -> String {
    format!(
        "arn:jafari:sts::{}:assumed-role/{role}/{session_name}",
        tenant.as_str()
    )
}

/// A request for temporary credentials (identity already validated, the
/// role already authorized).
#[derive(Debug, Clone)]
pub struct NewSession {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub role: String,
    pub issuer: String,
    pub subject: String,
    pub user: String,
    pub groups: Vec<String>,
    pub session_name: String,
    pub duration: chrono::Duration,
    /// Refuse when the subject already holds this many active sessions.
    pub max_active_per_subject: u32,
}

/// Freshly issued temporary credentials. Secret and token are shown once.
pub struct IssuedSession {
    pub session: StsSession,
    pub secret: String,
    pub token: String,
}

impl std::fmt::Debug for IssuedSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedSession")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

const CACHE_CAPACITY: usize = 10_000;

/// Looks up access keys, unseals secrets and caches the result briefly.
///
/// Only *positive* lookups are cached (so random key ids cannot grow the
/// cache), and changes made through this type invalidate the entry at once
/// (role and binding changes call [`invalidate_all`](Self::invalidate_all)).
/// Changes made by another process become visible after `ttl`.
pub struct CredentialStore {
    meta: Arc<dyn MetadataStore>,
    sealer: SecretSealer,
    ttl: Duration,
    cache: RwLock<HashMap<String, (Instant, Arc<Credentials>)>>,
}

/// A freshly created key. The secret is shown exactly once.
pub struct IssuedKey {
    pub key: AccessKey,
    pub secret: String,
}

#[derive(Debug, Clone)]
pub struct NewKeyRequest {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub role: Role,
    pub bucket_scope: Option<Vec<String>>,
    pub description: Option<String>,
    /// Use these credentials instead of generating them (bootstrap only).
    pub fixed: Option<(String, String)>,
}

impl CredentialStore {
    pub fn new(meta: Arc<dyn MetadataStore>, sealer: SecretSealer, ttl: Duration) -> Self {
        Self {
            meta,
            sealer,
            ttl,
            cache: RwLock::new(HashMap::new()),
        }
    }

    pub async fn resolve(&self, access_key_id: &str) -> Result<Option<Arc<Credentials>>> {
        if let Some((at, creds)) = self
            .cache
            .read()
            .expect("credential cache poisoned")
            .get(access_key_id)
            && at.elapsed() < self.ttl
        {
            return Ok(Some(creds.clone()));
        }
        // Temporary credentials have their own prefix; anything else (and
        // a bootstrap key that happens to look alike) is an access key.
        if secrets::is_session_key_id(access_key_id)
            && let Some(session) = self.meta.get_sts_session(access_key_id).await?
        {
            let creds = Arc::new(self.session_credentials(session).await?);
            self.remember(access_key_id, creds.clone());
            return Ok(Some(creds));
        }
        let Some(key) = self.meta.get_access_key(access_key_id).await? else {
            return Ok(None);
        };
        let secret = self.sealer.open(&key.access_key_id, &key.sealed_secret)?;
        // Roles bound to the key add to its own role.
        let grants = Grants::from_rows(
            self.meta
                .permissions_for(&[PrincipalRef::new(
                    PrincipalKind::AccessKey,
                    &key.access_key_id,
                )])
                .await?,
        );
        let creds = Arc::new(Credentials {
            principal: Principal {
                access_key_id: key.access_key_id.clone(),
                tenant_id: key.tenant_id,
                user_id: key.user_id,
                role: Some(key.role),
                bucket_scope: key.bucket_scope,
                grants: Arc::new(grants),
                session: None,
            },
            secret,
            status: key.status,
            session: None,
        });
        self.remember(&key.access_key_id, creds.clone());
        Ok(Some(creds))
    }

    fn remember(&self, access_key_id: &str, creds: Arc<Credentials>) {
        let mut cache = self.cache.write().expect("credential cache poisoned");
        if cache.len() >= CACHE_CAPACITY {
            cache.clear();
        }
        cache.insert(access_key_id.to_owned(), (Instant::now(), creds));
    }

    /// Temporary credentials act with the permissions of their role alone
    /// (resolved now, so role changes apply like binding changes).
    async fn session_credentials(&self, session: StsSession) -> Result<Credentials> {
        let secret = self
            .sealer
            .open(&session.access_key_id, &session.sealed_secret)?;
        let grants = Grants::from_rows(
            self.meta
                .role_permissions(std::slice::from_ref(&session.role))
                .await?,
        );
        let assumed = AssumedRole {
            role_arn: role_arn(&session.tenant_id, &session.role),
            arn: assumed_role_arn(&session.tenant_id, &session.role, &session.session_name),
            role: session.role,
            issuer: session.issuer,
            subject: session.subject,
            session_name: session.session_name,
        };
        Ok(Credentials {
            principal: Principal {
                access_key_id: session.access_key_id,
                tenant_id: session.tenant_id,
                user_id: session.user_id,
                role: None,
                bucket_scope: None,
                grants: Arc::new(grants),
                session: Some(Arc::new(assumed)),
            },
            secret,
            status: if session.revoked_at.is_some() {
                KeyStatus::Disabled
            } else {
                KeyStatus::Active
            },
            session: Some(SessionCheck {
                token_hash: session.token_hash,
                expires_at: session.expires_at,
            }),
        })
    }

    /// Issue temporary credentials. `Ok(None)`: the subject already holds
    /// the maximum number of active sessions.
    pub async fn issue_session(&self, request: NewSession) -> Result<Option<IssuedSession>> {
        let access_key_id = secrets::generate_session_key_id()?;
        let secret = secrets::generate_secret_key()?;
        let token = secrets::generate_session_token()?;
        let now = Utc::now();
        let session = StsSession {
            id: 0,
            sealed_secret: self.sealer.seal(&access_key_id, &secret)?,
            token_hash: session_token_hash(&token),
            access_key_id,
            tenant_id: request.tenant_id,
            user_id: request.user_id,
            role: request.role,
            issuer: request.issuer,
            subject: request.subject,
            user: request.user,
            groups: request.groups,
            session_name: request.session_name,
            created_at: now,
            expires_at: now + request.duration,
            revoked_at: None,
        };
        match self
            .meta
            .insert_sts_session(&session, request.max_active_per_subject)
            .await?
        {
            StsInsert::TooManySessions => Ok(None),
            StsInsert::Inserted(id) => {
                tracing::info!(
                    access_key_id = %session.access_key_id,
                    role = %session.role,
                    expires_at = %session.expires_at,
                    "temporary credentials issued"
                );
                Ok(Some(IssuedSession {
                    session: StsSession { id, ..session },
                    secret,
                    token,
                }))
            }
        }
    }

    /// Revoke one session (effective at once on this node, on the others
    /// after the cache TTL). Returns it when it was not revoked yet.
    pub async fn revoke_session(&self, access_key_id: &str) -> Result<Option<StsSession>> {
        let revoked = self
            .meta
            .revoke_sts_session(access_key_id, Utc::now())
            .await?;
        self.invalidate(access_key_id);
        if revoked.is_some() {
            tracing::info!(%access_key_id, "temporary credentials revoked");
        }
        Ok(revoked)
    }

    /// Revoke every unexpired session of a subject.
    pub async fn revoke_sessions_of(&self, subject: &str) -> Result<u64> {
        let revoked = self
            .meta
            .revoke_sts_sessions_of(subject, Utc::now())
            .await?;
        if revoked > 0 {
            self.invalidate_all();
            tracing::info!(revoked, "temporary credentials of a subject revoked");
        }
        Ok(revoked)
    }

    pub fn invalidate(&self, access_key_id: &str) {
        self.cache
            .write()
            .expect("credential cache poisoned")
            .remove(access_key_id);
    }

    /// Forget every cached key (role or binding changes).
    pub fn invalidate_all(&self) {
        self.cache
            .write()
            .expect("credential cache poisoned")
            .clear();
    }

    pub async fn issue(&self, request: NewKeyRequest) -> Result<IssuedKey> {
        let (access_key_id, secret) = match request.fixed {
            Some((id, secret)) => {
                secrets::validate_access_key_id(&id)?;
                secrets::validate_secret_key(&secret)?;
                (id, secret)
            }
            None => (
                secrets::generate_access_key_id()?,
                secrets::generate_secret_key()?,
            ),
        };
        let key = AccessKey {
            sealed_secret: self.sealer.seal(&access_key_id, &secret)?,
            access_key_id,
            tenant_id: request.tenant_id,
            user_id: request.user_id,
            role: request.role,
            status: KeyStatus::Active,
            bucket_scope: request.bucket_scope,
            description: request.description,
            created_at: Utc::now(),
        };
        self.meta.insert_access_key(&key).await?;
        tracing::info!(
            access_key_id = %key.access_key_id,
            tenant = %key.tenant_id,
            role = key.role.as_str(),
            "access key issued"
        );
        Ok(IssuedKey { key, secret })
    }

    pub async fn set_status(&self, access_key_id: &str, status: KeyStatus) -> Result<bool> {
        let changed = self
            .meta
            .set_access_key_status(access_key_id, status)
            .await?;
        self.invalidate(access_key_id);
        if changed {
            tracing::info!(%access_key_id, status = status.as_str(), "access key status changed");
        }
        Ok(changed)
    }

    pub async fn revoke(&self, access_key_id: &str) -> Result<bool> {
        let removed = self.meta.delete_access_key(access_key_id).await?;
        self.invalidate(access_key_id);
        if removed {
            tracing::info!(%access_key_id, "access key deleted");
        }
        Ok(removed)
    }

    pub async fn list(&self) -> Result<Vec<AccessKey>> {
        self.meta.list_access_keys().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(session: Option<SessionCheck>) -> Credentials {
        Credentials {
            principal: Principal {
                access_key_id: "JTKEY".into(),
                tenant_id: TenantId::from_raw("ten"),
                user_id: UserId::from_raw("usr"),
                role: None,
                bucket_scope: None,
                grants: Arc::default(),
                session: None,
            },
            secret: "top-secret".into(),
            status: KeyStatus::Active,
            session,
        }
    }

    #[test]
    fn session_tokens_and_expiry() {
        let now = Utc::now();
        let long_term = credentials(None);
        assert_eq!(long_term.check_session(None, now), Ok(()));
        assert_eq!(
            long_term.check_session(Some("token"), now),
            Err(AuthError::InvalidToken)
        );
        let temporary = credentials(Some(SessionCheck {
            token_hash: session_token_hash("the-token"),
            expires_at: now + chrono::Duration::minutes(5),
        }));
        assert_eq!(temporary.check_session(Some("the-token"), now), Ok(()));
        assert_eq!(
            temporary.check_session(None, now),
            Err(AuthError::InvalidAccessKeyId)
        );
        assert_eq!(
            temporary.check_session(Some("another"), now),
            Err(AuthError::InvalidToken)
        );
        assert_eq!(
            temporary.check_session(Some("the-token"), now + chrono::Duration::minutes(5)),
            Err(AuthError::ExpiredToken)
        );
        assert!(!format!("{temporary:?}").contains("top-secret"));
    }

    #[test]
    fn arns() {
        let tenant = TenantId::from_raw("ten_default");
        assert_eq!(
            role_arn(&tenant, "ci"),
            "arn:jafari:iam::ten_default:role/ci"
        );
        assert_eq!(
            assumed_role_arn(&tenant, "ci", "run-1"),
            "arn:jafari:sts::ten_default:assumed-role/ci/run-1"
        );
    }
}
