//! Metrics handle built on the OpenTelemetry SDK.
//!
//! Provides a [`Metrics`] handle for creating instruments and managing
//! the meter provider lifecycle. The default meter uses the `spectro`
//! instrumentation scope; callers that need their own scope should call
//! [`Metrics::meter`] first and build instruments from that meter.
//!
//! # Instruments
//!
//! Synchronous instruments ([`Metrics::counter`], [`Metrics::histogram`],
//! ...) record on the calling thread. Use the `*_builder` methods
//! ([`Metrics::counter_builder`], [`Metrics::histogram_builder`], ...)
//! when an instrument needs a unit or description: units follow the
//! semantic conventions (`s` for durations, `By` for bytes, `1` for
//! dimensionless counts).
//!
//! Observable instruments ([`Metrics::observable_counter`],
//! [`Metrics::observable_gauge`], ...) report through a callback that
//! runs when a reader collects. Keep the returned handle alive for as
//! long as observations should be collected; dropping it unregisters
//! the callback. For an observable with a unit or description, build it
//! from a meter directly: `metrics.meter("scope").u64_observable_gauge(..)`
//! supports `with_unit` and `with_description` before `build()`.
//!
//! # Bound instruments
//!
//! [`Bound`] pairs an instrument with a fixed attribute set, so hot
//! paths record without rebuilding attributes on every call: the
//! attributes are converted once, at bind time. OpenTelemetry
//! instruments are already cheap clones, so a bound handle is purely
//! that cached attribute set plus the instrument — no new aggregation,
//! no background work. Build one with the [`Metrics::bound_counter`]
//! family, or with [`Bound::new`] for an instrument built any other
//! way (a described instrument, or one from a named meter).
//!
//! # Views and cardinality
//!
//! Views ([`crate::config::View`], configured with [`crate::config::MetricsConfigBuilder::view`])
//! select instruments by name and kind and reshape their exported
//! stream: rename, description, unit, attribute allowlist, aggregation,
//! and a cardinality limit. The cardinality limit defaults to 2000
//! distinct attribute combinations per stream; beyond it, further
//! combinations fold into one overflow point marked
//! `otel.metric.overflow=true`. A global limit
//! ([`crate::config::MetricsConfigBuilder::cardinality_limit`]) applies to every view's
//! stream unless the view sets its own; instruments matching no view
//! keep the SDK default of 2000, because SDK 0.33 has no global limit
//! knob — the limit lives per stream.
//!
//! # Exemplars
//!
//! SDK 0.33 never attaches exemplars: there is no exemplar-filter API
//! (no `ExemplarFilter` type, and `OTEL_METRICS_EXEMPLAR_FILTER` is not
//! read — neither by spectro nor anywhere in the SDK), and every internal
//! aggregator hardcodes
//! an empty exemplar list. There is therefore no exemplar configuration
//! to set — and no dead builder field for one. When the SDK gains a
//! filter, spectro will default it to trace-based, keeping only the
//! `trace_id`/`span_id` labels and a label budget of 128 code points.
//!
//! # `metrics`-crate bridge
//!
//! [`MetricsRecorder`] implements the `metrics` crate's `Recorder`, so
//! existing `counter!`/`gauge!`/`histogram!` call sites record into
//! OpenTelemetry instruments. Install it globally with
//! [`Metrics::install_metrics_recorder`], or scope it to one closure
//! with `metrics::with_local_recorder`. See [`MetricsRecorder`] for the
//! mapping rules.
//!
//! # Example
//!
//! ```rust
//! use spectro::{Config, ExporterKind, MetricsConfig};
//!
//! let mut guard = Config::builder()
//!     .service_name("doc-example")
//!     .disable_logging()
//!     .metrics(
//!         MetricsConfig::builder()
//!             .exporter_kind(ExporterKind::Console)
//!             .build(),
//!     )
//!     .init()?;
//! // The Console kind builds a handle without an endpoint, so this is
//! // `Some` here; in general, handle the `None` case.
//! if let Some(metrics) = guard.metrics() {
//!     // A duration histogram with the semantic-conventions unit (`s`) and a
//!     // description, built with the instrument builder. Boundaries are in
//!     // the instrument's unit: the SDK defaults are millisecond-scale, so
//!     // a seconds histogram without them buckets every request together.
//!     let requests = metrics
//!         .histogram_builder("http.server.request.duration")
//!         .with_unit("s")
//!         .with_boundaries(vec![
//!             0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
//!         ])
//!         .with_description("Duration of HTTP server requests")
//!         .build();
//!     requests.record(0.042, &[]);
//! }
//!
//! guard.shutdown()?;
//! # Ok::<(), spectro::Error>(())
//! ```

