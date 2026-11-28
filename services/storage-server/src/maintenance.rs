//! Background maintenance: garbage collection, multipart expiry, outbox
//! delivery, lifecycle rules, integrity scrubbing and metrics gauges.
//!
//! All loops work in small batches and stop promptly on shutdown. They run
//! in-process for standalone mode; the same functions back the separate
//! `maintenance-worker` planned for distributed mode.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use storage_core::audit::{Actor, AuditEvent, actions};
use storage_core::bucket::lifecycle::LifecycleReport;
use storage_core::events::{EventSubscriber, LoggingSubscriber};
use storage_core::governor::Priority;
use storage_core::integrity::{ScrubOptions, ScrubReport};
use storage_core::ports::{BlobStore, MetadataStore};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::Instrument as _;

use crate::runtime::Runtime;

const GC_BATCH: u32 = 500;
const GC_MAX_BATCHES_PER_PASS: usize = 20;

#[derive(Debug, Default, Clone, Copy)]
pub struct GcReport {
    pub blobs_deleted: u64,
    pub bytes_reclaimed: u64,
    pub stale_pending_removed: u64,
    pub uploads_expired: u64,
}

/// One garbage-collection pass.
pub async fn gc_pass(runtime: &Runtime) -> anyhow::Result<GcReport> {
    let mut report = GcReport::default();
    let maintenance = &runtime.config.maintenance;
    let meta = &runtime.metadata;
    // Through placement: copies on other nodes and backends go too.
    let blobs = &runtime.placement;

    // 1. Unreferenced blobs past the grace period. Claiming flips them to
    //    `deleting` atomically, so a concurrent copy can never resurrect a
    //    blob whose file is about to disappear.
    let idle_since =
        Utc::now() - chrono::Duration::seconds(maintenance.gc_grace_period_secs as i64);
    for _ in 0..GC_MAX_BATCHES_PER_PASS {
        let claimed = meta.claim_garbage_blobs(idle_since, GC_BATCH).await?;
        if claimed.is_empty() {
            break;
        }
        let mut purged = Vec::with_capacity(claimed.len());
        for blob in claimed {
            match blobs.delete(&blob.id).await {
                Ok(()) => {
                    report.blobs_deleted += 1;
                    report.bytes_reclaimed += blob.size;
                    purged.push(blob.id);
                }
                // Stays in `deleting`; retried by the next pass / recovery.
                Err(err) => {
                    tracing::warn!(blob_id = %blob.id, error = %err, "failed to delete blob")
                }
            }
        }
        meta.purge_blobs(&purged).await?;
    }

    // 2. Pending blobs whose writer vanished without cleaning up.
    let stale =
        Utc::now() - chrono::Duration::seconds(maintenance.pending_blob_timeout_secs as i64);
    for blob in meta.list_pending_blobs(stale, GC_BATCH).await? {
        blobs.delete(&blob.id).await?;
        meta.delete_pending_blob(&blob.id).await?;
        report.stale_pending_removed += 1;
    }

    // 3. Abandoned multipart uploads (S3 "incomplete multipart cleanup").
    let expiry = Utc::now() - chrono::Duration::hours(maintenance.multipart_expiry_hours as i64);
    for upload_id in meta.list_stale_uploads(expiry, 100).await? {
        if meta.abort_upload(&upload_id).await? {
            report.uploads_expired += 1;
        }
    }

    if report.blobs_deleted + report.stale_pending_removed + report.uploads_expired > 0 {
        tracing::info!(?report, "garbage collection pass");
    }
    metrics::counter!("jafari_gc_blobs_deleted_total").increment(report.blobs_deleted);
    metrics::counter!("jafari_gc_bytes_reclaimed_total").increment(report.bytes_reclaimed);
    Ok(report)
}

