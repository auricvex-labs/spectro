//! HTTP client middleware: [`ClientTelemetryLayer`].
//!
//! One client span per outgoing request, the
//! `http.client.request.duration` histogram, and the
//! `http.client.active_requests` gauge, over any tower service that speaks
//! `http::Request`/`http::Response`. The client span's own context is
//! injected into the outgoing headers, so the downstream service becomes
//! a child of the client span.
//!
//! This wraps tower services, not `reqwest::Client` — reqwest is not a
//! tower `Service`, so there is nothing for a tower layer to wrap. See
//! the parent module docs for the reqwest and sqlx guidance.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::{Request, Response};
use opentelemetry::KeyValue;
use opentelemetry::metrics::{Histogram, UpDownCounter};
use opentelemetry_semantic_conventions::attribute::{
    ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, NETWORK_PROTOCOL_NAME,
    NETWORK_PROTOCOL_VERSION, SERVER_ADDRESS, SERVER_PORT, URL_SCHEME,
};
use opentelemetry_semantic_conventions::metric::{
    HTTP_CLIENT_ACTIVE_REQUESTS, HTTP_CLIENT_REQUEST_DURATION,
};
use tower::{Layer, Service};
use tracing::{Instrument, Span, field};
use tracing_opentelemetry::OpenTelemetrySpanExt;

use crate::metrics::Metrics;
use crate::semconv::HTTP_REQUEST_DURATION_BOUNDARIES;
use crate::span::SpanExt;
use crate::tower::headers::inject_context;
use crate::tower::{ActiveGuard, protocol_version, record_attributes};

/// The instruments a [`ClientTelemetryLayer`] holds when a [`Metrics`]
/// handle was attached: the duration histogram and the active-requests
/// gauge, built once so the hot path never builds an instrument per
/// request.
#[derive(Clone, Debug)]
struct Instruments {
    /// `http.client.request.duration`, in seconds.
    duration: Histogram<f64>,
    /// `http.client.active_requests`, in requests.
    active: UpDownCounter<i64>,
}

/// A tower `Layer` that instruments outgoing HTTP requests.
///
/// The layer is cheap to clone: the instruments are cheap handles, and
/// the metrics handle is only borrowed while building them.
///
/// # Example
///
/// ```rust
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use spectro::tower::ClientTelemetryLayer;
/// use tower::{Layer, Service};
///
/// let mut service = ClientTelemetryLayer::new().layer(tower::service_fn(
///     |_request: http::Request<()>| async {
///         Ok::<_, std::convert::Infallible>(http::Response::new(()))
///     },
/// ));
/// let request = http::Request::builder().uri("http://example.test/").body(())?;
/// let response = service.call(request).await?;
/// assert_eq!(response.status(), 200);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct ClientTelemetryLayer {
    instruments: Option<Instruments>,
}

impl ClientTelemetryLayer {
    /// Creates a layer that records spans only: no histogram, no gauge.
    ///
    /// Attach a metrics handle with [`ClientTelemetryLayer::with_metrics`]
    /// to record those too.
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
                .histogram_builder(HTTP_CLIENT_REQUEST_DURATION)
                .with_unit("s")
                .with_boundaries(HTTP_REQUEST_DURATION_BOUNDARIES.to_vec())
                .with_description("Duration of HTTP client requests")
                .build(),
            active: metrics
                .up_down_counter_builder(HTTP_CLIENT_ACTIVE_REQUESTS)
                .with_unit("{request}")
                .with_description("Number of active HTTP client requests")
                .build(),
        });
        self
    }
}

impl<S> Layer<S> for ClientTelemetryLayer {
    type Service = ClientTelemetryService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ClientTelemetryService { inner, instruments: self.instruments.clone() }
    }
}

/// The `Service` produced by [`ClientTelemetryLayer`].
///
/// Created by [`ClientTelemetryLayer::layer`]; construct it that way
/// rather than directly.
#[derive(Clone, Debug)]
pub struct ClientTelemetryService<S> {
    inner: S,
    instruments: Option<Instruments>,
}

/// The request facts the span and the metrics need, captured before the
/// request is handed to the inner service.
#[derive(Clone, Debug)]
struct Facts {
    /// Request method, as sent.
    method: String,
    /// URL scheme, `http` when the request carries none.
    scheme: String,
    /// Destination host, when the request URI carries an authority.
    server_address: Option<String>,
    /// Destination port, when the authority carries one.
    server_port: Option<u16>,
    /// HTTP version of the request.
    version: http::Version,
}

