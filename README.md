# spectro

[![CI](https://github.com/auricvex-labs/spectro/actions/workflows/ci.yml/badge.svg)](https://github.com/auricvex-labs/spectro/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/spectro.svg)](https://crates.io/crates/spectro)
[![Docs.rs](https://docs.rs/spectro/badge.svg)](https://docs.rs/spectro)

Modern, modular observability helpers for Rust — traces, metrics, and
logs via OTLP, behind one-call initialization.

spectro wraps the official OpenTelemetry Rust SDK (0.33.1, pinned exactly)
instead of re-implementing it. One call sets up all three signals with
sane defaults a beginner cannot get wrong, and knobs an operator can
reach: per-signal enable/disable, OTLP/HTTP by default with gRPC and
HTTP/JSON as features, a Prometheus scrape endpoint as a feature,
full `OTEL_*` env support, spec sampling and propagation, resource
detection, visible export errors, and a shutdown that never loses the
final batch or deadlocks.

- **Version:** 0.4.0 (fourth release; pre-1.0, matching upstream)
- **MSRV:** Rust 1.85+
- **Crate:** [crates.io/crates/spectro](https://crates.io/crates/spectro)
- **Docs:** [docs.rs/spectro](https://docs.rs/spectro)
- **License:** MIT or Apache-2.0

## Install

```bash
cargo add spectro
```

or in `Cargo.toml`:

```toml
[dependencies]
spectro = "0.4"
```

## Quickstart

```rust
use spectro::Config;

fn main() -> Result<(), spectro::Error> {
    let mut guard = Config::builder()
        .service_name("my-service")
        .service_version("1.0.0")
        .environment("production")
        .exporter(
            spectro::Exporter::builder()
                .endpoint("https://otel.example.com:4318")
                .bearer_token("...")
                .build(),
        )
        .tracing(
            spectro::TracingConfig::builder()
                .sampling(spectro::Sampling::trace_id_ratio(0.1))
                .build(),
        )
        .allow_crate("my_service")
        .init()?;

    tracing::info!("Hello from my-service!");

    if let Some(metrics) = guard.metrics() {
        metrics.counter("requests_total").add(1, &[]);
    }

    guard.shutdown()?;
    Ok(())
}
```

`init()` is synchronous: the default path needs no async runtime. With
no endpoint configured, init still succeeds with console-only output and
logs one clear line saying telemetry is not being exported — spectro never
sends anything to the spec's `localhost:4318` default silently. A second
`init()` returns `Err(Error::SubscriberAlreadySet)` instead of panicking.
`guard.shutdown()` flushes all three providers (traces, logs, **and**
metrics) and reports the first export error; `guard.flush()` does the
same without shutting down. See the crate docs
(`cargo doc --open`) for the full API.

## Migrating from otel-rs

spectro is the successor to otel-rs. If you are coming from otel-rs,
read [docs/migration-from-otel-rs.md](docs/migration-from-otel-rs.md):
it covers every rename (`OtelConfig` → `Config`, `OtelError` →
`Error`, `OtlpProtocol` → `Protocol`, …), the sync `init()` /
`shutdown()`, and the behaviour changes that will surprise you — no
endpoint means console-only (otel-rs silently exported to
`localhost:4317`), the default protocol is now HTTP/protobuf on port
`4318`, `flush()` now covers metrics too and returns `Result`, and
`record_error` is span-only. otel-rs will be archived (not yanked)
once spectro 0.1.0 ships, so existing builds keep working.

## Features

| Feature | Default | Enables |
|---|---|---|
| `traces` | yes | Trace export, `tracing-opentelemetry` layer |
| `logs` | yes | Log export via OTLP, appender bridge |
| `metrics` | yes | Metrics export, OTel instruments + `metrics`-crate bridge |
| `otlp-http` | yes | OTLP/HTTP+protobuf, blocking reqwest, no tokio |
| `otlp-grpc` | no | OTLP/gRPC via tonic (pulls tokio) |
| `otlp-json` | no | OTLP/HTTP+JSON |
| `prometheus` | no | Prometheus scrape endpoint: mountable handler + standalone `:9464` listener |
| `tokio` | no | `shutdown_async`, gRPC runtime support |
| `test` | no | `TestTelemetry` harness: in-memory span/log/metric capture for downstream tests |
| `tower` | no | tower/axum HTTP server + client middleware (implies `traces` + `metrics`) |
| `relay` | no | OTLP relay: tower `Service` accepting OTLP/HTTP protobuf traces and logs from untrusted clients (implies `tower` + `tokio`) |

`--no-default-features` still builds.

Authentication is mandatory for the relay: `RelayService::builder()` fails without an `Authenticator`, and there is no anonymous mode. Limits are on by default (`Limits::default()`): 1 MiB max body, 2,000 spans/logs per request, 60 requests/minute sustained with a 120-request burst, 10 MiB per device per rolling 24 h.

## Configuration

Precedence is builder > config file > environment variables >
defaults. A bad value in a variable spectro reads fails `build()` /
`init()` with a typed error naming the variable — never a panic, never
silently sampling everything. The same holds for a config file: a
missing, unparseable, or invalid file fails with a typed
`Error::ConfigFile` naming the file and the field.

`RUST_LOG` filters logs and console output only; the sampler filters
traces. The two never empty each other.

`allow_crate` / `allow_crates` filter console and file output: only the
named crates' logs are written, at the configured level. `spectro` and
`opentelemetry_sdk` are always allowed, so the startup line and the SDK's
shutdown drop events stay visible; `RUST_LOG` takes full precedence over
the built filter when set. Sampling — not this filter — decides which
spans export.

### Environment variables

| Group | Variables |
|---|---|
| Identity | `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`, `OTEL_SDK_DISABLED` |
| Exporters (generic) | `OTEL_EXPORTER_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_PROTOCOL`, `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TIMEOUT`, `OTEL_EXPORTER_OTLP_COMPRESSION` |
| Exporters (per signal) | `OTEL_EXPORTER_OTLP_{TRACES,METRICS,LOGS}_{ENDPOINT,HEADERS,PROTOCOL,TIMEOUT,COMPRESSION}` |
| Signal selection | `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER`, `OTEL_LOGS_EXPORTER` (`otlp` / `console` / `none`; `prometheus` also for metrics) |
| Sampling | `OTEL_TRACES_SAMPLER` (`always_on`, `always_off`, `traceidratio`, `parentbased_always_on`, `parentbased_always_off`, `parentbased_traceidratio`; `jaeger_remote` is rejected), `OTEL_TRACES_SAMPLER_ARG` |
| Propagation | `OTEL_PROPAGATORS` (default `tracecontext,baggage`; also `b3`, `b3multi`, `jaeger`, `xray`, `none`) |
| Batching | `OTEL_BSP_SCHEDULE_DELAY`, `OTEL_BSP_EXPORT_TIMEOUT`¹, `OTEL_BSP_MAX_QUEUE_SIZE`, `OTEL_BSP_MAX_EXPORT_BATCH_SIZE`, `OTEL_BSP_MAX_CONCURRENT_EXPORTS`¹, `OTEL_BLRP_SCHEDULE_DELAY`, `OTEL_BLRP_MAX_QUEUE_SIZE`, `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE`, `OTEL_METRIC_EXPORT_INTERVAL` |
| Span limits | `OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT`, `OTEL_SPAN_EVENT_COUNT_LIMIT`, `OTEL_SPAN_LINK_COUNT_LIMIT`, `OTEL_ATTRIBUTE_COUNT_LIMIT` |
| Redaction | `SPECTRO_PII_REDACTION_MODE` (`off` / `standard` / `strict`, default `standard`) |
| Not honoured (see Known gaps) | `OTEL_BLRP_EXPORT_TIMEOUT`, `OTEL_METRIC_EXPORT_TIMEOUT`, `OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT`, `OTEL_METRICS_EXEMPLAR_FILTER` |

¹ Validated but not applied — see Known gaps.

A builder-set value wins over a *valid* env value — but a bad env
value fails `build()` with a typed error naming the variable, even
when the builder overrides that setting. Per-signal exporter settings
override the generic ones; a per-signal `none` disables only that
signal. A per-signal endpoint enables export for that signal on its
own: with no global endpoint, a signal with its own endpoint still
exports via OTLP, while signals without any endpoint stay console-only.
`OTEL_SDK_DISABLED=true` disables
signals that are builder-unset; an explicitly built sub-config wins
over it.

### Config file

`Config::builder().from_file("spectro.toml")` loads a **TOML subset of
the OTel declarative schema — a subset, not spec parity**. Only TOML is
supported (a `.yaml`/`.yml`/`.json` path fails outright); the
declarative schema itself is YAML-first, and this loader deliberately
does not implement it. Without an explicit `from_file` call, `build()`
loads the file named by `SPECTRO_CONFIG_FILE` when set, else
`OTEL_CONFIG_FILE`. String values support `${VAR}` and
`${VAR:-default}` substitution (`$${VAR}` writes a literal `${VAR}`);
an unset `${VAR}` fails the load, naming the variable.

```toml
[exporter]                                   # global OTLP exporter
endpoint = "http://localhost:4318"
protocol = "http/protobuf"                   # grpc | http/protobuf | http/json
timeout_ms = 10000
compression = "gzip"                         # gzip | none
headers = { "x-api-key" = "${API_KEY}" }

[resource]
attributes = [
  { name = "service.name", value = "my-service" },
  { name = "team", value = "eng" },
]

[propagator]
composite = ["tracecontext", "baggage"]

[tracer_provider]
exporter = "otlp"                           # otlp | console | none
sampler = "parentbased_traceidratio"
sampler_arg = 0.25

[tracer_provider.otlp]
endpoint = "http://traces:4318"

[tracer_provider.batch]
schedule_delay_ms = 5000
max_queue_size = 2048

[meter_provider]
exporter = "prometheus"                     # otlp | console | none | prometheus
export_interval_ms = 15000

[logger_provider]
exporter = "none"
```

Supported per signal: the `exporter` kind, an `otlp` table with the
same fields as `[exporter]`, a `batch` table (`schedule_delay_ms`,
`max_queue_size`, `max_export_batch_size`; traces also
`export_timeout_ms` and `max_concurrent_exports`, validated but not
applied), plus `sampler`/`sampler_arg` and `span_limits` for traces and
`export_interval_ms` for metrics. Not supported: multiple processors
per signal (one batch processor; a `processors` key is rejected), TLS,
retry policies, custom samplers, metric views, the Prometheus listener,
the file appender, console settings, log levels, and `allow_crate`
(builder-only), bearer/basic auth (use `headers`), and any global
disable flag (disable a signal with `exporter = "none"`). A file that
sets no endpoint still means console-only.

### Sampling

Default is `parentbased_always_on`. A custom sampler can be plugged in
with `TracingConfigBuilder::custom_sampler(Box<dyn ShouldSample>)` — it
takes precedence over any `Sampling` strategy. `ShouldSample`,
`SamplingResult`, and `SamplingDecision` are re-exported from the spectro
root so no direct SDK dependency is needed. Rule-based sampling
(experimental, non-spec, v1.1 S4) wraps the sampler with
`TracingConfigBuilder::sampling_rules(SamplingRules)`: drop rules
(`Rule::drop_route("/healthz")`, `Rule::drop_status_range`) win over the
inner sampler, and every keep rule (`Rule::keep_errors()`,
`Rule::keep_slow`, `Rule::keep_status_range`) keeps 100% of matching
spans whatever the inner sampler says.

### Propagation

Default is the W3C TraceContext + Baggage composite. B3, B3-multi,
Jaeger, and X-Ray are opt-in legacy formats for interop with older
systems. Baggage limits (8192 bytes total, 64 entries) are enforced by
the SDK on extraction — an over-limit header is dropped whole. Never
put PII or secrets in baggage: it travels in headers, any hop can read
it, and it is not encrypted.

### Resource detection

At init, the env, host, OS, process, container, and Kubernetes
detectors run best-effort and never fail init; explicit attributes win
on conflicts. `service.name` is required and comes from the builder or
the environment, never from a hardcoded default. `service.instance.id`
is generated (UUID v4) when unset. A custom detector hook is available
as `ConfigBuilder::resource_detector(|| vec![...])`. Cloud detectors
(AWS/GCP/Azure) are Collector-side and deliberately absent.

### Metrics

`guard.metrics()` returns the `Metrics` handle: counters, gauges,
histograms, and up-down counters (u64/i64/f64), observable variants
with callbacks, and `*_builder` constructors for units and
descriptions (use `s` for durations, per semconv). `Metrics::meter(name)`
gives a named instrumentation scope; `bound_*` handles cache a fixed
attribute set for hot paths. Views (`MetricsConfigBuilder::view`) select
instruments and set attribute keys, aggregation, rename, and a per-stream
cardinality limit (default 2000 distinct attribute combinations;
overflow folds into one point marked `otel.metric.overflow=true`).
Exemplars: SDK 0.33 exports none — there is no exemplar-filter API, so
no filter is configurable. When the SDK gains a filter, spectro will
default it to trace-based, keeping only the `trace_id`/`span_id` labels
and a label budget of 128 code points. The `metrics` crate is bridged in: install the
recorder with `Metrics::install_metrics_recorder(&metrics)` and existing
`counter!`/`gauge!`/`histogram!` call sites work unchanged.

### Logs

Console output is JSON by default when stdout is not a TTY, pretty when
it is; an explicitly configured `Format` always wins
(`resolve_format(is_tty, configured)` exposes the rule). Every JSON line
carries `trace_id` and `span_id` when the event is inside a span, and
omits them otherwise.

### Error recording

`record_error(&err)` (or `SpanExt::record_error`) sets the span status
to Error, adds a real OTel `exception` event (`exception.message`,
`exception.type`, `exception.stacktrace` when supplied), and sets the
`error.type` attribute. `InstrumentedResult`, `try_record!`, and
`try_record_return!` delegate to it. Recording is span-only now: the
old `tracing::error!` event is gone (it duplicated the exception as a
second span event); log the error at the call site if it belongs in
logs. The SDK enforces the span-event limit (128 by default,
`OTEL_SPAN_EVENT_COUNT_LIMIT` / `span_event_count_limit` to change it).

### Testing your code

Enable the `test` feature and use `TestTelemetry` to assert on emitted
spans, logs, and metrics with no network endpoint:

```rust
use spectro::TestTelemetry;

fn main() -> Result<(), spectro::Error> {
    let mut telemetry = TestTelemetry::init_test()?;
    tracing::info_span!("work").in_scope(|| {
        tracing::info!("hello");
    });
    assert_eq!(telemetry.spans()?.len(), 1);
    telemetry.shutdown()?;
    Ok(())
}
```

Assert *before* shutting down: shutdown wipes the captured spans and logs
(the SDK in-memory exporters reset on shutdown); metrics survive it. For
per-test isolation without a global install, build with
`TestTelemetry::new()` and run code under `telemetry.subscriber()` with
`tracing::subscriber::with_default`.

### Semantic conventions

`spectro::semconv` records a finished HTTP server exchange as a span plus one
`http.server.request.duration` histogram measurement, using the stable
semantic-convention constants (`http.request.method`, `http.route`,
`http.response.status_code`, …). Labels carry the route pattern, never the
concrete URL, user IDs, or request bodies. The span name is the fixed
`"HTTP request"` (`tracing` bakes span names into static metadata, so a
dynamic `{method} {route}` name does not compile); method and route are
attributes, which is where backends group anyway. Framework middleware is
`spectro::tower` (v1.1, S5): a tower `Layer` for axum routes that keeps one
`"HTTP request"` span live for the whole request, records the same duration
histogram plus an active-requests gauge, and propagates `traceparent` in
both directions — see `examples/axum_telemetry.rs`.

### Known gaps

Six spec variables cannot be honoured, because SDK 0.33 exposes no way
to apply them — split into two groups, because they fail differently:

- **Validated but not applied** (a bad value still fails init with a
  typed error naming the variable; a good value is accepted and then
  has no effect): `OTEL_BSP_EXPORT_TIMEOUT` and
  `OTEL_BSP_MAX_CONCURRENT_EXPORTS`. The SDK gates both setters behind
  the experimental `experimental_trace_batch_span_processor_with_async_runtime`
  feature, and the thread-based batch processor spectro uses ignores both
  fields.
- **Not read at all** (setting them, to any value, has no effect and
  produces no error): `OTEL_BLRP_EXPORT_TIMEOUT` (the log batch timeout
  field itself only exists behind the experimental
  `experimental_logs_batch_log_processor_with_async_runtime` feature),
  `OTEL_METRIC_EXPORT_TIMEOUT` (the periodic reader has no timeout
  setter — its docs say the exporter enforces timeouts),
  `OTEL_SPAN_ATTRIBUTE_VALUE_LENGTH_LIMIT` (no such field in SDK
  `SpanLimits`; spectro does not truncate values itself, because the SDK
  enforces the other span limits at record time inside `Span` and an
  export-time rewrite would be a second limit layer the SDK cannot see),
  and `OTEL_METRICS_EXEMPLAR_FILTER` (no exemplar-filter API in the SDK
  — all metric aggregators in SDK 0.33 hardcode empty exemplars, so no
  exemplar is ever exported, whatever the filter setting). When the SDK
  gains a filter, spectro will default it to trace-based, keeping only
  the `trace_id`/`span_id` labels and a label budget of 128 code points.

OTLP/gRPC additionally requires a running Tokio runtime at
exporter-build time (tonic spawns on it); without one, `init()` fails
with a typed error instead of panicking — use HTTP+protobuf/JSON, or
call `init()` from within a Tokio runtime.

Batch-processor drop counts are likewise not programmatically readable
in SDK 0.33 (the counters are private; totals appear only in the SDK's
shutdown log events), so spectro captures those events itself:
`Guard::stats()` reports dropped spans/logs after shutdown (and `0`
for metrics, whose periodic reader has no queue and drops nothing),
plus failed export attempts per signal, and `ConfigBuilder::on_error`
registers a callback invoked when an export or shutdown fails. There
is no exported count: the SDK exposes no counter for successful
exports. A full queue drops the record and never backpressures the
request path.

### Redaction

Built-in redaction ships in v1.1 (S3): `BuiltInRedactor` implements the
v1.0 `Redactor` trait with hand-rolled, regex-free patterns —
`Authorization` / `Cookie` / `x-api-key` header values, Bearer tokens,
JWTs, generic high-entropy API keys, AWS access keys (`AKIA…`) and
secret keys, email addresses, Luhn-checked card-like numbers, and
password / private-key / blob value shapes — not just the field names.
It runs everywhere telemetry leaves the process: span attributes (and
span-event/link attributes) are redacted on span end before export,
log fields and bodies are scrubbed as the record is built, metric
labels are redacted at bind time, and console/file output lines are
scrubbed before they are written. Never log `Authorization`, `Cookie`,
or `x-api-key` values.

| Setting | Values | Default |
|---|---|---|
| `SPECTRO_PII_REDACTION_MODE` | `off` / `standard` / `strict` (case-insensitive) | `standard` |

`standard` redacts sensitive-named fields and secret-shaped values and
scrubs secret spans out of free text. `strict` additionally redacts
every string value whose field is not on the allowlist (numbers and
booleans still pass, except card-like integers). `off` passes
everything through. The allowlist is builder-only
(`ConfigBuilder::allow_field` / `allow_fields`): allowlisted fields
pass through in every mode. Matching is case-insensitive and ignores
`.` / `_` / `-` differences, so `user.email`, `user_email`, and
`user-email` are the same field. A bad env value fails `build()` /
`init()` with a typed error naming the variable.

## Development

This section is for contributors to spectro itself. Users only need Rust
1.85+ and the Install section above.

### Requirements

- Rust 1.85+ (MSRV, see `clippy.toml`) — the edition-2024 minimum,
  deliberately lower than current stable so the library stays usable on
  older toolchains
- Nightly toolchain with rustfmt, for formatting (`rustfmt.toml` enables
  unstable options)
- [`just`](https://github.com/casey/just) — the task runner

### Getting started

```bash
git clone https://github.com/auricvex-labs/spectro.git
cd spectro

just setup        # toolchains, clippy
just ci           # full verification gate: fmt-check, clippy, test, doc
just build        # build the whole workspace
cargo run -p spectro --example basic
```

### Layout

| Path | Role |
|---|---|
| `Cargo.toml` | Workspace root: shared version, edition, MSRV, license, dependencies, lints. No `[package]`. |
| `crates/spectro` | The library: the only publishable crate to start. |
| `crates/spectro/src/lib.rs` | Facade only: crate docs + re-exports. |
| `crates/spectro/src/config/` | `Config`, `ConfigBuilder`, `Exporter`, `Sampling`, and friends. |
| `crates/spectro/src/env/` | `OTEL_*` parsing and validation. |
| `crates/spectro/src/error.rs` | Typed `Error` enum (thiserror). |
| `crates/spectro/src/guard.rs` | `Guard`: flush, sync shutdown, async shutdown, drop. |
| `crates/spectro/src/init.rs` + `init/` | `init_with_config` and `ConfigBuilder::init`; provider/layer/resource setup. |
| `crates/spectro/src/transport/` | OTLP exporter construction (HTTP, gRPC, JSON). |
| `crates/spectro/src/tracing.rs` | Tracer provider and sampling. |
| `crates/spectro/src/metrics.rs` + `metrics/` | `Metrics` handle, instruments, `metrics`-crate recorder bridge, meter-provider construction. |
| `crates/spectro/src/console.rs` | Console exporters (stdout) for traces, logs, metrics. |
| `crates/spectro/src/file_appender.rs` | Rolling file log appender (daily rotation, keep-N). |
| `crates/spectro/src/prometheus.rs` + `prometheus/` | Prometheus scrape rendering, handler, standalone listener. |
| `crates/spectro/src/logs.rs` | Logger provider. |
| `crates/spectro/src/span.rs` | `SpanExt`, `InstrumentedResult`, `TimingContext`. |
| `crates/spectro/src/filter.rs` | `EnvFilter` building, `FilterBuilder`. |
| `crates/spectro/src/propagate.rs` | Global propagator setup (TraceContext + Baggage, legacy opt-ins). |
| `crates/spectro/src/redaction/` | `Redactor` trait + `BuiltInRedactor` built-ins, span/log/format redaction. |
| `crates/spectro/src/semconv.rs` | HTTP server semconv: span + duration histogram. |
| `crates/spectro/src/test.rs` | `TestTelemetry` harness (`test` feature). |
| `crates/spectro/src/macros.rs` | `try_record!` / `try_record_return!`. |
| `crates/spectro/tests/` | Integration tests, through the public API. |
| `crates/spectro/examples/` | Runnable usage examples. |

Dependencies are declared once in the root `Cargo.toml`
`[workspace.dependencies]` and inherited by member crates. Feature
flags live in `crates/spectro/Cargo.toml` (`[features]`).

### Commands

- `just ci` is the gate: formatting (nightly rustfmt), clippy (pedantic,
  deny-level), tests, and docs. Everything must pass.
- `just audit` — audit dependencies against the RustSec advisory DB.
- `just licenses` — check dependency licenses against `deny.toml`
  (cargo-deny). New dependencies must pass it; see `AGENTS.md` §8.
- `just semver-checks` — check for breaking API changes against the last
  published release (needs a published baseline).
- `just publish` — dry-run a crates.io publish; it never publishes for real.
- `just fmt` / `just clippy-fix` — auto-fix formatting and clippy findings.
- `cargo bench --bench hot_paths` — Criterion benchmarks for the hot
  paths (span creation, metric recording, log emission). No perf budget
  is enforced in CI yet.
- `./conformance/smoke-test.sh` — starts the pinned Collector +
  Jaeger + Prometheus + Loki stack in `conformance/` and asserts
  spans, metrics, and logs arrive end to end.
- Files stay at or under 350 code lines. No `unwrap()`, `expect()`,
  `panic!`, or `println!` in production code. Public items must be
  documented, and doc examples must run (never `ignore`). See `AGENTS.md`
  for the binding rules.
- `Cargo.lock` is committed deliberately, so CI, the MSRV check, and
  Dependabot all resolve against the same versions.

## CI

Consolidated workflows in `.github/workflows/`, kept few and cached so
they stay fast and cheap on Actions minutes: CI (Lint = nightly fmt,
clippy, docs, licenses; Test; MSRV on Rust 1.85), Audit (weekly
cargo-audit), and Release (manual dispatch, or automatically on `v*`
tags). Conformance runs the pinned Collector stack on pull requests
and on manual dispatch. Dependabot updates cargo and GitHub Actions
dependencies weekly.

## Publishing

Releases go through `.github/workflows/release.yml`: manual dispatch with
a version, or a push of a `v*` tag. It verifies the version matches the
workspace version, runs tests and clippy, runs `cargo package`, publishes
each publishable member to crates.io in dependency order, and creates the
GitHub Release, using that version's `CHANGELOG.md` section as the
release notes. It needs a `CARGO_REGISTRY_TOKEN` secret
(a crates.io API token), which is already set. See
`AGENTS.md` §11 for the version-bump procedure: workspace version,
`CHANGELOG.md`, and tag, in one commit.

## Scaling

The workspace starts with one lib crate, and that is the standard shape —
not a placeholder. Split a crate only when a trigger fires: one crate
passes ~3,000 lines, you need a proc-macro, you need a `no-std` core, a
subsystem pulls in a heavy dependency most users should not pay for, or
release cadences genuinely diverge. Never split by file count alone, by
layer, or to hide a messy module. The full rules — when to split, when
not to, and the six steps for doing it — are in `AGENTS.md` §9.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Please read the
[Code of Conduct](CODE_OF_CONDUCT.md) before contributing.

## Security

See [SECURITY.md](SECURITY.md). Do not open a public issue for a
vulnerability; use private vulnerability reporting or email.

## License

Dual-licensed under MIT or Apache-2.0, at your option: see
[LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
