//! Transfer efficiency: delta transfer (content-defined chunks), resumable
//! uploads, and prefetch budgets.
//!
//! | Endpoint | Action |
//! |---|---|
//! | `POST /jtp/v1/chunks/query` `{bucket,key,chunks:[{hash,size}]}` → `{missing:[i]}` | `s3:PutObject` |
//! | `PUT /jtp/v1/chunks/{hash}?bucket=&key=` (raw chunk) | `s3:PutObject` |
//! | `POST /jtp/v1/delta/commit` `{bucket,key,chunks,contentType?,metadata?,intent?}` | `s3:PutObject` |
//! | `GET /jtp/v1/delta/{bucket}/{key}?versionId=` → chunk manifest | `s3:GetObject` |
//! | `GET /jtp/v1/chunks/{hash}?bucket=&key=&versionId=` (a chunk of that object) | `s3:GetObject` |
//! | `POST /jtp/v1/uploads` `{bucket,key,contentType?,metadata?,intent?}` | `s3:PutObject` |
//! | `PUT /jtp/v1/uploads/{id}/parts/{n}` (raw part) · `GET /jtp/v1/uploads/{id}` · `POST …/complete` · `DELETE` | `s3:PutObject` / `s3:AbortMultipartUpload` |
//! | `GET /jtp/v1/prefetch` → budget for the current load | authenticated |

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::response::Response;
use futures::StreamExt;
use http::StatusCode;
use serde::Deserialize;
use serde_json::json;
use storage_auth::S3Action;
use storage_core::governor::{Mode, TransferClass};
use storage_core::multipart::{
    CompleteUploadInput, CompletedPart, CreateUploadInput, UploadPartInput,
};
use storage_core::ports::WritePrecondition;
use storage_core::transfer::{ChunkRef, DeltaCommit};
use storage_core::types::{ObjectAttributes, Tag};
use storage_s3::S3State;

use crate::{JtpError, caller, json, json_body, new_request_id, respond};

/// Attributes and tags a JTP write may set.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteMeta {
    content_type: Option<String>,
    cache_control: Option<String>,
    content_disposition: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    intent: Option<String>,
    #[serde(default)]
    tags: BTreeMap<String, String>,
}

impl WriteMeta {
    fn attributes(&self) -> Result<ObjectAttributes, JtpError> {
        if let Some(intent) = &self.intent
            && !storage_core::intent::valid_intent_name(intent)
        {
            return Err(JtpError::bad_request(
                "intent must be 1-64 characters of [a-z0-9-]",
            ));
        }
        Ok(ObjectAttributes {
            content_type: self.content_type.clone(),
            cache_control: self.cache_control.clone(),
            content_disposition: self.content_disposition.clone(),
            user_metadata: self
                .metadata
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                .collect(),
            intent: self.intent.clone(),
            ..Default::default()
        })
    }