impl Facts {
    /// Captures the facts from a request.
    fn from<ReqBody>(request: &Request<ReqBody>) -> Self {
        let authority = request.uri().authority();
        Self {
            method: request.method().to_string(),
            scheme: request.uri().scheme_str().unwrap_or("http").to_string(),
            server_address: authority.map(|authority| authority.host().to_string()),
            server_port: authority.and_then(http::uri::Authority::port_u16),
            version: request.version(),
        }
    }
}

/// The span attributes for a finished client exchange.
///
/// The concrete URL path is deliberately absent: the destination host is
/// a bounded label, the path is not. The metric subset is these
/// attributes without the port.
fn attributes(facts: &Facts, status: Option<u16>, error_type: Option<&str>) -> Vec<KeyValue> {
    let mut attributes = vec![
        KeyValue::new(HTTP_REQUEST_METHOD, facts.method.clone()),
        KeyValue::new(URL_SCHEME, facts.scheme.clone()),
    ];
    if let Some(address) = &facts.server_address {
        attributes.push(KeyValue::new(SERVER_ADDRESS, address.clone()));
    }
    if let Some(port) = facts.server_port {
        attributes.push(KeyValue::new(SERVER_PORT, i64::from(port)));
    }
    attributes.push(KeyValue::new(NETWORK_PROTOCOL_NAME, "http"));
    attributes.push(KeyValue::new(NETWORK_PROTOCOL_VERSION, protocol_version(facts.version)));
    if let Some(status) = status {
        attributes.push(KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(status)));
    }
    if let Some(error_type) = error_type {
        attributes.push(KeyValue::new(ERROR_TYPE, error_type.to_string()));
    }
    attributes
}

/// Finishes a request that produced a response: records the attributes
/// on the span, marks 5xx responses as errors, and records the duration
/// histogram (without the port, which is not a metric label).
fn finish_ok<ResBody>(
    span: &Span,
    instruments: Option<&Instruments>,
    response: Response<ResBody>,
    facts: &Facts,
    duration: Duration,
) -> Response<ResBody> {
    let status = response.status().as_u16();
    let error_type = if status >= 500 { Some(status.to_string()) } else { None };
    let attrs = attributes(facts, Some(status), error_type.as_deref());
    record_attributes(span, &attrs);
    if status >= 500 {
        span.set_error(&format!("HTTP {status}"));
    }
    if let Some(instruments) = instruments {
        let metric_attributes: Vec<KeyValue> = attrs
            .iter()
            .filter(|attribute| attribute.key.as_str() != SERVER_PORT)
            .cloned()
            .collect();
        instruments.duration.record(duration.as_secs_f64(), &metric_attributes);
    }
    response
}

/// Finishes a request whose inner service failed: there is no response
/// status to record, so the histogram is skipped, and the span carries
/// the error type name and an Error status instead.
fn finish_err<E>(span: &Span, facts: &Facts) {
    let attrs = attributes(facts, None, None);
    record_attributes(span, &attrs);
    span.record("error.type", std::any::type_name::<E>());
    span.set_error(std::any::type_name::<E>());
}

impl<S, ReqBody, ResBody> Service<Request<ReqBody>> for ClientTelemetryService<S>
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

    fn call(&mut self, mut request: Request<ReqBody>) -> Self::Future {
        let facts = Facts::from(&request);
        let start = Instant::now();
        let instruments = self.instruments.clone();
        // The gauge attributes are fixed here — method and destination
        // host only — so the decrement at the end lands on the same
        // series as the increment.
        let mut gauge_attributes = vec![KeyValue::new(HTTP_REQUEST_METHOD, facts.method.clone())];
        if let Some(address) = &facts.server_address {
            gauge_attributes.push(KeyValue::new(SERVER_ADDRESS, address.clone()));
        }
        if let Some(instruments) = &instruments {
            instruments.active.add(1, &gauge_attributes);
        }
        let active = ActiveGuard::new(
            instruments.as_ref().map(|instruments| instruments.active.clone()),
            gauge_attributes,
        );
        let span = tracing::info_span!(
            "HTTP client request",
            "otel.kind" = "client",
            "http.request.method" = field::Empty,
            "server.address" = field::Empty,
            "server.port" = field::Empty,
            "url.scheme" = field::Empty,
            "http.response.status_code" = field::Empty,
            "error.type" = field::Empty,
            "network.protocol.name" = field::Empty,
            "network.protocol.version" = field::Empty,
        );
        // Inject the client span's own context, so the downstream service
        // becomes a child of this span rather than of whatever span made
        // the call.
        inject_context(&span.context(), request.headers_mut());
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
                    finish_err::<S::Error>(&span_handle, &facts);
                    Err(error)
                }
            }
        };
        Box::pin(future.instrument(span))
    }
}
