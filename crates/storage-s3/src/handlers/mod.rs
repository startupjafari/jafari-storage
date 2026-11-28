//! Operation handlers.

mod bucket;
mod cors;
pub(crate) mod lifecycle;
mod list;
mod multipart;
mod object;
mod policy;
mod post;

use std::net::IpAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::response::Response;
use http::StatusCode;
use http::request::Parts;
use storage_core::StorageCore;
use storage_core::audit::{Actor, ActorKind, AuditEvent};
use storage_core::types::{RequestContext, UserId};

use crate::S3State;
use crate::access::{self, BucketAccess};
use crate::auth::{Authenticated, authenticate};
use crate::error::S3Error;
use crate::request::{Operation, Query, Target, unconfigured_error};
use crate::security;

pub struct Ctx<'a> {
    pub state: &'a Arc<S3State>,
    pub target: &'a Target,
    pub parts: &'a Parts,
    pub request_id: &'a str,
    pub client_ip: Option<IpAddr>,
    /// The request arrived over the node's own TLS listener.
    pub secure_transport: bool,
}

impl Ctx<'_> {
    pub fn core(&self) -> &StorageCore {
        &self.state.core
    }

    pub fn query(&self) -> &Query {
        &self.target.query
    }

    pub fn headers(&self) -> &http::HeaderMap {
        &self.parts.headers
    }
}

pub fn xml_response(status: StatusCode, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/xml")
        .body(Body::from(body))
        .expect("valid response")
}

pub fn empty_response(status: StatusCode) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .expect("valid response")
}

pub async fn dispatch(ctx: Ctx<'_>, operation: Operation, body: Body) -> Result<Response, S3Error> {
    // Form uploads authenticate with a signed policy inside the body.
    if operation == Operation::PostObject {
        return post::post_object(ctx, body).await;
    }
    let auth = authenticate(ctx.state, ctx.parts).await?;
    let principal = auth.principal.as_ref();
    if let Some(principal) = principal {
        security::check_key_rate(ctx.state, &principal.access_key_id)?;
    }
    let bucket = ctx.target.bucket.as_deref();
    let access = match (operation, bucket) {
        // Multi-object delete is authorized key by key in the handler.
        (Operation::DeleteObjects, Some(bucket)) => {
            Some(access::bucket_access(&ctx, principal, bucket).await?)
        }
        _ => {
            access::authorize(
                &ctx,
                principal,
                operation.action(ctx.query()),
                bucket,
                ctx.target.key.as_deref(),
            )
            .await?
        }
    };
    let result = execute(&ctx, operation, body, &auth, access.as_deref()).await;
    if result.is_ok() {
        if matches!(
            operation,
            Operation::CreateBucket
                | Operation::DeleteBucket
                | Operation::PutBucketPolicy
                | Operation::DeleteBucketPolicy
        ) && let Some(bucket) = bucket
        {
            ctx.state.policies.invalidate(bucket);
        }
        if let Some(action) = security::audited_action(operation) {
            let source_ip = ctx.client_ip.map(|ip| ip.to_string());
            let actor = match principal {
                Some(p) => Actor::access_key(&p.access_key_id, source_ip),
                None => Actor {
                    kind: ActorKind::Anonymous,
                    id: None,
                    source_ip,
                },
            };
            let mut event =
                AuditEvent::success(actor, action, ctx.target.bucket()).request_id(ctx.request_id);
            if let Some(tenant) = principal
                .map(|p| &p.tenant_id)
                .or_else(|| access.as_ref()?.bucket.as_ref().map(|b| &b.tenant_id))
            {
                event = event.tenant(tenant);
            }
            ctx.state.audit.record(event).await;
        }
    }
    result
}

/// Anonymous callers act inside the tenant that owns the bucket.
pub(crate) const ANONYMOUS_USER: &str = "usr_anonymous";

