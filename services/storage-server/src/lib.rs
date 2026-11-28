//! # Jafari Storage server
//!
//! Wires configuration, storage adapters, protocol front-ends and background
//! maintenance into a running node (standalone mode).

pub mod accounts;
pub mod config;
pub mod embedder;
pub mod jobs;
pub mod maintenance;
pub mod runtime;
pub mod sampler;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use storage_api::{AdminState, NodeInfo, ServeOptions};
use storage_auth::throttle::{AuthFailureThrottle, FailureThrottleConfig, KeyRateLimiter};
use storage_s3::{RequestLimits, S3Config, S3State};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub use config::Config;
pub use runtime::Runtime;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A running node.
pub struct ServerHandle {
    pub data_addr: SocketAddr,
    pub admin_addr: Option<SocketAddr>,
    /// Internal (cluster) API listener.
    pub cluster_addr: Option<SocketAddr>,
    pub runtime: Arc<Runtime>,
    shutdown: CancellationToken,
    tracker: TaskTracker,
}

impl ServerHandle {
    /// Request a graceful shutdown (stop accepting, drain, stop background work).
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Wait until every listener and background task has stopped.
    pub async fn wait(self) {
        self.tracker.close();
        self.tracker.wait().await;
        self.runtime.close().await;
        tracing::info!("Jafari Storage stopped");
    }
}