    fn tags(&self) -> Vec<Tag> {
        self.tags
            .iter()
            .map(|(key, value)| Tag {
                key: key.clone(),
                value: value.clone(),
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Delta transfer
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct QueryBody {
    bucket: String,
    key: String,
    chunks: Vec<ChunkRef>,
}

pub async fn query_chunks(State(state): State<Arc<S3State>>, request: Request) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, body) = caller(&state, request, &rid).await?;
        let body: QueryBody = json_body(body).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &body.bucket, Some(&body.key))
            .await?;
        let missing = state.core.missing_chunks(&auth.rc.tenant_id, &body.chunks).await?;
        let missing_bytes: u64 = missing.iter().map(|&i| body.chunks[i].size).sum();
        Ok(json(
            StatusCode::OK,
            &json!({ "missing": missing, "missingBytes": missing_bytes, "total": body.chunks.len() }),
        ))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkTarget {
    bucket: String,
    key: String,
    version_id: Option<String>,
}

pub async fn put_chunk(
    State(state): State<Arc<S3State>>,
    Path(hash): Path<String>,
    Query(target): Query<ChunkTarget>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, body) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &target.bucket, Some(&target.key))
            .await?;
        let _permit = state.governor.admit(TransferClass::Upload).await?;
        let (stream, length, integrity) = caller.payload(body)?;
        let outcome = state
            .core
            .store_chunk(&auth.rc, &hash, stream, length, &integrity)
            .await?;
        Ok(json(
            StatusCode::OK,
            &json!({ "hash": hash, "outcome": outcome }),
        ))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitBody {
    bucket: String,
    key: String,
    chunks: Vec<ChunkRef>,
    #[serde(flatten)]
    meta: WriteMeta,
    /// Only if the current object has this ETag; `*` = must exist.
    if_match: Option<String>,
    /// `*`: only if the key does not exist.
    if_none_match: Option<String>,
}

pub async fn commit_delta(State(state): State<Arc<S3State>>, request: Request) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, body) = caller(&state, request, &rid).await?;
        let body: CommitBody = json_body(body).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &body.bucket, Some(&body.key))
            .await?;
        let committed = state
            .core
            .commit_chunks(
                &auth.rc,
                DeltaCommit {
                    attributes: body.meta.attributes()?,
                    tags: body.meta.tags(),
                    bucket: body.bucket,
                    key: body.key,
                    chunks: body.chunks,
                    precondition: WritePrecondition {
                        if_match: body.if_match.map(|e| vec![e]),
                        if_none_match_any: body.if_none_match.as_deref() == Some("*"),
                        if_none_match: body.if_none_match.filter(|e| e != "*").map(|e| vec![e]),
                    },
                },
            )
            .await?;
        Ok(json(StatusCode::OK, &committed))
    }
    .await;
    respond(&rid, result)
}

pub async fn delta_manifest(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<VersionQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let action = if query.version_id.is_some() {
            S3Action::GetObjectVersion
        } else {
            S3Action::GetObject
        };
        let auth = caller.authorize(action, &bucket, Some(&key)).await?;
        let (_, version) = state
            .core
            .readable_version(&auth.rc, &bucket, &key, query.version_id.as_deref())
            .await?;
        let chunks = storage_core::StorageCore::chunk_manifest(&version);
        let mut response = json(
            StatusCode::OK,
            &json!({
                "bucket": bucket,
                "key": key,
                "versionId": version.version_id,
                "etag": version.etag,
                "size": version.size,
                "chunks": chunks,
            }),
        );
        response.headers_mut().insert(
            "etag",
            format!("\"{}\"", version.etag).parse().expect("valid"),
        );
        Ok(response)
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionQuery {
    version_id: Option<String>,
}

pub async fn get_chunk(
    State(state): State<Arc<S3State>>,
    Path(hash): Path<String>,
    Query(target): Query<ChunkTarget>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let action = if target.version_id.is_some() {
            S3Action::GetObjectVersion
        } else {
            S3Action::GetObject
        };
        let auth = caller
            .authorize(action, &target.bucket, Some(&target.key))
            .await?;
        let (_, version) = state
            .core
            .readable_version(
                &auth.rc,
                &target.bucket,
                &target.key,
                target.version_id.as_deref(),
            )
            .await?;
        // Archived data that needs a restore first, as for S3 GetObject.
        state.core.ensure_readable(&version).await?;
        let permit = state.governor.admit(TransferClass::Download).await?;
        let (size, stream) = state.core.open_chunk(&version, &hash)?;
        let body = Body::from_stream(stream.map(move |chunk| {
            let _hold = &permit;
            chunk
        }));
        Ok(Response::builder()
            .header("content-type", "application/octet-stream")
            .header("content-length", size)
            .header("etag", format!("\"{hash}\""))
            // A chunk is immutable: its name is its content.
            .header("cache-control", "private, max-age=31536000, immutable")
            .body(body)
            .expect("valid response"))
    }
    .await;
    respond(&rid, result)
}

