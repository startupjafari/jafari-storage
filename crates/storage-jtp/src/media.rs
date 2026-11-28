//! Intents, media manifests and adaptive delivery.
//!
//! * `GET /jtp/v1/intents`, `GET /jtp/v1/intents/{name}` — the registry and
//!   policy history of the caller's tenant (authenticated callers only).
//! * `GET /jtp/v1/manifests/{bucket}/{key}` — media facts, placeholders and
//!   renditions (`s3:GetObject`).
//! * `GET /jtp/v1/delivery/{bucket}/{key}` — the best rendition for the
//!   client's constraints, streamed (`s3:GetObject`); `explain=1` returns
//!   the scoring instead.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::response::Response;
use futures::StreamExt;
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::json;
use storage_auth::S3Action;
use storage_core::delivery::{DeliveryRequest, Manifest, select};
use storage_core::governor::{Priority, TransferClass};
use storage_core::object::{RangeRequest, etag_matches};
use storage_s3::S3State;

use crate::{JtpError, caller, json, new_request_id, respond};

pub async fn intents(State(state): State<Arc<S3State>>, request: Request) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let principal = caller.principal.as_ref().ok_or_else(|| {
            JtpError::new(
                StatusCode::FORBIDDEN,
                "AccessDenied",
                "intents need an authenticated caller",
            )
        })?;
        let registry = state.core.intent_registry(&principal.tenant_id).await?;
        Ok(json(StatusCode::OK, &json!({ "intents": registry })))
    }
    .await;
    respond(&rid, result)
}

pub async fn intent(
    State(state): State<Arc<S3State>>,
    Path(name): Path<String>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let principal = caller.principal.as_ref().ok_or_else(|| {
            JtpError::new(
                StatusCode::FORBIDDEN,
                "AccessDenied",
                "intents need an authenticated caller",
            )
        })?;
        let history = state
            .core
            .intent_history(&principal.tenant_id, &name)
            .await?;
        let Some(current) = history.first().cloned() else {
            return Err(JtpError::not_found(format!(
                "no policy for intent '{name}'"
            )));
        };
        Ok(json(
            StatusCode::OK,
            &json!({ "current": current, "versions": history }),
        ))
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestQuery {
    version_id: Option<String>,
}

fn action_for(version_id: &Option<String>) -> S3Action {
    if version_id.is_some() {
        S3Action::GetObjectVersion
    } else {
        S3Action::GetObject
    }
}

/// Relative delivery URL of a rendition.
fn delivery_url(manifest: &Manifest, variant: &str) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    format!(
        "/jtp/v1/delivery/{}/{}?versionId={}&variant={variant}",
        manifest.bucket,
        utf8_percent_encode(&manifest.key, KEEP),
        utf8_percent_encode(&manifest.version_id, KEEP),
    )
}

