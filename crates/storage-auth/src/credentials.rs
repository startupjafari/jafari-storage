//! Credential resolution and access-key lifecycle.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use storage_core::errors::Result;
use storage_core::ports::MetadataStore;
use storage_core::rbac::{PrincipalKind, PrincipalRef};
use storage_core::types::{AccessKey, KeyStatus, Role, TenantId, UserId};

use crate::policy::Principal;
use crate::rbac::Grants;
use crate::secrets::{self, SecretSealer};

/// Resolved credentials: everything needed to verify a signature and
/// authorize the request.
pub struct Credentials {
    pub principal: Principal,
    pub secret: String,
    pub status: KeyStatus,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("principal", &self.principal)
            .field("status", &self.status)
            .field("secret", &"<redacted>")
            .finish()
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
                role: key.role,
                bucket_scope: key.bucket_scope,
                grants: Arc::new(grants),
            },
            secret,
            status: key.status,
        });
        let mut cache = self.cache.write().expect("credential cache poisoned");
        if cache.len() >= CACHE_CAPACITY {
            cache.clear();
        }
        cache.insert(key.access_key_id, (Instant::now(), creds.clone()));
        Ok(Some(creds))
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