/// Open the node, run crash recovery, bind listeners and start serving.
pub async fn start(config: Config) -> anyhow::Result<ServerHandle> {
    storage_api::install_metrics();
    let runtime = Arc::new(Runtime::open(config, true).await?);
    let config = &runtime.config;

    let report = runtime
        .recover()
        .await
        .context("start-up recovery failed")?;
    tracing::info!(
        staging_files_removed = report.staging_files_removed,
        pending_blobs_rolled_back = report.pending_blobs_rolled_back,
        interrupted_deletions_completed = report.interrupted_deletions_completed,
        "start-up recovery complete"
    );
    runtime.bootstrap_root_key().await?;
    accounts::bootstrap_admin_user(&runtime).await?;
    // The dummy hash that unknown usernames are checked against.
    tokio::spawn(storage_auth::passwords::warm_up());
    // Register before serving, so placement sees this node from the start.
    storage_cluster::workers::heartbeat(&runtime.placement, VERSION, chrono::Utc::now())
        .await
        .context("cannot register the node")?;
    if runtime.metadata.list_access_keys().await?.is_empty() {
        tracing::warn!(
            "no access keys exist yet; create one with `jafari-storage keys create --role owner`"
        );
    }

    let node = Arc::new(NodeInfo {
        version: VERSION,
        mode: if config.cluster.enabled {
            "cluster"
        } else {
            "standalone"
        },
        region: config.server.region.clone(),
        started_at: chrono::Utc::now(),
    });
    let limits = Arc::new(RequestLimits {
        per_key: KeyRateLimiter::new(
            config.limits.per_key_requests_per_second,
            config.limits.per_key_burst,
        ),
        auth_failures: AuthFailureThrottle::new(FailureThrottleConfig {
            threshold: config.limits.auth_failure_threshold,
            window: Duration::from_secs(config.limits.auth_failure_window_secs),
            block: Duration::from_secs(config.limits.auth_failure_block_secs),
        }),
    });
    let s3 = Arc::new(S3State {
        core: runtime.core.clone(),
        credentials: runtime.credentials.clone(),
        governor: runtime.governor.clone(),
        audit: runtime.audit.clone(),
        limits: limits.clone(),
        policies: storage_s3::PolicyCache::default(),
        config: S3Config {
            region: config.server.region.clone(),
            max_clock_skew: chrono::Duration::seconds(config.security.max_clock_skew_secs),
            trust_forwarded_for: config.server.trust_forwarded_for,
            instant_render_ms: config.jobs.instant_timeout_ms,
            virtual_host_domains: config
                .server
                .virtual_host_domains
                .iter()
                .filter_map(|d| storage_s3::normalize_virtual_host_domain(d))
                .collect(),
            ..S3Config::default()
        },
        sts: config.sts.service(&runtime.tenant, &runtime.user)?,
    });

    let shutdown = CancellationToken::new();
    let tracker = TaskTracker::new();
    // Request spans when tracing export is on. The admin and cluster
    // listeners always continue incoming traces; S3/JTP clients only with
    // `telemetry.trust_client_context`.
    let request_tracing = |trust_remote_parent| {
        config
            .telemetry
            .enabled
            .then_some(storage_api::RequestTracing {
                trust_remote_parent,
            })
    };
    let serve_options = |name| ServeOptions {
        name,
        max_connections: config.server.max_connections,
        header_read_timeout: Duration::from_secs(config.server.header_read_timeout_secs),
        shutdown_grace: Duration::from_secs(config.server.shutdown_grace_secs),
        tracing: request_tracing(true),
    };

    // Certificates are loaded before binding, so a broken TLS setup fails
    // the start instead of every handshake.
    let tls_for = |settings: Option<storage_api::TlsSettings>, name: &str| {
        settings
            .map(|settings| {
                let terminator = storage_api::TlsTerminator::new(settings)
                    .with_context(|| format!("cannot set up TLS for the {name} listener"))?;
                tracker.spawn(terminator.clone().watch(shutdown.clone()));
                anyhow::Ok(terminator.acceptor().clone())
            })
            .transpose()
    };
    let data_tls = tls_for(config.server.tls.settings()?, "data")?;
    let admin_tls = tls_for(config.admin.tls.settings()?, "admin")?;

    let data_listener = TcpListener::bind(&config.server.listen)
        .await
        .with_context(|| format!("cannot bind data listener on {}", config.server.listen))?;
    let data_addr = data_listener.local_addr()?;
    tracker.spawn(storage_api::serve(
        data_listener,
        storage_api::data_router(s3, node.clone()),
        ServeOptions {
            tracing: request_tracing(config.telemetry.trust_client_context),
            ..serve_options("data")
        },
        data_tls.clone(),
        shutdown.clone(),
    ));

    let admin_addr = if config.admin.enabled {
        let listener = TcpListener::bind(&config.admin.listen)
            .await
            .with_context(|| format!("cannot bind admin listener on {}", config.admin.listen))?;
        let addr = listener.local_addr()?;
        let state = Arc::new(AdminState {
            core: runtime.core.clone(),
            credentials: runtime.credentials.clone(),
            governor: runtime.governor.clone(),
            audit: runtime.audit.clone(),
            limits,
            node,
            token_hash: config
                .admin
                .token
                .as_ref()
                .map(|t| AdminState::hash_token(t.expose())),
            oidc: config.admin.oidc.login()?,
            sessions: Default::default(),
            passwords: storage_api::PasswordLogin {
                session_ttl: Duration::from_secs(config.admin.session_ttl_secs),
                bootstrap: config.bootstrap.admin_username.is_some(),
                ..Default::default()
            },
            default_tenant: runtime.tenant.clone(),
            default_user: runtime.user.clone(),
            keys: runtime.keys.clone(),
            encrypt: config.encryption.enabled,
            placement: Some(runtime.placement.clone()),
            console_dir: config.admin.console_dir.clone(),
        });
        tracker.spawn(storage_api::serve(
            listener,
            storage_api::admin_router(state),
            ServeOptions {
                max_connections: 256,
                ..serve_options("admin")
            },
            admin_tls,
            shutdown.clone(),
        ));
        Some(addr)
    } else {
        None
    };

    // Internal API for the other nodes of the cluster.
    let cluster_addr = if config.cluster.enabled {
        let cluster_tls = tls_for(config.cluster.tls.settings()?, "cluster")?;
        let listener = TcpListener::bind(&config.cluster.listen)
            .await
            .with_context(|| {
                format!("cannot bind cluster listener on {}", config.cluster.listen)
            })?;
        let addr = listener.local_addr()?;
        let secret = config
            .cluster
            .secret
            .as_ref()
            .map(|s| s.expose().as_bytes().to_vec())
            .unwrap_or_default();
        tracker.spawn(storage_api::serve(
            listener,
            storage_cluster::server::router(storage_cluster::server::InternalState {
                store: runtime.placement.clone(),
                secret: Arc::new(secret),
            }),
            ServeOptions {
                max_connections: 1024,
                ..serve_options("cluster")
            },
            cluster_tls,
            shutdown.clone(),
        ));
        Some(addr)
    } else {
        None
    };

    // Intent jobs run on the media engine; delivery may run one inline.
    jobs::clean_work_dir(&config.storage.data_dir);
    let engine = jobs::media_engine(&config.media).await;
    runtime
        .core
        .set_renderer(Arc::new(jobs::InstantRenderer::new(
            &runtime,
            engine.clone(),
        )));
    let runner = Arc::new(jobs::JobRunner::new(runtime.clone(), engine));
    maintenance::spawn(runtime.clone(), &tracker, shutdown.clone(), runner);
    tracing::info!(
        version = VERSION,
        %data_addr,
        admin_addr = ?admin_addr,
        tls = data_tls.is_some(),
        data_dir = %config.storage.data_dir.display(),
        durability = %config.storage.durability,
        "Jafari Storage is ready"
    );
    Ok(ServerHandle {
        data_addr,
        admin_addr,
        cluster_addr,
        runtime,
        shutdown,
        tracker,
    })
}

/// Serve until SIGINT/SIGTERM, then shut down gracefully.
pub async fn run(config: Config) -> anyhow::Result<()> {
    let handle = start(config).await?;
    shutdown_signal().await;
    tracing::info!("shutdown requested; draining connections");
    handle.shutdown();
    handle.wait().await;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
