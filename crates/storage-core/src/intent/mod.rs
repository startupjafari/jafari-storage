//! Jafari Intent: what an object is *for* decides what happens to it.
//!
//! A write may carry `x-jafari-intent: <name>`. The intent's policy — the
//! tenant's latest stored version, else the built-in default (version 0) —
//! is applied in two places:
//!
//! 1. **At write time** (synchronously): the accept rules (content types,
//!    size) admit or refuse the write.
//! 2. **After commit** (asynchronously, outbox-driven): the policy compiles
//!    into idempotent jobs — `media` (probe, placeholders, then the
//!    renditions it schedules), `image:<name>`, `video:<name>` and `expire`.
//!
//! Jobs are keyed by (version, action, policy version), so an event
//! delivered twice schedules nothing twice. Intent can never widen access:
//! authorization happens before any of this.

pub mod policy;

use std::path::Path;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use storage_media::{ImageProfile, MediaInfo, MediaKind, Placeholders, Rendition, VideoProfile};

use crate::StorageCore;
use crate::errors::{Result, StorageError};
use crate::events::{EventSubscriber, OutboxEvent, StorageEvent};
use crate::object::PayloadIntegrity;
use crate::ports::{
    DeleteObjectRequest, DeletePrecondition, JobRecord, MediaRecord, NewJob, StoredPolicy,
    VariantRecord,
};
use crate::types::{Bucket, ObjectAttributes, ObjectVersion, Segment, TenantId};

pub use policy::{BUILTIN_INTENTS, IntentPolicy, builtin, valid_intent_name};

/// A policy in force for an intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolicy {
    pub intent: String,
    /// 0 for the built-in default.
    pub version: u32,
    pub builtin: bool,
    pub policy: IntentPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

/// What a job does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum JobSpec {
    /// Probe, record media facts and placeholders, schedule renditions.
    Media {
        placeholders: bool,
    },
    /// Render an image variant (of a still, or of a video's poster).
    Image {
        profile: ImageProfile,
    },
    /// Extract the poster frame of a video (variant `poster`).
    Poster,
    Video {
        profile: VideoProfile,
    },
    /// Delete the object if this version is still the latest.
    Expire,
}

impl JobSpec {
    pub fn action(&self) -> String {
        match self {
            Self::Media { .. } => "media".into(),
            Self::Image { profile } => format!("image:{}", profile.name),
            Self::Poster => "poster".into(),
            Self::Video { profile } => format!("video:{}", profile.name),
            Self::Expire => "expire".into(),
        }
    }
}

fn stored(intent: &str, stored: StoredPolicy) -> Result<ResolvedPolicy> {
    let policy = IntentPolicy::parse(&stored.document).map_err(|e| {
        StorageError::internal(format!(
            "stored policy {intent} v{} is invalid: {e}",
            stored.version
        ))
    })?;
    Ok(ResolvedPolicy {
        intent: intent.to_owned(),
        version: stored.version,
        builtin: false,
        policy,
        created_at: Some(stored.created_at),
    })
}

impl StorageCore {
    /// The policy in force for `intent` (latest stored, else built-in).
    pub async fn resolve_intent(
        &self,
        tenant: &TenantId,
        intent: &str,
    ) -> Result<Option<ResolvedPolicy>> {
        if let Some(found) = self.meta.intent_policy(tenant, intent, None).await? {
            return stored(intent, found).map(Some);
        }
        Ok(builtin(intent).map(|policy| ResolvedPolicy {
            intent: intent.to_owned(),
            version: 0,
            builtin: true,
            policy,
            created_at: None,
        }))
    }

    /// A specific version (0 = built-in).
    pub async fn intent_version(
        &self,
        tenant: &TenantId,
        intent: &str,
        version: u32,
    ) -> Result<Option<ResolvedPolicy>> {
        if version == 0 {
            return Ok(builtin(intent).map(|policy| ResolvedPolicy {
                intent: intent.to_owned(),
                version: 0,
                builtin: true,
                policy,
                created_at: None,
            }));
        }
        self.meta
            .intent_policy(tenant, intent, Some(version))
            .await?
            .map(|found| stored(intent, found))
            .transpose()
    }

    /// Every version of an intent, newest first (built-in last).
    pub async fn intent_history(
        &self,
        tenant: &TenantId,
        intent: &str,
    ) -> Result<Vec<ResolvedPolicy>> {
        let mut out = Vec::new();
        for version in self.meta.intent_policy_versions(tenant, intent).await? {
            out.push(stored(intent, version)?);
        }
        if let Some(policy) = builtin(intent) {
            out.push(ResolvedPolicy {
                intent: intent.to_owned(),
                version: 0,
                builtin: true,
                policy,
                created_at: None,
            });
        }
        Ok(out)
    }

