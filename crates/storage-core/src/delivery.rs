//! Instant Media and Adaptive Delivery: media manifests and variant
//! selection.
//!
//! The renditions of a version come from its intent policy — a bounded set
//! of profiles; clients choose among them, they never ask for arbitrary
//! transformations. Selection scores every candidate (the original, the
//! rendered variants and, for instant delivery, variants the policy defines
//! but that are not rendered yet) against the client's constraints:
//!
//! * **fit**: target pixels = requested CSS width (or height) × DPR; a
//!   candidate smaller than the target loses quality (heavy penalty), a
//!   larger one wastes bytes (mild penalty);
//! * **format**: only formats the client accepts (`Accept`, `formats=`);
//!   AVIF and WebP earn a bonus over JPEG/PNG;
//! * **budget**: a byte budget (`maxBytes`, or derived from `Save-Data`,
//!   `ECT`/`Downlink` and a latency budget) penalises anything above it;
//! * the original is always a valid fallback.

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::StorageCore;
use crate::errors::{Result, StorageError};
use crate::intent::{IntentPolicy, JobSpec};
use crate::object::ByteRange;
use crate::ports::{JobFilter, JobState, VariantRecord};
use crate::types::{Bucket, ByteStream, ObjectVersion, RequestContext};
use storage_media::Fit;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Placeholder {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blurhash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbhash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaFacts {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    pub placeholder: Placeholder,
}

/// A rendition (rendered, or defined by the policy and still pending).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VariantInfo {
    pub name: String,
    pub content_type: String,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Bytes (rendered variants only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    pub ready: bool,
    /// Job action that renders it (pending variants).
    #[serde(skip)]
    pub action: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifestStatus {
    /// No intent processing applies.
    None,
    Processing,
    Ready,
    /// Some work failed for good; what is listed is what exists.
    Partial,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub bucket: String,
    pub key: String,
    pub version_id: String,
    pub etag: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub last_modified: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<u32>,
    pub status: ManifestStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaFacts>,
    pub variants: Vec<VariantInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<String>,
}

/// What a client wants and can handle.
#[derive(Debug, Clone, Default)]
pub struct DeliveryRequest {
    /// CSS pixels.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Device pixel ratio (1–4).
    pub dpr: f64,
    /// Accepted MIME types (from `Accept` and `formats=`).
    pub accepts: Vec<String>,
    pub max_bytes: Option<u64>,
    pub save_data: bool,
    /// Effective downlink (Mbit/s) and the time the client may wait.
    pub downlink_mbps: Option<f64>,
    pub latency_budget_ms: Option<u64>,
    /// `image` (stills, or a video's poster) or `video`.
    pub kind: Option<String>,
    /// Force one rendition (`original` for the original).
    pub variant: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scored {
    /// `original` or a variant name.
    pub name: String,
    pub content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub ready: bool,
    pub score: f64,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub chosen: String,
    pub candidates: Vec<Scored>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_budget: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_width: Option<u32>,
}

fn kind_of(content_type: &str) -> &str {
    content_type.split('/').next().unwrap_or("")
}

fn accepted(request: &DeliveryRequest, content_type: &str) -> bool {
    match content_type {
        // Baseline formats every client handles.
        "image/jpeg" | "image/png" | "image/gif" | "video/mp4" => true,
        other => request.accepts.iter().any(|a| {
            a == other || a == "*/*" || a.strip_suffix("/*").is_some_and(|m| kind_of(other) == m)
        }),
    }
}

/// Byte budget from explicit limits and network hints.
fn byte_budget(request: &DeliveryRequest) -> Option<u64> {
    let from_network = match (request.downlink_mbps, request.latency_budget_ms) {
        (Some(mbps), Some(ms)) if mbps > 0.0 => {
            Some((mbps * 1_000_000.0 / 8.0 * ms as f64 / 1000.0) as u64)
        }
        _ => None,
    };
    let save_data = request.save_data.then_some(150 * 1024);
    [request.max_bytes, from_network, save_data]
        .into_iter()
        .flatten()
        .min()
}

/// Score every candidate and pick the best (pure; see module docs).
pub fn select(manifest: &Manifest, request: &DeliveryRequest) -> Result<Selection> {
    let original_kind = manifest
        .media
        .as_ref()
        .map(|m| m.kind.clone())
        .or_else(|| {
            manifest
                .content_type
                .as_deref()
                .map(|c| kind_of(c).to_owned())
        })
        .unwrap_or_default();
    let want_kind = request
        .kind
        .clone()
        .unwrap_or_else(|| original_kind.clone());
    let dpr = if request.dpr > 0.0 {
        request.dpr.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let target_width = request.width.map(|w| (f64::from(w) * dpr).round() as u32);
    let target_height = request.height.map(|h| (f64::from(h) * dpr).round() as u32);
    let budget = byte_budget(request);

    let original = VariantInfo {
        name: "original".into(),
        content_type: manifest
            .content_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".into()),
        format: "original".into(),
        width: manifest.media.as_ref().and_then(|m| m.width),
        height: manifest.media.as_ref().and_then(|m| m.height),
        size: Some(manifest.size),
        etag: Some(manifest.etag.clone()),
        ready: true,
        action: None,
    };
    let mut pool: Vec<&VariantInfo> = Vec::new();
    if original_kind == want_kind || want_kind.is_empty() {
        pool.push(&original);
    }
    pool.extend(
        manifest
            .variants
            .iter()
            .filter(|v| kind_of(&v.content_type) == want_kind),
    );
    if let Some(name) = &request.variant {
        let forced = if name == "original" {
            Some(&original)
        } else {
            manifest.variants.iter().find(|v| &v.name == name)
        };
        let Some(forced) = forced else {
            return Err(StorageError::InvalidArgument(format!(
                "no variant named '{name}' (the policy defines a bounded set; see the manifest)"
            )));
        };
        return Ok(Selection {
            chosen: forced.name.clone(),
            candidates: vec![Scored {
                name: forced.name.clone(),
                content_type: forced.content_type.clone(),
                width: forced.width,
                size: forced.size,
                ready: forced.ready,
                score: 0.0,
                reasons: vec!["requested by name".into()],
            }],
            byte_budget: budget,
            target_width,
        });
    }
    if pool.is_empty() {
        pool.push(&original);
    }

    let mut candidates: Vec<Scored> = pool
        .into_iter()
        .map(|c| {
            let mut score = 100.0;
            let mut reasons = Vec::new();
            let is_original = c.name == "original";
            if !is_original && !accepted(request, &c.content_type) {
                return Scored {
                    name: c.name.clone(),
                    content_type: c.content_type.clone(),
                    width: c.width,
                    size: c.size,
                    ready: c.ready,
                    score: f64::NEG_INFINITY,
                    reasons: vec![format!("{} not accepted by the client", c.content_type)],
                };
            }
            // Fit against the target, on the requested axis.
            let fit = match (target_width, c.width, target_height, c.height) {
                (Some(t), Some(w), _, _) => Some((f64::from(w), f64::from(t))),
                (None, _, Some(t), Some(h)) => Some((f64::from(h), f64::from(t))),
                _ => None,
            };
            if let Some((have, want)) = fit {
                let ratio = have / want.max(1.0);
                if ratio >= 1.0 {
                    let waste = (ratio - 1.0).min(4.0) * 12.0;
                    score -= waste;
                    reasons.push(format!(
                        "{:.0}% larger than needed (-{waste:.0})",
                        (ratio - 1.0) * 100.0
                    ));
                } else {
                    let loss = (1.0 - ratio) * 120.0;
                    score -= loss;
                    reasons.push(format!(
                        "{:.0}% smaller than needed (-{loss:.0})",
                        (1.0 - ratio) * 100.0
                    ));
                }
            } else if !is_original && target_width.is_none() && target_height.is_none() {
                // No size given: prefer full-size renditions.
                if let (Some(w), Some(ow)) = (c.width, original.width) {
                    let shrink = (1.0 - f64::from(w) / f64::from(ow.max(1))).max(0.0) * 30.0;
                    score -= shrink;
                }
            }
            match c.content_type.as_str() {
                "image/avif" => {
                    score += 12.0;
                    reasons.push("AVIF (+12)".into());
                }
                "image/webp" | "video/webm" => {
                    score += 8.0;
                    reasons.push("modern format (+8)".into());
                }
                _ => {}
            }
            if is_original && original_kind == "image" {
                score -= 5.0;
                reasons.push("original: not optimised for delivery (-5)".into());
            }
            match (budget, c.size) {
                (Some(b), Some(size)) if size > b => {
                    let over = 200.0 + (size - b) as f64 / b.max(1) as f64 * 50.0;
                    score -= over;
                    reasons.push(format!("over the byte budget (-{over:.0})"));
                }
                (Some(_), None) if !c.ready => reasons.push("size unknown until rendered".into()),
                _ => {}
            }
            if request.save_data
                && let Some(size) = c.size
            {
                score -= size as f64 / (100.0 * 1024.0);
            }
            if !c.ready {
                reasons.push("not rendered yet (instant rendition)".into());
            }
            Scored {
                name: c.name.clone(),
                content_type: c.content_type.clone(),
                width: c.width,
                size: c.size,
                ready: c.ready,
                score,
                reasons,
            }
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.size.unwrap_or(u64::MAX).cmp(&b.size.unwrap_or(u64::MAX)))
    });
    let chosen = candidates
        .iter()
        .find(|c| c.score.is_finite())
        .map(|c| c.name.clone())
        .unwrap_or_else(|| "original".into());
    Ok(Selection {
        chosen,
        candidates,
        byte_budget: budget,
        target_width,
    })
}

/// Expected output size of a profile for an original of `w`×`h`.
fn estimate(
    fit: Fit,
    want_w: Option<u32>,
    want_h: Option<u32>,
    w: Option<u32>,
    h: Option<u32>,
) -> (Option<u32>, Option<u32>) {
    let (Some(w), Some(h)) = (w, h) else {
        return (want_w, want_h);
    };
    let (fw, fh) = (f64::from(w), f64::from(h));
    match fit {
        Fit::Cover => (want_w.map(|x| x.min(w)), want_h.map(|y| y.min(h))),
        Fit::Inside => {
            let sx = want_w.map_or(f64::INFINITY, |x| f64::from(x) / fw);
            let sy = want_h.map_or(f64::INFINITY, |y| f64::from(y) / fh);
            let s = sx.min(sy).min(1.0);
            (Some((fw * s).round() as u32), Some((fh * s).round() as u32))
        }
    }
}

impl StorageCore {
    /// Resolve a version the caller may read (latest when no id).
    pub async fn readable_version(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        key: &str,
        version_id: Option<&str>,
    ) -> Result<(Bucket, ObjectVersion)> {
        let bucket = self.bucket_for(ctx, bucket).await?;
        let version = self
            .meta
            .get_version(&bucket.id, key, version_id)
            .await?
            .ok_or_else(|| StorageError::NoSuchKey {
                bucket: bucket.name.clone(),
                key: key.to_owned(),
                delete_marker_version: None,
            })?;
        if version.is_delete_marker {
            return Err(StorageError::NoSuchKey {
                bucket: bucket.name.clone(),
                key: key.to_owned(),
                delete_marker_version: Some(version.version_id.clone()),
            });
        }
        Ok((bucket, version))
    }

    /// The media manifest of a version: facts, placeholders, rendered
    /// variants and the ones its policy still owes.
    pub async fn manifest(
        &self,
        bucket: &Bucket,
        version: &ObjectVersion,
    ) -> Result<(Manifest, Vec<VariantRecord>)> {
        let media = self.meta.object_media(version.seq).await?;
        let rendered = self.meta.list_variants(version.seq).await?;
        let jobs = self
            .meta
            .list_jobs(&JobFilter {
                version_seq: Some(version.seq),
                limit: 1000,
                ..Default::default()
            })
            .await?;
        let intent = version.attributes.intent.clone();
        let policy_version = jobs.iter().map(|j| j.job.policy_version).max();
        let policy: Option<IntentPolicy> = match (&intent, policy_version) {
            (Some(name), Some(v)) => self
                .intent_version(&bucket.tenant_id, name, v)
                .await?
                .map(|r| r.policy),
            (Some(name), None) => self
                .resolve_intent(&bucket.tenant_id, name)
                .await?
                .map(|r| r.policy),
            _ => None,
        };

        let mut variants: Vec<VariantInfo> = rendered
            .iter()
            .map(|v| VariantInfo {
                name: v.name.clone(),
                content_type: v.content_type.clone(),
                format: v.format.clone(),
                width: v.width,
                height: v.height,
                size: Some(v.segment.size),
                etag: Some(v.etag.clone()),
                ready: true,
                action: None,
            })
            .collect();
        // Renditions the policy defines but that are not rendered yet (only
        // once the kind is known, and only while their job may still run).
        let open: std::collections::HashMap<&str, JobState> = jobs
            .iter()
            .map(|j| (j.job.action.as_str(), j.state))
            .collect();
        if let (Some(policy), Some(media)) = (&policy, &media) {
            let (w, h) = (media.width, media.height);
            let mut owed: Vec<(JobSpec, VariantInfo)> = Vec::new();
            let images = policy
                .image
                .as_ref()
                .map(|i| i.variants.clone())
                .unwrap_or_default();
            let video = policy.video.clone();
            let image_like = media.kind == "image"
                || (media.kind == "video" && video.as_ref().is_some_and(|v| v.poster));
            if image_like {
                for p in images {
                    let (ew, eh) = estimate(p.fit, p.width, p.height, w, h);
                    owed.push((
                        JobSpec::Image { profile: p.clone() },
                        VariantInfo {
                            name: p.name.clone(),
                            content_type: p.format.content_type().into(),
                            format: p.format.as_str().into(),
                            width: ew,
                            height: eh,
                            size: None,
                            etag: None,
                            ready: false,
                            action: None,
                        },
                    ));
                }
            }
            if media.kind == "video"
                && let Some(video) = video
            {
                if video.poster {
                    owed.push((
                        JobSpec::Poster,
                        VariantInfo {
                            name: "poster".into(),
                            content_type: "image/jpeg".into(),
                            format: "jpeg".into(),
                            width: w,
                            height: h,
                            size: None,
                            etag: None,
                            ready: false,
                            action: None,
                        },
                    ));
                }
                for p in video.variants {
                    let s =
                        (f64::from(p.height) / f64::from(h.unwrap_or(p.height).max(1))).min(1.0);
                    owed.push((
                        JobSpec::Video { profile: p.clone() },
                        VariantInfo {
                            name: p.name.clone(),
                            content_type: p.format.content_type().into(),
                            format: p.format.as_str().into(),
                            width: w.map(|w| (f64::from(w) * s).round() as u32),
                            height: h.map(|h| (f64::from(h) * s).round() as u32),
                            size: None,
                            etag: None,
                            ready: false,
                            action: None,
                        },
                    ));
                }
            }
            for (spec, mut info) in owed {
                let action = spec.action();
                let rendered_already = variants.iter().any(|v| v.name == info.name);
                let alive = matches!(
                    open.get(action.as_str()),
                    Some(JobState::Pending | JobState::Running)
                );
                if !rendered_already && alive {
                    info.action = Some(action);
                    variants.push(info);
                }
            }
        }
        let status = if policy.as_ref().is_none_or(|p| !p.processes_media()) {
            ManifestStatus::None
        } else if jobs.iter().any(|j| {
            j.job.action != "expire" && matches!(j.state, JobState::Pending | JobState::Running)
        }) || (media.is_none() && jobs.iter().all(|j| j.job.action == "expire"))
        {
            // Work queued, or not even scheduled yet (outbox lag).
            ManifestStatus::Processing
        } else if jobs.iter().any(|j| j.state == JobState::Failed) {
            ManifestStatus::Partial
        } else {
            ManifestStatus::Ready
        };
        let manifest = Manifest {
            bucket: bucket.name.clone(),
            key: version.key.clone(),
            version_id: version.version_id.clone(),
            etag: version.etag.clone(),
            size: version.size,
            content_type: version.attributes.content_type.clone(),
            last_modified: version.last_modified,
            intent,
            policy_version,
            status,
            media: media.map(|m| MediaFacts {
                kind: m.kind,
                width: m.width,
                height: m.height,
                duration_ms: m.duration_ms,
                format: m.format,
                placeholder: Placeholder {
                    blurhash: m.blurhash,
                    thumbhash: m.thumbhash,
                },
            }),
            variants,
            cache_control: policy.and_then(|p| p.cache_control),
        };
        Ok((manifest, rendered))
    }

    /// Stream a rendered variant (verified like any blob read).
    pub fn open_variant(
        &self,
        variant: &VariantRecord,
        range: Option<ByteRange>,
    ) -> Result<ByteStream> {
        if variant.segment.health.is_damaged() {
            return Err(StorageError::Integrity {
                blob_id: variant.segment.blob_id.to_string(),
                detail: format!(
                    "variant {} is {}",
                    variant.name,
                    variant.segment.health.as_str()
                ),
            });
        }
        let segment = variant.segment.clone();
        let store = self.blobs.clone();
        let sub = range.map(|r| crate::ports::ReadRange {
            offset: r.start,
            length: r.end - r.start + 1,
        });
        let verify = self.limits.verify_on_read && sub.is_none();
        let stream = futures::stream::once(async move { store.open(&segment, sub, verify).await });
        Ok(Box::pin(futures::TryStreamExt::try_flatten(stream)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant(name: &str, ct: &str, w: u32, size: u64) -> VariantInfo {
        VariantInfo {
            name: name.into(),
            content_type: ct.into(),
            format: ct.split('/').nth(1).unwrap().into(),
            width: Some(w),
            height: Some(w),
            size: Some(size),
            etag: Some("e".into()),
            ready: true,
            action: None,
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            bucket: "b".into(),
            key: "k".into(),
            version_id: "null".into(),
            etag: "e".into(),
            size: 4_000_000,
            content_type: Some("image/jpeg".into()),
            last_modified: Utc::now(),
            intent: Some("avatar".into()),
            policy_version: Some(0),
            status: ManifestStatus::Ready,
            media: Some(MediaFacts {
                kind: "image".into(),
                width: Some(3000),
                height: Some(3000),
                duration_ms: None,
                format: None,
                placeholder: Placeholder {
                    blurhash: None,
                    thumbhash: None,
                },
            }),
            variants: vec![
                variant("s128", "image/webp", 128, 4_000),
                variant("s256", "image/webp", 256, 12_000),
                variant("s256-avif", "image/avif", 256, 8_000),
                variant("s512", "image/webp", 512, 40_000),
            ],
            cache_control: None,
        }
    }

    fn request(width: u32, dpr: f64, accepts: &[&str]) -> DeliveryRequest {
        DeliveryRequest {
            width: Some(width),
            dpr,
            accepts: accepts.iter().map(|s| (*s).to_owned()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn picks_the_smallest_sufficient_modern_rendition() {
        let m = manifest();
        // 128 CSS px at DPR 2 → 256 px; AVIF wins when accepted.
        let s = select(&m, &request(128, 2.0, &["image/avif", "image/webp"])).unwrap();
        assert_eq!(s.chosen, "s256-avif");
        assert_eq!(s.target_width, Some(256));
        // Without AVIF support, WebP.
        let s = select(&m, &request(128, 2.0, &["image/webp"])).unwrap();
        assert_eq!(s.chosen, "s256");
        // Neither: the original JPEG is the only acceptable candidate.
        let s = select(&m, &request(128, 2.0, &[])).unwrap();
        assert_eq!(s.chosen, "original");
        // Upscaling loses: 400 px needs s512 rather than s256.
        let s = select(&m, &request(400, 1.0, &["image/webp"])).unwrap();
        assert_eq!(s.chosen, "s512");
    }

    #[test]
    fn byte_budgets_and_save_data() {
        let m = manifest();
        let mut r = request(512, 1.0, &["image/webp"]);
        r.max_bytes = Some(20_000);
        assert_eq!(select(&m, &r).unwrap().chosen, "s256");
        let mut r = request(512, 1.0, &["image/webp"]);
        r.save_data = true;
        r.max_bytes = Some(10_000);
        assert_eq!(select(&m, &r).unwrap().chosen, "s128");
        // Network hints: 1 Mbit/s for 100 ms is 12.5 kB.
        let mut r = request(512, 1.0, &["image/webp"]);
        r.downlink_mbps = Some(1.0);
        r.latency_budget_ms = Some(100);
        assert_eq!(byte_budget(&r), Some(12_500));
        assert_eq!(select(&m, &r).unwrap().chosen, "s256");
    }

    #[test]
    fn named_variants_and_bounded_profiles() {
        let m = manifest();
        let mut r = request(10, 1.0, &[]);
        r.variant = Some("s512".into());
        assert_eq!(select(&m, &r).unwrap().chosen, "s512");
        r.variant = Some("w9999".into());
        assert!(
            select(&m, &r).is_err(),
            "only policy-defined renditions exist"
        );
    }

    #[test]
    fn estimates_follow_fit() {
        assert_eq!(
            estimate(Fit::Inside, Some(640), None, Some(1920), Some(1080)),
            (Some(640), Some(360))
        );
        assert_eq!(
            estimate(Fit::Inside, Some(4000), None, Some(1920), Some(1080)),
            (Some(1920), Some(1080))
        );
        assert_eq!(
            estimate(Fit::Cover, Some(128), Some(128), Some(1920), Some(1080)),
            (Some(128), Some(128))
        );
    }
}
