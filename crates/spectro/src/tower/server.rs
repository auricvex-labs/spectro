//! HTTP server middleware: [`TelemetryLayer`].
//!
//! One server span per request, the `http.server.request.duration`
//! histogram, and the `http.server.active_requests` gauge. The span is
//! created when the request arrives — so handler logs land in it — and
//! its attributes are recorded from the finished [`HttpServerExchange`]
//! exactly once, when the response arrives; see the parent module docs
//! for why the span is not built by `http_server_span`.
//!
//! [`HttpServerExchange`]: crate::semconv::HttpServerExchange

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::extract::MatchedPath;
use http::{Request, Response};
use opentelemetry::KeyValue;
use opentelemetry::metrics::{Histogram, UpDownCounter};
use opentelemetry_semantic_conventions::attribute::{
    HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, URL_SCHEME,
};
use opentelemetry_semantic_conventions::metric::{
    HTTP_SERVER_ACTIVE_REQUESTS, HTTP_SERVER_REQUEST_DURATION,
};
use tower::{Layer, Service};
use tracing::{Instrument, Span, field};

use crate::metrics::Metrics;
use crate::semconv::{HTTP_REQUEST_DURATION_BOUNDARIES, HttpServerExchange};
use crate::span::SpanExt;
use crate::tower::headers::extract_context;
use crate::tower::{ActiveGuard, protocol_version, record_attributes};

/// The instruments a [`TelemetryLayer`] holds when a [`Metrics`] handle
/// was attached: the duration histogram and the active-requests gauge,
/// built once so the hot path never builds an instrument per request.
#[derive(Clone, Debug)]
struct Instruments {
    /// `http.server.request.duration`, in seconds.
    duration: Histogram<f64>,
    /// `http.server.active_requests`, in requests.
    active: UpDownCounter<i64>,
}

/// A tower `Layer` that instruments HTTP servers, axum included.
///
/// The layer is cheap to clone: the instruments are cheap handles, and
/// the metrics handle is only borrowed while building them.
///
/// # Example
///
/// ```rust
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use spectro::tower::TelemetryLayer;
/// use tower::{Layer, Service};
///
/// let mut service = TelemetryLayer::new().layer(tower::service_fn(
///     |_request: http::Request<()>| async {
///         Ok::<_, std::convert::Infallible>(http::Response::new(()))
///     },
/// ));
/// let request = http::Request::builder().uri("/users/123").body(())?;
/// let response = service.call(request).await?;
/// assert_eq!(response.status(), 200);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct TelemetryLayer {
    instruments: Option<Instruments>,
}

impl TelemetryLayer {
    /// Creates a layer that records spans only: no histogram, no gauge.
    ///
    /// Attach a metrics handle with [`TelemetryLayer::with_metrics`] to
    /// record those too.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the duration histogram and the active-requests gauge as
    /// well as spans, using `metrics`.
    #[must_use]
    pub fn with_metrics(mut self, metrics: &Metrics) -> Self {
        self.instruments = Some(Instruments {
            duration: metrics
                .histogram_builder(HTTP_SERVER_REQUEST_DURATION)
                .with_unit("s")
                .with_boundaries(HTTP_REQUEST_DURATION_BOUNDARIES.to_vec())
                .with_description("Duration of HTTP server requests")
                .build(),
            active: metrics
                .up_down_counter_builder(HTTP_SERVER_ACTIVE_REQUESTS)
                .with_unit("{request}")
                .with_description("Number of active HTTP server requests")
                .build(),
        });
        self
    }
}

impl<S> Layer<S> for TelemetryLayer {
    type Service = TelemetryService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        TelemetryService { inner, instruments: self.instruments.clone() }
    }
}

/// The `Service` produced by [`TelemetryLayer`].
///
/// Created by [`TelemetryLayer::layer`]; construct it that way rather
/// than directly.
#[derive(Clone, Debug)]
pub struct TelemetryService<S> {
    inner: S,
    instruments: Option<Instruments>,
}

/// The request facts the span and the metrics need, captured before the
/// request is handed to the inner service.
#[derive(Clone, Debug)]
struct Facts {
    /// Request method, as sent.
    method: String,
    /// Matched route template, when the router supplied one.
    route: Option<String>,
    /// URL scheme, `http` when the request carries none.
    scheme: String,
    /// Request authority (host and port), when present.
    authority: Option<http::uri::Authority>,
    /// HTTP version of the request.
    version: http::Version,
}

impl Facts {
    /// Captures the facts from a request.
    fn from<ReqBody>(request: &Request<ReqBody>) -> Self {
        Self {
            method: request.method().to_string(),
            route: request
                .extensions()
                .get::<MatchedPath>()
                .map(|matched| matched.as_str().to_string()),
            scheme: request.uri().scheme_str().unwrap_or("http").to_string(),
            authority: request.uri().authority().cloned(),
            version: request.version(),
        }
    }
}

