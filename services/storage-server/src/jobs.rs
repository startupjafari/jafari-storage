//! Intent job runner: leases due jobs and executes them with the Media
//! Engine, as *derived* background work of the adaptive governor.
//!
//! Outcomes: success → `done`; the version disappeared → `skipped`; the
//! input is unacceptable (too many pixels, not media, resource limits) →
//! `failed` at once; anything else retries with exponential back-off until
//! `jobs.max_attempts`, then `failed`. Failed jobs can be re-queued through
//! the admin API.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use storage_core::governor::Priority;
use storage_core::intent::{JobSpec, Renderer};
use storage_core::ports::{JobOutcome, JobRecord, MetadataStore};
use storage_core::types::ObjectVersion;
use storage_media::{MediaEngine, MediaError, MediaKind, Rendition};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::runtime::Runtime;

/// Lease length per job; a crashed worker's job is picked up afterwards.
fn lease(runtime: &Runtime) -> chrono::Duration {
    chrono::Duration::seconds((runtime.config.media.timeout_secs * 3).max(60) as i64)
}

pub struct JobRunner {
    runtime: Arc<Runtime>,
    engine: Option<Arc<MediaEngine>>,
}

/// The instant-rendition hook installed in the core. It holds the runtime
/// weakly: the core owns it, and the runtime owns the core.
pub struct InstantRenderer {
    runtime: std::sync::Weak<Runtime>,
    engine: Option<Arc<MediaEngine>>,
}

impl InstantRenderer {
    pub fn new(runtime: &Arc<Runtime>, engine: Option<Arc<MediaEngine>>) -> Self {
        Self {
            runtime: Arc::downgrade(runtime),
            engine,
        }
    }
}

#[async_trait]
impl Renderer for InstantRenderer {
    async fn render(&self, job: JobRecord) {
        if let Some(runtime) = self.runtime.upgrade() {
            execute_and_record(&runtime, self.engine.as_deref(), job).await;
        }
    }
}

impl JobRunner {
    pub fn new(runtime: Arc<Runtime>, engine: Option<Arc<MediaEngine>>) -> Self {
        Self { runtime, engine }
    }

    /// Run due jobs until none is left (or shutdown). Returns how many ran.
    pub async fn pass(&self, shutdown: &CancellationToken) -> anyhow::Result<usize> {
        let mut ran = 0;
        let slots = self.runtime.config.governor.adaptive.derived_slots.max(1);
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            // Wait for capacity before leasing, so that leased jobs are not
            // held hostage by a busy node.
            let adaptive = self.runtime.governor.adaptive();
            let Some(first) = adaptive.background(Priority::Derived, shutdown).await else {
                break;
            };
            let now = Utc::now();
            let jobs = self
                .runtime
                .metadata
                .claim_jobs(now, now + lease(&self.runtime), slots as u32)
                .await?;
            if jobs.is_empty() {
                break;
            }
            let mut permits = vec![first];
            let mut batch = Vec::new();
            for job in jobs {
                if permits.is_empty() {
                    // No slot for it: hand it back for the next pass.
                    self.runtime
                        .metadata
                        .finish_job(
                            job.id,
                            &JobOutcome::Retry {
                                error: "deferred: no capacity".into(),
                                at: Utc::now(),
                            },
                        )
                        .await?;
                    continue;
                }
                let permit = permits.pop();
                batch.push((job, permit));
                if let Some(next) = adaptive.try_background(Priority::Derived) {
                    permits.push(next);
                }
            }
            drop(permits);
            ran += batch.len();
            let engine = self.engine.as_deref();
            futures::future::join_all(batch.into_iter().map(|(job, permit)| async move {
                execute_and_record(&self.runtime, engine, job).await;
                drop(permit);
            }))
            .await;
        }
        Ok(ran)
    }
}

async fn execute_and_record(runtime: &Runtime, engine: Option<&MediaEngine>, job: JobRecord) {
    let span = storage_telemetry::background_span("intent job");
    execute_and_record_in(runtime, engine, job, &span)
        .instrument(span.clone())
        .await;
}

