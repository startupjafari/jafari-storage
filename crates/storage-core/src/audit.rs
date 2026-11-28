//! Security audit log.
//!
//! Two kinds of entries, with different durability trade-offs:
//!
//! * **Administrative actions** (access keys, bucket lifecycle, bucket
//!   configuration) are rare and must not get lost: [`AuditLog::record`]
//!   writes them before the caller answers the request.
//! * **Failures** (authentication errors, denied requests) can be produced at
//!   any rate by anyone on the network. Writing each one would let an attacker
//!   flood the metadata store, so [`AuditLog::record_failure`] only counts them
//!   in memory, per (action, source, actor, reason). [`AuditLog::flush`] turns
//!   each group into one entry carrying the count. The number of groups is
//!   bounded; beyond it, failures are counted in a single overflow group.
//!
//! Entries never contain secrets.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::errors::Result;
use crate::ports::MetadataStore;
use crate::types::TenantId;

/// Most distinct failure groups held between two flushes.
pub const MAX_FAILURE_GROUPS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActorKind {
    /// An S3 access key.
    AccessKey,
    /// The admin API bearer token (break-glass).
    AdminToken,
    /// A person signed in to the admin plane through OpenID Connect.
    OidcUser,
    /// An admin account signed in with username and password.
    AdminUser,
    /// The local `jafari-storage` CLI.
    Cli,
    /// The server itself (bootstrap, maintenance).
    System,
    /// No usable credentials.
    Anonymous,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AccessKey => "access-key",
            Self::AdminToken => "admin-token",
            Self::OidcUser => "oidc-user",
            Self::AdminUser => "admin-user",
            Self::Cli => "cli",
            Self::System => "system",
            Self::Anonymous => "anonymous",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "access-key" => Self::AccessKey,
            "admin-token" => Self::AdminToken,
            "oidc-user" => Self::OidcUser,
            "admin-user" => Self::AdminUser,
            "cli" => Self::Cli,
            "system" => Self::System,
            "anonymous" => Self::Anonymous,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuditOutcome {
    Success,
    /// Authentication failed (unknown key, bad signature, bad token, …).
    Failure,
    /// Authenticated (or anonymous) but not allowed.
    Denied,
}

impl AuditOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Denied => "denied",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "success" => Self::Success,
            "failure" => Self::Failure,
            "denied" => Self::Denied,
            _ => return None,
        })
    }
}

/// Who did something, and from where.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Actor {
    pub kind: ActorKind,
    /// Access key id, CLI user name, … (never a secret).
    pub id: Option<String>,
    pub source_ip: Option<String>,
}

impl Actor {
    pub fn access_key(id: impl Into<String>, source_ip: Option<String>) -> Self {
        Self {
            kind: ActorKind::AccessKey,
            id: Some(id.into()),
            source_ip,
        }
    }

    pub fn admin_token(source_ip: Option<String>) -> Self {
        Self {
            kind: ActorKind::AdminToken,
            id: None,
            source_ip,
        }
    }

    /// An OpenID Connect user (id: the user claim, e.g. the subject).
    pub fn oidc_user(id: impl Into<String>, source_ip: Option<String>) -> Self {
        Self {
            kind: ActorKind::OidcUser,
            id: Some(id.into()),
            source_ip,
        }
    }

    /// An admin account (id: its username).
    pub fn admin_user(username: impl Into<String>, source_ip: Option<String>) -> Self {
        Self {
            kind: ActorKind::AdminUser,
            id: Some(username.into()),
            source_ip,
        }
    }

    pub fn cli(user: Option<String>) -> Self {
        Self {
            kind: ActorKind::Cli,
            id: user,
            source_ip: None,
        }
    }

    pub fn system() -> Self {
        Self {
            kind: ActorKind::System,
            id: None,
            source_ip: None,
        }
    }
}

