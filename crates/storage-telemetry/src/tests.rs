use super::*;
use opentelemetry_sdk::trace::InMemorySpanExporter;
use tracing_subscriber::layer::SubscriberExt as _;

const PARENT_TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT_SPAN: &str = "00f067aa0ba902b7";

fn env_of(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

fn traceparent(sampled: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let flags = if sampled { "01" } else { "00" };
    headers.insert(
        "traceparent",
        HeaderValue::try_from(format!("00-{PARENT_TRACE}-{PARENT_SPAN}-{flags}")).unwrap(),
    );
    headers
}

/// A subscriber with an in-memory exporter; `ratio` is the sampler's.
fn capture(ratio: f64) -> (InMemorySpanExporter, Telemetry, impl tracing::Subscriber) {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .with_sampler(sampler(ratio))
        .build();
    let telemetry = Telemetry::from_provider(provider);
    let subscriber = tracing_subscriber::registry().with(telemetry.layer());
    (exporter, telemetry, subscriber)
}

#[test]
fn resolves_targets_like_the_specification() {
    let defaults = Settings::default();
    let target = resolve_target(&defaults, env_of(&[])).unwrap();
    assert_eq!(target.protocol, Protocol::HttpProtobuf);
    assert_eq!(target.endpoint, "http://localhost:4318/v1/traces");

    let target = resolve_target(
        &defaults,
        env_of(&[
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4317"),
        ]),
    )
    .unwrap();
    assert_eq!(target.protocol, Protocol::Grpc);
    assert_eq!(target.endpoint, "http://collector:4317");

    // The general variable is a base URL, the per-signal one is used as is.
    let env = env_of(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "https://otel.example:4318/")]);
    let target = resolve_target(&defaults, env).unwrap();
    assert_eq!(target.endpoint, "https://otel.example:4318/v1/traces");
    let env = env_of(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://ignored:4318"),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "http://c:4318/custom"),
    ]);
    assert_eq!(
        resolve_target(&defaults, env).unwrap().endpoint,
        "http://c:4318/custom"
    );

    // Configuration wins over the environment.
    let settings = Settings {
        endpoint: Some("http://jaeger:4318/v1/traces".into()),
        protocol: Some(Protocol::HttpProtobuf),
        ..Settings::default()
    };
    let env = env_of(&[
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "http://other:1"),
    ]);
    let target = resolve_target(&settings, env).unwrap();
    assert_eq!(target.protocol, Protocol::HttpProtobuf);
    assert_eq!(target.endpoint, "http://jaeger:4318/v1/traces");

    for bad in ["collector:4317", "ftp://collector", "http://"] {
        let settings = Settings {
            endpoint: Some(bad.into()),
            ..Settings::default()
        };
        assert!(resolve_target(&settings, env_of(&[])).is_err(), "{bad}");
    }
    let env = env_of(&[("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json")]);
    assert!(resolve_target(&defaults, env).is_err());

    assert!(disabled_by_env(env_of(&[("OTEL_SDK_DISABLED", "TRUE")])));
    assert!(!disabled_by_env(env_of(&[("OTEL_SDK_DISABLED", "false")])));
    assert!(!disabled_by_env(env_of(&[])));
}

#[test]
fn settings_debug_hides_header_values() {
    let mut settings = Settings::default();
    settings
        .headers
        .insert("authorization".into(), "Bearer hunter2".into());
    let rendered = format!("{settings:?}");
    assert!(rendered.contains("authorization"));
    assert!(!rendered.contains("hunter2"));
}

#[test]
fn continues_an_incoming_trace_and_propagates_it() {
    let (exporter, telemetry, subscriber) = capture(1.0);
    let outgoing = tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!("request", trace_id = tracing::field::Empty);
        set_parent_from_headers(&span, &traceparent(true));
        record_trace_id(&span);
        assert_eq!(trace_id(&span).as_deref(), Some(PARENT_TRACE));
        let _entered = span.enter();
        current_headers()
    });
    let spans = exporter.get_finished_spans().unwrap();
    assert_eq!(spans.len(), 1);
    let exported = &spans[0];
    assert_eq!(exported.span_context.trace_id().to_string(), PARENT_TRACE);
    assert_eq!(exported.parent_span_id.to_string(), PARENT_SPAN);
    assert!(exported.parent_span_is_remote);
    assert!(
        exported
            .attributes
            .iter()
            .any(|kv| kv.key.as_str() == "trace_id" && kv.value.as_str() == PARENT_TRACE)
    );
    // Outgoing calls carry this span as their parent.
    let header = outgoing["traceparent"].to_str().unwrap();
    assert_eq!(
        header,
        format!("00-{PARENT_TRACE}-{}-01", exported.span_context.span_id())
    );
    telemetry.shutdown();
}

#[test]
fn the_sampler_follows_the_parent_decision() {
    // Ratio 0: new traces are never sampled, sampled parents always are.
    let (exporter, _telemetry, subscriber) = capture(0.0);
    tracing::subscriber::with_default(subscriber, || {
        let root = tracing::info_span!("root");
        drop(root.enter());
        let child_of_sampled = tracing::info_span!("sampled");
        set_parent_from_headers(&child_of_sampled, &traceparent(true));
        drop(child_of_sampled.enter());
        let child_of_unsampled = tracing::info_span!("unsampled");
        set_parent_from_headers(&child_of_unsampled, &traceparent(false));
        // Unsampled spans still propagate their trace (with flags 00).
        let headers = {
            let _entered = child_of_unsampled.enter();
            current_headers()
        };
        assert!(
            headers["traceparent"]
                .to_str()
                .unwrap()
                .starts_with(&format!("00-{PARENT_TRACE}-"))
        );
    });
    let names: Vec<_> = exporter
        .get_finished_spans()
        .unwrap()
        .into_iter()
        .map(|s| s.name.to_string())
        .collect();
    assert_eq!(names, ["sampled"]);
}

#[test]
fn exports_only_our_own_spans() {
    let (exporter, _telemetry, subscriber) = capture(1.0);
    tracing::subscriber::with_default(subscriber, || {
        let ours = tracing::info_span!("ours");
        let _entered = ours.enter();
        tracing::info!(key = "private/object.txt", "an event is not exported");
        drop(tracing::info_span!(target: "hyper::client", "foreign").enter());
        drop(tracing::debug_span!("too detailed").enter());
    });
    let spans = exporter.get_finished_spans().unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].name, "ours");
    assert!(spans[0].events.is_empty());
}

#[test]
fn without_a_layer_nothing_is_propagated() {
    let span = tracing::info_span!("request");
    set_parent_from_headers(&span, &traceparent(true));
    assert_eq!(trace_id(&span), None);
    let _entered = span.enter();
    assert!(current_headers().is_empty());
}

#[test]
fn background_spans_are_exported_with_their_outcome() {
    let (exporter, _telemetry, subscriber) = capture(1.0);
    tracing::subscriber::with_default(subscriber, || {
        let span = background_span("gc");
        assert!(trace_id(&span).is_some());
        span.record("jafari.outcome", "done");
        mark_error(&span);
    });
    let spans = exporter.get_finished_spans().unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].name, "gc");
    assert_eq!(spans[0].status, opentelemetry::trace::Status::error(""));
    assert!(
        spans[0]
            .attributes
            .iter()
            .any(|kv| kv.key.as_str() == "jafari.outcome" && kv.value.as_str() == "done")
    );
}