/// Apply the lifecycle rules of every bucket. Each bucket that changed gets
/// one audit entry with the counts.
pub async fn lifecycle_pass(runtime: &Runtime) -> anyhow::Result<Vec<LifecycleReport>> {
    let max = runtime
        .config
        .maintenance
        .lifecycle_max_actions_per_pass
        .max(1);
    let now = Utc::now();
    let mut reports = Vec::new();
    let never = tokio_util::sync::CancellationToken::new();
    for bucket in runtime.metadata.list_buckets(None).await? {
        // Maintenance work waits while the node is under pressure.
        let Some(_slot) = runtime
            .governor
            .adaptive()
            .background(Priority::Maintenance, &never)
            .await
        else {
            break;
        };
        let report = match runtime.core.run_lifecycle(&bucket, now, false, max).await {
            Ok(report) => report,
            Err(err) => {
                tracing::error!(bucket = %bucket.name, error = %err, "lifecycle pass failed");
                continue;
            }
        };
        let changed = report.changes();
        if changed > 0 {
            metrics::counter!("jafari_lifecycle_actions_total").increment(changed);
            metrics::counter!("jafari_lifecycle_transitions_total")
                .increment(report.transitioned + report.noncurrent_transitioned);
            runtime
                .audit
                .record(
                    AuditEvent::success(Actor::system(), actions::LIFECYCLE_RUN, &bucket.name)
                        .tenant(&bucket.tenant_id)
                        .detail(serde_json::to_value(&report).unwrap_or_default()),
                )
                .await;
        }
        reports.push(report);
    }
    Ok(reports)
}

/// Move the data of objects in backend-tiered storage classes (lifecycle
/// transitions, writes in such a class) to their backend.
pub async fn tiering_pass(
    runtime: &Runtime,
) -> anyhow::Result<storage_cluster::tiering::TierReport> {
    let portable = &runtime.config.portable;
    let report = storage_cluster::tiering::tier_pass(
        &runtime.placement,
        runtime.core.storage_classes(),
        storage_cluster::tiering::TierOptions {
            max_moves: portable.tiering_batch.max(1),
            max_bytes: portable.tiering_bytes_per_pass.max(1),
        },
        Utc::now(),
    )
    .await?;
    if report.moved + report.retried > 0 {
        tracing::info!(?report, "tiering pass");
    }
    Ok(report)
}

/// Finish running restores of archived objects (S3 RestoreObject) and
/// clean up expired ones.
pub async fn restore_pass(
    runtime: &Runtime,
) -> anyhow::Result<storage_cluster::restore::RestoreReport> {
    let restore = &runtime.config.restore;
    Ok(storage_cluster::restore::restore_pass(
        &runtime.placement,
        runtime.core.storage_classes(),
        storage_cluster::restore::RestoreOptions {
            max_restores: restore.batch.max(1),
            max_bytes: restore.bytes_per_pass.max(1),
        },
        Utc::now(),
    )
    .await?)
}

/// Deliver pending outbox events to subscribers (at-least-once).
pub async fn outbox_pass(
    meta: &dyn MetadataStore,
    subscribers: &[Arc<dyn EventSubscriber>],
) -> anyhow::Result<usize> {
    let events = meta.fetch_outbox(100).await?;
    let mut done = Vec::with_capacity(events.len());
    for event in &events {
        let mut failure = None;
        for subscriber in subscribers {
            if let Err(err) = subscriber.handle(event).await {
                failure = Some(format!("{}: {err}", subscriber.name()));
                break;
            }
        }
        match failure {
            None => done.push(event.id),
            Some(error) => {
                tracing::warn!(event_id = event.id, %error, "event delivery failed; will retry");
                meta.fail_outbox(event.id, &error).await?;
            }
        }
    }
    meta.complete_outbox(&done).await?;
    metrics::counter!("jafari_events_delivered_total").increment(done.len() as u64);
    Ok(done.len())
}

/// Scrubber options from the configuration (background pass).
pub fn scrub_options(runtime: &Runtime) -> ScrubOptions {
    let maintenance = &runtime.config.maintenance;
    ScrubOptions {
        max_age: Duration::from_secs(maintenance.scrub_interval_hours.saturating_mul(3600)),
        bytes_per_sec: maintenance.scrub_bytes_per_sec,
        yield_load: maintenance.scrub_yield_load,
        quarantine: maintenance.scrub_quarantine,
        record: true,
        max_blobs: None,
    }
}

/// One background scrub pass over the blobs that are due.
pub async fn scrub_pass(
    runtime: &Runtime,
    shutdown: &CancellationToken,
) -> anyhow::Result<ScrubReport> {
    let report = runtime
        .core
        .scrub(
            &scrub_options(runtime),
            Some(&runtime.governor),
            Some(&runtime.audit),
            shutdown,
            |_, _| {},
        )
        .await?;
    Ok(report)
}

