//! Connection handling.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::service::TowerToHyperService;
use storage_s3::{ClientAddr, SecureTransport};
use tokio::io::{AsyncRead, AsyncWrite};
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
    /// Request spans for OpenTelemetry tracing (`None` = no spans).
    pub tracing: Option<crate::RequestTracing>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            name: "data",
            max_connections: 4096,
            header_read_timeout: Duration::from_secs(30),
            shutdown_grace: Duration::from_secs(30),
            tracing: None,
        }
    }
}

/// Serve `router` on `listener` until `shutdown` is cancelled, then drain
/// in-flight connections for up to `shutdown_grace`. With `tls`, every
/// connection is a TLS connection (HTTP/2 via ALPN, HTTP/1.1 otherwise).
pub async fn serve(
    listener: TcpListener,
    router: Router,
    options: ServeOptions,
    tls: Option<tokio_rustls::TlsAcceptor>,
    shutdown: CancellationToken,
) {
    // Added here, after routing, so the span sees the route template.
    let router = match options.tracing {
        Some(tracing) => router.layer(axum::middleware::from_fn_with_state(
            (options.name, tracing),
            crate::trace::trace_request,
        )),
        None => router,
    };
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
        let secure = tls.is_some();
        // Handlers learn the peer address (and TLS) from request extensions.
        let service = TowerToHyperService::new(router.clone().map_request(
            move |mut request: axum::http::Request<hyper::body::Incoming>| {
                request.extensions_mut().insert(ClientAddr(peer));
                if secure {
                    request.extensions_mut().insert(SecureTransport);
                }
                request
            },
        ));
        let shutdown = shutdown.clone();
        let header_timeout = options.header_read_timeout;
        let tls = tls.clone();
        let name = options.name;
        tracker.spawn(async move {
            match tls {
                None => serve_connection(stream, service, header_timeout, shutdown, peer).await,
                Some(acceptor) => {
                    // The handshake runs in the connection task (never in
                    // the accept loop) and shares the header deadline, so a
                    // silent client cannot hold a slot forever.
                    match tokio::time::timeout(header_timeout, acceptor.accept(stream)).await {
                        Ok(Ok(stream)) => {
                            serve_connection(stream, service, header_timeout, shutdown, peer).await
                        }
                        Ok(Err(err)) => {
                            tracing::debug!(listener = name, %peer, error = %err, "TLS handshake failed");
                            metrics::counter!("jafari_tls_handshake_failures_total", "listener" => name)
                                .increment(1);
                        }
                        Err(_) => {
                            tracing::debug!(listener = name, %peer, "TLS handshake timed out");
                            metrics::counter!("jafari_tls_handshake_failures_total", "listener" => name)
                                .increment(1);
                        }
                    }
                }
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

async fn serve_connection<I, S>(
    io: I,
    service: S,
    header_timeout: Duration,
    shutdown: CancellationToken,
    peer: std::net::SocketAddr,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    S: hyper::service::Service<
            hyper::Request<hyper::body::Incoming>,
            Response = hyper::Response<axum::body::Body>,
        > + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    S::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut builder = auto::Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(header_timeout)
        .keep_alive(true);
    builder.http2().timer(TokioTimer::new());
    let connection = builder.serve_connection_with_upgrades(TokioIo::new(io), service);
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
}