/// Stable action names (`<area>.<verb>`), used for filtering.
pub mod actions {
    pub const ACCESS_KEY_CREATE: &str = "access-key.create";
    pub const ACCESS_KEY_ENABLE: &str = "access-key.enable";
    pub const ACCESS_KEY_DISABLE: &str = "access-key.disable";
    pub const ACCESS_KEY_DELETE: &str = "access-key.delete";
    pub const BUCKET_CREATE: &str = "bucket.create";
    pub const BUCKET_DELETE: &str = "bucket.delete";
    pub const BUCKET_VERSIONING_PUT: &str = "bucket.versioning.put";
    pub const BUCKET_CORS_PUT: &str = "bucket.cors.put";
    pub const BUCKET_CORS_DELETE: &str = "bucket.cors.delete";
    pub const BUCKET_POLICY_PUT: &str = "bucket.policy.put";
    pub const BUCKET_POLICY_DELETE: &str = "bucket.policy.delete";
    pub const BUCKET_LIFECYCLE_PUT: &str = "bucket.lifecycle.put";
    pub const BUCKET_LIFECYCLE_DELETE: &str = "bucket.lifecycle.delete";
    /// A lifecycle pass that changed something (one entry per bucket and pass).
    pub const LIFECYCLE_RUN: &str = "lifecycle.run";
    /// The scrubber found a blob damaged (once per transition, with the
    /// affected objects).
    pub const INTEGRITY_DAMAGE: &str = "integrity.damage";
    /// Quota set or changed (resource `bucket:<name>` / `tenant:<id>`).
    pub const QUOTA_PUT: &str = "quota.put";
    pub const QUOTA_DELETE: &str = "quota.delete";
    /// A new intent policy version (resource: the intent name).
    pub const INTENT_POLICY_PUT: &str = "intent.policy.put";
    /// A new KEK version (resource: its key id).
    pub const KEK_ROTATE: &str = "encryption.kek.rotate";
    /// Cluster node administrative state (resource: node id).
    pub const NODE_STATE: &str = "cluster.node.state";
    /// External backend registry (resource: backend name).
    pub const BACKEND_CREATE: &str = "backend.create";
    pub const BACKEND_UPDATE: &str = "backend.update";
    pub const BACKEND_DELETE: &str = "backend.delete";
    /// Portable Objects migration started or controlled (resource: id).
    pub const MIGRATION_START: &str = "migration.start";
    pub const MIGRATION_CONTROL: &str = "migration.control";
    /// Residency rule of a bucket (resource: bucket name).
    pub const RESIDENCY_PUT: &str = "bucket.residency.put";
    pub const RESIDENCY_DELETE: &str = "bucket.residency.delete";
    pub const CACHE_PURGE: &str = "cache.purge";
    pub const SEARCH_REINDEX: &str = "search.reindex";
    /// S3 request authentication (header, presigned URL or POST policy).
    pub const S3_AUTH: &str = "s3.auth";
    /// An S3 request that authenticated but was not allowed.
    pub const S3_ACCESS: &str = "s3.access";
    pub const ADMIN_AUTH: &str = "admin.auth";
    /// An admin request that authenticated (OIDC) but was not allowed.
    pub const ADMIN_ACCESS: &str = "admin.access";
    /// An admin session opened through OpenID Connect (resource: subject)
    /// or with a username and password (resource: the username).
    pub const ADMIN_SESSION_CREATE: &str = "admin.session.create";
    /// Admin accounts managed by an administrator (resource: username).
    pub const ADMIN_USER_CREATE: &str = "admin.user.create";
    pub const ADMIN_USER_UPDATE: &str = "admin.user.update";
    pub const ADMIN_USER_DELETE: &str = "admin.user.delete";
    /// An administrator set another account's password.
    pub const ADMIN_USER_PASSWORD: &str = "admin.user.password";
    /// An admin account changed its own profile or password.
    pub const ACCOUNT_UPDATE: &str = "account.update";
    pub const ACCOUNT_PASSWORD: &str = "account.password";
    /// RBAC roles (resource: role name) and bindings (resource: binding id).
    pub const ROLE_CREATE: &str = "rbac.role.create";
    pub const ROLE_UPDATE: &str = "rbac.role.update";
    pub const ROLE_DELETE: &str = "rbac.role.delete";
    pub const BINDING_CREATE: &str = "rbac.binding.create";
    pub const BINDING_DELETE: &str = "rbac.binding.delete";
    /// Temporary credentials issued by the STS endpoint (resource: their
    /// access key id; actor: the OIDC user).
    pub const STS_SESSION_CREATE: &str = "sts.session.create";
    /// Temporary credentials revoked through the admin API (resource: the
    /// access key id, or `subject:<sub>` for all of a subject's sessions).
    pub const STS_SESSION_REVOKE: &str = "sts.session.revoke";
    /// A web identity token the STS endpoint refused.
    pub const STS_AUTH: &str = "sts.auth";
    /// A valid identity that may not assume the requested role.
    pub const STS_ACCESS: &str = "sts.access";
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuditEvent {
    pub occurred_at: DateTime<Utc>,
    pub actor: Actor,
    pub tenant_id: Option<TenantId>,
    pub action: String,
    /// What was acted on: bucket name, access key id, request path, …
    pub resource: Option<String>,
    pub outcome: AuditOutcome,
    /// Extra structured facts (JSON object).
    pub detail: Option<Value>,
    pub request_id: Option<String>,
}

impl AuditEvent {
    pub fn success(actor: Actor, action: &str, resource: impl Into<String>) -> Self {
        Self {
            occurred_at: Utc::now(),
            actor,
            tenant_id: None,
            action: action.to_owned(),
            resource: Some(resource.into()),
            outcome: AuditOutcome::Success,
            detail: None,
            request_id: None,
        }
    }