async fn execute(
    ctx: &Ctx<'_>,
    operation: Operation,
    body: Body,
    auth: &Authenticated,
    access: Option<&BucketAccess>,
) -> Result<Response, S3Error> {
    let rc = match (&auth.principal, access.and_then(|a| a.bucket.as_ref())) {
        (Some(principal), _) => RequestContext {
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            access_key_id: Some(principal.access_key_id.clone()),
            request_id: ctx.request_id.to_owned(),
        },
        (None, Some(bucket)) => RequestContext {
            tenant_id: bucket.tenant_id.clone(),
            user_id: UserId::from_raw(ANONYMOUS_USER),
            access_key_id: None,
            request_id: ctx.request_id.to_owned(),
        },
        (None, None) => return Err(S3Error::access_denied("Access Denied")),
    };
    let call = Call { ctx, rc: &rc, auth };
    match operation {
        Operation::ListBuckets => bucket::list_buckets(call).await,
        Operation::CreateBucket => bucket::create_bucket(call, body).await,
        Operation::DeleteBucket => bucket::delete_bucket(call).await,
        Operation::HeadBucket => bucket::head_bucket(call).await,
        Operation::GetBucketLocation => bucket::get_bucket_location(call).await,
        Operation::GetBucketVersioning => bucket::get_bucket_versioning(call).await,
        Operation::PutBucketVersioning => bucket::put_bucket_versioning(call, body).await,
        Operation::GetBucketCors => cors::get_bucket_cors(call).await,
        Operation::PutBucketCors => cors::put_bucket_cors(call, body).await,
        Operation::DeleteBucketCors => cors::delete_bucket_cors(call).await,
        Operation::GetBucketPolicy => policy::get_bucket_policy(call).await,
        Operation::PutBucketPolicy => policy::put_bucket_policy(call, body).await,
        Operation::DeleteBucketPolicy => policy::delete_bucket_policy(call).await,
        Operation::GetBucketLifecycle => lifecycle::get_bucket_lifecycle(call).await,
        Operation::PutBucketLifecycle => lifecycle::put_bucket_lifecycle(call, body).await,
        Operation::DeleteBucketLifecycle => lifecycle::delete_bucket_lifecycle(call).await,
        Operation::UnconfiguredBucketSubresource(sub) => {
            // Existence and permission are checked first, as S3 does.
            ctx.core().head_bucket(&rc, ctx.target.bucket()).await?;
            Err(unconfigured_error(sub))
        }
        Operation::ListObjects => list::list_objects_v1(call).await,
        Operation::ListObjectsV2 => list::list_objects_v2(call).await,
        Operation::ListObjectVersions => list::list_object_versions(call).await,
        Operation::ListMultipartUploads => list::list_multipart_uploads(call).await,
        Operation::DeleteObjects => object::delete_objects(call, body).await,
        Operation::PostObject => unreachable!("handled before header authentication"),
        Operation::PutObject => object::put_object(call, body).await,
        Operation::CopyObject => object::copy_object(call).await,
        Operation::GetObject => object::get_object(call, false).await,
        Operation::HeadObject => object::get_object(call, true).await,
        Operation::DeleteObject => object::delete_object(call).await,
        Operation::GetObjectTagging => object::get_object_tagging(call).await,
        Operation::PutObjectTagging => object::put_object_tagging(call, body).await,
        Operation::DeleteObjectTagging => object::delete_object_tagging(call).await,
        Operation::CreateMultipartUpload => multipart::create(call).await,
        Operation::UploadPart => multipart::upload_part(call, body).await,
        Operation::UploadPartCopy => multipart::upload_part_copy(call).await,
        Operation::CompleteMultipartUpload => multipart::complete(call, body).await,
        Operation::AbortMultipartUpload => multipart::abort(call).await,
        Operation::ListParts => multipart::list_parts(call).await,
        Operation::RestoreObject => object::restore_object(call, body).await,
    }
}

/// Everything a handler needs for one authenticated call.
#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub ctx: &'a Ctx<'a>,
    pub rc: &'a RequestContext,
    pub auth: &'a Authenticated,
}

/// Encode a value for `encoding-type=url` listings.
pub fn encode_if(value: &str, url: bool) -> String {
    if url {
        storage_auth::sigv4::uri_encode(value.as_bytes(), false)
    } else {
        value.to_owned()
    }
}

/// Validate the `encoding-type` parameter.
pub fn url_encoding(query: &Query) -> Result<bool, S3Error> {
    match query.get("encoding-type") {
        None => Ok(false),
        Some(v) if v.eq_ignore_ascii_case("url") => Ok(true),
        Some(_) => Err(S3Error::invalid_argument(
            "Invalid Encoding Method specified in Request",
        )),
    }
}