async fn execute_and_record_in(
    runtime: &Runtime,
    engine: Option<&MediaEngine>,
    job: JobRecord,
    span: &tracing::Span,
) {
    let started = std::time::Instant::now();
    let outcome = execute(runtime, engine, &job).await;
    let max_attempts = runtime.config.jobs.max_attempts.max(1);
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(Failure::Permanent(error)) => JobOutcome::Failed(error),
        Err(Failure::Transient(error)) if job.attempts >= max_attempts => {
            JobOutcome::Failed(format!("gave up after {} attempts: {error}", job.attempts))
        }
        Err(Failure::Transient(error)) => {
            let backoff = 30i64 * 2i64.saturating_pow(job.attempts.saturating_sub(1).min(7));
            JobOutcome::Retry {
                error,
                at: Utc::now() + chrono::Duration::seconds(backoff.min(3600)),
            }
        }
    };
    let label = match &outcome {
        JobOutcome::Done => "done",
        JobOutcome::Skipped(_) => "skipped",
        JobOutcome::Failed(_) => "failed",
        JobOutcome::Retry { .. } => "retry",
    };
    span.record("jafari.outcome", label);
    if matches!(outcome, JobOutcome::Failed(_)) {
        storage_telemetry::mark_error(span);
    }
    metrics::counter!("jafari_jobs_total", "outcome" => label).increment(1);
    metrics::histogram!("jafari_job_duration_seconds").record(started.elapsed().as_secs_f64());
    match &outcome {
        JobOutcome::Failed(error) | JobOutcome::Retry { error, .. } => {
            tracing::warn!(job = job.id, action = %job.job.action, key = %job.job.key, %error, outcome = label, "intent job did not complete");
        }
        _ => tracing::debug!(job = job.id, action = %job.job.action, outcome = label, "intent job"),
    }
    if let Err(err) = runtime.metadata.finish_job(job.id, &outcome).await {
        tracing::error!(job = job.id, error = %err, "cannot record job outcome");
    }
}

enum Failure {
    Permanent(String),
    Transient(String),
}

impl From<MediaError> for Failure {
    fn from(err: MediaError) -> Self {
        if err.is_permanent() {
            Self::Permanent(err.to_string())
        } else {
            Self::Transient(err.to_string())
        }
    }
}

impl From<storage_core::StorageError> for Failure {
    fn from(err: storage_core::StorageError) -> Self {
        Self::Transient(err.to_string())
    }
}

impl From<std::io::Error> for Failure {
    fn from(err: std::io::Error) -> Self {
        Self::Transient(err.to_string())
    }
}

/// A private working directory, removed on drop.
struct WorkDir(PathBuf);

