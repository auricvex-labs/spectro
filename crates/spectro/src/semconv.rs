//! HTTP server semantic conventions, framework-agnostic.
//!
//! Helpers that apply the standard HTTP server conventions using the
//! stable constants from `opentelemetry-semantic-conventions` (default
//! features only — nothing here needs the experimental `semconv_experimental`
//! feature). The entry point is [`record_http_server_exchange`]: give it a
//! finished [`HttpServerExchange`] and it creates the server span and
//! records one `http.server.request.duration` histogram measurement.
//!
//! This module is deliberately framework-agnostic: it takes plain values,
//! not a request type, so any server can use it. The tower/axum
//! middleware ([`crate::tower`], v1.1 S5) builds on these helpers: it
//! keeps one span live for the whole request and fills its attributes
//! from [`HttpServerExchange`] at the end, so the two stay in agreement.
//!
//! # Cardinality
//!
//! The span carries the full attribute set; the duration histogram carries
//! only the low-cardinality subset ([`HttpServerExchange::metric_attributes`]:
//! method, route, status code, scheme, error type). The route pattern is
//! the label — never the concrete URL, a user ID, or a request body, and
//! never `url.path` or `url.query`. One label value per route pattern is
//! the worst case.
//!
//! # Span names
//!
//! The conventions recommend naming the server span `{method} {route}`,
//! but `tracing` bakes the span name into static metadata, so a runtime
//! route cannot become the name. The span is therefore named the fixed
//! `"HTTP request"` and the method and route are attributes instead —
//! which is where backends group by anyway.

use std::borrow::Cow;
use std::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry_semantic_conventions::attribute::{
    CLIENT_ADDRESS, ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE,
    NETWORK_PROTOCOL_NAME, NETWORK_PROTOCOL_VERSION, SERVER_ADDRESS, SERVER_PORT, URL_SCHEME,
};
#[cfg(feature = "metrics")]
use opentelemetry_semantic_conventions::metric::HTTP_SERVER_REQUEST_DURATION;
use tracing::field;

#[cfg(feature = "metrics")]
use crate::metrics::Metrics;

/// Explicit bucket boundaries, in seconds, for the HTTP request-duration
/// histograms (`http.server.request.duration` and
/// `http.client.request.duration`).
///
/// The SDK default boundaries are millisecond-scale (`0, 5, 10, 25, ...`),
/// so a seconds-unit histogram built without boundaries puts every
/// realistic request in the first bucket and quantile interpolation over
/// the exported buckets reports seconds-scale nonsense (a p95 pinned
/// near 5 s). These match the boundaries spectro-js sets for the same
/// instrument, so both report comparable quantiles.
#[cfg(feature = "metrics")]
pub(crate) const HTTP_REQUEST_DURATION_BOUNDARIES: [f64; 14] =
    [0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0];

/// A finished HTTP server exchange, described the way the OpenTelemetry
/// HTTP semantic conventions describe it.
///
/// The route is the matched route pattern (`/users/{id}`), never the
/// concrete request URL (`/users/123`): the pattern is a bounded label,
/// the URL is not. There is deliberately no URL field on this type — a
/// caller cannot leak a high-cardinality value into the metric by
/// accident.
///
/// # Example
///
/// ```rust
/// use spectro::semconv::HttpServerExchange;
/// use std::time::Duration;
///
/// let exchange = HttpServerExchange::new("GET", "/users/{id}", 200, Duration::from_millis(12))
///     .with_scheme("https")
///     .with_server_address("127.0.0.1");
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct HttpServerExchange {
    method: String,
    route: String,
    status_code: u16,
    scheme: Option<String>,
    server_address: Option<String>,
    server_port: Option<u16>,
    client_address: Option<String>,
    protocol_name: Option<String>,
    protocol_version: Option<String>,
    error_type: Option<String>,
    duration: Duration,
}