mod bridge;
#[cfg(test)]
mod tests;

pub(crate) mod provider;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

pub use bridge::MetricsRecorder;
use opentelemetry::KeyValue;
use opentelemetry::metrics::{
    AsyncInstrument, Counter, Gauge, Histogram, HistogramBuilder, InstrumentBuilder, Meter,
    MeterProvider, ObservableCounter, ObservableGauge, ObservableUpDownCounter, UpDownCounter,
};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
use provider::provider_builder;

use crate::config::{Config, ExporterKind, MetricsConfig};
use crate::error::{Error, Result};
#[cfg(feature = "prometheus")]
use crate::prometheus::Scraper;
use crate::redaction::{Redactor, redact_attributes};

/// Metrics provider handle.
///
/// Holds the underlying [`SdkMeterProvider`] and a default [`Meter`] in
/// the `spectro` scope. Cloning is cheap: the provider is `Arc`-wrapped and
/// the meter is itself a cheap handle.
///
/// Label values recorded through this handle's `bound_*` constructors
/// and the [`MetricsRecorder`] bridge are redacted with the configured
/// redactor before they reach the provider. Instruments built directly
/// from [`Metrics::meter`] are raw `OTel` instruments: redact their
/// labels yourself with [`Metrics::redacted_attributes`].
#[derive(Clone)]
pub struct Metrics {
    provider: Arc<SdkMeterProvider>,
    meter: Meter,
    /// The redactor applied to bound-instrument labels and bridge labels.
    redactor: Arc<dyn Redactor>,
    /// The scrape renderer, present only for the Prometheus kind.
    #[cfg(feature = "prometheus")]
    scraper: Option<Scraper>,
}

impl fmt::Debug for Metrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `Meter` does not implement `Debug`, so the fields' internals
        // cannot be printed; the struct name alone is the stable output.
        f.debug_struct("Metrics").finish_non_exhaustive()
    }
}

impl Metrics {
    /// Creates a metrics handle from configuration and a resource.
    ///
    /// For the `otlp` kind, builds the metric exporter, a periodic reader
    /// using the configured export interval (builder, then
    /// `OTEL_METRIC_EXPORT_INTERVAL`, then 60s), and the meter provider.
    /// For the `console` kind the provider is built with the stdout
    /// exporter on a periodic reader, printing measurements to stdout on
    /// the configured export interval. For the `prometheus`
    /// kind the provider is built with the Prometheus exporter as its
    /// reader, and the handle keeps the scraper the handler and the
    /// standalone listener render from (see the `prometheus` module).
    ///
    /// Views from the metrics config are applied to the provider in
    /// every case; an invalid view fails here with
    /// [`Error::invalid_config`] naming the view, instead of being
    /// silently dropped when the first instrument is created.
    ///
    /// # Errors
    ///
    /// Returns [`Error::invalid_config`] when metrics are not configured,
    /// when the kind is `otlp` and no exporter is configured, when no
    /// transport feature (`otlp-http`, `otlp-grpc`, or `otlp-json`) is
    /// enabled, when the kind is `prometheus` and the `prometheus` cargo
    /// feature is off, or when a configured view is rejected by the SDK.
    /// Returns an exporter-build error when the exporter cannot be
    /// constructed.
    pub(crate) fn new(config: &Config, resource: Resource) -> Result<Self> {
        let metrics_config: &MetricsConfig = config
            .metrics
            .as_ref()
            .ok_or_else(|| Error::invalid_config("metrics", "metrics are not configured"))?;
        match metrics_config.exporter_kind.unwrap_or(ExporterKind::Otlp) {
            ExporterKind::Disabled => Err(Error::invalid_config("metrics", "metrics are disabled")),
            ExporterKind::Console => {
                let exporter = opentelemetry_stdout::MetricExporter::default();
                let reader = PeriodicReader::builder(exporter)
                    .with_interval(
                        metrics_config.export_interval.unwrap_or(Duration::from_secs(60)),
                    )
                    .build();
                let provider =
                    provider_builder(resource, metrics_config)?.with_reader(reader).build();
                let meter = provider.meter("spectro");
                Ok(Self {
                    provider: Arc::new(provider),
                    meter,
                    redactor: config.redactor.clone(),
                    #[cfg(feature = "prometheus")]
                    scraper: None,
                })
            }
            #[cfg(feature = "prometheus")]
            ExporterKind::Prometheus => Self::new_prometheus(config, metrics_config, resource),
            #[cfg(not(feature = "prometheus"))]
            ExporterKind::Prometheus => Err(Error::invalid_config(
                "metrics",
                "prometheus exporter requires the 'prometheus' cargo feature",
            )),
            ExporterKind::Otlp => Self::new_otlp(config, metrics_config, resource),
        }
    }

