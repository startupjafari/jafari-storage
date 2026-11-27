//! Connection handling.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::service::TowerToHyperService;
use storage_s3::ClientAddr;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower::ServiceExt as _;

#[derive(Debug, Clone)]
pub struct ServeOptions {
    /// Name used in logs ("data", "admin").
    pub name: &'static str,
    pub max_connections: usize,
    /// Time allowed for a client to send complete request headers.
    pub header_read_timeout: Duration,
    /// How long in-flight requests may run after shutdown was requested.
    pub shutdown_grace: Duration,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            name: "data",
            max_connections: 4096,
            header_read_timeout: Duration::from_secs(30),
            shutdown_grace: Duration::from_secs(30),
        }
    }
}

/// Serve `router` on `listener` until `shutdown` is cancelled, then drain
/// in-flight connections for up to `shutdown_grace`.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    options: ServeOptions,
    shutdown: CancellationToken,
) {
    let connections = Arc::new(Semaphore::new(options.max_connections.max(1)));
    let tracker = TaskTracker::new();
    let local = listener.local_addr().ok();
    tracing::info!(listener = options.name, address = ?local, "listening");

    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = shutdown.cancelled() => break,
        };
        let (stream, peer) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                // e.g. EMFILE: back off instead of spinning.
                tracing::warn!(listener = options.name, error = %err, "accept failed");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            tracing::warn!(listener = options.name, %peer, "connection limit reached; dropping connection");
            metrics::counter!("jafari_connections_rejected_total", "listener" => options.name)
                .increment(1);
            continue;
        };
        let _ = stream.set_nodelay(true);
        // Handlers learn the peer address from a request extension.
        let service = TowerToHyperService::new(router.clone().map_request(
            move |mut request: axum::http::Request<hyper::body::Incoming>| {
                request.extensions_mut().insert(ClientAddr(peer));
                request
            },
        ));
        let shutdown = shutdown.clone();
        let header_timeout = options.header_read_timeout;
        tracker.spawn(async move {
            let mut builder = auto::Builder::new(TokioExecutor::new());
            builder
                .http1()
                .timer(TokioTimer::new())
                .header_read_timeout(header_timeout)
                .keep_alive(true);
            builder.http2().timer(TokioTimer::new());
            let connection = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
            tokio::pin!(connection);
            let result = tokio::select! {
                result = connection.as_mut() => result,
                () = shutdown.cancelled() => {
                    connection.as_mut().graceful_shutdown();
                    connection.await
                }
            };
            if let Err(err) = result {
                tracing::debug!(%peer, error = %err, "connection closed with error");
            }
            drop(permit);
        });
    }

    tracker.close();
    if tokio::time::timeout(options.shutdown_grace, tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!(
            listener = options.name,
            "shutdown grace period elapsed; abandoning connections"
        );
    }
    tracing::info!(listener = options.name, "listener stopped");
}