    /// The registry: every built-in intent and every stored one, with the
    /// policy in force.
    pub async fn intent_registry(&self, tenant: &TenantId) -> Result<Vec<ResolvedPolicy>> {
        let mut registry: std::collections::BTreeMap<String, ResolvedPolicy> = BUILTIN_INTENTS
            .iter()
            .filter_map(|name| {
                builtin(name).map(|policy| {
                    (
                        (*name).to_owned(),
                        ResolvedPolicy {
                            intent: (*name).to_owned(),
                            version: 0,
                            builtin: true,
                            policy,
                            created_at: None,
                        },
                    )
                })
            })
            .collect();
        for found in self.meta.list_intent_policies(tenant).await? {
            let intent = found.intent.clone();
            registry.insert(intent.clone(), stored(&intent, found)?);
        }
        Ok(registry.into_values().collect())
    }

    /// Validate and store a new policy version.
    pub async fn put_intent_policy(
        &self,
        tenant: &TenantId,
        intent: &str,
        document: &str,
        created_by: Option<&str>,
    ) -> Result<ResolvedPolicy> {
        if !valid_intent_name(intent) {
            return Err(StorageError::invalid_argument(
                "intent names are 1-64 characters of [a-z0-9-]",
            ));
        }
        let policy = IntentPolicy::parse(document).map_err(StorageError::InvalidArgument)?;
        // Store the normalized form.
        let normalized =
            serde_json::to_string(&policy).map_err(|e| StorageError::internal(e.to_string()))?;
        let version = self
            .meta
            .put_intent_policy(tenant, intent, &normalized, created_by)
            .await?;
        Ok(ResolvedPolicy {
            intent: intent.to_owned(),
            version,
            builtin: false,
            policy,
            created_at: Some(Utc::now()),
        })
    }

    /// Write-time admission: the accept rules of the object's intent.
    /// Returns the size cap the policy imposes, if any.
    pub(crate) async fn admit_intent(
        &self,
        tenant: &TenantId,
        attributes: &ObjectAttributes,
        content_length: Option<u64>,
    ) -> Result<Option<u64>> {
        let Some(intent) = attributes.intent.as_deref() else {
            return Ok(None);
        };
        let Some(resolved) = self.resolve_intent(tenant, intent).await? else {
            // Unknown intents are recorded as metadata only.
            return Ok(None);
        };
        let policy = &resolved.policy;
        if !policy.accepts_type(attributes.content_type.as_deref()) {
            return Err(StorageError::InvalidRequest(format!(
                "intent '{intent}' does not accept Content-Type {}",
                attributes.content_type.as_deref().unwrap_or("(none)")
            )));
        }
        if let (Some(max), Some(len)) = (policy.max_bytes(), content_length)
            && len > max
        {
            return Err(StorageError::EntityTooLarge { max });
        }
        Ok(policy.max_bytes())
    }

    /// Schedule the policy's jobs for a freshly written version.
    pub async fn schedule_intent(&self, bucket: &Bucket, version: &ObjectVersion) -> Result<u64> {
        let Some(intent) = version.attributes.intent.as_deref() else {
            return Ok(0);
        };
        let Some(resolved) = self.resolve_intent(&bucket.tenant_id, intent).await? else {
            return Ok(0);
        };
        let mut specs = Vec::new();
        if resolved.policy.processes_media() && version.size > 0 {
            specs.push((
                JobSpec::Media {
                    placeholders: resolved
                        .policy
                        .image
                        .as_ref()
                        .is_some_and(|i| i.placeholders),
                },
                version.last_modified,
            ));
        }
        if let Some(days) = resolved.policy.expire_after_days {
            specs.push((
                JobSpec::Expire,
                version.last_modified + chrono::Duration::days(i64::from(days)),
            ));
        }
        let jobs: Vec<NewJob> = specs
            .into_iter()
            .map(|(spec, not_before)| {
                job_for(bucket, version, intent, resolved.version, &spec, not_before)
            })
            .collect::<Result<_>>()?;
        let scheduled = self.meta.enqueue_jobs(&jobs).await?;
        metrics::counter!("jafari_jobs_scheduled_total").increment(scheduled);
        Ok(scheduled)
    }

