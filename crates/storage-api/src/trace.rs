//! Request spans for OpenTelemetry tracing.
//!
//! One `server` span per request, named after the method and the route
//! template (`GET /admin/v1/buckets/{bucket}`); S3 requests are renamed by
//! the S3 front-end to their operation (`S3 PutObject`) and carry the
//! bucket. Attributes are a fixed set: method, route template, status,
//! listener, request id, S3 operation and bucket. Never the raw path or
//! object key (keys can hold personal data), never the query string
//! (presigned signatures), never headers or credentials.
//!
//! The span covers the request up to the response head; streamed bodies
//! continue afterwards. Health checks and metric scrapes are not traced.

use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use tracing::Instrument as _;
use tracing::field::Empty;

/// Tracing of one listener.
#[derive(Debug, Clone, Copy)]
pub struct RequestTracing {
    /// Continue traces from an incoming `traceparent`. Off means every
    /// request starts a new trace (and clients cannot force sampling).
    pub trust_remote_parent: bool,
}

/// Paths polled by probes and scrapers: tracing them only adds noise.
const UNTRACED: &[&str] = &[
    "/health/live",
    "/health/ready",
    "/metrics",
    "/jtp/v1/health",
];

pub(crate) async fn trace_request(
    State((listener, options)): State<(&'static str, RequestTracing)>,
    request: Request,
    next: Next,
) -> Response {
    if UNTRACED.contains(&request.uri().path()) {
        return next.run(request).await;
    }
    let method = request.method().clone();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let span = tracing::info_span!(
        target: "storage_api::request",
        "request",
        otel.name = Empty,
        otel.kind = "server",
        otel.status_code = Empty,
        http.request.method = %method,
        http.route = Empty,
        http.response.status_code = Empty,
        jafari.listener = listener,
        jafari.request_id = Empty,
        s3.operation = Empty,
        aws.s3.bucket = Empty,
        trace_id = Empty,
    );
    match &route {
        Some(route) => {
            span.record("otel.name", format!("{method} {route}"));
            span.record("http.route", route.as_str());
        }
        None => {
            span.record("otel.name", method.as_str());
        }
    }
    if options.trust_remote_parent {
        storage_telemetry::set_parent_from_headers(&span, request.headers());
    }
    storage_telemetry::record_trace_id(&span);
    let response = next.run(request).instrument(span.clone()).await;
    if let Some(operation) = response.extensions().get::<storage_s3::OperationName>() {
        storage_telemetry::rename(&span, format!("S3 {}", operation.0));
    }
    let status = response.status();
    span.record("http.response.status_code", status.as_u16());
    if status.is_server_error() {
        span.record("otel.status_code", "error");
    }
    if let Some(id) = response
        .headers()
        .get("x-amz-request-id")
        .and_then(|v| v.to_str().ok())
    {
        span.record("jafari.request_id", id);
    }
    response
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::{any, get};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
    use storage_telemetry::Telemetry;
    use tower::ServiceExt as _;
    use tracing_subscriber::layer::SubscriberExt as _;

    use super::*;

    const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    fn router(trust_remote_parent: bool) -> Router {
        Router::new()
            .route("/admin/v1/buckets/{bucket}", any(|| async { "bucket" }))
            .route("/health/ready", get(|| async { "ok" }))
            // Stands in for the S3 front-end, which records its operation
            // and bucket on the request span.
            .fallback(|| async {
                let span = tracing::Span::current();
                span.record("s3.operation", "PutObject");
                span.record("aws.s3.bucket", "photos");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [("x-amz-request-id", "REQ1")],
                    axum::Extension(storage_s3::OperationName("PutObject")),
                )
            })
            .layer(axum::middleware::from_fn_with_state(
                (
                    "data",
                    RequestTracing {
                        trust_remote_parent,
                    },
                ),
                trace_request,
            ))
    }

    fn attribute(span: &opentelemetry_sdk::trace::SpanData, key: &str) -> Option<String> {
        span.attributes
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.to_string())
    }

    async fn send(router: &Router, uri: &str, traceparent: bool) {
        let mut request = Request::builder().method("PUT").uri(uri);
        if traceparent {
            request = request.header("traceparent", PARENT);
        }
        router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn spans_carry_route_templates_and_continue_incoming_traces() {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let telemetry = Telemetry::from_provider(provider);
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(telemetry.layer()),
        );

        let trusting = router(true);
        send(&trusting, "/admin/v1/buckets/secret-bucket", true).await;
        send(
            &trusting,
            "/photos/people/jane-doe.jpg?X-Amz-Signature=abc",
            true,
        )
        .await;
        send(&trusting, "/health/ready", true).await;
        send(&router(false), "/admin/v1/buckets/b", true).await;
        tokio::time::sleep(Duration::from_millis(10)).await;

        let spans = exporter.get_finished_spans().unwrap();
        assert_eq!(spans.len(), 3, "health checks are not traced");
        let admin = &spans[0];
        assert_eq!(admin.name, "PUT /admin/v1/buckets/{bucket}");
        assert_eq!(admin.span_kind, opentelemetry::trace::SpanKind::Server);
        assert_eq!(
            attribute(admin, "http.route").as_deref(),
            Some("/admin/v1/buckets/{bucket}")
        );
        assert_eq!(
            attribute(admin, "http.response.status_code").as_deref(),
            Some("200")
        );
        assert_eq!(
            admin.span_context.trace_id().to_string(),
            "4bf92f3577b34da6a3ce929d0e0e4736"
        );
        assert_eq!(admin.parent_span_id.to_string(), "00f067aa0ba902b7");

        let s3 = &spans[1];
        assert_eq!(s3.name, "S3 PutObject");
        assert_eq!(attribute(s3, "s3.operation").as_deref(), Some("PutObject"));
        assert_eq!(attribute(s3, "aws.s3.bucket").as_deref(), Some("photos"));
        assert_eq!(attribute(s3, "jafari.request_id").as_deref(), Some("REQ1"));
        assert_eq!(attribute(s3, "http.route"), None);
        assert_eq!(s3.status, opentelemetry::trace::Status::error(""));
        // Neither the key nor the query string reaches the exporter.
        for span in &spans {
            let rendered = format!("{:?}", span.attributes);
            assert!(!rendered.contains("jane-doe"), "{rendered}");
            assert!(!rendered.contains("Signature"), "{rendered}");
            assert!(!rendered.contains("secret-bucket"), "{rendered}");
        }

        // Without trust, an incoming traceparent starts a new trace.
        let untrusted = &spans[2];
        assert_ne!(
            untrusted.span_context.trace_id().to_string(),
            "4bf92f3577b34da6a3ce929d0e0e4736"
        );
        assert_eq!(
            untrusted.parent_span_id,
            opentelemetry::trace::SpanId::INVALID
        );
        telemetry.shutdown();
    }
}