    /// Build a metrics handle that exports via Prometheus scraping.
    ///
    /// The Prometheus exporter is the provider's reader, and the
    /// returned handle keeps the [`Scraper`] bound to the exporter's
    /// registry, so [`Self::scraper`] renders the same measurements the
    /// provider collects.
    #[cfg(feature = "prometheus")]
    fn new_prometheus(
        config: &Config,
        metrics_config: &MetricsConfig,
        resource: Resource,
    ) -> Result<Self> {
        let (exporter, scraper) = crate::prometheus::build_exporter()?;
        let provider = provider_builder(resource, metrics_config)?.with_reader(exporter).build();
        let meter = provider.meter("spectro");
        Ok(Self {
            provider: Arc::new(provider),
            meter,
            redactor: config.redactor.clone(),
            scraper: Some(scraper),
        })
    }

    /// Build a metrics handle that exports over OTLP.
    fn new_otlp(
        config: &Config,
        metrics_config: &MetricsConfig,
        resource: Resource,
    ) -> Result<Self> {
        let exporter = metrics_config
            .exporter
            .as_ref()
            .or(config.exporter.as_ref())
            .ok_or_else(|| Error::invalid_config("exporter", "no exporter configured"))?;

        #[cfg(any(feature = "otlp-http", feature = "otlp-grpc", feature = "otlp-json"))]
        {
            let metric_exporter = crate::transport::build_metric_exporter(exporter)?;
            let reader = PeriodicReader::builder(metric_exporter)
                .with_interval(metrics_config.export_interval.unwrap_or(Duration::from_secs(60)))
                .build();
            let provider = provider_builder(resource, metrics_config)?.with_reader(reader).build();
            let meter = provider.meter("spectro");
            Ok(Self {
                provider: Arc::new(provider),
                meter,
                redactor: config.redactor.clone(),
                #[cfg(feature = "prometheus")]
                scraper: None,
            })
        }

        #[cfg(not(any(feature = "otlp-http", feature = "otlp-grpc", feature = "otlp-json")))]
        {
            let _ = (metrics_config, exporter, resource);
            Err(Error::invalid_config(
                "exporter",
                "metrics export requires a transport feature (otlp-http, otlp-grpc, or otlp-json)",
            ))
        }
    }

    /// Build a handle from an already-built provider (tests and the
    /// `test`-feature `TestTelemetry` harness only).
    #[cfg(any(test, feature = "test"))]
    pub(crate) fn from_provider(provider: SdkMeterProvider, redactor: Arc<dyn Redactor>) -> Self {
        let meter = provider.meter("spectro");
        Self {
            provider: Arc::new(provider),
            meter,
            redactor,
            #[cfg(feature = "prometheus")]
            scraper: None,
        }
    }

