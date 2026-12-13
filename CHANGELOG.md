# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.2] - 2026-12-14

### Changed

- Repository transferred to the `auricvex-labs` GitHub organization;
  crate metadata URLs updated. Releases now publish to crates.io via
  trusted publishing (OIDC) instead of a long-lived registry token.
  No API or behavior changes.

## [0.4.1] - 2026-12-12

### Fixed

- HTTP request-duration histograms (`http.server.request.duration` from
  the tower server middleware and `record_http_server_exchange`, and
  `http.client.request.duration` from the tower client middleware) now
  carry explicit bucket boundaries in seconds
  (`0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1, 2.5, 5,
  7.5, 10`, matching spectro-js). They previously inherited the SDK's
  millisecond-scale default boundaries, so every realistic request
  landed in the first bucket and quantile queries over the exported
  buckets (e.g. Grafana `histogram_quantile`) reported a p95 pinned
  near 5 s regardless of actual latency.

## [0.4.0] - 2026-12-11

### Changed

- **Behaviour change:** sampling keep rules (`Rule::KeepStatusRange`,
  `Rule::KeepSlow`) now force-keep matching spans whatever the inner
  sampler says, like `Rule::KeepErrors` already did. In 0.2.0 they only
  shielded matching spans from later drop rules and deferred to the
  inner sampler, so a slow span under a low ratio was usually still
  dropped despite the keep rule. (#41)
- OTLP relay: for DPoP-bound tokens the host's `Authenticator` must
  require and validate the `DPoP` proof header — a bearer token alone
  is not proof the caller holds the device key. The relay itself does
  no DPoP validation; `RelayRequest` already carries the full headers,
  so the host reads the proof from `request.headers()`. A missing or
  invalid proof is `AuthError::Unauthorized` (401). (#42)

## [0.3.0] - 2026-12-11

### Added

- OTLP relay (`relay` feature, off by default): a tower `Service`
  that accepts OTLP/HTTP protobuf traces and logs from untrusted
  clients, authenticates them through a host-provided
  `Authenticator`, enforces per-identity limits, stamps the
  authenticated identity onto resources, redacts with the built-in
  redactor, and forwards upstream over OTLP/HTTP+protobuf. Built
  so a mobile app can send telemetry without holding the backend
  token. Authentication is mandatory; there is no anonymous mode.
  Metrics and OTLP/JSON inbound are out of scope for this release.
  Gzip-compressed inbound bodies are accepted.

## [0.2.0] - 2026-12-10

### Added

- Config file loader (#20): `ConfigBuilder::from_file` loads a TOML subset
  of the OpenTelemetry declarative schema (resource, propagators,
  per-signal processors/exporters, sampler) with `${VAR:-default}`
  substitution. `SPECTRO_CONFIG_FILE` / `OTEL_CONFIG_FILE` pick up a file
  automatically. Precedence: builder > file > env > defaults. Documented
  as a subset, not spec parity; YAML is deliberately not supported.
- Redaction built-ins (#22): `BuiltInRedactor` and `RedactionMode`
  (`off` / `standard` / `strict`, default `standard`, via builder or
  `SPECTRO_PII_REDACTION_MODE`) cover Authorization / Cookie / `x-api-key`
  values, Bearer tokens, JWTs, API keys, AWS keys, email addresses, and
  Luhn-checked card-like numbers, plus password / private-key / blob value
  shapes. Applied pre-export and pre-local-log to span attributes, log
  fields, and metric labels, with a builder-only field allowlist.
- Rule-based sampler (#23): `SamplingRules` composes with the existing
  samplers (ParentBased, ratio, custom hook) — drop by route or status
  range, keep 100% of errors, keep slow spans. Experimental and clearly
  non-spec; error detection is via error attributes / 5xx status, since
  span status is set after sampling decides.
- tower/axum HTTP middleware (#24): new `tower` feature with
  `TelemetryLayer` (server) and `ClientTelemetryLayer` (client) —
  automatic request spans via the existing semconv helpers,
  `http.server.request.duration`, an active-requests gauge, and trace ID
  propagation in logs. Route labels use the matched route template, never
  concrete URLs.
- SDK self-diagnostics (#25): `Guard::stats()` reports dropped spans/logs
  (captured from the SDK's own drop events — the SDK exposes no counter,
  so exported counts are not reported), export errors, and an `on_error`
  callback set via `ConfigBuilder::on_error`. The startup line now carries
  per-signal state. Counts are `None` (unknown) before shutdown, never
  invented.

### Fixed

- Exemplar policy documented: the SDK 0.33.1 exposes no exemplar filter
  API, so exemplars stay empty; when the SDK gains a filter, spectro will
  default it to trace-based with only `trace_id`/`span_id` labels.
- The six currently unhonourable `OTEL_*` variables
  (`OTEL_BSP_EXPORT_TIMEOUT`, `OTEL_BSP_MAX_CONCURRENT_EXPORTS`,
  `OTEL_BLRP_EXPORT_TIMEOUT`, `OTEL_METRIC_EXPORT_TIMEOUT`,
  `OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT`,
  `OTEL_METRICS_EXEMPLAR_FILTER`) are documented with the verified reason
  each cannot be honoured on SDK 0.33.1; no code pretends to honour them.
- OTLP-only export is now covered by a test proving that enabling the
  `prometheus` feature alone starts no listener.

## [0.1.0] - 2026-12-06

First public release. Note: the crate was named `iris` during development and renamed to `spectro` before its first publish, because crates.io reserves the `iris` name. spectro is the successor to otel-rs: one call sets up
traces, metrics, and logs for a Rust application, wrapping the official
OpenTelemetry Rust SDK (0.33.x, pinned exactly) instead of re-implementing
it. It needs no async runtime on the default path, sends nothing until you
configure an endpoint, and shuts down without losing the final batch.

See `docs/migration-from-otel-rs.md` for the full otel-rs → spectro migration
guide, including every rename and behaviour change.

### Added

- One-call setup: `Config::builder() … .init()` returns a `Guard` that
  owns shutdown. `Guard::shutdown()` is synchronous and idempotent,
  `Guard::shutdown_async()` is available behind the `tokio` feature, and
  `Guard::flush()` flushes all three signals. Dropping the guard flushes
  best-effort. Calling `init()` a second time returns a typed error
  instead of panicking.
- All three signals — traces, metrics, logs — each independently
  enableable. OTLP/HTTP with protobuf is the default transport and needs
  no Tokio runtime; OTLP/gRPC and OTLP/HTTP+JSON are opt-in features.
- Opt-in sending: with no endpoint configured anywhere, `init()` still
  succeeds with console-only output and logs one clear line saying
  telemetry is not being exported. Nothing is ever sent to the spec's
  `localhost:4318` default silently.
- Full `OTEL_*` environment-variable support with builder > environment >
  defaults precedence. A bad value fails `init()` with a typed error that
  names the variable — never a panic, never a silent fallback.
  `RUST_LOG` filters logs and console output only; it never affects
  sampling.
- `allow_crate` / `allow_crates` filter console and file output as
  documented: only the named crates' logs are written, at the configured
  level. `spectro` and `opentelemetry_sdk` stay visible by default, so
  the startup line and the SDK's shutdown drop events are never
  silenced; `RUST_LOG` takes full precedence when set. Sampling still
  decides which spans export — the filter never gates traces.
- Sampling: `AlwaysOn`, `AlwaysOff`, `TraceIdRatio`, and the full
  five-branch `ParentBased` sampler with every branch configurable, plus
  a hook for a custom sampler. Jaeger remote sampling is rejected with a
  typed error.
- Propagation: W3C TraceContext + Baggage by default, with opt-in legacy
  B3, B3-multi, Jaeger, and X-Ray propagators. Baggage limits (8192 bytes,
  64 entries) are enforced.
- Resource detection: environment, host, OS, process, container, and
  Kubernetes detectors run best-effort at init and never fail it.
  `service.instance.id` is generated when unset, and a custom-detector
  hook accepts extra attributes.
- Per-signal exporter choice: each signal can export via OTLP, to the
  console, or not at all, plus Prometheus for metrics. gzip compression
  is supported for HTTP and gRPC transports.
- Metrics: counters, gauges, histograms, and up-down counters (u64/i64/
  f64), observable instruments with callbacks, named meters, and `Bound`
  handles that cache a fixed attribute set for hot paths. A
  `metrics`-crate recorder bridge forwards existing `counter!` /
  `gauge!` / `histogram!` call sites with no changes. Views support
  instrument selection, renaming, attribute keys, and aggregation, with
  a per-stream cardinality limit (default 2000; overflow folds into one
  point marked `otel.metric.overflow=true`).
- Logs: structured JSON lines by default when stdout is not a TTY,
  pretty output on a TTY, with `trace_id` and `span_id` on every line
  inside a span. Bridges from both `tracing` and the `log` crate.
- Error recording: `record_error` sets the span status to Error, adds a
  real OpenTelemetry `exception` event, and sets the `error.type`
  attribute. `SpanExt`, `InstrumentedResult`, `TimingContext`,
  `FilterBuilder`, and the `try_record!` / `try_record_return!` macros
  are carried over from otel-rs.
- `tracing` and `log` bridges, so `#[instrument]` works unchanged and
  existing log call sites need no changes.
- Authentication and TLS for exporters: Bearer, Basic, and custom
  headers, a rotating-token callback for short-lived tokens (the token
  is never logged), custom CA files, mTLS client certificates, and an
  `insecure_skip_verify` escape hatch that is development-only, HTTP
  only, and builder-only. Retries are on by default (up to 3 attempts,
  exponential backoff with jitter, on 429/502/503/504, honouring
  `Retry-After`). Header values are never logged.
- Spec batching defaults, wired end to end and pinned by tests: batch
  span processor 5000 ms / 2048 queue / 512 batch / 30 s; batch log
  processor 1000 ms / 2048 / 512 / 30 s; metrics export every 60 s. A
  full queue drops and counts — it never backpressures the request path —
  and export never does I/O on the request path.
- Console exporters for local development: each signal can also print
  its OpenTelemetry records to stdout (`.console_output(false)` turns
  this off; note that with it on, log lines appear twice — once as the
  formatted line, once as the exported record).
- Rolling file log appender: JSON lines with trace/span IDs, daily or
  never rotation, and keep-N retention, flushed on `Guard` shutdown.
- Prometheus scrape support (`prometheus` feature): a mountable
  `/metrics` handler plus a standalone listener (`:9464` by default,
  configurable address and path), started by `init()` and stopped by
  `Guard` shutdown. Views and cardinality limits apply to the Prometheus
  reader too.
- `Redactor` trait for redacting sensitive data before export. Built-in
  redaction patterns arrive in v1.1; the trait ships now so adding them
  later is not a breaking change.
- `TestTelemetry` harness (`test` feature): in-memory capture of spans,
  logs, and metrics for downstream tests, with `init_test()`, a scoped
  subscriber, `spans()` / `logs()` / `metrics()` accessors, assertion
  finders, and deterministic sequential IDs via
  `TestTelemetryBuilder::deterministic_ids`. Assert before shutdown: the
  in-memory exporters clear spans and logs on shutdown.
- Semantic-convention HTTP server helpers (`HttpServerExchange`,
  `http_server_span`, `record_http_server_exchange`): a finished exchange
  is recorded as a span plus one `http.server.request.duration`
  histogram, using the stable semconv constants. Labels carry the route
  pattern, never the URL, user IDs, or request bodies.
- Criterion benchmarks (`benches/hot_paths.rs`) for span creation,
  metric recording, log emission, and unsampled-span cost.
- Conformance suite in `conformance/`: a pinned docker-compose stack
  (OpenTelemetry Collector, Jaeger, Prometheus, Loki) plus a smoke test
  that proves spans, metrics, and logs arrive end to end. The same stack
  runs in CI on every pull request.
- Shutdown hardening: `shutdown()` flushes before shutting down, so a
  failing final export is reported instead of swallowed; the first error
  wins, shutdown stays idempotent, and it is bounded by the exporter
  timeout. Regression tests pin the deadlock pattern from
  opentelemetry-rust as not reproducing in spectro.
- Runnable doc examples (never ignored), unit tests, and integration
  tests through the public API, including an end-to-end init test
  against a fake OTLP/HTTP collector.
- Migration guide for otel-rs users (`docs/migration-from-otel-rs.md`).
- Minimum supported Rust version 1.85; edition 2024; dual licensed
  MIT OR Apache-2.0.

### Changed

Behaviour changes relative to otel-rs that existing users will notice:

- `init()` and `shutdown()` are synchronous now; only
  `shutdown_async()` needs Tokio.
- No endpoint means console-only output, where otel-rs silently
  exported to `localhost:4317`.
- Batch settings you configure now actually apply (otel-rs shipped
  batch fields that were never read); the spec defaults above apply
  when you configure nothing.
- JSON logs by default when stdout is not a TTY.
- `record_error` is span-only: the duplicate `tracing::error!` event
  is gone.
- `flush()` covers metrics as well as traces and logs.
- The default sampler is `parentbased_always_on` with all five branches
  honoured, where otel-rs hard-coded an AlwaysOn root.
- Metrics use named meters per crate/module instead of a single shared
  meter.

### Known limitations

- Six spec variables cannot be honoured, because SDK 0.33 exposes no way to apply them. Two are validated but not applied — a bad value still fails init, a good value is accepted and then has no effect: `OTEL_BSP_EXPORT_TIMEOUT` and `OTEL_BSP_MAX_CONCURRENT_EXPORTS`. Four are not read at all — setting them, to any value, has no effect and produces no error: `OTEL_BLRP_EXPORT_TIMEOUT`, `OTEL_METRIC_EXPORT_TIMEOUT`, `OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT`, and `OTEL_METRICS_EXEMPLAR_FILTER`. They are documented in the README and the crate docs; surfacing dropped counts and the remaining diagnostics is planned for v1.1.
- No exemplars are ever exported: SDK 0.33 has no exemplar-filter API.
  The Prometheus scrape output likewise carries no exemplars.
- Batch-processor drop counts are not programmatically readable in
  SDK 0.33; totals appear only in the SDK's shutdown log events.
- OTLP/gRPC requires a running Tokio runtime at exporter-build time;
  without one, `init()` fails with a typed error instead of panicking.
  Use HTTP+protobuf/JSON, or call `init()` from within a Tokio runtime.
- A dead gRPC endpoint makes a *sync* shutdown slow (bounded by the
  flush timeout), because tonic needs a live Tokio runtime to drive its
  connect task. Use `shutdown_async()` from async code.
- No config-file loader yet (planned for v1.1 as
  `ConfigBuilder::from_file`); the file appender writes log lines, not
  OTLP/JSON-lines export (v1.1); no framework middleware yet (axum/tower,
  v1.1); no native Jaeger/Zipkin exporters (both accept OTLP).

[Unreleased]: https://github.com/auricvex-labs/spectro/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/auricvex-labs/spectro/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/auricvex-labs/spectro/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/auricvex-labs/spectro/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/auricvex-labs/spectro/releases/tag/v0.1.0
