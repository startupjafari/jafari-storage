//! What the remote key providers share: the HTTPS client, bounded retries
//! with jittered exponential backoff, and request metrics.
//!
//! Metrics (labels `provider` = `vault|aws|gcp`, `operation`):
//! * `jafari_kms_requests_total{provider, operation, outcome}` — one per
//!   logical call (after retries), `outcome` = `ok|error`;
//! * `jafari_kms_request_duration_seconds{provider, operation}`;
//! * `jafari_kms_retries_total{provider, operation}`.

use tracing::Instrument as _;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use storage_core::errors::{Result, StorageError};
use zeroize::Zeroizing;

/// Error bodies are quoted in errors up to this many characters (remote
/// error bodies never contain key material).
const ERROR_BODY_CHARS: usize = 300;
/// Responses of a key service are small JSON documents.
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

pub(crate) fn tls_config(ca_file: Option<&Path>, what: &str) -> Result<rustls::ClientConfig> {
    let err = |e: String| StorageError::internal(format!("{what}: ca_file: {e}"));
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if let Some(path) = ca_file {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        for cert in CertificateDer::pem_file_iter(path).map_err(|e| err(e.to_string()))? {
            roots
                .add(cert.map_err(|e| err(e.to_string()))?)
                .map_err(|e| err(e.to_string()))?;
        }
    }
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| StorageError::internal(format!("{what}: {e}")))?
    .with_root_certificates(roots)
    .with_no_client_auth())
}

/// An HTTPS client with the node's trust roots (plus `ca_file`) and a total
/// timeout per request. Cloud key services never redirect, and following a
/// redirect could send credentials elsewhere, so only Vault (whose standby
/// nodes may redirect to the active one) follows redirects.
pub(crate) fn client(
    ca_file: Option<&Path>,
    timeout: Duration,
    what: &str,
) -> Result<reqwest::Client> {
    let redirects = if what == "vault" {
        reqwest::redirect::Policy::default()
    } else {
        reqwest::redirect::Policy::none()
    };
    reqwest::Client::builder()
        .use_preconfigured_tls(tls_config(ca_file, what)?)
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(5)))
        .redirect(redirects)
        .build()
        .map_err(|e| StorageError::internal(format!("{what}: {e}")))
}

/// How a failed attempt may be retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retry {
    /// Rejected before doing anything (429, throttling): always safe.
    Throttled,
    /// 5xx or a lost connection: safe for idempotent calls only.
    Transient,
    /// A definite answer (4xx): never retried.
    Never,
}

/// Bounded retries with full-jitter exponential backoff.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Attempts in total, including the first one (at least 1).
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
        }
    }
}

impl RetryPolicy {
    fn delay(&self, attempt: u32) -> Duration {
        let ceiling = self
            .base_delay
            .saturating_mul(1u32 << attempt.min(16))
            .min(self.max_delay);
        let mut random = [0u8; 8];
        if getrandom::fill(&mut random).is_err() {
            return ceiling;
        }
        let fraction = u64::from_le_bytes(random) as f64 / u64::MAX as f64;
        ceiling.mul_f64(fraction)
    }
}

/// A successful (2xx) response. The body may hold key material (a base64
/// plaintext data key) and is zeroized on drop.
pub(crate) struct Reply {
    pub body: Zeroizing<String>,
}

impl Reply {
    pub fn json(&self, what: &str) -> Result<serde_json::Value> {
        if self.body.trim().is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_str(&self.body)
            .map_err(|e| StorageError::internal(format!("{what}: malformed response: {e}")))
    }
}

/// A non-2xx response, as the provider classifies it.
pub(crate) struct Rejection {
    pub retry: Retry,
    pub error: StorageError,
}

/// Default classification of an HTTP status.
pub(crate) fn retry_for_status(status: reqwest::StatusCode) -> Retry {
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        Retry::Throttled
    } else if status.is_server_error() || status == reqwest::StatusCode::REQUEST_TIMEOUT {
        Retry::Transient
    } else {
        Retry::Never
    }
}

/// Quote (a bounded prefix of) an error body.
pub(crate) fn quote(body: &str) -> String {
    body.chars().take(ERROR_BODY_CHARS).collect()
}

async fn read_body(mut response: reqwest::Response) -> reqwest::Result<Zeroizing<String>> {
    let mut raw = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await? {
        if raw.len() + chunk.len() > MAX_RESPONSE_BYTES {
            break;
        }
        raw.extend_from_slice(&chunk);
    }
    Ok(Zeroizing::new(String::from_utf8_lossy(&raw).into_owned()))
}