    /// Redact attribute values with this handle's redactor, keeping the
    /// keys and the order.
    ///
    /// Use this for labels on instruments built directly from
    /// [`Metrics::meter`]: those are raw `OTel` instruments, so their
    /// labels are recorded exactly as given unless redacted first.
    /// The `bound_*` constructors and the [`MetricsRecorder`] bridge
    /// already call this for you.
    ///
    /// The argument is taken by value on purpose: the `bound_*`
    /// constructors (v1.0 public API) take their attribute set as a
    /// `Vec<KeyValue>` and move it through here, so a slice parameter
    /// would only push a borrow into every one of those signatures.
    ///
    /// # Example
    ///
    /// ```rust
    /// use opentelemetry::KeyValue;
    /// use spectro::{Config, ExporterKind, MetricsConfig};
    ///
    /// let mut guard = Config::builder()
    ///     .service_name("doc-example")
    ///     .disable_logging()
    ///     .metrics(MetricsConfig::builder().exporter_kind(ExporterKind::Console).build())
    ///     .init()?;
    /// if let Some(metrics) = guard.metrics() {
    ///     let labels = metrics.redacted_attributes(vec![
    ///         KeyValue::new("user.email", "ade@example.com"),
    ///         KeyValue::new("http.route", "/users/{id}"),
    ///     ]);
    ///     assert_eq!(labels[0].value.as_str().as_ref(), "[redacted]");
    ///     assert_eq!(labels[1].value.as_str().as_ref(), "/users/{id}");
    /// }
    /// guard.shutdown()?;
    /// # Ok::<(), spectro::Error>(())
    /// ```
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn redacted_attributes(&self, attributes: Vec<KeyValue>) -> Vec<KeyValue> {
        redact_attributes(&*self.redactor, &attributes)
    }

    /// Returns a meter with the given instrumentation scope name.
    ///
    /// Use this when instruments should be attributed to a specific crate
    /// or module instead of the default `spectro` scope.
    pub fn meter(&self, name: &'static str) -> Meter {
        self.provider.meter(name)
    }

    /// Returns the Prometheus scraper, when the metrics exporter is
    /// Prometheus. `None` for OTLP and console export: there is no
    /// registry to render from. Use [`Scraper::scrape`] to render the
    /// current metrics, or mount it on the application's own server.
    #[cfg(feature = "prometheus")]
    #[must_use]
    pub fn scraper(&self) -> Option<&Scraper> {
        self.scraper.as_ref()
    }

    /// Creates a `u64` counter on the default (`spectro`) meter.
    pub fn counter(&self, name: &'static str) -> Counter<u64> {
        self.meter.u64_counter(name).build()
    }

    /// Creates an `f64` counter on the default (`spectro`) meter.
    pub fn f64_counter(&self, name: &'static str) -> Counter<f64> {
        self.meter.f64_counter(name).build()
    }

    /// Creates an `f64` histogram on the default (`spectro`) meter.
    pub fn histogram(&self, name: &'static str) -> Histogram<f64> {
        self.meter.f64_histogram(name).build()
    }

    /// Creates a `u64` gauge on the default (`spectro`) meter.
    pub fn gauge(&self, name: &'static str) -> Gauge<u64> {
        self.meter.u64_gauge(name).build()
    }

    /// Creates an `f64` gauge on the default (`spectro`) meter.
    pub fn f64_gauge(&self, name: &'static str) -> Gauge<f64> {
        self.meter.f64_gauge(name).build()
    }

    /// Creates an `i64` up-down counter on the default (`spectro`) meter.
    pub fn up_down_counter(&self, name: &'static str) -> UpDownCounter<i64> {
        self.meter.i64_up_down_counter(name).build()
    }

    /// Creates an `f64` up-down counter on the default (`spectro`) meter.
    pub fn f64_up_down_counter(&self, name: &'static str) -> UpDownCounter<f64> {
        self.meter.f64_up_down_counter(name).build()
    }