impl HttpServerExchange {
    /// Creates an exchange for a finished request.
    ///
    /// `method` is the request method as sent (`GET`, `post`, … — the
    /// standard methods are normalised to upper case when recorded),
    /// `route` is the matched route pattern, `status_code` is the
    /// response status, and `duration` is the time the server spent on
    /// the exchange.
    pub fn new(
        method: impl Into<String>,
        route: impl Into<String>,
        status_code: u16,
        duration: Duration,
    ) -> Self {
        Self {
            method: method.into(),
            route: route.into(),
            status_code,
            scheme: None,
            server_address: None,
            server_port: None,
            client_address: None,
            protocol_name: None,
            protocol_version: None,
            error_type: None,
            duration,
        }
    }

    /// Sets the URL scheme (`http` or `https`).
    pub fn with_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.scheme = Some(scheme.into());
        self
    }

    /// Sets the server address the request was served on.
    pub fn with_server_address(mut self, address: impl Into<String>) -> Self {
        self.server_address = Some(address.into());
        self
    }

    /// Sets the server port the request was served on.
    pub fn with_server_port(mut self, port: u16) -> Self {
        self.server_port = Some(port);
        self
    }

    /// Sets the client address the request came from.
    pub fn with_client_address(mut self, address: impl Into<String>) -> Self {
        self.client_address = Some(address.into());
        self
    }

    /// Sets the network protocol name (`http`, `spdy`, …).
    pub fn with_protocol_name(mut self, name: impl Into<String>) -> Self {
        self.protocol_name = Some(name.into());
        self
    }

    /// Sets the network protocol version (`1.1`, `2`, …).
    pub fn with_protocol_version(mut self, version: impl Into<String>) -> Self {
        self.protocol_version = Some(version.into());
        self
    }

    /// Sets the error type for a failed exchange (for example `"timeout"`).
    ///
    /// Only set this when the exchange actually failed; a successful
    /// exchange has no error type.
    pub fn with_error_type(mut self, error_type: impl Into<String>) -> Self {
        self.error_type = Some(error_type.into());
        self
    }

    /// The time the server spent on the exchange.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// The request method, with the standard methods normalised to upper
    /// case so one method is one label value. Unknown methods are kept
    /// exactly as sent.
    #[must_use]
    pub fn normalized_method(&self) -> Cow<'_, str> {
        let upper = self.method.to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "CONNECT" | "OPTIONS" | "TRACE" | "PATCH"
        ) {
            Cow::Owned(upper)
        } else {
            Cow::Borrowed(self.method.as_str())
        }
    }

    /// The span attributes for this exchange, using the stable
    /// semantic-convention constant names.
    ///
    /// This is the full set: method, route, status code, scheme, server
    /// address and port, client address, protocol name and version, and
    /// error type when set. It never contains `url.path` or `url.query`.
    #[must_use]
    pub fn attributes(&self) -> Vec<KeyValue> {
        let mut attributes = vec![
            KeyValue::new(HTTP_REQUEST_METHOD, self.normalized_method().into_owned()),
            KeyValue::new(HTTP_ROUTE, self.route.clone()),
            KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(self.status_code)),
        ];
        if let Some(scheme) = &self.scheme {
            attributes.push(KeyValue::new(URL_SCHEME, scheme.clone()));
        }
        if let Some(address) = &self.server_address {
            attributes.push(KeyValue::new(SERVER_ADDRESS, address.clone()));
        }
        if let Some(port) = self.server_port {
            attributes.push(KeyValue::new(SERVER_PORT, i64::from(port)));
        }
        if let Some(address) = &self.client_address {
            attributes.push(KeyValue::new(CLIENT_ADDRESS, address.clone()));
        }
        if let Some(name) = &self.protocol_name {
            attributes.push(KeyValue::new(NETWORK_PROTOCOL_NAME, name.clone()));
        }
        if let Some(version) = &self.protocol_version {
            attributes.push(KeyValue::new(NETWORK_PROTOCOL_VERSION, version.clone()));
        }
        if let Some(error_type) = &self.error_type {
            attributes.push(KeyValue::new(ERROR_TYPE, error_type.clone()));
        }
        attributes
    }

    /// The low-cardinality attribute subset recorded on the
    /// `http.server.request.duration` histogram: method, route, status
    /// code, scheme, and error type when set.
    ///
    /// Server address, client address, and protocol stay off the metric:
    /// they belong on the span, where one more value costs nothing, not
    /// on a histogram, where every new combination is a new time series.
    #[must_use]
    pub fn metric_attributes(&self) -> Vec<KeyValue> {
        let mut attributes = vec![
            KeyValue::new(HTTP_REQUEST_METHOD, self.normalized_method().into_owned()),
            KeyValue::new(HTTP_ROUTE, self.route.clone()),
            KeyValue::new(HTTP_RESPONSE_STATUS_CODE, i64::from(self.status_code)),
        ];
        if let Some(scheme) = &self.scheme {
            attributes.push(KeyValue::new(URL_SCHEME, scheme.clone()));
        }
        if let Some(error_type) = &self.error_type {
            attributes.push(KeyValue::new(ERROR_TYPE, error_type.clone()));
        }
        attributes
    }
}

