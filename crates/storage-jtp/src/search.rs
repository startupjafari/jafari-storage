//! `GET /jtp/v1/search?q=&bucket=&prefix=&type=&intent=&mode=&limit=` —
//! full-text, semantic or hybrid search over the caller's readable buckets
//! (authenticated callers only; every bucket searched is authorized with
//! `s3:ListBucket`, so search never reveals keys a listing would not).

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, Request, State};
use axum::response::Response;
use http::StatusCode;
use serde::Deserialize;
use serde_json::json;
use storage_auth::S3Action;
use storage_core::ports::SearchFilter;
use storage_core::search::SearchMode;
use storage_s3::S3State;

use crate::{JtpError, caller, json, new_request_id, respond};

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    q: String,
    bucket: Option<String>,
    prefix: Option<String>,
    #[serde(rename = "type")]
    content_type: Option<String>,
    intent: Option<String>,
    mode: Option<String>,
    limit: Option<u32>,
}

pub async fn search(
    State(state): State<Arc<S3State>>,
    Query(query): Query<SearchQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let principal = caller.principal.clone().ok_or_else(|| {
            JtpError::new(
                StatusCode::FORBIDDEN,
                "AccessDenied",
                "search needs an authenticated caller",
            )
        })?;
        if state.core.search_settings().is_none() {
            return Err(JtpError::new(
                StatusCode::NOT_IMPLEMENTED,
                "NotImplemented",
                "search is disabled on this node",
            ));
        }
        if query.q.len() > 512 {
            return Err(JtpError::bad_request("q is limited to 512 bytes"));
        }
        let mode = match query.mode.as_deref() {
            None => {
                if state
                    .core
                    .search_settings()
                    .is_some_and(|s| s.embedder.is_some())
                {
                    SearchMode::Hybrid
                } else {
                    SearchMode::Text
                }
            }
            Some(raw) => SearchMode::parse(raw)
                .ok_or_else(|| JtpError::bad_request("mode is text, semantic or hybrid"))?,
        };
        // The buckets the caller may list.
        let candidates: Vec<String> = match &query.bucket {
            Some(bucket) => vec![bucket.clone()],
            None => state
                .core
                .metadata()
                .list_buckets(Some(&principal.tenant_id))
                .await?
                .into_iter()
                .map(|b| b.name)
                .filter(|name| {
                    principal
                        .bucket_scope
                        .as_ref()
                        .is_none_or(|scope| scope.iter().any(|s| s == name))
                })
                .collect(),
        };
        let mut names = HashMap::new();
        for name in candidates {
            match caller.authorize(S3Action::ListBucket, &name, None).await {
                Ok(auth) => {
                    names.insert(auth.bucket.id.clone(), auth.bucket.name.clone());
                }
                Err(err) if query.bucket.is_some() => return Err(err.into()),
                Err(_) => {}
            }
        }
        if names.is_empty() {
            return Ok(json(
                StatusCode::OK,
                &json!({ "query": query.q, "mode": mode_name(mode), "results": [] }),
            ));
        }
        let filter = SearchFilter {
            tenant_id: principal.tenant_id.clone(),
            buckets: names.keys().cloned().collect(),
            prefix: query.prefix.clone().filter(|p| !p.is_empty()),
            content_type: query.content_type.clone().filter(|p| !p.is_empty()),
            intent: query.intent.clone().filter(|p| !p.is_empty()),
        };
        let hits = state
            .core
            .search(&filter, &query.q, mode, query.limit.unwrap_or(20))
            .await?;
        let results: Vec<serde_json::Value> = hits
            .into_iter()
            .map(|h| {
                let mut v = serde_json::to_value(&h).unwrap_or_default();
                v["bucket"] = json!(names.get(&h.bucket_id));
                v
            })
            .collect();
        metrics::counter!("jafari_search_queries_total", "mode" => mode_name(mode)).increment(1);
        Ok(json(
            StatusCode::OK,
            &json!({ "query": query.q, "mode": mode_name(mode), "results": results }),
        ))
    }
    .await;
    respond(&rid, result)
}

fn mode_name(mode: SearchMode) -> &'static str {
    match mode {
        SearchMode::Text => "text",
        SearchMode::Semantic => "semantic",
        SearchMode::Hybrid => "hybrid",
    }
}
