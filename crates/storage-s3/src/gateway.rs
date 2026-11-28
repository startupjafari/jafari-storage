//! Authentication and authorization for the other data-plane protocols
//! (JTP), with exactly the S3 semantics: SigV4 (header or presigned),
//! anonymous access where a bucket policy allows it, per-address blocking
//! after failed authentication, per-key rate limits, key scopes, roles and
//! bucket policies.

use std::net::IpAddr;
use std::sync::Arc;

use http::request::Parts;
use storage_auth::{Principal, S3Action};
use storage_core::StorageError;
use storage_core::types::{Bucket, RequestContext, UserId};

use crate::auth::authenticate;
use crate::error::S3Error;
use crate::handlers::Ctx;
use crate::request::{Query, Target};
use crate::{S3State, SecureTransport, access, security};

/// An authenticated caller, able to authorize further actions (e.g. every
/// object of a deletion plan) without re-verifying the signature.
pub struct Caller {
    state: Arc<S3State>,
    auth: crate::auth::Authenticated,
    pub principal: Option<Principal>,
    pub client_ip: Option<IpAddr>,
    secure: bool,
    query: Query,
    parts: Parts,
    pub request_id: String,
}

/// The result of authorizing one action on one bucket (and key).
pub struct Authorized {
    pub bucket: Bucket,
    /// Context for core calls (anonymous callers act in the bucket owner's
    /// tenant).
    pub rc: RequestContext,
}

/// Authenticate a request. Failures count towards the per-address block,
/// like S3 failures.
pub async fn authenticate_caller(
    state: &Arc<S3State>,
    parts: &Parts,
    request_id: &str,
) -> Result<Caller, S3Error> {
    let ip = security::client_ip(parts, state.config.trust_forwarded_for);
    let result = async {
        security::check_blocked(state, ip)?;
        let auth = authenticate(state, parts).await?;
        if let Some(principal) = &auth.principal {
            security::check_key_rate(state, &principal.access_key_id)?;
        }
        Ok(Caller {
            state: state.clone(),
            principal: auth.principal.clone(),
            auth,
            client_ip: ip,
            secure: parts.extensions.get::<SecureTransport>().is_some(),
            query: Query::parse(parts.uri.query().unwrap_or(""))?,
            parts: parts.clone(),
            request_id: request_id.to_owned(),
        })
    }
    .await;
    if let Err(err) = &result {
        security::note_rejection(state, parts, ip, Some(parts.uri.path().to_owned()), err);
    }
    result
}

impl Caller {
    /// Authorize `action` on `bucket` / `key` (scope, bucket policy, role).
    pub async fn authorize(
        &self,
        action: S3Action,
        bucket: &str,
        key: Option<&str>,
    ) -> Result<Authorized, S3Error> {
        let target = Target {
            bucket: Some(bucket.to_owned()),
            key: key.map(str::to_owned),
            query: self.query.clone(),
            virtual_hosted: false,
        };
        let ctx = Ctx {
            state: &self.state,
            target: &target,
            parts: &self.parts,
            request_id: &self.request_id,
            client_ip: self.client_ip,
            secure_transport: self.secure,
        };
        let result = access::authorize(&ctx, self.principal.as_ref(), action, Some(bucket), key)
            .await
            .and_then(|access| {
                access.and_then(|a| a.bucket.clone()).ok_or_else(|| {
                    StorageError::NoSuchBucket {
                        bucket: bucket.to_owned(),
                    }
                    .into()
                })
            });
        let found = match result {
            Ok(found) => found,
            Err(err) => {
                security::note_rejection(
                    &self.state,
                    &self.parts,
                    self.client_ip,
                    Some(format!("/{bucket}")),
                    &err,
                );
                return Err(err);
            }
        };
        let rc = match &self.principal {
            Some(p) => RequestContext {
                tenant_id: p.tenant_id.clone(),
                user_id: p.user_id.clone(),
                access_key_id: Some(p.access_key_id.clone()),
                request_id: self.request_id.clone(),
            },
            None => RequestContext {
                tenant_id: found.tenant_id.clone(),
                user_id: UserId::from_raw(crate::handlers::ANONYMOUS_USER),
                access_key_id: None,
                request_id: self.request_id.clone(),
            },
        };
        Ok(Authorized { bucket: found, rc })
    }

    /// Whether `action` would be allowed, without recording a denial.
    pub async fn may(&self, action: S3Action, bucket: &str, key: Option<&str>) -> bool {
        let target = Target {
            bucket: Some(bucket.to_owned()),
            key: key.map(str::to_owned),
            query: self.query.clone(),
            virtual_hosted: false,
        };
        let ctx = Ctx {
            state: &self.state,
            target: &target,
            parts: &self.parts,
            request_id: &self.request_id,
            client_ip: self.client_ip,
            secure_transport: self.secure,
        };
        access::authorize(&ctx, self.principal.as_ref(), action, Some(bucket), key)
            .await
            .is_ok()
    }

    pub fn state(&self) -> &Arc<S3State> {
        &self.state
    }

    /// The request body as the core consumes it: decoded (`aws-chunked`),
    /// length-checked, with the integrity the client signed (payload
    /// SHA-256, `Content-MD5`, `x-amz-checksum-*`).
    pub fn payload(
        &self,
        body: axum::body::Body,
    ) -> Result<
        (
            storage_core::types::ByteStream,
            Option<u64>,
            storage_core::object::PayloadIntegrity,
        ),
        S3Error,
    > {
        let payload = crate::auth::prepare_payload(body, &self.parts.headers, &self.auth)?;
        Ok((payload.stream, payload.length, payload.integrity))
    }
}