    pub fn tenant(mut self, tenant: &TenantId) -> Self {
        self.tenant_id = Some(tenant.clone());
        self
    }

    pub fn detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }

    pub fn request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }
}

/// A stored entry.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditRecord {
    pub id: i64,
    pub event: AuditEvent,
}

/// Filter for reading the log, newest first.
#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    /// Only entries with an id below this (pagination cursor).
    pub before_id: Option<i64>,
    pub since: Option<DateTime<Utc>>,
    /// Exact action, or a prefix ending in `.` / `*` (e.g. `access-key.`).
    pub action: Option<String>,
    pub actor_id: Option<String>,
    pub outcome: Option<AuditOutcome>,
    pub limit: u32,
}

/// Identity of a failure group.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FailureKey {
    pub action: &'static str,
    pub outcome: AuditOutcome,
    pub actor: Actor,
    /// Machine-readable reason, e.g. the S3 error code.
    pub reason: String,
}

struct FailureGroup {
    tenant_id: Option<TenantId>,
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    count: u64,
    resource: Option<String>,
}

pub struct AuditLog {
    meta: Arc<dyn MetadataStore>,
    failures: Mutex<HashMap<FailureKey, FailureGroup>>,
}

impl AuditLog {
    pub fn new(meta: Arc<dyn MetadataStore>) -> Self {
        Self {
            meta,
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// Persist an entry now. Audit problems never fail the audited operation
    /// (which has already happened): they are logged loudly and counted.
    pub async fn record(&self, event: AuditEvent) {
        metrics::counter!("jafari_audit_events_total", "outcome" => event.outcome.as_str())
            .increment(1);
        if let Err(err) = self
            .meta
            .insert_audit_events(std::slice::from_ref(&event))
            .await
        {
            metrics::counter!("jafari_audit_write_failures_total").increment(1);
            tracing::error!(action = %event.action, error = %err, "failed to write audit event");
        }
    }

    /// Count a failure in memory; it is written by the next [`flush`](Self::flush).
    pub fn record_failure(
        &self,
        key: FailureKey,
        tenant_id: Option<TenantId>,
        resource: Option<String>,
    ) {
        metrics::counter!(
            "jafari_auth_failures_total",
            "action" => key.action,
            "outcome" => key.outcome.as_str()
        )
        .increment(1);
        let now = Utc::now();
        let mut groups = self.failures.lock().expect("audit failures poisoned");
        let key = if groups.len() >= MAX_FAILURE_GROUPS && !groups.contains_key(&key) {
            FailureKey {
                action: key.action,
                outcome: key.outcome,
                actor: Actor {
                    kind: ActorKind::Anonymous,
                    id: None,
                    source_ip: None,
                },
                reason: "overflow".into(),
            }
        } else {
            key
        };
        groups
            .entry(key)
            .and_modify(|g| {
                g.count += 1;
                g.last = now;
            })
            .or_insert(FailureGroup {
                tenant_id,
                first: now,
                last: now,
                count: 1,
                resource,
            });
    }

    /// Write the counted failures as one entry per group.
    pub async fn flush(&self) -> Result<usize> {
        let groups: Vec<_> = {
            let mut groups = self.failures.lock().expect("audit failures poisoned");
            groups.drain().collect()
        };
        if groups.is_empty() {
            return Ok(0);
        }
        let events: Vec<AuditEvent> = groups
            .into_iter()
            .map(|(key, group)| AuditEvent {
                occurred_at: group.last,
                actor: key.actor,
                tenant_id: group.tenant_id,
                action: key.action.to_owned(),
                resource: group.resource,
                outcome: key.outcome,
                detail: Some(json!({
                    "reason": key.reason,
                    "count": group.count,
                    "firstAt": group.first.to_rfc3339(),
                })),
                request_id: None,
            })
            .collect();
        metrics::counter!("jafari_audit_events_total", "outcome" => "aggregated")
            .increment(events.len() as u64);
        self.meta.insert_audit_events(&events).await?;
        Ok(events.len())
    }

    pub async fn query(&self, query: &AuditQuery) -> Result<Vec<AuditRecord>> {
        self.meta.list_audit_events(query).await
    }

    pub async fn prune(&self, before: DateTime<Utc>) -> Result<u64> {
        self.meta.prune_audit_events(before).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for kind in [
            ActorKind::AccessKey,
            ActorKind::AdminToken,
            ActorKind::OidcUser,
            ActorKind::Cli,
            ActorKind::System,
            ActorKind::Anonymous,
        ] {
            assert_eq!(ActorKind::parse(kind.as_str()), Some(kind));
        }
        for outcome in [
            AuditOutcome::Success,
            AuditOutcome::Failure,
            AuditOutcome::Denied,
        ] {
            assert_eq!(AuditOutcome::parse(outcome.as_str()), Some(outcome));
        }
    }
}