/// Loops that wake every few seconds, mostly to find nothing to do.
const POLLING_LOOPS: &[&str] = &[
    "jobs",
    "outbox",
    "audit",
    "governor",
    "heartbeat",
    "gauges",
    "sts",
];

async fn every(
    period: Duration,
    shutdown: CancellationToken,
    name: &'static str,
    mut task: impl AsyncFnMut() -> anyhow::Result<()>,
) {
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Frequent polling loops get no span of their own (the work they find
    // does, e.g. each intent job); the others get one span per run.
    let traced = !POLLING_LOOPS.contains(&name);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            () = shutdown.cancelled() => return,
        }
        let span = if traced {
            storage_telemetry::background_span(name)
        } else {
            tracing::Span::none()
        };
        if let Err(err) = task().instrument(span.clone()).await {
            storage_telemetry::mark_error(&span);
            tracing::error!(task = name, error = %err, "background task failed");
        }
    }
}

/// Delete STS sessions that expired before `now`: at most
/// [`STS_SWEEP_BATCHES`] batches per pass.
pub async fn sts_sweep(
    metadata: &dyn MetadataStore,
    now: chrono::DateTime<Utc>,
) -> anyhow::Result<u64> {
    let mut removed = 0;
    for _ in 0..STS_SWEEP_BATCHES {
        let batch = metadata
            .delete_expired_sts_sessions(now, STS_SWEEP_BATCH)
            .await?;
        removed += batch;
        if batch < u64::from(STS_SWEEP_BATCH) {
            break;
        }
    }
    Ok(removed)
}

const STS_SWEEP_BATCH: u32 = 1000;
const STS_SWEEP_BATCHES: u32 = 20;