pub async fn manifest(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<ManifestQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let headers_in = request.headers().clone();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(action_for(&query.version_id), &bucket, Some(&key))
            .await?;
        let (found, version) = state
            .core
            .readable_version(&auth.rc, &bucket, &key, query.version_id.as_deref())
            .await?;
        let (manifest, _) = state.core.manifest(&found, &version).await?;
        let mut body = serde_json::to_value(&manifest).map_err(|e| {
            JtpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                e.to_string(),
            )
        })?;
        if let Some(list) = body["variants"].as_array_mut() {
            for v in list.iter_mut() {
                let name = v["name"].as_str().unwrap_or_default().to_owned();
                v["url"] = json!(delivery_url(&manifest, &name));
            }
        }
        body["originalUrl"] = json!(delivery_url(&manifest, "original"));
        // A ready-made `srcset` for images.
        let srcset: Vec<String> = manifest
            .variants
            .iter()
            .filter(|v| v.ready && v.content_type.starts_with("image/") && v.width.is_some())
            .map(|v| {
                format!(
                    "{} {}w",
                    delivery_url(&manifest, &v.name),
                    v.width.unwrap_or(0)
                )
            })
            .collect();
        if !srcset.is_empty() {
            body["srcset"] = json!(srcset.join(", "));
        }
        // Manifests change while renditions are produced: revalidate with
        // the ETag (cheap 304s for clients polling a processing object).
        let etag = {
            use sha2::Digest;
            format!(
                "\"{}\"",
                &hex::encode(sha2::Sha256::digest(body.to_string()))[..32]
            )
        };
        if headers_in
            .get("if-none-match")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
        {
            return Ok(Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header("etag", &etag)
                .body(Body::empty())
                .expect("valid response"));
        }
        let mut response = json(StatusCode::OK, &body);
        response
            .headers_mut()
            .insert("etag", etag.parse().expect("valid"));
        response
            .headers_mut()
            .insert("cache-control", "no-cache".parse().expect("valid"));
        Ok(response)
    }
    .await;
    respond(&rid, result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryQuery {
    version_id: Option<String>,
    /// CSS pixels.
    w: Option<u32>,
    h: Option<u32>,
    dpr: Option<f64>,
    /// Comma-separated: avif, webp, webm, …
    formats: Option<String>,
    max_bytes: Option<u64>,
    /// Time budget for the transfer (with `Downlink`/`ECT` hints).
    latency_ms: Option<u64>,
    kind: Option<String>,
    variant: Option<String>,
    explain: Option<bool>,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn delivery_request(query: &DeliveryQuery, headers: &HeaderMap) -> DeliveryRequest {
    let mut accepts: Vec<String> = header(headers, "accept")
        .map(|a| {
            a.split(',')
                .map(|t| {
                    t.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase()
                })
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if let Some(formats) = &query.formats {
        for f in formats.split(',').map(str::trim) {
            accepts.push(match f {
                "avif" | "webp" | "jpeg" | "png" => format!("image/{f}"),
                "jpg" => "image/jpeg".into(),
                "webm" | "mp4" => format!("video/{f}"),
                other => other.to_owned(),
            });
        }
    }
    let number = |name: &str| header(headers, name).and_then(|v| v.trim().parse::<f64>().ok());
    // ECT (effective connection type) as a downlink estimate.
    let ect = header(headers, "ect").and_then(|e| match e.trim() {
        "slow-2g" => Some(0.05),
        "2g" => Some(0.25),
        "3g" => Some(0.7),
        "4g" => Some(10.0),
        _ => None,
    });
    DeliveryRequest {
        width: query.w.or_else(|| {
            number("sec-ch-width")
                .or_else(|| number("width"))
                .map(|v| v as u32)
        }),
        height: query.h,
        dpr: query
            .dpr
            .or_else(|| number("sec-ch-dpr").or_else(|| number("dpr")))
            .unwrap_or(1.0),
        accepts,
        max_bytes: query.max_bytes,
        save_data: header(headers, "save-data")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("on")),
        downlink_mbps: number("downlink").or(ect),
        latency_budget_ms: query.latency_ms,
        kind: query.kind.clone(),
        variant: query.variant.clone(),
    }
}

pub async fn delivery(
    State(state): State<Arc<S3State>>,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<DeliveryQuery>,
    request: Request,
) -> Response {
    let rid = new_request_id();
    let headers = request.headers().clone();
    let result = async {
        let (caller, _) = caller(&state, request, &rid).await?;
        let auth = caller
            .authorize(action_for(&query.version_id), &bucket, Some(&key))
            .await?;
        let core = &state.core;
        let (found, version) = core
            .readable_version(&auth.rc, &bucket, &key, query.version_id.as_deref())
            .await?;
        let wanted = delivery_request(&query, &headers);
        let (mut manifest, mut rendered) = core.manifest(&found, &version).await?;
        let timeout = std::time::Duration::from_millis(state.config.instant_render_ms);
        let room = || state.governor.adaptive().allows(Priority::Derived);
        // Not probed yet: the renditions the policy owes depend on the
        // media kind, so probe first (instantly, if there is room).
        if manifest.media.is_none()
            && manifest.status == storage_core::delivery::ManifestStatus::Processing
            && !timeout.is_zero()
            && room()
            && core.render_now(version.seq, "media", timeout).await?
        {
            (manifest, rendered) = core.manifest(&found, &version).await?;
        }
        let mut selection = select(&manifest, &wanted)?;
        let mut instant = None;

        // Instant Media: the best choice is owed by the policy but not
        // rendered yet — render it now if the node has room, briefly.
        let pending = manifest
            .variants
            .iter()
            .find(|v| v.name == selection.chosen && !v.ready)
            .and_then(|v| v.action.clone());
        if let Some(action) = pending {
            let done = !timeout.is_zero()
                && room()
                && core.render_now(version.seq, &action, timeout).await?;
            instant = Some(done);
            (manifest, rendered) = core.manifest(&found, &version).await?;
            if !done {
                manifest.variants.retain(|v| v.ready);
            }
            selection = select(&manifest, &wanted)?;
            if manifest.variants.iter().any(|v| v.name == selection.chosen && !v.ready) {
                manifest.variants.retain(|v| v.ready);
                selection = select(&manifest, &wanted)?;
            }
        }

        if query.explain.unwrap_or(false) {
            return Ok(json(
                StatusCode::OK,
                &json!({ "selection": selection, "instant": instant, "status": manifest.status }),
            ));
        }

        let (content_type, etag, size) = if selection.chosen == "original" {
            (
                manifest.content_type.clone().unwrap_or_else(|| "application/octet-stream".into()),
                version.etag.clone(),
                version.size,
            )
        } else {
            let v = rendered
                .iter()
                .find(|v| v.name == selection.chosen)
                .ok_or_else(|| JtpError::new(StatusCode::INTERNAL_SERVER_ERROR, "InternalError", "selected rendition vanished"))?;
            (v.content_type.clone(), v.etag.clone(), v.segment.size)
        };
        let quoted = format!("\"{etag}\"");
        let mut builder = Response::builder()
            .header("content-type", &content_type)
            .header("etag", &quoted)
            .header("accept-ranges", "bytes")
            .header("vary", "Accept, Save-Data, DPR, Sec-CH-DPR, Width, Sec-CH-Width, Downlink, ECT")
            .header("x-jafari-variant", &selection.chosen)
            .header("x-jafari-version-id", &version.version_id);
        // A rendition addressed by version is immutable; otherwise the
        // policy's Cache-Control applies.
        match (&manifest.cache_control, &query.version_id) {
            (Some(cc), _) if cc.contains("no-store") || cc.contains("private") => {
                builder = builder.header("cache-control", cc);
            }
            (_, Some(_)) => {
                builder = builder.header("cache-control", "public, max-age=31536000, immutable");
            }
            (Some(cc), None) => builder = builder.header("cache-control", cc),
            (None, None) => builder = builder.header("cache-control", "no-cache"),
        }
        builder = builder.header(
            "x-jafari-prefetch",
            crate::transfer::prefetch_header(state.governor.adaptive().mode()),
        );
        if let Some(inm) = header(&headers, "if-none-match")
            && etag_matches(&inm.split(',').map(|s| s.trim().to_owned()).collect::<Vec<_>>(), &etag)
        {
            return Ok(builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()).expect("valid response"));
        }
        let range = match header(&headers, "range").and_then(RangeRequest::parse) {
            Some(r) => Some(r.resolve(size)?),
            None => None,
        };
        if selection.chosen == "original" {
            // Archived data that needs a restore first, as for S3 GetObject.
            core.ensure_readable(&version).await?;
        }
        let permit = state.governor.admit(TransferClass::Download).await?;
        let stream = if selection.chosen == "original" {
            core.open_version(&version, range).await?
        } else {
            let v = rendered.iter().find(|v| v.name == selection.chosen).expect("checked above");
            core.open_variant(v, range)?
        };
        let length = range.map_or(size, |r| r.end - r.start + 1);
        metrics::counter!("jafari_bytes_sent_total").increment(length);
        metrics::counter!("jafari_deliveries_total", "variant" => if selection.chosen == "original" { "original" } else { "variant" }).increment(1);
        let body = Body::from_stream(stream.map(move |chunk| {
            let _hold = &permit;
            chunk
        }));
        let mut builder = builder.header("content-length", length);
        let status = match range {
            Some(r) => {
                builder = builder.header("content-range", format!("bytes {}-{}/{size}", r.start, r.end));
                StatusCode::PARTIAL_CONTENT
            }
            None => StatusCode::OK,
        };
        Ok(builder.status(status).body(body).expect("valid response"))
    }
    .await;
    respond(&rid, result)
}
