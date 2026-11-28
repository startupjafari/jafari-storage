//! # Jafari Storage telemetry
//!
//! Optional OpenTelemetry tracing export:
//!
//! * [`Telemetry::init`] builds an OTLP span exporter (HTTP/protobuf or
//!   gRPC), a parent-based sampler and a bounded batch processor, and
//!   [`Telemetry::layer`] turns `tracing` spans into OpenTelemetry spans;
//! * [`set_parent_from_headers`] continues a trace from an incoming W3C
//!   `traceparent`, and [`inject_current`] / [`current_headers`] propagate
//!   the current trace to outgoing HTTP calls;
//! * [`record_trace_id`] writes the trace id into a span's `trace_id` field,
//!   so every log line inside the span can be correlated with its trace.
//!
//! Only spans are exported, never log events: events can carry object keys
//! and other request details, spans carry a fixed, reviewed set of
//! attributes. Only spans of Jafari's own crates (`storage_*` targets) at
//! `INFO` or above are exported, so the exporter's own HTTP/gRPC client can
//! never feed spans back into itself.
//!
//! Every function here is a cheap no-op while no [`Telemetry`] layer is
//! installed.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use http::{HeaderMap, HeaderName, HeaderValue};
use opentelemetry::propagation::{Extractor, Injector, TextMapPropagator};
use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
use opentelemetry::{Context, KeyValue};
use opentelemetry_otlp::{WithExportConfig, WithHttpConfig, WithTonicConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{
    BatchConfigBuilder, BatchSpanProcessor, Sampler, SdkTracerProvider,
};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::Layer;
use tracing_subscriber::registry::LookupSpan;

/// Default `service.name`.
pub const DEFAULT_SERVICE_NAME: &str = "jafari-storage";
/// Instrumentation scope of every span.
const SCOPE: &str = "jafari-storage";
/// Most header entries taken from configuration (bounded like everything).
const MAX_HEADERS: usize = 64;

/// Set once a [`Telemetry`] exists: background spans are only created
/// then, so logs look the same as without tracing when it is off.
static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("invalid telemetry configuration: {0}")]
    Config(String),
    #[error("cannot build the OTLP exporter: {0}")]
    Exporter(String),
}

/// OTLP transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// OTLP/HTTP with protobuf bodies (`/v1/traces`, port 4318).
    HttpProtobuf,
    /// OTLP/gRPC (port 4317).
    Grpc,
}

impl Protocol {
    /// Parse the values the OpenTelemetry specification uses
    /// (`OTEL_EXPORTER_OTLP_PROTOCOL`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "http/protobuf" | "http" => Some(Self::HttpProtobuf),
            "grpc" => Some(Self::Grpc),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::HttpProtobuf => "http/protobuf",
            Self::Grpc => "grpc",
        }
    }

    fn default_endpoint(self) -> &'static str {
        match self {
            Self::HttpProtobuf => "http://localhost:4318",
            Self::Grpc => "http://localhost:4317",
        }
    }
}

/// Exporter settings. `None` means "the standard `OTEL_*` variable, else the
/// specification's default".
#[derive(Clone, Default)]
pub struct Settings {
    /// Collector base URL (`/v1/traces` is appended for HTTP).
    pub endpoint: Option<String>,
    pub protocol: Option<Protocol>,
    /// Extra request headers / gRPC metadata (e.g. authentication). Merged
    /// with `OTEL_EXPORTER_OTLP_HEADERS`.
    pub headers: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
    /// Extra CA certificate (PEM) trusted for an `https` endpoint.
    pub ca_file: Option<PathBuf>,
    pub service_name: Option<String>,
    pub service_version: Option<String>,
    /// `service.instance.id` (the node id).
    pub service_instance_id: Option<String>,
    /// Merged over `OTEL_RESOURCE_ATTRIBUTES`.
    pub resource_attributes: BTreeMap<String, String>,
    /// Ratio of new traces sampled; children follow their parent's
    /// decision.
    pub sample_ratio: Option<f64>,
    pub max_queue_size: Option<usize>,
    pub max_export_batch_size: Option<usize>,
    pub scheduled_delay: Option<Duration>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Header values are credentials.
        f.debug_struct("Settings")
            .field("endpoint", &self.endpoint)
            .field("protocol", &self.protocol)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("timeout", &self.timeout)
            .field("ca_file", &self.ca_file)
            .field("service_name", &self.service_name)
            .field("sample_ratio", &self.sample_ratio)
            .finish_non_exhaustive()
    }
}

/// Where spans go once resolved against the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub protocol: Protocol,
    /// Full URL: the traces path is included for HTTP.
    pub endpoint: String,
}