    /// After probing: record the facts and schedule the renditions the
    /// policy asks for, by media kind.
    pub async fn record_media(
        &self,
        job: &JobRecord,
        info: &MediaInfo,
        placeholders: Option<&Placeholders>,
    ) -> Result<bool> {
        let recorded = self
            .meta
            .put_object_media(&MediaRecord {
                version_seq: job.job.version_seq,
                kind: info.kind.as_str().to_owned(),
                width: info.width,
                height: info.height,
                duration_ms: info.duration_ms,
                pages: info.pages,
                format: info.format.clone(),
                blurhash: placeholders.map(|p| p.blurhash.clone()),
                thumbhash: placeholders.map(|p| p.thumbhash.clone()),
                probed_at: Utc::now(),
            })
            .await?;
        if !recorded {
            return Ok(false);
        }
        let Some(resolved) = self
            .intent_version(&job.job.tenant_id, &job.job.intent, job.job.policy_version)
            .await?
        else {
            return Ok(true);
        };
        let policy = &resolved.policy;
        let mut specs = Vec::new();
        let image_variants = policy
            .image
            .as_ref()
            .map(|i| i.variants.clone())
            .unwrap_or_default();
        match info.kind {
            MediaKind::Image => {
                specs.extend(
                    image_variants
                        .into_iter()
                        .map(|profile| JobSpec::Image { profile }),
                );
            }
            MediaKind::Video => {
                if let Some(video) = &policy.video {
                    if video.poster {
                        specs.push(JobSpec::Poster);
                        specs.extend(
                            image_variants
                                .into_iter()
                                .map(|profile| JobSpec::Image { profile }),
                        );
                    }
                    specs.extend(
                        video
                            .variants
                            .iter()
                            .cloned()
                            .map(|profile| JobSpec::Video { profile }),
                    );
                }
            }
            MediaKind::Audio => {}
        }
        let now = Utc::now();
        let jobs: Vec<NewJob> = specs
            .iter()
            .map(|spec| {
                let mut next = job.job.clone();
                next.action = spec.action();
                next.spec = serde_json::to_string(spec)
                    .map_err(|e| StorageError::internal(e.to_string()))?;
                next.not_before = now;
                Ok(next)
            })
            .collect::<Result<_>>()?;
        self.meta.enqueue_jobs(&jobs).await?;
        Ok(true)
    }