// ---------------------------------------------------------------------------
// Resumable uploads
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateBody {
    bucket: String,
    key: String,
    #[serde(flatten)]
    meta: WriteMeta,
}

/// Recommended part size for resumable uploads.
const PART_SIZE: u64 = 8 * 1024 * 1024;

pub async fn create_upload(State(state): State<Arc<S3State>>, request: Request) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, body) = caller(&state, request, &rid).await?;
        let body: CreateBody = json_body(body).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &body.bucket, Some(&body.key))
            .await?;
        let (_, upload) = state
            .core
            .create_multipart_upload(
                &auth.rc,
                CreateUploadInput {
                    attributes: body.meta.attributes()?,
                    tags: body.meta.tags(),
                    bucket: body.bucket,
                    key: body.key,
                    checksum_algorithm: None,
                },
            )
            .await?;
        Ok(json(
            StatusCode::CREATED,
            &json!({
                "uploadId": upload.upload_id,
                "bucket": auth.bucket.name,
                "key": upload.key,
                "partSize": PART_SIZE,
                "maxParts": state.core.limits().max_parts,
                "initiated": upload.initiated.to_rfc3339(),
            }),
        ))
    }
    .await;
    respond(&rid, result)
}

pub async fn upload_status(
    State(state): State<Arc<S3State>>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let rc = session_context(&caller, &state, &id).await?;
        let (bucket, upload, parts) = state.core.upload_session(&rc, &id).await?;
        caller
            .authorize(S3Action::PutObject, &bucket.name, Some(&upload.key))
            .await?;
        let received: u64 = parts.iter().map(|p| p.size).sum();
        Ok(json(
            StatusCode::OK,
            &json!({
                "uploadId": id,
                "bucket": bucket.name,
                "key": upload.key,
                "received": received,
                "parts": parts.iter().map(|p| json!({
                    "partNumber": p.part_number,
                    "size": p.size,
                    "etag": p.etag,
                })).collect::<Vec<_>>(),
            }),
        ))
    }
    .await;
    respond(&rid, result)
}

/// Uploads are found by id; the tenant comes from the caller (anonymous
/// callers have none and cannot resume uploads).
async fn session_context(
    caller: &storage_s3::gateway::Caller,
    _state: &Arc<S3State>,
    _id: &str,
) -> Result<storage_core::types::RequestContext, JtpError> {
    let principal = caller.principal.as_ref().ok_or_else(|| {
        JtpError::new(
            StatusCode::FORBIDDEN,
            "AccessDenied",
            "resumable uploads need an authenticated caller",
        )
    })?;
    Ok(storage_core::types::RequestContext {
        tenant_id: principal.tenant_id.clone(),
        user_id: principal.user_id.clone(),
        access_key_id: Some(principal.access_key_id.clone()),
        request_id: caller.request_id.clone(),
    })
}

pub async fn upload_part(
    State(state): State<Arc<S3State>>,
    Path((id, number)): Path<(String, u32)>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, body) = caller(&state, request, &rid).await?;
        let rc = session_context(&caller, &state, &id).await?;
        let (bucket, upload, _) = state.core.upload_session(&rc, &id).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &bucket.name, Some(&upload.key))
            .await?;
        let _permit = state.governor.admit(TransferClass::Upload).await?;
        let (stream, length, integrity) = caller.payload(body)?;
        let out = state
            .core
            .upload_part(
                &auth.rc,
                UploadPartInput {
                    bucket: bucket.name.clone(),
                    key: upload.key.clone(),
                    upload_id: id,
                    part_number: number,
                    body: stream,
                    content_length: length,
                    integrity,
                },
            )
            .await?;
        Ok(json(
            StatusCode::OK,
            &json!({ "partNumber": number, "etag": out.etag }),
        ))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteBody {
    /// Part numbers to assemble (default: every part received, in order).
    parts: Option<Vec<u32>>,
}

