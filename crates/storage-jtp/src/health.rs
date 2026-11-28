//! `GET /jtp/v1/health/{bucket}/{key}?versionId=` — the object's health
//! passport: integrity verdicts of its segments, when they were last
//! verified, and how many copies exist where (by kind, zone and
//! jurisdiction; never node ids, URLs, backend endpoints or paths).
//!
//! Authorized like reading the object (`s3:GetObject`, or
//! `s3:GetObjectVersion` with `versionId`), and answered even when the
//! object is damaged — that is when it matters most.

use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::response::Response;
use http::StatusCode;
use serde::Deserialize;
use serde_json::json;
use storage_auth::S3Action;
use storage_s3::S3State;

use crate::{JtpError, caller, json, new_request_id, respond};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthQuery {
    version_id: Option<String>,
}

pub async fn passport(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<HealthQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        if query
            .version_id
            .as_deref()
            .is_some_and(|v| !storage_core::types::ids::is_valid_version_id(v))
        {
            return Err(JtpError::bad_request("Invalid version id specified"));
        }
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
        let passport = state.core.health_passport(&version).await?;
        let mut body = json!({
            "bucket": bucket,
            "key": key,
            "versionId": version.version_id,
            "etag": version.etag,
            "size": version.size,
            "lastModified": version.last_modified,
        });
        if let (Some(out), Ok(serde_json::Value::Object(fields))) =
            (body.as_object_mut(), serde_json::to_value(&passport))
        {
            out.extend(fields);
        }
        let mut response = json(StatusCode::OK, &body);
        // A passport changes with every scrub; never cache it.
        response.headers_mut().insert(
            http::header::CACHE_CONTROL,
            http::HeaderValue::from_static("no-store"),
        );
        Ok(response)
    }
    .await;
    respond(&rid, result)
}