/// Spawn all background loops on `tracker`.
pub fn spawn(
    runtime: Arc<Runtime>,
    tracker: &TaskTracker,
    shutdown: CancellationToken,
    runner: Arc<crate::jobs::JobRunner>,
) {
    let maintenance = runtime.config.maintenance.clone();

    // Intent jobs (media renditions, expiry), plus hourly pruning of
    // finished ones.
    let rt = runtime.clone();
    let stop = shutdown.clone();
    let mut last_prune: Option<std::time::Instant> = None;
    tracker.spawn(every(
        Duration::from_millis(runtime.config.jobs.poll_interval_ms.max(50)),
        shutdown.clone(),
        "jobs",
        async move || {
            runner.pass(&stop).await?;
            if last_prune.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
                last_prune = Some(std::time::Instant::now());
                crate::jobs::prune(rt.metadata.as_ref(), rt.config.jobs.retention_hours).await?;
            }
            Ok(())
        },
    ));

    let rt = runtime.clone();
    tracker.spawn(every(
        Duration::from_secs(maintenance.gc_interval_secs.max(1)),
        shutdown.clone(),
        "gc",
        async move || gc_pass(&rt).await.map(|_| ()),
    ));

    let rt = runtime.clone();
    let subscribers: Vec<Arc<dyn EventSubscriber>> = vec![
        Arc::new(LoggingSubscriber),
        Arc::new(storage_core::intent::IntentScheduler {
            core: runtime.core.clone(),
        }),
        Arc::new(storage_core::search::SearchIndexer {
            core: runtime.core.clone(),
        }),
    ];
    let retention = maintenance.outbox_retention_hours;
    let mut last_prune = std::time::Instant::now();
    tracker.spawn(every(
        Duration::from_millis(maintenance.outbox_poll_interval_ms.max(10)),
        shutdown.clone(),
        "outbox",
        async move || {
            outbox_pass(rt.metadata.as_ref(), &subscribers).await?;
            if last_prune.elapsed() > Duration::from_secs(3600) {
                last_prune = std::time::Instant::now();
                let cutoff = Utc::now() - chrono::Duration::hours(retention as i64);
                rt.metadata.prune_outbox(cutoff).await?;
            }
            Ok(())
        },
    ));

    // Failures are counted in memory and written in batches; old entries
    // are pruned once an hour.
    let rt = runtime.clone();
    let retention_days = maintenance.audit_retention_days;
    let mut last_prune: Option<std::time::Instant> = None;
    tracker.spawn(every(
        Duration::from_secs(10),
        shutdown.clone(),
        "audit",
        async move || {
            rt.audit.flush().await?;
            if retention_days > 0
                && last_prune.is_none_or(|t| t.elapsed() > Duration::from_secs(3600))
            {
                last_prune = Some(std::time::Instant::now());
                let cutoff = Utc::now() - chrono::Duration::days(retention_days as i64);
                let removed = rt.audit.prune(cutoff).await?;
                if removed > 0 {
                    tracing::info!(removed, "pruned old audit entries");
                }
            }
            Ok(())
        },
    ));

    // Expired STS sessions (temporary credentials), in bounded batches.
    let rt = runtime.clone();
    tracker.spawn(every(
        Duration::from_secs(300),
        shutdown.clone(),
        "sts",
        async move || {
            let removed = sts_sweep(rt.metadata.as_ref(), Utc::now()).await?;
            if removed > 0 {
                tracing::info!(removed, "removed expired STS sessions");
            }
            Ok(())
        },
    ));

    if maintenance.lifecycle_interval_secs > 0 {
        let rt = runtime.clone();
        tracker.spawn(every(
            Duration::from_secs(maintenance.lifecycle_interval_secs),
            shutdown.clone(),
            "lifecycle",
            async move || lifecycle_pass(&rt).await.map(|_| ()),
        ));
    }

    // Encryption: re-wrap data keys of older KEK versions.
    if let Some(keys) = runtime.keys.clone() {
        let rt = runtime.clone();
        let stop = shutdown.clone();
        let batch = runtime.config.encryption.rewrap_batch.max(1);
        tracker.spawn(every(
            Duration::from_secs(runtime.config.encryption.rewrap_interval_secs.max(60)),
            shutdown.clone(),
            "rewrap",
            async move || {
                let Some(_slot) = rt
                    .governor
                    .adaptive()
                    .background(Priority::Maintenance, &stop)
                    .await
                else {
                    return Ok(());
                };
                rt.core.rewrap_keys(keys.as_ref(), batch).await?;
                Ok(())
            },
        ));
    }

    // Reconciliation: reference counts and duplicate blobs (hourly).
    let rt = runtime.clone();
    let stop = shutdown.clone();
    tracker.spawn(every(
        Duration::from_secs(3600),
        shutdown.clone(),
        "reconcile",
        async move || {
            let Some(_slot) = rt
                .governor
                .adaptive()
                .background(Priority::Maintenance, &stop)
                .await
            else {
                return Ok(());
            };
            rt.core.reconcile(1_000_000).await?;
            Ok(())
        },
    ));

    // Object graph: drop edges whose source object is gone (hourly).
    let rt = runtime.clone();
    let stop = shutdown.clone();
    tracker.spawn(every(
        Duration::from_secs(3600),
        shutdown.clone(),
        "graph",
        async move || {
            let Some(_slot) = rt
                .governor
                .adaptive()
                .background(Priority::Maintenance, &stop)
                .await
            else {
                return Ok(());
            };
            let pruned = rt.core.prune_relations(100_000).await?;
            if pruned > 0 {
                tracing::info!(pruned, "pruned relations of deleted objects");
            }
            Ok(())
        },
    ));

    // Adaptive governor: sample resources and update the operating mode.
    if runtime.config.governor.adaptive.enabled {
        let rt = runtime.clone();
        let mut sampler = crate::sampler::Sampler::new();
        tracing::info!(source = sampler.source(), "adaptive governor sampling");
        tracker.spawn(every(
            Duration::from_millis(runtime.config.governor.adaptive.sample_interval_ms.max(100)),
            shutdown.clone(),
            "governor",
            async move || {
                let signals = sampler.sample(&rt).await;
                rt.governor.adaptive().observe(signals);
                Ok(())
            },
        ));
    }

    // The scrubber wakes every few minutes and verifies whatever is due;
    // pacing and load-yielding happen inside the pass.
    // In a cluster every node verifies its own copies instead (and heals
    // them from other copies).
    if maintenance.scrub_interval_hours > 0 && !runtime.config.cluster.enabled {
        let rt = runtime.clone();
        let stop = shutdown.clone();
        tracker.spawn(every(
            Duration::from_secs(300),
            shutdown.clone(),
            "scrub",
            async move || scrub_pass(&rt, &stop).await.map(|_| ()),
        ));
    }

    spawn_placement(runtime.clone(), tracker, shutdown.clone());

    // Store statistics come from incremental counters; the remaining
    // aggregates (pending, garbage, uploads, outbox) are index-bounded.
    let rt = runtime;
    tracker.spawn(every(
        Duration::from_secs(60),
        shutdown,
        "gauges",
        async move || {
            if let Some(handle) = storage_api::metrics_handle() {
                handle.run_upkeep();
            }
            let stats = rt.metadata.stats().await?;
            metrics::gauge!("jafari_buckets").set(stats.buckets as f64);
            metrics::gauge!("jafari_object_versions").set(stats.object_versions as f64);
            metrics::gauge!("jafari_blobs").set(stats.blobs as f64);
            metrics::gauge!("jafari_blob_bytes").set(stats.blob_bytes as f64);
            metrics::gauge!("jafari_stored_bytes").set(stats.stored_bytes as f64);
            metrics::gauge!("jafari_garbage_blobs").set(stats.garbage_blobs as f64);
            metrics::gauge!("jafari_multipart_uploads").set(stats.multipart_uploads as f64);
            metrics::gauge!("jafari_outbox_backlog").set(stats.outbox_backlog as f64);
            for entry in rt.metadata.list_usage().await? {
                if let Some(name) = entry.name {
                    metrics::gauge!("jafari_bucket_objects", "bucket" => name.clone())
                        .set(entry.usage.objects as f64);
                    metrics::gauge!("jafari_bucket_bytes", "bucket" => name)
                        .set(entry.usage.bytes as f64);
                }
            }
            let health = rt.metadata.blob_health_summary().await?;
            for (state, count) in [
                ("unverified", health.unverified),
                ("healthy", health.healthy),
                ("corrupted", health.corrupted),
                ("missing", health.missing),
            ] {
                metrics::gauge!("jafari_blobs_by_health", "health" => state).set(count as f64);
            }
            if let Ok(capacity) = rt.blobs.capacity().await {
                metrics::gauge!("jafari_storage_available_bytes")
                    .set(capacity.available_bytes as f64);
                metrics::gauge!("jafari_storage_total_bytes").set(capacity.total_bytes as f64);
            }
            Ok(())
        },
    ));
}