impl WorkDir {
    fn create(runtime: &Runtime, job: &JobRecord) -> std::io::Result<Self> {
        let path = runtime.config.storage.data_dir.join("work").join(format!(
            "job-{}-{}",
            job.id,
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn original(
    runtime: &Runtime,
    version: &ObjectVersion,
    dir: &Path,
) -> Result<PathBuf, Failure> {
    let path = dir.join("original");
    runtime
        .core
        .download_version(version, &path, runtime.config.media.max_input_bytes)
        .await
        .map_err(|e| match e {
            storage_core::StorageError::EntityTooLarge { max } => {
                Failure::Permanent(format!("original exceeds media.max_input_bytes ({max})"))
            }
            other => other.into(),
        })?;
    Ok(path)
}

async fn execute(
    runtime: &Runtime,
    engine: Option<&MediaEngine>,
    job: &JobRecord,
) -> Result<JobOutcome, Failure> {
    let spec: JobSpec = serde_json::from_str(&job.job.spec)
        .map_err(|e| Failure::Permanent(format!("unreadable job spec: {e}")))?;
    let core = &runtime.core;
    if spec == JobSpec::Expire {
        return Ok(if core.expire_job(job).await? {
            JobOutcome::Done
        } else {
            JobOutcome::Skipped("overwritten or already deleted".into())
        });
    }
    let Some(engine) = engine else {
        return Err(Failure::Transient(
            "the media engine is disabled or its tools are missing".into(),
        ));
    };
    let Some(version) = core.job_version(job).await? else {
        return Ok(JobOutcome::Skipped("the version no longer exists".into()));
    };
    let dir = WorkDir::create(runtime, job)?;
    let input = original(runtime, &version, &dir.0).await?;
    let stored = |name: &str, rendition: Rendition| {
        let name = name.to_owned();
        async move {
            Ok::<_, Failure>(if core.store_variant(job, &name, &rendition).await? {
                JobOutcome::Done
            } else {
                JobOutcome::Skipped("the version no longer exists".into())
            })
        }
    };
    match spec {
        JobSpec::Media { placeholders } => {
            let info = engine.probe(&input, &dir.0).await?;
            let still = match info.kind {
                MediaKind::Image => Some(input.clone()),
                MediaKind::Video => Some(engine.video_poster(&input, &info, &dir.0).await?),
                MediaKind::Audio => None,
            };
            let hashes = match (&still, placeholders) {
                (Some(still), true) => Some(engine.placeholders(still, &dir.0).await?),
                _ => None,
            };
            Ok(if core.record_media(job, &info, hashes.as_ref()).await? {
                JobOutcome::Done
            } else {
                JobOutcome::Skipped("the version no longer exists".into())
            })
        }
        JobSpec::Poster => {
            let info = engine.probe(&input, &dir.0).await?;
            let poster = engine.video_poster(&input, &info, &dir.0).await?;
            let probed = engine.probe(&poster, &dir.0).await?;
            stored(
                "poster",
                Rendition {
                    path: poster,
                    content_type: "image/jpeg",
                    format: "jpeg",
                    width: probed.width,
                    height: probed.height,
                },
            )
            .await
        }
        JobSpec::Image { profile } => {
            // Stills render from the original, videos from their poster.
            let media = runtime.metadata.object_media(version.seq).await?;
            let source = match media.as_ref().map(|m| m.kind.as_str()) {
                Some("video") => {
                    let info = engine.probe(&input, &dir.0).await?;
                    engine.video_poster(&input, &info, &dir.0).await?
                }
                Some(_) => input,
                None => return Err(Failure::Transient("not probed yet".into())),
            };
            let rendition = engine.image_variant(&source, &profile, &dir.0).await?;
            stored(&profile.name, rendition).await
        }
        JobSpec::Video { profile } => {
            let rendition = engine.video_variant(&input, &profile, &dir.0).await?;
            stored(&profile.name, rendition).await
        }
        JobSpec::Expire => unreachable!("handled above"),
    }
}

/// Build the media engine from the configuration (`None` when disabled or
/// the tools are missing).
pub async fn media_engine(config: &crate::config::MediaConfig) -> Option<Arc<MediaEngine>> {
    if !config.enabled {
        return None;
    }
    let tools = storage_media::Tools::discover(
        config.vips_dir.as_deref(),
        config.ffmpeg_dir.as_deref(),
        config.isolate_network,
        config.allow_unsandboxed,
    )
    .await;
    if !tools.images() && !tools.video() {
        tracing::warn!(
            "media engine unavailable: install libvips-tools, ffmpeg and util-linux (prlimit); intent media jobs will wait"
        );
        return None;
    }
    tracing::info!(
        images = tools.images(),
        video = tools.video(),
        network_isolation = tools.network_isolation,
        "media engine ready"
    );
    Some(Arc::new(MediaEngine::new(
        tools,
        storage_media::SandboxLimits {
            memory_bytes: config.memory_limit_mb.saturating_mul(1024 * 1024),
            cpu_secs: config.cpu_limit_secs.max(1),
            wall: Duration::from_secs(config.timeout_secs.max(1)),
            max_output_bytes: config.max_input_bytes.max(64 << 20),
            threads: config.threads.max(1),
        },
        config.max_pixels,
        Duration::from_secs(config.max_video_secs),
    )))
}

/// Remove leftover working directories (start-up; nothing runs yet).
pub fn clean_work_dir(data_dir: &Path) {
    let work = data_dir.join("work");
    if work.exists() {
        let _ = std::fs::remove_dir_all(&work);
    }
}

/// Prune old finished jobs.
pub async fn prune(meta: &dyn MetadataStore, retention_hours: u64) -> anyhow::Result<u64> {
    let cutoff = Utc::now() - chrono::Duration::hours(retention_hours as i64);
    Ok(meta.prune_jobs(cutoff).await?)
}