    /// Returns a builder for a `u64` counter, to set its unit and
    /// description before building it. Units follow the semantic
    /// conventions (`s` for durations, `By` for bytes, `1` for counts).
    pub fn counter_builder(&self, name: &'static str) -> InstrumentBuilder<'_, Counter<u64>> {
        self.meter.u64_counter(name)
    }

    /// Returns a builder for an `f64` counter, to set its unit and
    /// description before building it.
    pub fn f64_counter_builder(&self, name: &'static str) -> InstrumentBuilder<'_, Counter<f64>> {
        self.meter.f64_counter(name)
    }

    /// Returns a builder for an `f64` histogram, to set its unit,
    /// description, and bucket boundaries before building it.
    pub fn histogram_builder(&self, name: &'static str) -> HistogramBuilder<'_, Histogram<f64>> {
        self.meter.f64_histogram(name)
    }

    /// Returns a builder for a `u64` gauge, to set its unit and
    /// description before building it.
    pub fn gauge_builder(&self, name: &'static str) -> InstrumentBuilder<'_, Gauge<u64>> {
        self.meter.u64_gauge(name)
    }

    /// Returns a builder for an `f64` gauge, to set its unit and
    /// description before building it.
    pub fn f64_gauge_builder(&self, name: &'static str) -> InstrumentBuilder<'_, Gauge<f64>> {
        self.meter.f64_gauge(name)
    }

    /// Returns a builder for an `i64` up-down counter, to set its unit
    /// and description before building it.
    pub fn up_down_counter_builder(
        &self,
        name: &'static str,
    ) -> InstrumentBuilder<'_, UpDownCounter<i64>> {
        self.meter.i64_up_down_counter(name)
    }

    /// Returns a builder for an `f64` up-down counter, to set its unit
    /// and description before building it.
    pub fn f64_up_down_counter_builder(
        &self,
        name: &'static str,
    ) -> InstrumentBuilder<'_, UpDownCounter<f64>> {
        self.meter.f64_up_down_counter(name)
    }

    /// Creates a `u64` observable counter on the default (`spectro`) meter.
    ///
    /// The callback runs when a reader collects: keep the returned
    /// handle alive for as long as observations should be collected;
    /// dropping it unregisters the callback.
    pub fn observable_counter(
        &self,
        name: &'static str,
        callback: impl Fn(&dyn AsyncInstrument<u64>) + Send + Sync + 'static,
    ) -> ObservableCounter<u64> {
        self.meter.u64_observable_counter(name).with_callback(callback).build()
    }

    /// Creates an `f64` observable counter on the default (`spectro`) meter.
    ///
    /// The callback runs when a reader collects: keep the returned
    /// handle alive for as long as observations should be collected;
    /// dropping it unregisters the callback.
    pub fn observable_f64_counter(
        &self,
        name: &'static str,
        callback: impl Fn(&dyn AsyncInstrument<f64>) + Send + Sync + 'static,
    ) -> ObservableCounter<f64> {
        self.meter.f64_observable_counter(name).with_callback(callback).build()
    }

    /// Creates a `u64` observable gauge on the default (`spectro`) meter.
    ///
    /// The callback runs when a reader collects: keep the returned
    /// handle alive for as long as observations should be collected;
    /// dropping it unregisters the callback.
    pub fn observable_gauge(
        &self,
        name: &'static str,
        callback: impl Fn(&dyn AsyncInstrument<u64>) + Send + Sync + 'static,
    ) -> ObservableGauge<u64> {
        self.meter.u64_observable_gauge(name).with_callback(callback).build()
    }

    /// Creates an `f64` observable gauge on the default (`spectro`) meter.
    ///
    /// The callback runs when a reader collects: keep the returned
    /// handle alive for as long as observations should be collected;
    /// dropping it unregisters the callback.
    pub fn observable_f64_gauge(
        &self,
        name: &'static str,
        callback: impl Fn(&dyn AsyncInstrument<f64>) + Send + Sync + 'static,
    ) -> ObservableGauge<f64> {
        self.meter.f64_observable_gauge(name).with_callback(callback).build()
    }

    /// Creates an `i64` observable up-down counter on the default
    /// (`spectro`) meter.
    ///
    /// The callback runs when a reader collects: keep the returned
    /// handle alive for as long as observations should be collected;
    /// dropping it unregisters the callback.
    pub fn observable_up_down_counter(
        &self,
        name: &'static str,
        callback: impl Fn(&dyn AsyncInstrument<i64>) + Send + Sync + 'static,
    ) -> ObservableUpDownCounter<i64> {
        self.meter.i64_observable_up_down_counter(name).with_callback(callback).build()
    }

    /// Creates an `f64` observable up-down counter on the default
    /// (`spectro`) meter.
    ///
    /// The callback runs when a reader collects: keep the returned
    /// handle alive for as long as observations should be collected;
    /// dropping it unregisters the callback.
    pub fn observable_f64_up_down_counter(
        &self,
        name: &'static str,
        callback: impl Fn(&dyn AsyncInstrument<f64>) + Send + Sync + 'static,
    ) -> ObservableUpDownCounter<f64> {
        self.meter.f64_observable_up_down_counter(name).with_callback(callback).build()
    }

    /// Binds a `u64` counter to a fixed attribute set, for hot paths.
    ///
    /// See [`Bound`] for why binding exists. The attributes are copied
    /// once, at bind time; every [`Bound::add`] reuses them.
    #[must_use]
    pub fn bound_counter(&self, name: &'static str, attrs: Vec<KeyValue>) -> Bound<Counter<u64>> {
        Bound::new(self.counter(name), self.redacted_attributes(attrs))
    }

    /// Binds an `f64` counter to a fixed attribute set, for hot paths.
    #[must_use]
    pub fn bound_f64_counter(
        &self,
        name: &'static str,
        attrs: Vec<KeyValue>,
    ) -> Bound<Counter<f64>> {
        Bound::new(self.f64_counter(name), self.redacted_attributes(attrs))
    }

    /// Binds an `f64` histogram to a fixed attribute set, for hot paths.
    #[must_use]
    pub fn bound_histogram(
        &self,
        name: &'static str,
        attrs: Vec<KeyValue>,
    ) -> Bound<Histogram<f64>> {
        Bound::new(self.histogram(name), self.redacted_attributes(attrs))
    }

    /// Binds a `u64` gauge to a fixed attribute set, for hot paths.
    #[must_use]
    pub fn bound_gauge(&self, name: &'static str, attrs: Vec<KeyValue>) -> Bound<Gauge<u64>> {
        Bound::new(self.gauge(name), self.redacted_attributes(attrs))
    }

    /// Binds an `f64` gauge to a fixed attribute set, for hot paths.
    #[must_use]
    pub fn bound_f64_gauge(&self, name: &'static str, attrs: Vec<KeyValue>) -> Bound<Gauge<f64>> {
        Bound::new(self.f64_gauge(name), self.redacted_attributes(attrs))
    }

    /// Binds an `i64` up-down counter to a fixed attribute set, for hot
    /// paths.
    #[must_use]
    pub fn bound_up_down_counter(
        &self,
        name: &'static str,
        attrs: Vec<KeyValue>,
    ) -> Bound<UpDownCounter<i64>> {
        Bound::new(self.up_down_counter(name), self.redacted_attributes(attrs))
    }

    /// Binds an `f64` up-down counter to a fixed attribute set, for hot
    /// paths.
    #[must_use]
    pub fn bound_f64_up_down_counter(
        &self,
        name: &'static str,
        attrs: Vec<KeyValue>,
    ) -> Bound<UpDownCounter<f64>> {
        Bound::new(self.f64_up_down_counter(name), self.redacted_attributes(attrs))
    }

    /// Install the `metrics`-crate recorder bridge as the process-global
    /// recorder, so existing `counter!`/`gauge!`/`histogram!` call sites
    /// record into OpenTelemetry instruments on this handle's provider.
    ///
    /// See [`MetricsRecorder`] for the mapping rules. The recorder holds
    /// a clone of this handle, so it stays usable after the guard is
    /// dropped (until the provider is shut down).
    ///
    /// # Errors
    ///
    /// Returns [`Error::initialization`] when a global recorder is
    /// already installed — it can only be installed once per process.
    /// For tests, build a [`MetricsRecorder`] directly and pass it to
    /// `metrics::with_local_recorder` instead.
    pub fn install_metrics_recorder(&self) -> Result<()> {
        let recorder = MetricsRecorder::new(self);
        ::metrics::set_global_recorder(recorder)
            .map_err(|_| Error::initialization("a metrics recorder is already installed globally"))
    }

    /// Flushes pending measurements from the meter provider.
    ///
    /// Flush errors are reported through the [`Error::shutdown`] variant,
    /// prefixed with `"metrics flush: "`.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider fails to flush.
    pub(crate) fn flush(&self) -> Result<()> {
        self.provider.force_flush().map_err(|e| Error::shutdown(format!("metrics flush: {e}")))
    }

    /// Shuts down the meter provider gracefully.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider fails to shut down.
    pub(crate) fn shutdown(&self) -> Result<()> {
        self.provider.shutdown().map_err(|e| Error::shutdown(format!("metrics shutdown: {e}")))
    }
}

/// A synchronous instrument bound to a fixed attribute set, for hot paths.
///
/// OpenTelemetry instruments are cheap clones, so binding is purely an
/// ergonomic and allocation win: the attributes are stored once, at bind
/// time, instead of being rebuilt (and re-hashed and re-allocated) on
/// every measurement. Record with [`Bound::add`] or [`Bound::record`],
/// depending on the instrument kind; the attributes fixed here are used
/// for every measurement.
///
/// Build one with [`Bound::new`], or with the [`Metrics::bound_counter`]
/// family for the common kinds. The `bound_*` constructors redact the
/// attributes with the handle's redactor at bind time;
/// [`Bound::new`] does not — it uses the attributes exactly as given.
#[derive(Clone)]
pub struct Bound<I> {
    instrument: I,
    attributes: Vec<KeyValue>,
}

impl<I> Bound<I> {
    /// Bind an instrument to a fixed attribute set.
    ///
    /// The attributes are used exactly as given — they are *not*
    /// redacted here. Prefer the [`Metrics::bound_counter`] family,
    /// which redacts at bind time, or redact first with
    /// [`Metrics::redacted_attributes`].
    #[must_use]
    pub fn new(instrument: I, attributes: Vec<KeyValue>) -> Self {
        Self { instrument, attributes }
    }

    /// The attributes fixed at bind time.
    #[must_use]
    pub fn attributes(&self) -> &[KeyValue] {
        &self.attributes
    }
}

impl<I> fmt::Debug for Bound<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The instrument itself has no `Debug` impl; the attributes are
        // the interesting part.
        f.debug_struct("Bound").field("attributes", &self.attributes).finish_non_exhaustive()
    }
}

impl Bound<Counter<u64>> {
    /// Adds `value` to the counter, using the attributes fixed at bind time.
    pub fn add(&self, value: u64) {
        self.instrument.add(value, &self.attributes);
    }
}

impl Bound<Counter<f64>> {
    /// Adds `value` to the counter, using the attributes fixed at bind time.
    pub fn add(&self, value: f64) {
        self.instrument.add(value, &self.attributes);
    }
}

impl Bound<Histogram<f64>> {
    /// Records `value`, using the attributes fixed at bind time.
    pub fn record(&self, value: f64) {
        self.instrument.record(value, &self.attributes);
    }
}

impl Bound<Gauge<u64>> {
    /// Records `value`, using the attributes fixed at bind time.
    pub fn record(&self, value: u64) {
        self.instrument.record(value, &self.attributes);
    }
}

impl Bound<Gauge<f64>> {
    /// Records `value`, using the attributes fixed at bind time.
    pub fn record(&self, value: f64) {
        self.instrument.record(value, &self.attributes);
    }
}

impl Bound<UpDownCounter<i64>> {
    /// Adds `value` to the up-down counter, using the attributes fixed at bind time.
    pub fn add(&self, value: i64) {
        self.instrument.add(value, &self.attributes);
    }
}

impl Bound<UpDownCounter<f64>> {
    /// Adds `value` to the up-down counter, using the attributes fixed at bind time.
    pub fn add(&self, value: f64) {
        self.instrument.add(value, &self.attributes);
    }
}
