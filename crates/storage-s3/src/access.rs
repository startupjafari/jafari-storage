//! Authorization: access-key role and scope combined with the bucket policy.
//!
//! Decision order for one request (deny wins):
//!
//! 1. a bucket-scoped key may only touch its buckets (hard boundary),
//! 2. an explicit `Deny` in the bucket policy refuses the request,
//! 3. an `Allow` in the bucket policy, the key's role, or a role bound to
//!    the key (RBAC, possibly scoped to a bucket and key prefix) permits it,
//! 4. otherwise the request is refused.
//!
//! Anonymous (unsigned) requests have no role, so only a policy `Allow` for
//! `Principal: "*"` lets them through. Managing the policy itself is decided
//! by the roles alone: owners can always read, replace or delete it (no
//! lock-out), and a policy can never hand policy management to anyone else.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use storage_auth::bucket_policy::{BucketPolicy, Decision, RequestFacts, resource_arn};
use storage_auth::rbac::S3Target;
use storage_auth::{Principal, S3Action};
use storage_core::StorageError;
use storage_core::types::Bucket;

use crate::error::S3Error;
use crate::handlers::Ctx;
use crate::headers::header_str;

/// Cached entries are re-read at least this often, even without local
/// changes (another process — or a future cluster node — may change them).
const CACHE_TTL: Duration = Duration::from_secs(5);
const CACHE_CAPACITY: usize = 10_000;

/// A bucket as authorization sees it.
#[derive(Debug)]
pub struct BucketAccess {
    /// `None` when the bucket does not exist.
    pub bucket: Option<Bucket>,
    pub policy: Option<BucketPolicy>,
}

/// Parsed bucket policies, so that requests do not re-read and re-parse the
/// document. Local changes invalidate entries immediately.
#[derive(Default)]
pub struct PolicyCache {
    entries: Mutex<HashMap<String, (Instant, Arc<BucketAccess>)>>,
}

impl PolicyCache {
    pub fn invalidate(&self, bucket: &str) {
        self.entries
            .lock()
            .expect("policy cache poisoned")
            .remove(bucket);
    }

    async fn get(&self, ctx: &Ctx<'_>, bucket: &str) -> Result<Arc<BucketAccess>, S3Error> {
        if let Some((at, access)) = self
            .entries
            .lock()
            .expect("policy cache poisoned")
            .get(bucket)
            && at.elapsed() < CACHE_TTL
        {
            return Ok(access.clone());
        }
        let access = Arc::new(match ctx.core().policy_for_request(bucket).await? {
            None => BucketAccess {
                bucket: None,
                policy: None,
            },
            Some((found, document)) => {
                let policy = document
                    .map(|doc| BucketPolicy::parse(bucket, &doc))
                    .transpose()
                    .map_err(|err| {
                        // Fail closed: a policy we cannot read must not
                        // silently stop applying.
                        tracing::error!(bucket, error = %err, "stored bucket policy is invalid");
                        S3Error::internal()
                    })?;
                BucketAccess {
                    bucket: Some(found),
                    policy,
                }
            }
        });
        let mut entries = self.entries.lock().expect("policy cache poisoned");
        if entries.len() >= CACHE_CAPACITY {
            entries.clear();
        }
        entries.insert(bucket.to_owned(), (Instant::now(), access.clone()));
        Ok(access)
    }
}

fn denied(principal: Option<&Principal>, action: S3Action, why: &str) -> S3Error {
    tracing::debug!(
        access_key_id = principal.map(|p| p.access_key_id.as_str()).unwrap_or("-"),
        action = action.as_str(),
        reason = why,
        "authorization denied"
    );
    S3Error::access_denied("Access Denied")
}

/// The bucket's authorization view, enforcing only the key's bucket scope.
/// Used where the decision is taken per key afterwards (DeleteObjects).
pub async fn bucket_access(
    ctx: &Ctx<'_>,
    principal: Option<&Principal>,
    bucket: &str,
) -> Result<Arc<BucketAccess>, S3Error> {
    if let Some(scope) = principal.and_then(|p| p.bucket_scope.as_ref())
        && !scope.iter().any(|b| b == bucket)
    {
        return Err(denied(
            principal,
            S3Action::ListBucket,
            "outside the key's bucket scope",
        ));
    }
    ctx.state.policies.get(ctx, bucket).await
}

/// Decide whether `principal` (or an anonymous caller) may perform `action`
/// on `bucket` / `key`. Returns the bucket's authorization view.
pub async fn authorize(
    ctx: &Ctx<'_>,
    principal: Option<&Principal>,
    action: S3Action,
    bucket: Option<&str>,
    key: Option<&str>,
) -> Result<Option<Arc<BucketAccess>>, S3Error> {
    let access = match bucket {
        Some(bucket) => Some(bucket_access(ctx, principal, bucket).await?),
        None => None,
    };
    // A missing bucket answers NoSuchBucket for everyone, as in S3 (there
    // is no policy that could grant anything on it).
    if principal.is_none()
        && let (Some(name), Some(access)) = (bucket, &access)
        && access.bucket.is_none()
    {
        return Err(StorageError::NoSuchBucket {
            bucket: name.to_owned(),
        }
        .into());
    }
    let role_grants = principal.is_some_and(|p| {
        p.allows(
            action,
            S3Target {
                bucket,
                key: key.filter(|_| action.is_object_level()),
                list_prefix: ctx.query().get("prefix"),
            },
        )
    });
    if action.is_policy_management() {
        return if role_grants {
            Ok(access)
        } else {
            Err(denied(
                principal,
                action,
                "policy management needs the owner role",
            ))
        };
    }
    let decision = match (&access, bucket) {
        (Some(access), Some(bucket)) => match &access.policy {
            Some(policy) => {
                let key = key.filter(|_| action.is_object_level());
                let resource = resource_arn(bucket, key);
                let headers = ctx.headers();
                let secure = ctx.secure_transport
                    || (ctx.state.config.trust_forwarded_for
                        && header_str(headers, "x-forwarded-proto")
                            .is_some_and(|p| p.eq_ignore_ascii_case("https")));
                let session = principal.and_then(|p| p.session.as_deref());
                policy.evaluate(&RequestFacts {
                    access_key_id: principal.map(|p| p.access_key_id.as_str()),
                    role_arn: session.map(|s| s.role_arn.as_str()),
                    session_arn: session.map(|s| s.arn.as_str()),
                    action,
                    resource: &resource,
                    source_ip: ctx.client_ip,
                    secure_transport: secure,
                    referer: header_str(headers, "referer"),
                    user_agent: header_str(headers, "user-agent"),
                    prefix: ctx.query().get("prefix"),
                })
            }
            None => Decision::NotApplicable,
        },
        _ => Decision::NotApplicable,
    };
    match decision {
        Decision::Deny => Err(denied(
            principal,
            action,
            "explicit deny in the bucket policy",
        )),
        Decision::Allow => Ok(access),
        Decision::NotApplicable if role_grants => Ok(access),
        Decision::NotApplicable => Err(denied(
            principal,
            action,
            if principal.is_some() {
                "the role does not grant this action"
            } else {
                "anonymous access is not granted by a bucket policy"
            },
        )),
    }
}