/// Send a request with bounded retries and record metrics.
///
/// `build` makes a fresh request for every attempt (signatures and tokens
/// are time-bound); `classify` turns a non-2xx status and body into an
/// error and says whether it may be retried. Non-idempotent calls are only
/// retried when the service throttled them or the connection never opened.
pub(crate) async fn send<B, BF, C>(
    provider: &'static str,
    operation: &'static str,
    policy: RetryPolicy,
    idempotent: bool,
    build: B,
    classify: C,
) -> Result<Reply>
where
    B: Fn() -> BF,
    BF: Future<Output = Result<reqwest::RequestBuilder>>,
    C: Fn(reqwest::StatusCode, &str) -> Rejection,
{
    let started = Instant::now();
    // Client span: provider and operation only (no URLs, key names or
    // tokens); every attempt carries its trace context (after signing).
    let span = tracing::info_span!(
        "kms request",
        otel.name = %format_args!("{provider} {operation}"),
        otel.kind = "client",
        otel.status_code = tracing::field::Empty,
        jafari.kms.provider = provider,
        jafari.kms.operation = operation,
    );
    let result = attempts(provider, operation, policy, idempotent, build, classify)
        .instrument(span.clone())
        .await;
    if result.is_err() {
        span.record("otel.status_code", "error");
    }
    metrics::histogram!(
        "jafari_kms_request_duration_seconds",
        "provider" => provider,
        "operation" => operation,
    )
    .record(started.elapsed().as_secs_f64());
    metrics::counter!(
        "jafari_kms_requests_total",
        "provider" => provider,
        "operation" => operation,
        "outcome" => if result.is_ok() { "ok" } else { "error" },
    )
    .increment(1);
    result
}

async fn attempts<B, BF, C>(
    provider: &'static str,
    operation: &'static str,
    policy: RetryPolicy,
    idempotent: bool,
    build: B,
    classify: C,
) -> Result<Reply>
where
    B: Fn() -> BF,
    BF: Future<Output = Result<reqwest::RequestBuilder>>,
    C: Fn(reqwest::StatusCode, &str) -> Rejection,
{
    let max_attempts = policy.max_attempts.max(1);
    let mut attempt = 0;
    loop {
        attempt += 1;
        let request = build()
            .await?
            .headers(storage_telemetry::current_headers());
        let (retry, error) = match request.send().await {
            Ok(response) => {
                let status = response.status();
                let body = read_body(response).await;
                match body {
                    Ok(body) if status.is_success() => return Ok(Reply { body }),
                    Ok(body) => {
                        let rejection = classify(status, &body);
                        (rejection.retry, rejection.error)
                    }
                    Err(e) => (
                        Retry::Transient,
                        StorageError::Unavailable(format!("{provider} {operation}: {e}")),
                    ),
                }
            }
            Err(e) => {
                // A connection that never opened did not reach the service.
                let retry = if e.is_connect() {
                    Retry::Throttled
                } else {
                    Retry::Transient
                };
                (
                    retry,
                    StorageError::Unavailable(format!("{provider} {operation}: {e}")),
                )
            }
        };
        let retryable = match retry {
            Retry::Throttled => true,
            Retry::Transient => idempotent,
            Retry::Never => false,
        };
        if !retryable || attempt >= max_attempts {
            return Err(error);
        }
        metrics::counter!(
            "jafari_kms_retries_total",
            "provider" => provider,
            "operation" => operation,
        )
        .increment(1);
        let delay = policy.delay(attempt - 1);
        tracing::debug!(provider, operation, attempt, ?delay, error = %error, "retrying key service call");
        tokio::time::sleep(delay).await;
    }
}

/// Run a health probe with a short deadline (readiness probes must answer
/// quickly even when the key service hangs).
pub(crate) async fn probe<F>(provider: &str, check: F) -> Result<()>
where
    F: Future<Output = Result<()>>,
{
    match tokio::time::timeout(Duration::from_secs(3), check).await {
        Ok(result) => result,
        Err(_) => Err(StorageError::Unavailable(format!(
            "{provider}: health check timed out"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_bounded() {
        let policy = RetryPolicy::default();
        for attempt in 0..40 {
            assert!(policy.delay(attempt) <= policy.max_delay);
        }
    }
}
