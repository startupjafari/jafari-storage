//! `GET /jtp/v1/search?q=&bucket=&prefix=&type=&intent=&mode=&limit=&after=`
//! — full-text, semantic or hybrid search over the caller's readable
//! buckets (authenticated callers only; every bucket searched is authorized
//! with `s3:ListBucket`, so search never reveals keys a listing would not).
//!
//! Pages are addressed by an opaque cursor (`next` → `after`) that encodes
//! the position in the ranking and a fingerprint of the query, so it can
//! only continue the query it came from.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, Request, State};
use axum::response::Response;
use http::StatusCode;
use serde::Deserialize;
use serde_json::json;
use sha2::Digest;
use storage_auth::S3Action;
use storage_core::ports::SearchFilter;
use storage_core::search::{SEARCH_MAX_RESULTS, SearchMode};
use storage_s3::S3State;

use crate::{JtpError, JtpResult, caller, json, new_request_id, respond};

/// Longest query string, in bytes.
const MAX_QUERY_BYTES: usize = 512;
/// Longest filter value (prefix, type, intent), in bytes.
const MAX_FILTER_BYTES: usize = 1024;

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
    after: Option<String>,
}

impl SearchQuery {
    fn non_empty(value: &Option<String>) -> Option<String> {
        value.clone().filter(|v| !v.is_empty())
    }

    /// Binds a cursor to the query it continues.
    fn fingerprint(&self, mode: SearchMode) -> String {
        let mut hasher = sha2::Sha256::new();
        for part in [
            Some(self.q.as_str()),
            Some(mode_name(mode)),
            self.bucket.as_deref(),
            self.prefix.as_deref(),
            self.content_type.as_deref(),
            self.intent.as_deref(),
        ] {
            hasher.update(part.unwrap_or("").as_bytes());
            hasher.update([0u8]);
        }
        hex::encode(hasher.finalize())[..16].to_owned()
    }
}

/// The opaque cursor for the page that starts at `offset`.
fn encode_cursor(offset: u32, fingerprint: &str) -> String {
    format!("{offset}.{fingerprint}")
}

/// The offset a cursor points at, if it belongs to this query.
fn decode_cursor(cursor: &str, fingerprint: &str) -> JtpResult<u32> {
    let invalid = || JtpError::bad_request("after is not a cursor of this query");
    let (offset, fp) = cursor.split_once('.').ok_or_else(invalid)?;
    let offset: u32 = offset.parse().map_err(|_| invalid())?;
    if fp != fingerprint || offset >= SEARCH_MAX_RESULTS {
        return Err(invalid());
    }
    Ok(offset)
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
        if query.q.len() > MAX_QUERY_BYTES {
            return Err(JtpError::bad_request(format!(
                "q is limited to {MAX_QUERY_BYTES} bytes"
            )));
        }
        if [&query.prefix, &query.content_type, &query.intent]
            .iter()
            .any(|v| v.as_ref().is_some_and(|v| v.len() > MAX_FILTER_BYTES))
        {
            return Err(JtpError::bad_request(format!(
                "prefix, type and intent are limited to {MAX_FILTER_BYTES} bytes"
            )));
        }
        let mode = match query.mode.as_deref() {
            None | Some("") => {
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
            Some(raw) => SearchMode::parse(raw).ok_or_else(|| {
                JtpError::bad_request("mode is text (or keyword), semantic or hybrid")
            })?,
        };
        let fingerprint = query.fingerprint(mode);
        let offset = match query.after.as_deref() {
            None | Some("") => 0,
            Some(cursor) => decode_cursor(cursor, &fingerprint)?,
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
        let empty = || {
            json(
                StatusCode::OK,
                &json!({ "query": query.q, "mode": mode_name(mode), "results": [], "next": null }),
            )
        };
        if names.is_empty() {
            return Ok(empty());
        }
        let filter = SearchFilter {
            tenant_id: principal.tenant_id.clone(),
            buckets: names.keys().cloned().collect(),
            prefix: SearchQuery::non_empty(&query.prefix),
            content_type: SearchQuery::non_empty(&query.content_type),
            intent: SearchQuery::non_empty(&query.intent),
        };
        let page = state
            .core
            .search_page(&filter, &query.q, mode, offset, query.limit.unwrap_or(20))
            .await?;
        let next = page
            .more
            .then(|| encode_cursor(offset + page.hits.len() as u32, &fingerprint));
        let results: Vec<serde_json::Value> = page
            .hits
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
            &json!({
                "query": query.q,
                "mode": mode_name(mode),
                "results": results,
                "next": next,
            }),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn query(q: &str, bucket: Option<&str>) -> SearchQuery {
        SearchQuery {
            q: q.into(),
            bucket: bucket.map(str::to_owned),
            prefix: None,
            content_type: None,
            intent: None,
            mode: None,
            limit: None,
            after: None,
        }
    }

    #[test]
    fn cursors_only_continue_their_own_query() {
        let fp = query("budget", None).fingerprint(SearchMode::Text);
        let cursor = encode_cursor(20, &fp);
        assert_eq!(decode_cursor(&cursor, &fp).unwrap(), 20);

        for other in [
            query("budget", Some("work")).fingerprint(SearchMode::Text),
            query("budget", None).fingerprint(SearchMode::Hybrid),
            query("budgets", None).fingerprint(SearchMode::Text),
        ] {
            assert_ne!(other, fp);
            assert!(decode_cursor(&cursor, &other).is_err());
        }
        // Field boundaries are part of the fingerprint.
        let mut a = query("ab", None);
        a.prefix = Some("c".into());
        let mut b = query("a", None);
        b.prefix = Some("bc".into());
        assert_ne!(
            a.fingerprint(SearchMode::Text),
            b.fingerprint(SearchMode::Text)
        );

        for bad in [
            "",
            "20",
            "x.y",
            "-1.abc",
            &encode_cursor(SEARCH_MAX_RESULTS, &fp),
        ] {
            let err = decode_cursor(bad, &fp).unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "{bad}");
        }
    }
}