/// Resolve protocol and endpoint like the OpenTelemetry specification:
/// explicit setting, then the per-signal variable, then the general one,
/// then the default (`http/protobuf` to `localhost:4318`).
pub fn resolve_target(
    settings: &Settings,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Target, TelemetryError> {
    let env = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    let protocol = match settings.protocol {
        Some(protocol) => protocol,
        None => match env("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL")
            .or_else(|| env("OTEL_EXPORTER_OTLP_PROTOCOL"))
        {
            Some(raw) => Protocol::parse(&raw).ok_or_else(|| {
                TelemetryError::Config(format!(
                    "OTLP protocol '{raw}' is not supported (grpc or http/protobuf)"
                ))
            })?,
            None => Protocol::HttpProtobuf,
        },
    };
    let with_path = |base: &str| match protocol {
        Protocol::Grpc => base.to_owned(),
        Protocol::HttpProtobuf => {
            let base = base.trim_end_matches('/');
            if base.ends_with("/v1/traces") {
                base.to_owned()
            } else {
                format!("{base}/v1/traces")
            }
        }
    };
    let endpoint = if let Some(endpoint) = settings.endpoint.as_deref().filter(|e| !e.is_empty()) {
        with_path(endpoint)
    } else if let Some(endpoint) = env("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT") {
        // Signal-specific: used as is.
        endpoint
    } else if let Some(endpoint) = env("OTEL_EXPORTER_OTLP_ENDPOINT") {
        with_path(&endpoint)
    } else {
        with_path(protocol.default_endpoint())
    };
    let uri: http::Uri = endpoint
        .parse()
        .map_err(|e| TelemetryError::Config(format!("invalid OTLP endpoint '{endpoint}': {e}")))?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.host().is_none() {
        return Err(TelemetryError::Config(format!(
            "OTLP endpoint '{endpoint}' must be an http:// or https:// URL"
        )));
    }
    Ok(Target { protocol, endpoint })
}

/// `OTEL_SDK_DISABLED=true` turns export off whatever the configuration says.
pub fn disabled_by_env(env: impl Fn(&str) -> Option<String>) -> bool {
    env("OTEL_SDK_DISABLED").is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

/// A running tracer provider. Call [`Telemetry::shutdown`] before exit so
/// buffered spans are flushed.
pub struct Telemetry {
    provider: SdkTracerProvider,
    target: Option<Target>,
}

impl Telemetry {
    /// Build the OTLP exporter and tracer provider. Needs a Tokio runtime
    /// context for gRPC (enter one before calling it; do not call it from
    /// inside an async task, the HTTP client is a blocking one that runs on
    /// the batch processor's own thread).
    pub fn init(settings: &Settings) -> Result<Self, TelemetryError> {
        let env = |name: &str| std::env::var(name).ok();
        let target = resolve_target(settings, env)?;
        if settings.headers.len() > MAX_HEADERS {
            return Err(TelemetryError::Config(format!(
                "at most {MAX_HEADERS} OTLP headers"
            )));
        }
        for (name, value) in &settings.headers {
            HeaderName::try_from(name.as_str()).map_err(|_| {
                TelemetryError::Config(format!("invalid OTLP header name '{name}'"))
            })?;
            // Never echo the value: it is usually a credential.
            HeaderValue::try_from(value.as_str()).map_err(|_| {
                TelemetryError::Config(format!("invalid value for OTLP header '{name}'"))
            })?;
        }
        let https = target.endpoint.starts_with("https://");
        let exporter = match target.protocol {
            Protocol::HttpProtobuf => {
                let client = blocking_client(settings)?;
                let mut builder = opentelemetry_otlp::SpanExporter::builder()
                    .with_http()
                    .with_protocol(opentelemetry_otlp::Protocol::HttpBinary)
                    .with_endpoint(target.endpoint.clone())
                    .with_http_client(client);
                if !settings.headers.is_empty() {
                    builder = builder.with_headers(
                        settings
                            .headers
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect::<HashMap<_, _>>(),
                    );
                }
                if let Some(timeout) = settings.timeout {
                    builder = builder.with_timeout(timeout);
                }
                builder.build()
            }
            Protocol::Grpc => {
                let mut builder = opentelemetry_otlp::SpanExporter::builder()
                    .with_tonic()
                    .with_protocol(opentelemetry_otlp::Protocol::Grpc)
                    .with_endpoint(target.endpoint.clone());
                if https {
                    use opentelemetry_otlp::tonic_types::transport::{
                        Certificate, ClientTlsConfig,
                    };
                    let mut tls = ClientTlsConfig::new().with_native_roots();
                    if let Some(path) = &settings.ca_file {
                        let pem = std::fs::read(path).map_err(|e| {
                            TelemetryError::Config(format!("ca_file {}: {e}", path.display()))
                        })?;
                        tls = tls.ca_certificate(Certificate::from_pem(pem));
                    }
                    builder = builder.with_tls_config(tls);
                }
                if !settings.headers.is_empty() {
                    // Names and values were validated above.
                    let mut headers = HeaderMap::new();
                    for (name, value) in &settings.headers {
                        if let (Ok(name), Ok(value)) = (
                            HeaderName::try_from(name.to_ascii_lowercase()),
                            HeaderValue::try_from(value.as_str()),
                        ) {
                            headers.insert(name, value);
                        }
                    }
                    builder = builder.with_metadata(
                        opentelemetry_otlp::tonic_types::metadata::MetadataMap::from_headers(
                            headers,
                        ),
                    );
                }
                if let Some(timeout) = settings.timeout {
                    builder = builder.with_timeout(timeout);
                }
                builder.build()
            }
        }
        .map_err(|e| TelemetryError::Exporter(e.to_string()))?;

        let mut batch = BatchConfigBuilder::default();
        if let Some(size) = settings.max_queue_size {
            batch = batch.with_max_queue_size(size.clamp(1, 1 << 20));
        }
        if let Some(size) = settings.max_export_batch_size {
            batch = batch.with_max_export_batch_size(size.clamp(1, 1 << 16));
        }
        if let Some(delay) = settings.scheduled_delay {
            batch = batch.with_scheduled_delay(delay.max(Duration::from_millis(10)));
        }
        let processor = BatchSpanProcessor::builder(exporter)
            .with_batch_config(batch.build())
            .build();
        let mut builder = SdkTracerProvider::builder()
            .with_span_processor(processor)
            .with_resource(resource(settings, env));
        if let Some(ratio) = settings.sample_ratio {
            builder = builder.with_sampler(sampler(ratio));
        }
        ACTIVE.store(true, Ordering::Relaxed);
        Ok(Self {
            provider: builder.build(),
            target: Some(target),
        })
    }

    /// Wrap an already built provider (tests use an in-memory exporter).
    pub fn from_provider(provider: SdkTracerProvider) -> Self {
        ACTIVE.store(true, Ordering::Relaxed);
        Self {
            provider,
            target: None,
        }
    }

    /// Resolved exporter target (`None` for [`Telemetry::from_provider`]).
    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    /// The `tracing` layer exporting Jafari's spans through this provider.
    pub fn layer<S>(&self) -> impl Layer<S> + Send + Sync + use<S>
    where
        S: tracing::Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
    {
        let tracer = self.provider.tracer(SCOPE);
        tracing_opentelemetry::layer()
            .with_tracer(tracer)
            .with_location(false)
            .with_threads(false)
            .with_tracked_inactivity(false)
            .with_filter(tracing_subscriber::filter::filter_fn(exported))
    }

    /// Flush buffered spans and stop the exporter (blocking; call it outside
    /// async tasks, while the Tokio runtime is still alive).
    pub fn shutdown(self) {
        if let Err(err) = self.provider.shutdown_with_timeout(Duration::from_secs(10)) {
            eprintln!("warning: flushing trace spans failed: {err}");
        }
    }
}

/// Which `tracing` metadata reaches the exporter: our own spans only.
fn exported(meta: &tracing::Metadata<'_>) -> bool {
    meta.is_span()
        && *meta.level() <= tracing::Level::INFO
        && (meta.target().starts_with("storage_") || meta.target().starts_with("jafari"))
}

/// Parent-based ratio sampler: a sampled parent is always followed, an
/// unsampled one never; new traces are sampled with `ratio`.
pub fn sampler(ratio: f64) -> Sampler {
    let ratio = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(ratio)))
}

