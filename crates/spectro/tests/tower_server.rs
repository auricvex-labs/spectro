//! Tower/axum server middleware tests through the public API.
//!
//! One test only: the global subscriber can only be installed once per
//! process, and each test file is its own process. Phases run in order
//! with `reset()` between them, so each phase asserts on exactly the
//! spans, logs, and metrics its own requests produced.

#![cfg(all(feature = "tower", feature = "test", feature = "logs"))]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use opentelemetry::Value;
use opentelemetry::trace::{SpanKind, Status};
use opentelemetry_sdk::metrics::data::{
    AggregatedMetrics, Metric, MetricData, ResourceMetrics, ScopeMetrics, SumDataPoint,
};
use opentelemetry_sdk::trace::SpanData;
use spectro::TestTelemetry;
use spectro::tower::TelemetryLayer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, oneshot};
use tower::{Layer, ServiceExt};

/// One span attribute, if present.
fn attr<'a>(span: &'a SpanData, key: &str) -> Option<&'a Value> {
    span.attributes.iter().find(|kv| kv.key.as_str() == key).map(|kv| &kv.value)
}

/// How many times `key` appears on the span (a field recorded twice
/// would show up twice in the exported attributes).
fn attr_count(span: &SpanData, key: &str) -> usize {
    span.attributes.iter().filter(|kv| kv.key.as_str() == key).count()
}

/// The server spans captured so far.
fn server_spans(spans: &[SpanData]) -> Vec<&SpanData> {
    spans.iter().filter(|span| span.name.as_ref() == "HTTP request").collect()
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
/// with `route`, if one was recorded.
fn histogram_point(
    collected: &[ResourceMetrics],
    name: &str,
    route: &str,
) -> Option<(u64, f64, Vec<f64>)> {
    let metric = find_metric(collected, name)?;
    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
        return None;
    };
    histogram
        .data_points()
        .find(|point| {
            point.attributes().any(|kv| {
                kv.key.as_str() == "http.route"
                    && matches!(&kv.value, Value::String(value) if value.as_ref() == route)
            })
        })
        .map(|point| (point.count(), point.sum(), point.bounds().collect()))
}

/// The total of the active-requests gauge across its points, if any
/// point was recorded.
fn active_total(collected: &[ResourceMetrics], name: &str) -> Option<i64> {
    let metric = find_metric(collected, name)?;
    let AggregatedMetrics::I64(MetricData::Sum(sum)) = metric.data() else {
        return None;
    };
    Some(sum.data_points().map(SumDataPoint::value).sum())
}

/// A minimal HTTP/1.1 client: sends one request, returns status + body.
///
/// Returns `Err` on any I/O failure; callers unwrap it in the test body,
/// where `expect` is allowed.
async fn http_get(
    port: u16,
    path: &str,
    traceparent: Option<&str>,
) -> Result<(u16, String), Box<dyn std::error::Error + Send + Sync>> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
    let trace_header = traceparent
        .map(|traceparent| format!("traceparent: {traceparent}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "GET {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n{trace_header}\r\n"
    );
    stream.write_all(request.as_bytes()).await?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let text = String::from_utf8_lossy(&raw);
    let status: u16 = text.split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    Ok((status, body))
}

async fn user() -> &'static str {
    tracing::info!("inside handler");
    "user ok"
}

async fn boom() -> (StatusCode, &'static str) {
    (StatusCode::INTERNAL_SERVER_ERROR, "boom")
}