/// Creates the server span for a finished exchange.
///
/// The span is named the fixed `"HTTP request"` (see the module docs for
/// why the `{method} {route}` name is not possible) and carries the full
/// attribute set from [`HttpServerExchange::attributes`]. The span is
/// returned un-entered; drop it — or enter it first — and it is exported
/// with every attribute set.
///
/// # Example
///
/// ```rust
/// use spectro::semconv::{HttpServerExchange, http_server_span};
/// use std::time::Duration;
///
/// // With no subscriber installed this is a disabled span, and creating
/// // it is a no-op.
/// let exchange = HttpServerExchange::new("GET", "/users/{id}", 200, Duration::from_millis(12));
/// let span = http_server_span(&exchange);
/// drop(span);
/// ```
pub fn http_server_span(exchange: &HttpServerExchange) -> tracing::Span {
    // The macro needs string literals for field names, so these repeat
    // the constant values; the unit tests assert the recorded keys equal
    // the constants.
    let span = tracing::info_span!(
        "HTTP request",
        "http.request.method" = %exchange.normalized_method(),
        "http.route" = exchange.route.as_str(),
        "http.response.status_code" = i64::from(exchange.status_code),
        "url.scheme" = field::Empty,
        "server.address" = field::Empty,
        "server.port" = field::Empty,
        "client.address" = field::Empty,
        "network.protocol.name" = field::Empty,
        "network.protocol.version" = field::Empty,
        "error.type" = field::Empty,
    );
    if let Some(scheme) = &exchange.scheme {
        span.record("url.scheme", scheme.as_str());
    }
    if let Some(address) = &exchange.server_address {
        span.record("server.address", address.as_str());
    }
    if let Some(port) = exchange.server_port {
        span.record("server.port", i64::from(port));
    }
    if let Some(address) = &exchange.client_address {
        span.record("client.address", address.as_str());
    }
    if let Some(name) = &exchange.protocol_name {
        span.record("network.protocol.name", name.as_str());
    }
    if let Some(version) = &exchange.protocol_version {
        span.record("network.protocol.version", version.as_str());
    }
    if let Some(error_type) = &exchange.error_type {
        span.record("error.type", error_type.as_str());
    }
    span
}