fn resource(settings: &Settings, env: impl Fn(&str) -> Option<String>) -> Resource {
    let mut builder = Resource::builder();
    // OTEL_SERVICE_NAME wins over the built-in default, the configured name
    // wins over both.
    let service = settings
        .service_name
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| env("OTEL_SERVICE_NAME").filter(|s| !s.is_empty()))
        .unwrap_or_else(|| DEFAULT_SERVICE_NAME.to_owned());
    builder = builder.with_service_name(service);
    if let Some(version) = &settings.service_version {
        builder = builder.with_attribute(KeyValue::new("service.version", version.clone()));
    }
    if let Some(id) = &settings.service_instance_id {
        builder = builder.with_attribute(KeyValue::new("service.instance.id", id.clone()));
    }
    builder
        .with_attributes(
            settings
                .resource_attributes
                .iter()
                .map(|(k, v)| KeyValue::new(k.clone(), v.clone())),
        )
        .build()
}

fn blocking_client(settings: &Settings) -> Result<reqwest::blocking::Client, TelemetryError> {
    // Always preconfigured: reqwest is built without a default TLS provider
    // (rustls with ring is ours), even for plain-HTTP collectors.
    let tls = client_tls(settings.ca_file.as_ref())?;
    let timeout = settings.timeout.unwrap_or(Duration::from_secs(10));
    // The blocking client owns a runtime of its own and must not be built
    // inside another runtime's context.
    std::thread::Builder::new()
        .name("otlp-client-init".into())
        .spawn(move || {
            reqwest::blocking::Client::builder()
                .use_preconfigured_tls(tls)
                .timeout(timeout)
                .connect_timeout(Duration::from_secs(5))
                .build()
        })
        .map_err(|e| TelemetryError::Exporter(e.to_string()))?
        .join()
        .map_err(|_| TelemetryError::Exporter("HTTP client initialisation panicked".into()))?
        .map_err(|e| TelemetryError::Exporter(e.to_string()))
}