/// One test function holds all four phases: the global subscriber can
/// only be installed once per process, so the phases cannot be separate
/// `#[test]` functions. That makes it longer than clippy's 100-line
/// default for a function.
#[allow(clippy::too_many_lines)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tower_server_middleware() {
    let mut telemetry = TestTelemetry::init_test().expect("harness builds");
    opentelemetry::global::set_text_map_propagator(
        opentelemetry_sdk::propagation::TraceContextPropagator::new(),
    );
    let metrics = telemetry.metrics_handle().expect("metrics handle").clone();

    // The slow route signals when its handler starts, then waits for the
    // test to release it, so the gauge can be read mid-request.
    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
    let release_rx = Arc::new(Mutex::new(Some(release_rx)));
    let slow = {
        let entered_tx = Arc::clone(&entered_tx);
        let release_rx = Arc::clone(&release_rx);
        move || {
            let entered_tx = Arc::clone(&entered_tx);
            let release_rx = Arc::clone(&release_rx);
            async move {
                let entered = entered_tx.lock().await.take();
                if let Some(tx) = entered {
                    let _ = tx.send(());
                }
                let release = release_rx.lock().await.take();
                if let Some(rx) = release {
                    let _ = rx.await;
                }
                "slow-ok"
            }
        }
    };
    let app = Router::new()
        .route("/users/{id}", get(user))
        .route("/boom", get(boom))
        .route("/slow", get(slow))
        .layer(TelemetryLayer::new().with_metrics(&metrics));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });

    // Phase A: a successful request with an incoming traceparent.
    let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let (status, body) = http_get(port, "/users/123", Some(traceparent)).await.expect("request");
    assert_eq!(status, 200);
    assert_eq!(body, "user ok");
    let spans = telemetry.spans().expect("spans read");
    let servers = server_spans(&spans);
    assert_eq!(servers.len(), 1, "one server span, got {}", servers.len());
    let span = servers[0];
    assert_eq!(span.span_context.trace_id().to_string(), "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(span.parent_span_id.to_string(), "00f067aa0ba902b7");
    assert_eq!(span.span_kind, SpanKind::Server);
    assert!(matches!(span.status, Status::Unset));
    assert_eq!(attr(span, "http.request.method"), Some(&Value::String("GET".into())));
    assert_eq!(attr(span, "http.route"), Some(&Value::String("/users/{id}".into())));
    assert_eq!(attr(span, "http.response.status_code"), Some(&Value::I64(200)));
    assert_eq!(attr_count(span, "http.response.status_code"), 1);
    assert!(attr(span, "url.path").is_none());
    let log =
        telemetry.log_with_message("inside handler").expect("logs read").expect("handler log");
    let log_context = log.record.trace_context().expect("log has a trace context");
    assert_eq!(log_context.trace_id, span.span_context.trace_id());
    assert_eq!(log_context.span_id, span.span_context.span_id());
    let collected = telemetry.metrics().expect("metrics read");
    let (count, sum, bounds) =
        histogram_point(&collected, "http.server.request.duration", "/users/{id}")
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

    // Phase B: an error response keeps its span, with Error status.
    let (status, _) = http_get(port, "/boom", None).await.expect("request");
    assert_eq!(status, 500);
    let spans = telemetry.spans().expect("spans read");
    let servers = server_spans(&spans);
    assert_eq!(servers.len(), 1);
    let span = servers[0];
    assert!(matches!(span.status, Status::Error { .. }));
    assert_eq!(attr(span, "error.type"), Some(&Value::String("500".into())));
    assert_eq!(attr(span, "http.route"), Some(&Value::String("/boom".into())));
    let collected = telemetry.metrics().expect("metrics read");
    assert_eq!(
        histogram_point(&collected, "http.server.request.duration", "/boom").map(|point| point.0),
        Some(1)
    );
    telemetry.reset();

    // Phase C: the gauge is 1 mid-request and 0 after it.
    let request = tokio::spawn(http_get(port, "/slow", None));
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("slow handler entered")
        .expect("entered signal");
    let collected = telemetry.metrics().expect("metrics read");
    assert_eq!(active_total(&collected, "http.server.active_requests"), Some(1));
    release_tx.send(()).expect("release the slow handler");
    let (status, body) = request.await.expect("request task").expect("request");
    assert_eq!(status, 200);
    assert_eq!(body, "slow-ok");
    let collected = telemetry.metrics().expect("metrics read");
    assert_eq!(active_total(&collected, "http.server.active_requests"), Some(0));
    telemetry.reset();

    // Phase D: without a matched route — and without metrics — the
    // request is still one span, labelled "unknown".
    let bare =
        TelemetryLayer::new().layer(tower::service_fn(|_request: http::Request<()>| async {
            Ok::<_, std::convert::Infallible>(http::Response::new(()))
        }));
    let request = http::Request::builder().uri("/anything/123").body(()).expect("request");
    let response = bare.oneshot(request).await.expect("bare call");
    assert_eq!(response.status(), 200);
    let spans = telemetry.spans().expect("spans read");
    let servers = server_spans(&spans);
    assert_eq!(servers.len(), 1);
    assert_eq!(attr(servers[0], "http.route"), Some(&Value::String("unknown".into())));
    telemetry.shutdown().expect("shutdown");
}