/// Records a finished HTTP server exchange: the server span plus one
/// `http.server.request.duration` histogram measurement, in seconds.
///
/// The span is returned un-entered (see [`http_server_span`]); drop it to
/// export it. The histogram uses the low-cardinality attributes from
/// [`HttpServerExchange::metric_attributes`], so the route pattern — never
/// a URL, user ID, or request body — is the label.
///
/// The instrument is built from `metrics` on every call; on a hot path
/// where that shows up in profiles, hold a bound histogram built with
/// `Metrics::bound_histogram` instead and record the exchange's span and
/// duration separately.
///
/// # Example
///
/// ```rust
/// # #[cfg(feature = "metrics")]
/// # {
/// # use spectro::{Config, ExporterKind, MetricsConfig};
/// # use spectro::semconv::{HttpServerExchange, record_http_server_exchange};
/// # use std::time::Duration;
/// # let builder = Config::builder()
/// #     .service_name("doc-example")
/// #     .metrics(MetricsConfig::builder().exporter_kind(ExporterKind::Console).build());
/// # #[cfg(not(feature = "traces"))]
/// # let builder = builder.disable_tracing();
/// # #[cfg(not(feature = "logs"))]
/// # let builder = builder.disable_logging();
/// # let mut guard = builder.init()?;
/// # if let Some(metrics) = guard.metrics() {
/// let exchange = HttpServerExchange::new("GET", "/users/{id}", 200, Duration::from_millis(42));
/// let span = record_http_server_exchange(metrics, &exchange);
/// drop(span);
/// # }
/// # guard.shutdown()?;
/// # }
/// # Ok::<(), spectro::Error>(())
/// ```
#[cfg(feature = "metrics")]
pub fn record_http_server_exchange(
    metrics: &Metrics,
    exchange: &HttpServerExchange,
) -> tracing::Span {
    let span = http_server_span(exchange);
    metrics
        .histogram_builder(HTTP_SERVER_REQUEST_DURATION)
        .with_unit("s")
        .with_boundaries(HTTP_REQUEST_DURATION_BOUNDARIES.to_vec())
        .with_description("Duration of HTTP server requests")
        .build()
        .record(exchange.duration.as_secs_f64(), &exchange.metric_attributes());
    span
}

#[cfg(test)]
mod tests {
    use opentelemetry::Value;

    use super::*;

    fn full_exchange() -> HttpServerExchange {
        HttpServerExchange::new("get", "/users/{id}", 200, Duration::from_millis(42))
            .with_scheme("https")
            .with_server_address("127.0.0.1")
            .with_server_port(8080)
            .with_client_address("10.0.0.7")
            .with_protocol_name("http")
            .with_protocol_version("1.1")
    }

    fn value<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a Value> {
        attributes.iter().find(|kv| kv.key.as_str() == key).map(|kv| &kv.value)
    }

    #[test]
    fn standard_method_is_normalized_to_upper_case() {
        let exchange = HttpServerExchange::new("get", "/x", 200, Duration::from_millis(1));
        assert_eq!(exchange.normalized_method().as_ref(), "GET");
    }

    #[test]
    fn unknown_method_is_kept_as_sent() {
        let exchange = HttpServerExchange::new("PURGE", "/x", 200, Duration::from_millis(1));
        assert_eq!(exchange.normalized_method().as_ref(), "PURGE");
    }

    #[test]
    fn span_attributes_use_stable_names() {
        let attributes = full_exchange().attributes();
        assert_eq!(value(&attributes, HTTP_REQUEST_METHOD), Some(&Value::String("GET".into())));
        assert_eq!(value(&attributes, HTTP_ROUTE), Some(&Value::String("/users/{id}".into())));
        assert_eq!(value(&attributes, HTTP_RESPONSE_STATUS_CODE), Some(&Value::I64(200)));
        assert_eq!(value(&attributes, URL_SCHEME), Some(&Value::String("https".into())));
        assert_eq!(value(&attributes, SERVER_ADDRESS), Some(&Value::String("127.0.0.1".into())));
        assert_eq!(value(&attributes, SERVER_PORT), Some(&Value::I64(8080)));
        assert_eq!(value(&attributes, CLIENT_ADDRESS), Some(&Value::String("10.0.0.7".into())));
        assert_eq!(value(&attributes, NETWORK_PROTOCOL_NAME), Some(&Value::String("http".into())));
        assert_eq!(
            value(&attributes, NETWORK_PROTOCOL_VERSION),
            Some(&Value::String("1.1".into()))
        );
    }

    #[test]
    fn span_attributes_never_carry_a_url() {
        let attributes = full_exchange().attributes();
        assert!(value(&attributes, "url.path").is_none());
        assert!(value(&attributes, "url.query").is_none());
    }

    #[test]
    fn metric_attributes_stay_low_cardinality() {
        let attributes = full_exchange().metric_attributes();
        let keys: Vec<&str> = attributes.iter().map(|kv| kv.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["http.request.method", "http.route", "http.response.status_code", "url.scheme",]
        );
        let failed = full_exchange().with_error_type("timeout").metric_attributes();
        assert_eq!(value(&failed, ERROR_TYPE), Some(&Value::String("timeout".into())));
    }
}