/// Stage 5 loops: heartbeat, replication and rebalancing, verification and
/// self-healing of local copies, orphan sweeps, migrations, search index.
fn spawn_placement(runtime: Arc<Runtime>, tracker: &TaskTracker, shutdown: CancellationToken) {
    use storage_cluster::{migrate, residency::ResidencyIndex, workers};
    let cluster = runtime.config.cluster.clone();
    let node = cluster.node_id.clone();

    let rt = runtime.clone();
    let started = Utc::now();
    tracker.spawn(every(
        Duration::from_secs(cluster.heartbeat_secs.max(1)),
        shutdown.clone(),
        "heartbeat",
        async move || Ok(workers::heartbeat(&rt.placement, crate::VERSION, started).await?),
    ));

    if cluster.enabled {
        let rt = runtime.clone();
        let stop = shutdown.clone();
        let mut cursor: Option<storage_core::types::BlobId> = None;
        let mut ec_cursor: Option<storage_core::types::BlobId> = None;
        tracker.spawn(every(
            Duration::from_secs(cluster.replication_interval_secs.max(1)),
            shutdown.clone(),
            "replication",
            async move || {
                let Some(_slot) = rt
                    .governor
                    .adaptive()
                    .background(Priority::Maintenance, &stop)
                    .await
                else {
                    return Ok(());
                };
                let residency = ResidencyIndex::load(rt.core.metadata()).await?;
                let c = &rt.config.cluster;
                let mut budget = c.replication_bytes_per_pass;
                // One full sweep per pass at most, resuming where the last
                // pass stopped when the byte budget ran out.
                loop {
                    let report = workers::replication_pass(
                        &rt.placement,
                        &residency,
                        cursor.as_ref(),
                        c.replication_batch.max(1),
                        budget,
                    )
                    .await?;
                    budget = budget.saturating_sub(report.copied_bytes);
                    cursor = report.next.clone();
                    if report.copied + report.trimmed > 0 || report.under_replicated > 0 {
                        tracing::info!(?report, "replication pass");
                    }
                    metrics::gauge!("jafari_under_replicated_blobs")
                        .set(report.under_replicated as f64);
                    if cursor.is_none() || budget == 0 || stop.is_cancelled() {
                        break;
                    }
                }
                // Erasure-coded blobs: rebuild lost shards, move shards
                // off draining nodes, trim stale records (same budget).
                loop {
                    if budget == 0 || stop.is_cancelled() {
                        break;
                    }
                    let report = workers::erasure_pass(
                        &rt.placement,
                        &residency,
                        ec_cursor.as_ref(),
                        c.replication_batch.max(1),
                        budget,
                    )
                    .await?;
                    budget = budget.saturating_sub(report.bytes);
                    ec_cursor = report.next.clone();
                    if report.rebuilt + report.moved + report.trimmed > 0
                        || report.degraded + report.unavailable > 0
                    {
                        tracing::info!(?report, "erasure repair pass");
                    }
                    metrics::gauge!("jafari_erasure_degraded_blobs").set(report.degraded as f64);
                    if ec_cursor.is_none() {
                        break;
                    }
                }
                Ok(())
            },
        ));

        // Transcoding: existing blobs follow durability policy changes.
        // Every node sweeps every blob (the counts feed the status) and
        // works on the blobs it coordinates.
        runtime.placement.transcoding().configure(
            cluster.transcode_interval_secs > 0,
            cluster.transcode_paused,
        );
        if cluster.transcode_interval_secs > 0 {
            let rt = runtime.clone();
            let stop = shutdown.clone();
            let mut cursor: Option<storage_core::types::BlobId> = None;
            tracker.spawn(every(
                Duration::from_secs(cluster.transcode_interval_secs),
                shutdown.clone(),
                "transcode",
                async move || {
                    let Some(_slot) = rt
                        .governor
                        .adaptive()
                        .background(Priority::Maintenance, &stop)
                        .await
                    else {
                        return Ok(());
                    };
                    let residency = ResidencyIndex::load(rt.core.metadata()).await?;
                    let c = &rt.config.cluster;
                    let mut options = storage_cluster::transcode::TranscodeOptions {
                        limit: c.transcode_batch.max(1),
                        max_bytes: c.transcode_bytes_per_pass,
                        paused: c.transcode_paused,
                        stop_before_switch: false,
                    };
                    // One full sweep per pass at most; a spent byte budget
                    // only stops the work, the counting goes on.
                    loop {
                        let report = storage_cluster::transcode::transcode_pass(
                            &rt.placement,
                            &residency,
                            cursor.as_ref(),
                            &options,
                        )
                        .await?;
                        options.max_bytes = options.max_bytes.saturating_sub(report.bytes);
                        cursor = report.next.clone();
                        if report.to_shards + report.to_copies + report.errors + report.blocked > 0
                        {
                            tracing::info!(?report, "transcoding pass");
                        }
                        if cursor.is_none() || stop.is_cancelled() {
                            break;
                        }
                    }
                    Ok(())
                },
            ));
        }

        let rt = runtime.clone();
        let stop = shutdown.clone();
        tracker.spawn(every(
            Duration::from_secs(cluster.verify_interval_secs.max(10)),
            shutdown.clone(),
            "verify",
            async move || {
                let Some(_slot) = rt
                    .governor
                    .adaptive()
                    .background(Priority::Maintenance, &stop)
                    .await
                else {
                    return Ok(());
                };
                let c = &rt.config.cluster;
                let report = workers::verify_pass(
                    &rt.placement,
                    Duration::from_secs(c.verify_max_age_hours * 3600),
                    c.verify_batch.max(1),
                )
                .await?;
                if report.healed + report.damaged > 0 {
                    tracing::warn!(?report, "verified local copies");
                }
                let report = workers::verify_shards_pass(
                    &rt.placement,
                    Duration::from_secs(c.verify_max_age_hours * 3600),
                    c.verify_batch.max(1),
                )
                .await?;
                if report.healed + report.damaged > 0 {
                    tracing::warn!(?report, "verified local shards");
                }
                Ok(())
            },
        ));
    }

    if cluster.orphan_sweep_hours > 0 {
        let rt = runtime.clone();
        let grace = Duration::from_secs(cluster.orphan_grace_secs);
        tracker.spawn(every(
            Duration::from_secs(cluster.orphan_sweep_hours * 3600),
            shutdown.clone(),
            "orphans",
            async move || {
                let report = workers::local_orphan_pass(&rt.placement, grace).await?;
                if report.removed + report.adopted > 0 {
                    tracing::info!(?report, "local orphan sweep");
                }
                Ok(())
            },
        ));
    }

    let portable = runtime.config.portable.clone();
    if portable.backend_sweep_hours > 0 {
        let rt = runtime.clone();
        let holder = node.clone();
        let period = Duration::from_secs(portable.backend_sweep_hours * 3600);
        let mut previous = std::collections::HashMap::new();
        tracker.spawn(every(
            period,
            shutdown.clone(),
            "backend-orphans",
            async move || {
                if !rt
                    .metadata
                    .try_lease("backend-sweep", &holder, period * 2)
                    .await?
                {
                    return Ok(());
                }
                let report = workers::backend_orphan_pass(&rt.placement, &mut previous).await?;
                if report.removed > 0 {
                    tracing::info!(?report, "backend orphan sweep");
                }
                Ok(())
            },
        ));
    }

    let rt = runtime.clone();
    let holder = node.clone();
    let period = Duration::from_secs(portable.migration_interval_secs.max(1));
    let budget = Duration::from_secs(portable.migration_budget_secs.max(1));
    tracker.spawn(every(
        period,
        shutdown.clone(),
        "migrations",
        async move || {
            if !rt
                .metadata
                .try_lease("migrations", &holder, budget + period * 3)
                .await?
            {
                return Ok(());
            }
            let report = migrate::migration_pass(&rt.placement, budget).await?;
            if !report.finished.is_empty() {
                tracing::info!(finished = ?report.finished, "migrations finished");
            }
            Ok(())
        },
    ));

    // Storage-class tiers: one node at a time, as maintenance work.
    if portable.tiering_interval_secs > 0 {
        let rt = runtime.clone();
        let holder = node.clone();
        let stop = shutdown.clone();
        let period = Duration::from_secs(portable.tiering_interval_secs);
        tracker.spawn(every(
            period,
            shutdown.clone(),
            "tiering",
            async move || {
                if !rt
                    .metadata
                    .try_lease("tiering", &holder, period * 5)
                    .await?
                {
                    return Ok(());
                }
                let Some(_slot) = rt
                    .governor
                    .adaptive()
                    .background(Priority::Maintenance, &stop)
                    .await
                else {
                    return Ok(());
                };
                tiering_pass(&rt).await.map(|_| ())
            },
        ));
    }

    // Restores of archived objects: one node at a time. Restores are
    // client-facing (someone waits for them), so they do not wait for the
    // maintenance slot; the pass is bounded by `restore.bytes_per_pass`.
    let restore = &runtime.config.restore;
    if restore.interval_secs > 0 {
        let rt = runtime.clone();
        let holder = node.clone();
        let period = Duration::from_secs(restore.interval_secs);
        tracker.spawn(every(
            period,
            shutdown.clone(),
            "restore",
            async move || {
                if !rt
                    .metadata
                    .try_lease("restore", &holder, period * 5)
                    .await?
                {
                    return Ok(());
                }
                restore_pass(&rt).await.map(|_| ())
            },
        ));
    }

    // Vector graphs are not persisted: build them from the stored vectors
    // (queries use exact search until a tenant's graph is ready).
    if let Some(settings) = runtime.core.search_settings()
        && let (Some(ann), Some(embedder)) = (settings.ann.clone(), settings.embedder.clone())
    {
        let shutdown = shutdown.clone();
        tracker.spawn(async move {
            let model = embedder.model();
            tokio::select! {
                result = ann.warm(&model) => match result {
                    Ok(built) if built > 0 => tracing::info!(built, "vector indexes ready"),
                    Ok(_) => {}
                    Err(err) => tracing::warn!(error = %err, "cannot build vector indexes"),
                },
                () = shutdown.cancelled() => {}
            }
        });
    }

    if runtime.config.search.enabled && runtime.config.search.reindex_on_start {
        let rt = runtime;
        tracker.spawn(async move {
            tokio::select! {
                result = rt.core.reindex() => match result {
                    Ok(report) if report.indexed > 0 => tracing::info!(?report, "search index updated"),
                    Ok(_) => {}
                    Err(err) => tracing::warn!(error = %err, "search reindex failed"),
                },
                () = shutdown.cancelled() => {}
            }
        });
    }
}