    /// The version a job works on, if it still exists.
    pub async fn job_version(&self, job: &JobRecord) -> Result<Option<ObjectVersion>> {
        match self
            .meta
            .get_version(&job.job.bucket_id, &job.job.key, Some(&job.job.version_id))
            .await
        {
            Ok(Some(version))
                if version.seq == job.job.version_seq && !version.is_delete_marker =>
            {
                Ok(Some(version))
            }
            Ok(_) | Err(StorageError::NoSuchVersion { .. } | StorageError::NoSuchKey { .. }) => {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Store a rendition file as a variant of the job's version. Returns
    /// false when the version disappeared meanwhile (nothing is kept).
    pub async fn store_variant(
        &self,
        job: &JobRecord,
        name: &str,
        rendition: &Rendition,
    ) -> Result<bool> {
        let file = tokio::fs::File::open(&rendition.path).await?;
        let len = file.metadata().await?.len();
        let stream: crate::types::ByteStream = Box::pin(futures::StreamExt::map(
            tokio_util::io::ReaderStream::new(file),
            |chunk| chunk.map_err(StorageError::Io),
        ));
        let ingested = self
            .ingest(
                &job.job.tenant_id,
                stream,
                Some(len),
                self.limits.max_object_size,
                &PayloadIntegrity::default(),
                crate::service::IngestHints {
                    content_type: Some(rendition.content_type),
                    dedup: false,
                    storage_class: None,
                },
            )
            .await?;
        let Some(blob) = ingested.blob else {
            return Err(StorageError::internal("empty rendition"));
        };
        let committed = self
            .meta
            .commit_variant(&VariantRecord {
                version_seq: job.job.version_seq,
                name: name.to_owned(),
                content_type: rendition.content_type.to_owned(),
                format: rendition.format.to_owned(),
                width: rendition.width,
                height: rendition.height,
                etag: hex::encode(ingested.md5),
                policy_version: job.job.policy_version,
                created_at: Utc::now(),
                segment: Segment {
                    blob_id: blob.blob_id.clone(),
                    size: blob.size,
                    blake3: blob.blake3.clone(),
                    health: crate::types::BlobHealthState::Healthy,
                    format: blob.format,
                    key: blob.key.clone(),
                },
            })
            .await;
        match committed {
            Ok(true) => Ok(true),
            Ok(false) => {
                self.release_pending(&blob.blob_id).await;
                Ok(false)
            }
            Err(err) => {
                self.release_pending(&blob.blob_id).await;
                Err(err)
            }
        }
    }

    /// Copy a version's bytes into `path` (bounded by `max_bytes`).
    pub async fn download_version(
        &self,
        version: &ObjectVersion,
        path: &Path,
        max_bytes: u64,
    ) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        if version.size > max_bytes {
            return Err(StorageError::EntityTooLarge { max: max_bytes });
        }
        let mut stream = self.open_version(version, None).await?;
        let mut file = tokio::fs::File::create(path).await?;
        while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
            file.write_all(&chunk?).await?;
        }
        file.flush().await?;
        Ok(())
    }

    /// The `expire` action: delete the object if this version is still the
    /// latest (an overwrite resets the clock, as with lifecycle rules).
    pub async fn expire_job(&self, job: &JobRecord) -> Result<bool> {
        let bucket_name = self
            .meta
            .list_buckets(Some(&job.job.tenant_id))
            .await?
            .into_iter()
            .find(|b| b.id == job.job.bucket_id)
            .map(|b| b.name);
        let Some(bucket_name) = bucket_name else {
            return Ok(false);
        };
        let result = self
            .meta
            .delete_object(DeleteObjectRequest {
                tenant_id: job.job.tenant_id.clone(),
                bucket_id: job.job.bucket_id.clone(),
                bucket_name,
                key: job.job.key.clone(),
                version_id: None,
                precondition: DeletePrecondition::LatestSeq(job.job.version_seq),
            })
            .await;
        match result {
            Ok(_) => Ok(true),
            Err(StorageError::PreconditionFailed | StorageError::NoSuchKey { .. }) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

fn job_for(
    bucket: &Bucket,
    version: &ObjectVersion,
    intent: &str,
    policy_version: u32,
    spec: &JobSpec,
    not_before: DateTime<Utc>,
) -> Result<NewJob> {
    Ok(NewJob {
        tenant_id: bucket.tenant_id.clone(),
        bucket_id: bucket.id.clone(),
        key: version.key.clone(),
        version_id: version.version_id.clone(),
        version_seq: version.seq,
        intent: intent.to_owned(),
        policy_version,
        action: spec.action(),
        spec: serde_json::to_string(spec).map_err(|e| StorageError::internal(e.to_string()))?,
        not_before,
    })
}

/// Executes a leased job to completion (records its outcome).
#[async_trait]
pub trait Renderer: Send + Sync {
    async fn render(&self, job: JobRecord);
}

impl StorageCore {
    /// Instant rendition: run the pending job for `action` of a version
    /// right now, bounded by `timeout`. Returns true when it finished
    /// within the time; the job keeps running in the background otherwise.
    pub async fn render_now(
        &self,
        version_seq: i64,
        action: &str,
        timeout: std::time::Duration,
    ) -> Result<bool> {
        let Some(renderer) = self.renderer.get().cloned() else {
            return Ok(false);
        };
        let jobs = self
            .meta
            .list_jobs(&crate::ports::JobFilter {
                version_seq: Some(version_seq),
                limit: 1000,
                ..Default::default()
            })
            .await?;
        let Some(job) = jobs
            .into_iter()
            .filter(|j| j.job.action == action)
            .max_by_key(|j| j.job.policy_version)
        else {
            return Ok(false);
        };
        let lease = Utc::now() + chrono::Duration::from_std(timeout * 4).unwrap_or_default();
        let Some(claimed) = self.meta.claim_job(job.id, lease).await? else {
            return Ok(false);
        };
        let task = tokio::spawn(async move { renderer.render(claimed).await });
        Ok(tokio::time::timeout(timeout, task).await.is_ok())
    }
}

/// Outbox subscriber that turns `ObjectCreated` events with an intent into
/// jobs. Idempotent (jobs are unique per version, action and policy).
pub struct IntentScheduler {
    pub core: std::sync::Arc<StorageCore>,
}

#[async_trait]
impl EventSubscriber for IntentScheduler {
    fn name(&self) -> &'static str {
        "intent-scheduler"
    }

    async fn handle(&self, event: &OutboxEvent) -> Result<()> {
        let StorageEvent::ObjectCreated {
            bucket,
            key,
            version_id,
            intent: Some(_),
            ..
        } = &event.event
        else {
            return Ok(());
        };
        let Some(found) = self.core.meta.get_bucket(bucket).await? else {
            return Ok(());
        };
        let version = match self
            .core
            .meta
            .get_version(&found.id, key, Some(version_id))
            .await
        {
            Ok(Some(version)) if !version.is_delete_marker => version,
            Ok(_) | Err(StorageError::NoSuchVersion { .. } | StorageError::NoSuchKey { .. }) => {
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        self.core.schedule_intent(&found, &version).await?;
        Ok(())
    }
}