fn client_tls(ca_file: Option<&PathBuf>) -> Result<rustls::ClientConfig, TelemetryError> {
    let config_err = |e: &dyn std::fmt::Display| TelemetryError::Config(format!("ca_file: {e}"));
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if let Some(path) = ca_file {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        for cert in CertificateDer::pem_file_iter(path).map_err(|e| config_err(&e))? {
            roots
                .add(cert.map_err(|e| config_err(&e))?)
                .map_err(|e| config_err(&e))?;
        }
    }
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map(|b| b.with_root_certificates(roots).with_no_client_auth())
        .map_err(|e| TelemetryError::Exporter(e.to_string()))
}

struct HeaderExtractor<'a>(&'a HeaderMap);

impl Extractor for HeaderExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|v| v.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(HeaderName::as_str).collect()
    }
}

struct HeaderInjector<'a>(&'a mut HeaderMap);

impl Injector for HeaderInjector<'_> {
    fn set(&mut self, key: &str, value: String) {
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(key), HeaderValue::try_from(value)) {
            self.0.insert(name, value);
        }
    }
}

/// The trace context carried by `traceparent` / `tracestate`, if valid.
pub fn extract(headers: &HeaderMap) -> Context {
    TraceContextPropagator::new().extract(&HeaderExtractor(headers))
}

/// Continue the trace of an incoming request: make the remote span the
/// parent of `span`. Invalid or missing headers leave `span` a new root.
/// Must be called before the span is first entered.
pub fn set_parent_from_headers(span: &Span, headers: &HeaderMap) {
    let parent = extract(headers);
    if parent.span().span_context().is_valid() {
        let _ = span.set_parent(parent);
    }
}

/// Whether a [`Telemetry`] has been set up in this process.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Span of one run of a background job (`gc`, `replication`, an intent
/// job, …): a new trace, or a child of the current span. Disabled while
/// tracing is off. Record the outcome with [`mark_error`] and the
/// `jafari.outcome` field.
pub fn background_span(job: &'static str) -> Span {
    if !is_active() {
        return Span::none();
    }
    let span = tracing::info_span!(
        "background job",
        otel.name = job,
        otel.status_code = tracing::field::Empty,
        jafari.job = job,
        jafari.outcome = tracing::field::Empty,
        trace_id = tracing::field::Empty,
    );
    record_trace_id(&span);
    span
}

/// Rename `span` once more is known (the S3 operation), also after it was
/// started — the `otel.name` field only applies before that.
pub fn rename(span: &Span, name: impl Into<String>) {
    if is_active() && !span.is_disabled() {
        span.context().span().update_name(name.into());
    }
}

/// Mark `span` as failed (OpenTelemetry status `Error`).
pub fn mark_error(span: &Span) {
    span.record("otel.status_code", "error");
}

/// Hex trace id of `span`, if it belongs to an OpenTelemetry trace.
pub fn trace_id(span: &Span) -> Option<String> {
    let context = span.context();
    let span_context = context.span().span_context().clone();
    span_context
        .is_valid()
        .then(|| span_context.trace_id().to_string())
}

/// Record the trace id in the span's `trace_id` field (declared as
/// `tracing::field::Empty`), so log lines inside it carry the id.
pub fn record_trace_id(span: &Span) {
    if let Some(id) = trace_id(span) {
        span.record("trace_id", id.as_str());
    }
}

/// Add `traceparent` (and `tracestate`) of the current span to `headers`.
pub fn inject_current(headers: &mut HeaderMap) {
    let context = Span::current().context();
    if context.span().span_context().is_valid() {
        TraceContextPropagator::new().inject_context(&context, &mut HeaderInjector(headers));
    }
}

/// Trace headers of the current span, for `reqwest::RequestBuilder::headers`.
pub fn current_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    inject_current(&mut headers);
    headers
}

#[cfg(test)]
mod tests;