/// Builds the finished exchange for `facts`: the route pattern, never
/// the concrete URL, and no client address — a generic tower service
/// has no peer address to report.
fn exchange(facts: &Facts, status: u16, duration: Duration) -> HttpServerExchange {
    let mut exchange = HttpServerExchange::new(
        facts.method.as_str(),
        facts.route.as_deref().unwrap_or("unknown"),
        status,
        duration,
    )
    .with_scheme(facts.scheme.as_str())
    .with_protocol_name("http")
    .with_protocol_version(protocol_version(facts.version));
    if let Some(authority) = &facts.authority {
        exchange = exchange.with_server_address(authority.host());
        if let Some(port) = authority.port_u16() {
            exchange = exchange.with_server_port(port);
        }
    }
    exchange
}

/// Finishes a request that produced a response: records the exchange's
/// attributes on the span, marks 5xx responses as errors, and records
/// the duration histogram.
fn finish_ok<ResBody>(
    span: &Span,
    instruments: Option<&Instruments>,
    response: Response<ResBody>,
    facts: &Facts,
    duration: Duration,
) -> Response<ResBody> {
    let status = response.status().as_u16();
    let mut finished = exchange(facts, status, duration);
    if status >= 500 {
        finished = finished.with_error_type(status.to_string());
    }
    record_attributes(span, &finished.attributes());
    if status >= 500 {
        span.set_error(&format!("HTTP {status}"));
    }
    if let Some(instruments) = instruments {
        instruments.duration.record(duration.as_secs_f64(), &finished.metric_attributes());
    }
    response
}

/// Finishes a request whose inner service failed: there is no response
/// status to record, so the histogram is skipped, and the span carries
/// the error type name and an Error status instead.
fn finish_err<E>(span: &Span, facts: &Facts, duration: Duration) {
    let finished = exchange(facts, 0, duration);
    let attributes: Vec<KeyValue> = finished
        .attributes()
        .into_iter()
        .filter(|attribute| attribute.key.as_str() != HTTP_RESPONSE_STATUS_CODE)
        .collect();
    record_attributes(span, &attributes);
    span.record("error.type", std::any::type_name::<E>());
    span.set_error(std::any::type_name::<E>());
}

impl<S, ReqBody, ResBody> Service<Request<ReqBody>> for TelemetryService<S>
where
    S: Service<Request<ReqBody>, Response = Response<ResBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ReqBody: Send + 'static,
    ResBody: Send + 'static,
{
    type Response = Response<ResBody>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<ReqBody>) -> Self::Future {
        let facts = Facts::from(&request);
        let parent = extract_context(request.headers());
        let start = Instant::now();
        let instruments = self.instruments.clone();
        // The gauge attributes are fixed here — method and scheme only —
        // so the decrement at the end lands on the same series as the
        // increment, even though the route and status are only known
        // later.
        let gauge_attributes = vec![
            KeyValue::new(HTTP_REQUEST_METHOD, facts.method.clone()),
            KeyValue::new(URL_SCHEME, facts.scheme.clone()),
        ];
        if let Some(instruments) = &instruments {
            instruments.active.add(1, &gauge_attributes);
        }
        let active = ActiveGuard::new(
            instruments.as_ref().map(|instruments| instruments.active.clone()),
            gauge_attributes,
        );
        // Attach the extracted parent while the span is created, so the
        // request span becomes its child; the guard is dropped right
        // after, the span itself is what the request runs under.
        let span = {
            let _parent_guard = parent.attach();
            tracing::info_span!(
                "HTTP request",
                "otel.kind" = "server",
                "http.request.method" = field::Empty,
                "http.route" = field::Empty,
                "http.response.status_code" = field::Empty,
                "url.scheme" = field::Empty,
                "server.address" = field::Empty,
                "server.port" = field::Empty,
                "client.address" = field::Empty,
                "network.protocol.name" = field::Empty,
                "network.protocol.version" = field::Empty,
                "error.type" = field::Empty,
            )
        };
        let span_handle = span.clone();
        let mut inner = self.inner.clone();
        let future = async move {
            let _active = active;
            let outcome = inner.call(request).await;
            let duration = start.elapsed();
            match outcome {
                Ok(response) => {
                    Ok(finish_ok(&span_handle, instruments.as_ref(), response, &facts, duration))
                }
                Err(error) => {
                    finish_err::<S::Error>(&span_handle, &facts, duration);
                    Err(error)
                }
            }
        };
        Box::pin(future.instrument(span))
    }
}