pub async fn complete_upload(
    State(state): State<Arc<S3State>>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, body) = caller(&state, request, &rid).await?;
        let body: CompleteBody = json_body(body).await.unwrap_or_default();
        let rc = session_context(&caller, &state, &id).await?;
        let (bucket, upload, parts) = state.core.upload_session(&rc, &id).await?;
        let auth = caller
            .authorize(S3Action::PutObject, &bucket.name, Some(&upload.key))
            .await?;
        let chosen: Vec<CompletedPart> = match body.parts {
            Some(numbers) => numbers
                .into_iter()
                .map(|n| {
                    parts
                        .iter()
                        .find(|p| p.part_number == n)
                        .map(|p| CompletedPart { part_number: n, etag: p.etag.clone() })
                        .ok_or_else(|| JtpError::bad_request(format!("part {n} was not uploaded")))
                })
                .collect::<Result<_, _>>()?,
            None => parts
                .iter()
                .map(|p| CompletedPart { part_number: p.part_number, etag: p.etag.clone() })
                .collect(),
        };
        let out = state
            .core
            .complete_multipart_upload(
                &auth.rc,
                CompleteUploadInput {
                    bucket: bucket.name,
                    key: upload.key.clone(),
                    upload_id: id,
                    parts: chosen,
                    precondition: WritePrecondition::default(),
                    expected_checksum: None,
                    allow_small_parts: true,
                },
            )
            .await?;
        Ok(json(
            StatusCode::OK,
            &json!({ "key": upload.key, "etag": out.etag, "size": out.size, "versionId": out.version_id }),
        ))
    }
    .await;
    respond(&rid, result)
}

pub async fn abort_upload(
    State(state): State<Arc<S3State>>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let rc = session_context(&caller, &state, &id).await?;
        let (bucket, upload, _) = state.core.upload_session(&rc, &id).await?;
        let auth = caller
            .authorize(
                S3Action::AbortMultipartUpload,
                &bucket.name,
                Some(&upload.key),
            )
            .await?;
        state
            .core
            .abort_multipart_upload(&auth.rc, &bucket.name, &upload.key, &id)
            .await?;
        Ok(axum::response::IntoResponse::into_response(
            StatusCode::NO_CONTENT,
        ))
    }
    .await;
    respond(&rid, result)
}

// ---------------------------------------------------------------------------
// Prefetch budgets
// ---------------------------------------------------------------------------

/// What a client may prefetch right now, from the governor's mode.
pub fn prefetch_budget(mode: Mode) -> (u64, u32) {
    const MIB: u64 = 1024 * 1024;
    match mode {
        Mode::Performance => (64 * MIB, 4),
        Mode::Balanced => (32 * MIB, 2),
        Mode::Protection => (4 * MIB, 1),
        Mode::Critical | Mode::Recovery => (0, 0),
    }
}

/// `x-jafari-prefetch` value for responses.
pub fn prefetch_header(mode: Mode) -> String {
    let (bytes, concurrency) = prefetch_budget(mode);
    format!(
        "bytes-per-minute={bytes}, concurrency={concurrency}, mode={}",
        mode.as_str()
    )
}

pub async fn prefetch(State(state): State<Arc<S3State>>, request: Request) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        if caller.principal.is_none() {
            return Err(JtpError::new(
                StatusCode::FORBIDDEN,
                "AccessDenied",
                "authenticated callers only",
            ));
        }
        let mode = state.governor.adaptive().mode();
        let (bytes, concurrency) = prefetch_budget(mode);
        let mut response = json(
            StatusCode::OK,
            &json!({
                "mode": mode,
                "bytesPerMinute": bytes,
                "concurrency": concurrency,
                // Re-ask after this long (budgets follow the load).
                "ttlSeconds": 30,
                "cache": { "etag": true, "immutableVariants": true, "immutableChunks": true },
            }),
        );
        response.headers_mut().insert(
            "cache-control",
            "private, max-age=30".parse().expect("valid"),
        );
        Ok(response)
    }
    .await;
    respond(&rid, result)
}
