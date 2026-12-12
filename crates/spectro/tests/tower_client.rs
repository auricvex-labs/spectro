//! Tower client middleware tests through the public API.
//!
//! One test only: the global subscriber can only be installed once per
//! process, and each test file is its own process. The "downstream" is a
//! mock tower service that records the headers it receives, so the
//! injected `traceparent` and the client span can be checked without any
//! network.

#![cfg(all(feature = "tower", feature = "test"))]

use std::sync::{Arc, Mutex, PoisonError};

use http::HeaderMap;
use opentelemetry::Value;
use opentelemetry::trace::{SpanKind, Status};
use opentelemetry_sdk::metrics::data::{
    AggregatedMetrics, Metric, MetricData, ResourceMetrics, ScopeMetrics,
};
use opentelemetry_sdk::trace::SpanData;
use spectro::TestTelemetry;
use spectro::tower::ClientTelemetryLayer;
use tower::{Layer, ServiceExt};
use tracing::Instrument;

/// One span attribute, if present.
fn attr<'a>(span: &'a SpanData, key: &str) -> Option<&'a Value> {
    span.attributes.iter().find(|kv| kv.key.as_str() == key).map(|kv| &kv.value)
}

/// The client spans captured so far.
fn client_spans(spans: &[SpanData]) -> Vec<&SpanData> {
    spans.iter().filter(|span| span.name.as_ref() == "HTTP client request").collect()
}

/// Find one exported metric by name.
///
/// The newest snapshot: the in-memory exporter keeps one snapshot per
/// export, so the first match would be stale for a gauge that moves.
fn find_metric<'a>(collected: &'a [ResourceMetrics], name: &str) -> Option<&'a Metric> {
    collected
        .iter()
        .rev()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == name)
}

/// The (count, sum, bounds) of the duration histogram point labelled
/// with `server_address`, if one was recorded.
fn histogram_point(
    collected: &[ResourceMetrics],
    name: &str,
    server_address: &str,
) -> Option<(u64, f64, Vec<f64>)> {
    let metric = find_metric(collected, name)?;
    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
        return None;
    };
    histogram
        .data_points()
        .find(|point| {
            point.attributes().any(|kv| {
                kv.key.as_str() == "server.address"
                    && matches!(&kv.value, Value::String(value) if value.as_ref() == server_address)
            })
        })
        .map(|point| (point.count(), point.sum(), point.bounds().collect()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tower_client_middleware() {
    let mut telemetry = TestTelemetry::init_test().expect("harness builds");
    opentelemetry::global::set_text_map_propagator(
        opentelemetry_sdk::propagation::TraceContextPropagator::new(),
    );
    let metrics = telemetry.metrics_handle().expect("metrics handle").clone();

    // The mock downstream records every request's headers and answers
    // 200, or 500 for /boom.
    let seen: Arc<Mutex<Vec<HeaderMap>>> = Arc::new(Mutex::new(Vec::new()));
    let mock = {
        let seen = Arc::clone(&seen);
        tower::service_fn(move |request: http::Request<()>| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap_or_else(PoisonError::into_inner).push(request.headers().clone());
                let status = if request.uri().path() == "/boom" { 500 } else { 200 };
                Ok::<_, std::convert::Infallible>(
                    http::Response::builder().status(status).body(()).expect("response"),
                )
            }
        })
    };
    let service = ClientTelemetryLayer::new().with_metrics(&metrics).layer(mock);

    // The call runs inside a caller span, so the client span must be
    // its child — and the injected traceparent must name the client
    // span, not the caller.
    let caller = tracing::info_span!("caller");
    let response = async move {
        let request = http::Request::builder()
            .uri("http://downstream.test/users/123")
            .body(())
            .expect("request");
        service.oneshot(request).await.expect("client call")
    }
    .instrument(caller);
    let response = response.await;
    assert_eq!(response.status(), 200);

    let spans = telemetry.spans().expect("spans read");
    let callers: Vec<&SpanData> =
        spans.iter().filter(|span| span.name.as_ref() == "caller").collect();
    assert_eq!(callers.len(), 1);
    let clients = client_spans(&spans);
    assert_eq!(clients.len(), 1, "one client span, got {}", clients.len());
    let span = clients[0];
    assert_eq!(span.span_context.trace_id(), callers[0].span_context.trace_id());
    assert_eq!(span.parent_span_id, callers[0].span_context.span_id());
    assert_eq!(span.span_kind, SpanKind::Client);
    assert!(matches!(span.status, Status::Unset));
    assert_eq!(attr(span, "http.request.method"), Some(&Value::String("GET".into())));
    assert_eq!(attr(span, "server.address"), Some(&Value::String("downstream.test".into())));
    assert_eq!(attr(span, "http.response.status_code"), Some(&Value::I64(200)));
    assert!(attr(span, "http.route").is_none());
    assert!(attr(span, "url.path").is_none());
    // The guard is dropped before the next await: holding a std mutex
    // guard across one is a clippy error.
    let traceparent = {
        let headers = seen.lock().expect("headers lock");
        assert_eq!(headers.len(), 1);
        headers[0]
            .get("traceparent")
            .and_then(|value| value.to_str().ok())
            .expect("traceparent injected")
            .to_string()
    };
    let mut parts = traceparent.split('-');
    assert_eq!(parts.next(), Some("00"));
    assert_eq!(parts.next(), Some(span.span_context.trace_id().to_string().as_str()));
    assert_eq!(parts.next(), Some(span.span_context.span_id().to_string().as_str()));
    let collected = telemetry.metrics().expect("metrics read");
    let (count, sum, bounds) =
        histogram_point(&collected, "http.client.request.duration", "downstream.test")
            .expect("duration recorded");
    assert_eq!(count, 1);
    assert!(sum > 0.0);
    // Boundaries in seconds, matching spectro-js: the SDK defaults are
    // millisecond-scale and would bucket every request together.
    assert_eq!(
        bounds,
        vec![0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0]
    );
    telemetry.reset();

    // A 500 from downstream keeps its span, with Error status.
    let service = ClientTelemetryLayer::new().with_metrics(&metrics).layer({
        let seen = Arc::clone(&seen);
        tower::service_fn(move |request: http::Request<()>| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap_or_else(PoisonError::into_inner).push(request.headers().clone());
                Ok::<_, std::convert::Infallible>(
                    http::Response::builder().status(500).body(()).expect("response"),
                )
            }
        })
    });
    let request =
        http::Request::builder().uri("http://downstream.test/boom").body(()).expect("request");
    let response = service.oneshot(request).await.expect("client call");
    assert_eq!(response.status(), 500);
    let spans = telemetry.spans().expect("spans read");
    let clients = client_spans(&spans);
    assert_eq!(clients.len(), 1);
    assert!(matches!(clients[0].status, Status::Error { .. }));
    assert_eq!(attr(clients[0], "error.type"), Some(&Value::String("500".into())));
    telemetry.shutdown().expect("shutdown");
}
