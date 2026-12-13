# spectro OTLP relay — specification

- **Status:** Implemented and released in spectro **0.3.0** (2026-12-11). The spec below is the as-built record; §10 recommendations were followed as written, including the gzip amendment.
- **Target:** spectro **0.3.0** (new API, minor bump in 0.x). The already-published 0.2.0 is unaffected.
- **Repo state at writing:** `auricvex-labs/spectro`, main `233377c`, spectro 0.2.0 live on crates.io. OTel SDK 0.33.1 pinned exactly, MSRV 1.85.
- **Companion work (not this spec):** the spectro-kotlin client changes that point the Android exporter at the relay, and the host-server wiring in §6.

## 1. Problem, goals, non-goals

### 1.1 Problem

spectro-kotlin (Android) exports traces and logs to an OTLP endpoint
(Grafana Cloud), which requires one long-lived API token (Basic auth:
instance ID + API token). The token cannot live in the APK — anything
shipped in it can be extracted — and the endpoint cannot be left open,
or anyone on the internet can write fake telemetry, flood it, and run
up cost. Grafana Cloud offers no per-device or short-lived OTLP tokens;
there is exactly one long-lived token per stack.

The agreed direction (Ade, 2026-12-11): the telemetry travels
**app → relay host server → Grafana Cloud**. The relay runs inside the
host server process, which already holds the Grafana token in
server config and already issues short-lived, per-device, DPoP-bound
access tokens (15 min, revocable) to the app. The app authenticates to
the relay with the device token it already holds; the server forwards
to Grafana with the token the app never sees.

### 1.2 Goals

1. Telemetry reaches Grafana Cloud from the mobile app with **no
   secret in the APK** and **no open endpoint**.
2. The relay lives in **spectro as a feature-gated module**, so the host
   only implements authentication and mounts the service. All
   OTLP plumbing (decode, stamping, redaction, limits, forwarding,
   retries) is written and tested once, in the library.
3. A stolen device token has a blast radius of **one device's
   telemetry**, expires in 15 minutes, and is revocable by the host.
4. The relay is **safe by default**: authentication is mandatory,
   limits are on by default, and there is no anonymous mode.
5. The relay reuses spectro's existing pieces — the `Exporter`
   configuration, the `Redactor` trait and built-ins, `SamplingRules`,
   `RetryPolicy`, `TlsConfig`, and the tower conventions from S5 —
   instead of re-implementing them.

### 1.3 Non-goals

- **No anonymous mode.** The builder requires an authenticator; there
  is no flag, feature, or default that runs the relay without one.
- **No token minting for Grafana.** Grafana Cloud accepts only its one
  long-lived token, so there is nothing to mint. The relay holds that
  token server-side and never issues anything the client can use
  against Grafana directly.
- **No separate relay process or binary.** The relay is a tower
  `Service` mounted inside the host server (axum in the
  example host's case). The topology stays app → server → Grafana; only the code
  ownership changes.
- **No metrics in v1.** spectro-kotlin cannot export metrics yet (OTel
  Kotlin 0.11.0 has no metric reader / OTLP metric exporter; counters
  record in-process only). The relay serves `/v1/traces` and
  `/v1/logs` only. `/v1/metrics` is added later the same way, once the
  Kotlin side can send it.
- **No OTLP/JSON inbound in v1** (see §10, Q4). Protobuf only;
  gzip-compressed or uncompressed (§4 steps 2–3, §10, Q5).
- **No gRPC upstream in v1.** The relay forwards over OTLP/HTTP+protobuf
  only; a gRPC upstream is rejected at build time (§3.4).
- **No new secret storage.** The relay never stores tokens; the host
  owns its credential storage (server config / secrets manager).
- **No client-side work.** The spectro-kotlin changes (endpoint,
  auth header, buffering) are a separate spec; §7 states only the
  contract the relay guarantees the client.

## 2. Feature flag and dependencies

### 2.1 Flag

```toml
# crates/spectro/Cargo.toml
relay = [
    "tower",
    "tokio",
    "tokio/time",
    "dep:opentelemetry-proto",
    "dep:prost",
    "dep:http-body",
    "dep:http-body-util",
    "dep:flate2",
    "dep:reqwest",
    "dep:async-trait",
]
```

- `relay` is **off by default** (AGENTS.md §10: a new feature is a new
  module plus optional dependencies; named after what it enables).
- It implies `tower` (the `Service`/`Layer` traits and the `http`
  types), and `tokio` + `tokio/time` (the retry backoff sleeps on a
  Tokio runtime; the host is an axum server, so a runtime exists at
  request time).
- It does **not** imply `traces`, `logs`, or any signal feature: the
  relay decodes OTLP protobuf directly and never touches the SDK's
  trace/log providers. It also does **not** pull in `axum`: the relay
  is a plain tower `Service`, following the `tower` module's precedent
  (axum is used there only for `MatchedPath`; here it is needed only
  in dev-dependencies, tests, and the example).
- Document the feature in the crate docs (`lib.rs` features section)
  and in the README, per AGENTS.md §10. `just ci` runs
  `--all-features`; the feature matrix must also pass with
  `--no-default-features --features relay` (relay with no signal
  features), since the relay does not depend on them.

### 2.2 New direct dependencies

Declared in `[workspace.dependencies]` (AGENTS.md §8: all versions
there, member inherits), optional, enabled by the `relay` feature.
Verified against `Cargo.lock` and the registry sources on the dev VM
before writing this spec:

| Crate | Version | Why, and why no new transitive crates |
|---|---|---|
| `opentelemetry-proto` | `=0.33.1`, `default-features = false`, features `gen-tonic-messages`, `trace`, `logs` | The OTLP message types (`ExportTraceServiceRequest`, `ExportLogsServiceRequest`, `Resource`, `KeyValue`, `AnyValue`). Already in the tree via `opentelemetry-otlp`; **not** re-exported by it (checked: no `pub use opentelemetry_proto` in `opentelemetry-otlp-0.33.1/src/`), so a direct dependency is required. Feature gating verified in `opentelemetry-proto-0.33.1/src/proto.rs`: `pub mod tonic` needs `gen-tonic-messages`; `collector::trace::v1` needs `trace`; `collector::logs::v1` needs `logs`. The `trace`/`logs` features only enable the matching `opentelemetry(_sdk)` signal features, which are already in the tree. |
| `prost` | `=0.14.6` | `Message::decode` / `Message::encode` for the proto types. Already in the tree via `opentelemetry-proto`. Pinned exactly because its `rust-version` is **1.85 — exactly the MSRV floor**; a future 0.14.x could raise it above the floor. |
| `http-body` | `1` | The `Body` trait bound on the service's generic request body (§3.2). Already in the tree (1.1.0) via hyper/axum. |
| `http-body-util` | `0.1` | `Full<Bytes>` response bodies and `BodyExt` (frame-by-frame body streaming, §4 step 3). Already in the tree (0.1.5) via axum/hyper. |
| `flate2` | `1` | Gzip decompression of inbound batches (§4 step 3) and gzip compression of upstream bodies (§4 step 12). Already in the tree via `opentelemetry-otlp` (gzip-http). `rust-version = 1.67.0`, below the 1.85 MSRV floor. Chosen over `async-compression`, which is not in the lock: `flate2` is already there, covers both directions, and needs no new transitive crates. |
| `reqwest`, `async-trait`, `tokio` | already workspace deps | `reqwest` (async client for the upstream POST) and `async-trait` (the `#[async_trait]` on the extension traits) are already declared; the feature only enables them. No version change. |

No other new dependency. In particular: no `serde_json` (no JSON
inbound in v1), no Redis client (the default limit store is in-memory,
§3.3). `flate2` is in because gzip is in (§10, Q5) — it serves both
directions: inbound decompression (§4 step 3) and upstream compression
(§4 step 12).

## 3. Public API

Module `spectro::relay`, gated `#[cfg(feature = "relay")]` in
`lib.rs`, re-exported at the crate root like `tower`. Layout follows
AGENTS.md §6 (one module per concern, `lib.rs` is a facade) and §2
(≤ 350 code lines per file; split along the seams below):

```text
src/relay/
  mod.rs       — module docs, re-exports
  auth.rs      — Authenticator, RelayRequest, Identity, AuthError
  limits.rs    — Limits, LimitStore, InMemoryLimitStore
  service.rs   — RelayService
  builder.rs   — RelayBuilder
  decode.rs    — proto decode, identity stamping, proto redaction walk, re-encode
  upstream.rs  — async upstream client (TLS/auth reuse), POST + retry
  stats.rs     — RelayStats
```

### 3.1 Authentication: `Authenticator`, `RelayRequest`, `Identity`, `AuthError`

The host's only job. The trait is deliberately small: one async
method, and the relay owns everything around it.

```rust
use async_trait::async_trait;

/// What the relay hands to the authenticator: the request line facts,
/// the headers, and the already size-capped body (see §4 for the order:
/// the body is read under the size cap before auth runs, so the trait
/// can support body-bound schemes later; the cap bounds the wasted
/// work on an unauthenticated request to `Limits::max_body_bytes`).
pub struct RelayRequest<'a> {
    /// `POST` (any other method is rejected by the relay before auth).
    pub method: &'a http::Method,
    /// `/v1/traces` or `/v1/logs` (any other path is rejected before auth).
    pub path: &'a str,
    /// Request headers, including `authorization` and `content-type`.
    pub headers: &'a http::HeaderMap,
    /// Raw request body, already capped at `Limits::max_body_bytes`.
    pub body: &'a [u8],
}

/// Authenticates one relay request.
///
/// Implementations must be cheap and non-blocking per call beyond their
/// own lookup (token validation, device lookup): the relay calls this
/// on every request. The trait follows the `Redactor` precedent
/// (`Send + Sync + Debug`) and uses `#[async_trait]` like the SDK
/// `HttpClient` impl in `transport/http_client.rs`.
#[async_trait]
pub trait Authenticator: Send + Sync + std::fmt::Debug {
    /// Returns the authenticated identity, or an `AuthError` the relay
    /// maps to an HTTP status (§4). A missing or malformed credential
    /// is `AuthError::Unauthorized`; a valid credential that must not
    /// send telemetry — revoked or killed device, missing scope — is
    /// `AuthError::Forbidden`.
    async fn authenticate(&self, request: &RelayRequest<'_>) -> Result<Identity, AuthError>;
}

/// An authenticated sender: one device.
#[derive(Debug, Clone)]
pub struct Identity {
    /// The device's stable id. Stamped onto every resource as
    /// `device.id`, overriding whatever the client claimed (§4 step 9).
    pub device_id: String,
    /// Signals this identity may send, from the conventional values
    /// `"telemetry:traces"` and `"telemetry:logs"`. A signal not in
    /// this list is rejected with 403. An empty list allows nothing.
    pub scopes: Vec<String>,
    /// Extra resource attributes the relay stamps alongside `device.id`
    /// (host-chosen, host-namespaced — e.g. the example host's
    /// `example.group.id`). Client-claimed attributes with the same
    /// keys are dropped first.
    pub attributes: Vec<opentelemetry::KeyValue>,
}

impl Identity {
    /// Creates an identity with no scopes and no extra attributes.
    pub fn new(device_id: impl Into<String>) -> Self;
    /// Adds one scope.
    pub fn with_scope(mut self, scope: impl Into<String>) -> Self;
    /// Adds several scopes.
    pub fn with_scopes(mut self, scopes: impl Into<Vec<String>>) -> Self;
    /// Adds one extra resource attribute to stamp.
    pub fn with_attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> Self;
}

/// Why authentication failed. Mapped to HTTP statuses by the relay (§4).
/// Non-exhaustive: new failure modes may be added in a minor release.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// No credential, or an invalid or expired one. Relay answers 401.
    Unauthorized,
    /// Valid credential, not allowed: revoked or killed device, or a
    /// scope the identity does not hold. Relay answers 403.
    Forbidden,
    /// The auth backend itself failed (store down, lookup error).
    /// Relay answers 503. The client treats it as best-effort loss.
    Unavailable,
}
```

The relay imposes **no auth scheme**: which header the token lives in,
and how it is validated, is the authenticator's business. The example host's
implementation reads `Authorization: Bearer <access token>` and
validates the DPoP-bound token (§6), **and requires the `DPoP` proof
header on every request** (§10 Q11): a token without a valid proof is
rejected with 401, because a DPoP-bound token presented without its
proof is exactly a stolen token.

### 3.2 The service: `RelayService`

A leaf tower `Service`, not middleware: it terminates the request
(it is the handler), so there is **no `RelayLayer`** — a layer wraps
an inner service, and the relay has nothing to wrap. The host mounts
the service directly (§6). This is a deliberate decision, not an
omission.

```rust
/// Accepts OTLP/HTTP protobuf batches, authenticates them, enforces
/// limits, stamps the authenticated identity, redacts, and forwards
/// them upstream. Clone is cheap: all shared state is behind `Arc`.
/// The service never fails the call itself: every outcome is an HTTP
/// response, so `Error = Infallible` and mounting in axum is trivial.
pub struct RelayService { /* Arc-shared state */ }

impl RelayService {
    /// Creates the builder (§3.4).
    pub fn builder() -> RelayBuilder;
    /// Snapshots the counters (§3.5). All counts are exact: the relay
    /// measures them itself, unlike the SDK diagnostics in #25, where
    /// counts come from SDK events and unknown means `None`.
    pub fn stats(&self) -> RelayStats;
}

impl Clone for RelayService { /* Arc clones */ }
impl std::fmt::Debug for RelayService { /* never prints credentials */ }

impl<ReqBody> tower::Service<http::Request<ReqBody>> for RelayService
where
    ReqBody: http_body::Body<Data = bytes::Bytes> + Send + 'static,
    ReqBody::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Response = http::Response<http_body_util::Full<bytes::Bytes>>;
    type Error = std::convert::Infallible;
    type Future = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, _cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        // Always ready: limits are enforced inside `call`, not via backpressure.
    }
    fn call(&mut self, request: http::Request<ReqBody>) -> Self::Future;
}
```

Notes:

- The service is **generic over the request body type** (like
  `TelemetryService<S>` is generic over `ReqBody`): any body whose
  frames are `Bytes` works — axum's `Body`, hyper's `Incoming`, or
  a test body. The body is consumed frame-by-frame inside `call`
  (§4 step 3), never collected unboundedly. The response body is
  `Full<Bytes>`, which axum accepts.
- `Debug` never prints the upstream credential, any `Authorization`
  header, or any request body. (The `Credentials` enum already
  follows this rule; the relay follows it for everything it holds.)
- `poll_ready` always returns ready. The relay does not backpressure
  at the service level; abuse is handled by the per-identity limits
  inside `call`, which answer 429.

### 3.3 Limits: `Limits`, `LimitStore`, `InMemoryLimitStore`

```rust
/// Per-identity abuse controls. All fields are enforced; there is no
/// unlimited mode — a host that wants effectively no limits must set
/// very large numbers explicitly, and owns that risk. `build()` rejects
/// a zero value in any field with `Error::InvalidConfig` naming it.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Maximum request body, bytes. Default 1 MiB (1_048_576). A 1 MiB
    /// protobuf batch holds tens of thousands of spans; the SDK's own
    /// batch export is 512 spans, so a healthy mobile client batching
    /// every few seconds never approaches it.
    pub max_body_bytes: usize,
    /// Maximum spans in one `/v1/traces` request. Default 2_000
    /// (4x the SDK's 512-span batch). Over the cap: 429.
    pub max_spans_per_request: usize,
    /// Maximum log records in one `/v1/logs` request. Default 2_000.
    /// Over the cap: 429.
    pub max_logs_per_request: usize,
    /// Sustained requests per minute per identity. Default 60 (one
    /// batch a second, sustained — a phone batching every 5–30 s uses
    /// a small fraction of it).
    pub max_requests_per_minute: u32,
    /// Burst capacity of the per-identity token bucket. Default 120.
    pub max_burst_requests: u32,
    /// Maximum bytes accepted per identity per rolling 24 h window.
    /// Default 10 MiB (10_485_760). At that cap, 10 devices
    /// send ~100 MiB/day, ~3 GiB/month — inside Grafana Cloud's
    /// free-tier traces/logs allowances (confirm the exact allowance
    /// against the live plan at build time; see §10, Q3).
    pub max_bytes_per_day: u64,
}

impl Default for Limits { /* the defaults above */ }

/// Per-identity rate-limit state. The relay owns the policy (`Limits`);
/// the store owns only the counters. The trait is one method so a
/// custom store is trivial to write; it is `#[async_trait]` so a
/// future shared store (Redis) is possible without changing the trait.
#[async_trait]
pub trait LimitStore: Send + Sync + std::fmt::Debug {
    /// Atomically checks the per-identity token bucket
    /// (`max_requests_per_minute` / `max_burst_requests`) and the
    /// rolling-24 h byte budget (`max_bytes_per_day`) for a request of
    /// `bytes` bytes, recording the request when allowed. Returns
    /// `true` when the request is within `limits`. Called once per
    /// request, after auth, before decode (§4 step 6). The `identity`
    /// key is the authenticated `device_id`.
    async fn allow(&self, identity: &str, limits: &Limits, bytes: usize) -> bool;
}

/// The default store: `Mutex<HashMap<String, Bucket>>` in memory.
/// Correct for a single-process host (the example host runs one
/// Fly.io instance). With several instances, each enforces its own budget —
/// still safe, just per-instance rather than global (§10, Q9).
/// Entries untouched for over 25 h are pruned when the map grows past
/// 10_000 entries, so the map cannot grow without bound.
#[derive(Debug, Default)]
pub struct InMemoryLimitStore { /* ... */ }
```

### 3.4 Builder: `RelayBuilder`

```rust
pub struct RelayBuilder { /* ... */ }

impl RelayBuilder {
    /// Sets the authenticator. **Required**: `build()` returns
    /// `Err(Error::invalid_config("relay.authenticator", "an
    /// authenticator is required; the relay never runs without
    /// authentication"))` when it is missing. (Typestate was
    /// considered and rejected: the repo's builders are plain builders
    /// whose `build()` validates, e.g. `ExporterBuilder`; the relay
    /// follows them.)
    pub fn authenticator(mut self, authenticator: std::sync::Arc<dyn Authenticator>) -> Self;
    /// Sets the upstream as a spectro `Exporter` (endpoint +
    /// credentials + TLS + retry + compression). **Required**:
    /// `build()` returns `Err(Error::invalid_config(
    /// "relay.upstream.endpoint", ...))` when no endpoint is set.
    /// The protocol must be `HttpProtobuf`; `Grpc` or `HttpJson` is
    /// `Err(Error::invalid_config("relay.upstream.protocol", "the relay
    /// forwards over OTLP/HTTP+protobuf only; ..."))`.
    pub fn upstream(mut self, exporter: Exporter) -> Self;
    /// Overrides the limits. Default: `Limits::default()` (§3.3).
    pub fn limits(mut self, limits: Limits) -> Self;
    /// Overrides the limit store. Default: `InMemoryLimitStore`.
    pub fn limit_store(mut self, store: std::sync::Arc<dyn LimitStore>) -> Self;
    /// Overrides the redactor. Default: `BuiltInRedactor::default()`
    /// (Standard mode). The same redactor the host's own telemetry
    /// uses can be passed here for consistent rules.
    pub fn redactor(mut self, redactor: std::sync::Arc<dyn Redactor>) -> Self;
    /// Sampling rules applied post-hoc to relayed spans (§4 step 11).
    /// Default: none (forward everything that passes the limits).
    pub fn sampling_rules(mut self, rules: SamplingRules) -> Self;
    /// Builds the service, including the upstream async reqwest client
    /// (TLS loaded from the `Exporter`'s `TlsConfig`, same validation
    /// as `transport::build_http_client`: TLS with a non-`https://`
    /// endpoint and a malformed CA/identity PEM fail here with
    /// `Error::InvalidConfig` / `Error::ExporterBuild`). No Tokio
    /// runtime is needed at build time; one is required at request
    /// time, which any axum server provides.
    pub fn build(self) -> Result<RelayService, Error>;
}
```

### 3.5 Stats: `RelayStats`

```rust
/// Exact counters for the relay, all measured by the relay itself
/// (contrast `diagnostics::Stats`, whose counts come from SDK events
/// and are `None` until reported). Plain `u64`: every value here is
/// known, never estimated.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RelayStats {
    /// Requests accepted and forwarded upstream (including empty batches).
    pub requests_accepted: u64,
    /// Requests rejected by authentication (401/403/503).
    pub requests_rejected_auth: u64,
    /// Requests rejected by limits (413/429).
    pub requests_rejected_limits: u64,
    /// Requests rejected as malformed (400/415/404/405).
    pub requests_rejected_malformed: u64,
    /// Spans forwarded upstream.
    pub spans_forwarded: u64,
    /// Spans dropped by sampling rules (§4 step 11).
    pub spans_dropped_sampling: u64,
    /// Log records forwarded upstream.
    pub logs_forwarded: u64,
    /// Upstream attempts that failed after retries (§4 steps 12–13).
    pub upstream_errors: u64,
    /// Bytes forwarded upstream (re-encoded request bodies).
    pub bytes_forwarded: u64,
}
```

### 3.6 Errors

**Reuse `spectro::Error`; no new error type.** The relay service
itself never returns `Err` (`Error = Infallible`); per-request
failures are HTTP responses (§4). Only construction fails as a Rust
error, and those fit the existing variants:

- `Error::InvalidConfig` — missing authenticator, missing upstream
  endpoint, non-`HttpProtobuf` upstream protocol, zero limit, TLS
  with a non-`https://` endpoint. Each names the field, per the
  repo's rule that a bad value fails with a typed error naming the
  variable.
- `Error::ExporterBuild` — the upstream HTTP client could not be
  built (malformed CA/identity PEM, client build failure).

`AuthError` (§3.1) is separate on purpose: it is the *host's*
failure vocabulary, mapped to HTTP statuses by the relay, not a
spectro error.

## 4. Request flow

One request, in order. Steps 1–2 need no authentication and run
before any body is read; steps 3–6 need only headers plus the capped
body; step 7 onwards works on the decoded batch.

1. **Route and method.** The service dispatches on the request path:
   a path ending in `/v1/traces` is traces, `/v1/logs` is logs. Any
   other path → **404**, empty body. A non-`POST` method → **405**,
   empty body. (The host mounts the same service at both paths, §6;
   the dispatch is defensive — the router should never send another
   path here.)
2. **Content checks, from headers only.** `Content-Type` must be
   `application/x-protobuf` (media type compared case-insensitively,
   parameters ignored) — anything else → **415**, empty body.
   `Content-Encoding` must be absent, `identity`, or `gzip` — any
   other encoding → **400**, empty body. If `Content-Length` is
   present and exceeds `Limits::max_body_bytes` → **413**, empty
   body, without reading. (The `Content-Length` bound applies to the
   compressed bytes on the wire; the decompressed bound is enforced
   in step 3.)
3. **Read the body, streaming, under the cap.** The body is
   consumed frame-by-frame via `BodyExt::into_data_stream`,
   accumulating into a `Vec` with the cap checked per frame;
   crossing it stops the read and answers **413**. `collect()` is
   **not** used: it buffers everything first, so it cannot enforce
   the cap. A missing `Content-Length` (chunked) is handled the
   same way — the cap, not the header, is the bound. A frame error
   (transport failure mid-body) → **400**. **If `Content-Encoding`
   is `gzip`, the capped bytes are decompressed before decode
   (step 7): the decompression streams and the same
   `Limits::max_body_bytes` cap is enforced on the *decompressed*
   size — the moment decompressed output exceeds the cap the relay
   stops and answers **413**, without buffering unbounded output.
   A gzip stream that fails to decode → **400**. This is the
   zip-bomb protection (§5): a small wire body must never expand
   into unbounded memory.
4. **Authenticate.** The relay calls
   `Authenticator::authenticate` with the `RelayRequest` (method,
   path, headers, capped body). `AuthError::Unauthorized` → **401**;
   `Forbidden` → **403**; `Unavailable` → **503**. All with empty
   bodies. The relay imposes no scheme: which header carries the
   credential is the authenticator's decision.
5. **Scope check.** The signal for the path must be in
   `Identity::scopes` (`telemetry:traces` / `telemetry:logs`) —
   otherwise **403** (counted as an auth rejection).
6. **Rate-limit check.** `LimitStore::allow(device_id, limits,
   body_len)` — token bucket plus rolling-24 h byte budget. `false`
   → **429** with a `Retry-After: 60` header (seconds), empty body.
   The check consumes quota even if the request later fails decode:
   a malformed request still costs server work, and the quota exists
   to bound that cost.
7. **Decode.** `prost::Message::decode` into
   `ExportTraceServiceRequest` or `ExportLogsServiceRequest`
   (`opentelemetry_proto::tonic::collector::{trace,logs}::v1`). A
   decode failure → **400**, empty body. An empty batch (no
   `resource_spans` / `resource_logs`) is **accepted**: **200** with
   an empty response, counted in `requests_accepted` with zero
   spans/logs. The relay does **not** validate trace/span ID lengths
   or timestamp ranges — that is the upstream's job; the relay is
   not a validator.
8. **Count check.** Decoded span / log-record counts over
   `max_spans_per_request` / `max_logs_per_request` → **429**
   (limit rejection), empty body. The whole request is rejected;
   the relay never forwards a truncated prefix of a batch.
9. **Stamp identity.** For every resource in the batch: drop any
   resource attribute whose key is `device.id` or one of the
   `Identity.attributes` keys (exact match — OTel keys are
   case-sensitive), then set `device.id` to the authenticated
   `device_id` and add the extra attributes. A batch with no resource
   gets one created carrying exactly the stamped attributes. The
   client's `service.name` and `service.instance.id` are **not**
   touched: they identify the app, not the device, and are
   legitimate client data.
10. **Redact.** Walk the decoded batch with the configured `Redactor`
    (default `BuiltInRedactor`, Standard mode) — span attributes,
    span-event attributes, span-link attributes, log-record attributes
    and log bodies. This is a **new walk over the proto types**
    (`decode.rs`): the existing `redact_attributes` /
    `redact_any_value` work on the SDK's `opentelemetry::Value` /
    `logs::AnyValue`, not on proto `AnyValue`, so they cannot be
    reused as-is. The *rules* are reused — the same `Redactor`
    trait, the same sensitive-field patterns, the same
    `[redacted]` replacement. Proto specifics: `bytes_value` is
    opaque and always becomes `[redacted]`; maps recurse per key;
    arrays recurse per element; a 13–19 digit Luhn-valid integer
    is a card number and is redacted. Redaction runs after stamping,
    so a stamped identity value is never itself redacted (device
    ids are opaque identifiers, not secrets).
11. **Sample (spans only).** Apply `SamplingRules` post-hoc, per
    span: a drop rule drops the span whatever else matches;
    `KeepErrors` shields a span from drop rules; `KeepSlow` /
    `KeepStatusRange` defer to the inner sampler (which, for a relay
    with no inner sampler configured, means: forward). With no rules
    configured, everything forwards. Notes, carried over from the
    S4 rules: sampling decides on what the span carries — errors
    are detected from error attributes / 5xx status, never from
    `Status::Error` (set after sampling would decide); slow spans
    are detected from a caller-supplied `duration_ms` attribute.
    This is a **filter on already-created spans**, not head
    sampling: it cannot keep what the client already dropped.
    Dropped spans are counted in `spans_dropped_sampling` and
    reported in the response's `partial_success` (step 14). Log
    records are never sampled.
12. **Re-encode and forward upstream.** The mutated batch is
    re-encoded with prost and POSTed to
    `{endpoint}/v1/traces` or `/v1/logs` (the same
    `transport::http_endpoint` rule: endpoint with a trailing slash
    trimmed, suffix appended). Headers on the upstream request are
    built from the `Exporter`'s credentials only — Bearer, Basic,
    custom headers, or the rotating callback invoked per attempt —
    reusing the header-building logic from `transport` (not a copy).
    **Client headers are never forwarded upstream**, and upstream
    response headers are never returned to the client. When
    `Exporter.compression` is `Gzip`, the body is gzipped and
    `Content-Encoding: gzip` is set. Per-attempt timeout is
    `Exporter.timeout` (default 10 s).
13. **Retries.** The upstream POST retries under the `Exporter`'s
    `RetryPolicy` (default: the SDK recommended policy — 3 retries,
    100 ms initial, 1600 ms max, 100 ms jitter), with the same
    retryable classification documented for the SDK exporter in
    `config/exporter.rs`: **retryable** are 429 and 503 (a
    `Retry-After` header, seconds or HTTP date, seeds the backoff,
    any single throttle sleep capped at 30 s), 502 and 504, and
    transport errors; **never retried** is 401 and any other 4xx.
    The retry loop is the relay's own (the SDK exporter's loop is
    inside the exporter and cannot be reused for a raw POST), but it
    follows the same rules, and the same `RetryPolicy` type.
14. **Respond.**
    - Upstream 2xx → **200** with `Content-Type:
      application/x-protobuf` and the matching
      `ExportTraceServiceResponse` / `ExportLogsServiceResponse`.
      When sampling dropped spans, `partial_success` is set:
      `rejected_spans` (or `rejected_log_records`, always 0 in v1)
      is the dropped count and `error_message` names the rule that
      dropped them. The response reflects the **relay's** decisions,
      not the upstream's: an upstream `partial_success` body is
      ignored.
    - Upstream failure after retries → **502 Bad Gateway**, empty
      body. The upstream's response body is never passed through (it
      may contain backend details); the failure is logged server-side
      at WARN with the status only, and counted in
      `upstream_errors`.

**What the relay is not:** it is not a byte-preserving proxy.
prost drops unknown fields on decode, so a re-encoded batch may
differ from the client's bytes even when nothing was stamped,
redacted, or sampled. That is accepted: the relay's job is
authenticated, attributed, scrubbed forwarding, not byte fidelity.

## 5. Security defaults and abuse controls

- **Auth is mandatory.** `build()` fails without an authenticator
  (§3.4). There is no anonymous mode, no allowlist bypass, and no
  "dev mode" flag on the relay itself. A host that needs an
  unauthenticated test endpoint builds one outside the relay.
- **Limits are on by default** (`Limits::default()`, §3.3). They can
  be tuned, not turned off: `build()` rejects a zero in any field.
  Setting very large numbers is possible and is the host's explicit,
  documented risk.
- **Body cap** (`max_body_bytes`, default 1 MiB) is enforced while
  streaming, before auth and before decode, so an oversized request
  cannot force the server to buffer unboundedly.
- **Decompressed-size cap (zip-bomb protection).** The same
  `max_body_bytes` cap bounds the *decompressed* body (§4 step 3):
  decompression streams with the cap enforced on output, so a small
  gzip body that expands far beyond the cap is stopped with **413**
  before it can exhaust memory. The cap is on decompressed bytes,
  not on the wire bytes — the wire size is bounded separately by
  the same cap in step 2.
- **Identity cannot be spoofed.** Client-claimed `device.id` and
  extra-attribute keys are dropped and replaced with the
  authenticated values (§4 step 9). A device can only ever send as
  itself.
- **Kill-switch.** The host kills a device by making its
  authenticator return `AuthError::Forbidden` for it — typically by
  deleting or flagging the device record. No relay-level kill-switch
  list is needed, and no relay restart is needed to enforce it.
- **Blast radius.** A stolen device token buys one device's
  telemetry, bounded by that device's limits, until it expires
  (15 min in the example host) or the device is revoked. The Grafana
  credential is never in a response, a log line, or a client-visible
  header: the relay never echoes upstream headers or bodies, and
  its `Debug` impls never print secrets (the `Credentials` enum
  already redacts secrets in `Debug`; the relay holds no token
  material in any loggable field).
- **Logging discipline.** Rejections are logged at WARN with the
  device id (when known) and the reason only — never the
  `Authorization` value, never body bytes, never upstream response
  bodies. There is no debug logging of batches: a batch may contain
  PII even after redaction decisions, and a debug log would bypass
  them.
- **Upstream failure is best-effort.** The relay answers 502 and
  the client drops the batch (§7). Telemetry loss is acceptable;
  the app never blocks or retries forever on it.
- **No request smuggling surface.** The relay forwards exactly one
  upstream POST per accepted request, with headers it builds itself.
  It does not forward `Content-Length`, `Transfer-Encoding`,
  `Host`, or any client header upstream.

## 6. Host wiring (example)

This section shows the wiring is genuinely small. It is a sketch
against the *described* server behaviour (DPoP-bound access token,
device lookup); the exact token-validation function names are
**to-be-confirmed at build time** against the host server
source — do not invent them here.

```rust
use std::sync::Arc;

use spectro::relay::{AuthError, Authenticator, Identity, RelayRequest, RelayService};
use spectro::Exporter;

/// The host's half of the relay: validate the device access token.
/// Holds a handle to the server's token/device store (exact type and
/// validation function names TBC at build time).
#[derive(Debug)]
struct ExampleHostAuth {
    state: Arc<ServerState>, // TBC: the server's shared state handle
}

#[async_trait::async_trait]
impl Authenticator for ExampleHostAuth {
    async fn authenticate(&self, request: &RelayRequest<'_>) -> Result<Identity, AuthError> {
        // 1. Bearer token from the Authorization header; missing or
        //    malformed -> Unauthorized.
        let token = bearer_token(request.headers()).ok_or(AuthError::Unauthorized)?;
        // 2. Validate the DPoP proof from the `DPoP` header against the
        //    device's registered public key (signature, `htm`/`htu`
        //    match, `jti` replay, `iat` freshness) using the server's
        //    existing DPoP validator — no new crypto here. Missing or
        //    invalid proof -> Unauthorized: a DPoP-bound token without
        //    its proof is a stolen token.
        // 3. Validate the DPoP-bound access token and look up the
        //    device (TBC: exact server function). Expired/invalid ->
        //    Unauthorized; revoked/killed device -> Forbidden; store
        //    failure -> Unavailable.
        let device = self.state.validate_device_token(token).await?; // TBC
        // 3. Identity: the device id, the signals it may send, and the
        //    group id as a stamped resource attribute.
        Ok(Identity::new(device.id)
            .with_scopes(["telemetry:traces", "telemetry:logs"])
            .with_attribute("example.group.id", device.group_id))
    }
}

// Build once at server startup; mount on both OTLP paths.
let relay = RelayService::builder()
    .authenticator(Arc::new(ExampleHostAuth { state: state.clone() }))
    .upstream(
        Exporter::builder()
            .endpoint("https://otlp-gateway-prod-<region>.grafana.net/otlp")
            .basic_auth("<instance-id>", grafana_api_token) // from server config
            .build(),
    )
    .build()?;

let app = Router::new()
    // ... existing routes ...
    .route_service("/v1/traces", relay.clone())
    .route_service("/v1/logs", relay);
```

What stays in **server config** (Fly.io secrets / server config
file, never in the app): the Grafana endpoint, the instance ID,
and the API token. What stays in **server code**: the
`Authenticator` implementation above (~30 lines), the two
`route_service` mounts, and optional limits tuning
(`.limits(Limits { ..Limits::default() })`). The Grafana token is
read from config at startup; rotating it is a server redeploy, and
the app is unaffected.

Server dependency change: `spectro = { version = "0.3", features
= ["relay"] }` (plus whatever the server already enables). No
change to the server's own telemetry init: the relay is independent
of `Config::init()` and uses its own `Exporter` value.

## 7. Client contract (spectro-kotlin)

The Kotlin work is **not** part of this spec; this section states
only what the relay guarantees the client, so the Kotlin spec can
rely on it.

- **Transport.** `POST https://<relay-host>/v1/traces` and
  `/v1/logs`, `Content-Type: application/x-protobuf`, body is the
  OTLP protobuf export request, **gzip-compressed**
  (`Content-Encoding: gzip`) — the stock OTLP HTTP exporter gzips
  every request and offers no switch to turn it off, so the relay
  accepts gzip (§4 steps 2–3). Uncompressed bodies
  (`Content-Encoding` absent or `identity`) are also accepted.
- **Auth.** `Authorization: Bearer <device access token>` — the same
  short-lived token the app uses for the host API. The token
  is refreshed by the app's normal token flow; the relay never sees
  a refresh. **Plus a fresh `DPoP` proof header on every request**
  (§10 Q11): the app signs a new proof per batch (the stock
  exporter's per-request header supplier), and the relay rejects a
  batch with no valid proof as 401. A batch whose token is valid
  but whose proof is missing or invalid is treated exactly like a
  bad token.
- **Batching.** The client batches spans/logs and sends them on its
  normal schedule (not one request per span). The relay's defaults
  assume a batch every few seconds at most (§3.3).
- **Response codes.** The client relies on exactly the table in §4
  step 14: `200` means accepted (check `partial_success` for
  relay-dropped spans); `429` means back off until `Retry-After`
  (60 s) and then resume; `401`/`403` mean the token is bad or the
  device is not allowed — re-authenticate once, and if it persists,
  stop sending and surface nothing to the user; `502`/`503` mean
  the server side is having trouble — drop the batch and continue;
  `400`/`413`/`415` mean the client sent something the relay will
  never accept — drop the batch and log the bug locally, do not
  retry. (413 covers both an over-cap wire body and a batch whose
  decompressed size exceeds the cap.)
- **Best-effort.** Telemetry never blocks the UI, never blocks an
  API call, and never retries forever. Local buffering is bounded;
  when the buffer is full the oldest data is dropped, not the
  newest. If the relay is unreachable, the app works normally and
  the telemetry is lost.

## 8. Testing and definition of done

### 8.1 Unit tests (`src/relay/*/tests.rs` or `#[cfg(test)]` modules)

- Auth: missing header → 401; bad token → 401; revoked device →
  403; auth-backend failure → 503; valid token → identity returned
  with the right device id, scopes, and attributes.
- Scope: an identity without `telemetry:logs` sending to `/v1/logs`
  → 403; with it → accepted.
- Limits: a request over `max_body_bytes` → 413 without the body
  being decoded; a batch over `max_spans_per_request` → 429; the
  token bucket refuses the 121st burst request and allows again
  after refill; the daily byte budget refuses past the cap.
- Stamping: a batch claiming `device.id = "someone-else"` is
  forwarded with the authenticated id; a batch with no resource
  gains one; a batch with two resources has both stamped;
  `service.name` survives untouched.
- Redaction: a span attribute named `password` and a Bearer token
  in a log body arrive upstream as `[redacted]`; a `bytes_value`
  log body is redacted; a nested map key `password` is redacted.
- Decode: malformed protobuf → 400; wrong content-type → 415;
  unknown content-encoding → 400; empty batch → 200 with zero counts.
  Gzip: a gzip-compressed batch (traces and logs) is accepted and
  forwarded correctly; a gzip body whose decompressed size exceeds
  `max_body_bytes` → 413; a small gzip body that expands far beyond
  the cap (zip-bomb shape) → 413 without excessive memory;
  uncompressed bodies keep working.
- Sampling: a `DropRoute` rule drops the matching span and the
  response reports it in `partial_success.rejected_spans`; a
  `KeepErrors` span survives a drop rule that would otherwise match.
- Upstream retry: a fake upstream returning 429 with
  `Retry-After: 1` is retried and then succeeds; a fake upstream
  returning 401 is **not** retried and the relay answers 502.
- Stats: after a fixed scripted sequence, `stats()` returns the
  exact counts (accepted, auth-rejected, limit-rejected, forwarded,
  dropped-by-sampling, upstream errors).

### 8.2 Integration tests

- A real axum app with the relay mounted (`route_service` on both
  paths) plus a fake upstream collector (a tiny axum server that
  records the raw bytes it receives and answers 200): a client
  POSTs a batch with a valid test authenticator, and the test
  asserts the bytes the upstream received decode to a batch whose
  resources carry the stamped `device.id`, whose secret attributes
  are `[redacted]`, and whose request carried the upstream
  `Authorization` header — and that the client's `Authorization`
  header was **not** forwarded.
- The same setup with a bad token: the upstream receives nothing
  and the client gets 401.
- The same setup with the upstream down: the client gets 502 and
  the relay's `upstream_errors` increments by one.

### 8.3 Example and docs

- Runnable example `crates/spectro/examples/relay_axum.rs`
  (`required-features = ["relay"]`), mirroring
  `axum_telemetry.rs`: builds a relay with a test authenticator
  that accepts a fixed token, mounts it, serves one request, prints
  the status, exits. Runnable doc examples, never `ignore`.
- Crate docs (`lib.rs` features section) and README document the
  `relay` feature, the mandatory-auth rule, and the default limits.
- CHANGELOG entry (§9).

### 8.4 Verification gates

- `just ci` exit 0 (format, clippy with deny-level lints,
  `--all-features` tests, docs). Expect the test count to rise from
  370; record the new count at build time.
- `cargo test --no-default-features --features relay` exit 0 (the
  relay does not depend on the signal features).
- `cargo semver-checks` against 0.2.0: all new API is additive;
  the only new enum (`AuthError`) is `#[non_exhaustive]`; no
  existing public item changes. Any failure is a build failure, not
  something to work around.
- `just audit` exit 0. `cargo +1.85 check --workspace
  --all-targets --all-features --locked` exit 0 (MSRV floor: prost
  0.14.6 sits exactly on it).
- No `unwrap` / `expect` / `panic` / `print!` in library code
  outside `#[cfg(test)]` (clippy deny lints enforce this); no file
  over 350 code lines (AGENTS.md §2).
- `cargo publish -p spectro --dry-run --locked` exit 0 with the
  `relay` feature enabled and disabled.

### 8.5 Honesty rules (same as #25)

- Tests use a **fake upstream collector**, never Grafana Cloud.
  No test, doc, or log claims Grafana acceptance, a live trace id,
  or a real Grafana round-trip. Live Grafana verification, if Ade
  wants it, is a separate manual step with a real token, recorded
  as such.
- **No invented counts.** Every `RelayStats` field is counted by
  the relay from requests it actually handled. A count the relay
  cannot know (e.g. how many spans Grafana stored) is never
  reported — there is no field for it.
- The fake upstream asserts on the **decoded bytes it received**,
  not on a mock of the relay's internals.

## 9. Versioning and rollout

- **0.3.0.** New public API (`spectro::relay`, `Authenticator`,
  `Identity`, `AuthError`, `RelayService`, `RelayBuilder`, `Limits`,
  `LimitStore`, `RelayStats`) is a minor bump in 0.x. No existing
  public item changes; no breaking change. 0.2.0 (and its published
  crate) is unaffected — the relay only exists from 0.3.0 onward.
- CHANGELOG entry shape:

  ```markdown
  ## [0.3.0] - 2026-12-XX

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
  ```

- The relay ships **unpublished until 0.3.0 is released**: no tag,
  no publish from this work alone. A host server cannot use
  it until 0.3.0 is on crates.io (or a git dependency, if Ade
  prefers that for integration testing — decide at build time).
- The crates.io token ("Github") expires **Dec 16 2026**; if the
  0.3.0 publish slips past that, a new token is needed first.

## 10. Open questions for Ade

1. **Decode–stamp–re-encode vs pass-through.** *Recommendation:
   decode–stamp–re-encode, as specified.* The identity stamp is
   the property that stops one device impersonating another, and
   stamping requires decoding. Pass-through would be simpler and
   byte-preserving, but it could not stamp or redact, so the
   relay would be an authenticated pipe, not a guard. Cost: the
   relay drops unknown proto fields on re-encode (§4).
2. **Sampling on relayed spans.** *Recommendation: apply
   `SamplingRules` post-hoc as specified, default off.* It reuses
   S4 instead of inventing a second rules language, and a host
   that wants no sampling configures nothing. Alternative: no
   sampling in v1 (limits alone bound volume) — simpler, but then
   a noisy device's error spans cannot be preferentially kept.
3. **Default limits** (§3.3: 1 MiB body, 2,000 spans/logs per
   request, 60 req/min sustained / 120 burst, 10 MiB/day per
   device). *Recommendation: ship these.* They are generous for a
   small deployment and tight enough to bound abuse, but
   the daily byte cap in particular is a guess at Grafana's
   free-tier budget — confirm against the live plan, or raise it
   if the trial allowance is larger.
4. **OTLP/JSON inbound.** *Recommendation: out of v1 (protobuf
   only).* JSON would need the `with-serde` proto feature plus
   `serde_json` and the proto JSON mapping (hex trace/span ids),
   for a client that already speaks protobuf. Revisit if a
   non-protobuf client ever needs the relay.
5. **gzip-encoded inbound requests.** *Recommendation: in v1 —
   accept gzip (see §4 steps 2–3).* The stock OTLP HTTP exporter
   on the Kotlin side gzips every request (Ktor ContentEncoding
   `Mode.All`) with no switch to turn it off, so a relay that
   answers gzip with 400 would reject every stock-exporter request
   (verified from the OTel Kotlin SDK 0.11.0 bytecode; an earlier
   draft of this spec wrongly claimed the exporter sends
   uncompressed protobuf by default). Decompression uses `flate2`
   (already in the lock, `rust-version = 1.67.0`, below the 1.85
   MSRV floor; chosen over `async-compression`, which is not in
   the lock) with the same `max_body_bytes` cap enforced on the
   decompressed size as zip-bomb protection (§4 step 3, §5).
6. **Metrics (`/v1/metrics`).** *Recommendation: out of v1, add
   later the same way* (decode `ExportMetricsServiceRequest`,
   stamp, redact labels, forward). Blocked on the Kotlin side
   anyway — the SDK cannot export metrics yet.
7. **Should `RelayStats` also be exportable as metrics?**
   *Recommendation: `stats()` snapshot only in v1.* The host can
   already read it and export it through its own telemetry if it
   wants; building relay-owned instruments now would couple the
   relay to the host's meter.
8. **`AuthError::Unavailable` → 503.** *Recommendation: yes.*
   It tells the client the failure is the server's, not the
   token's, so the client drops the batch instead of
   re-authenticating. Alternative: map it to 401 — wrong, it would
   make clients churn tokens on a server outage.
9. **In-memory limit store assumes one server instance.**
   *Recommendation: accept for v1.* The example host runs a
   single Fly.io instance, so per-process budgets are the real budgets.
   If the server ever scales out, each instance enforces its own
   budget (still safe, just not global); a shared store is a later
   change behind the same `LimitStore` trait.
10. **Naming.** `relay` feature, `spectro::relay` module,
    `RelayService`, `Authenticator`, `Identity`, `AuthError`,
    `Limits`, `RelayStats`. *Recommendation: keep these.* They
    follow the repo's naming (short names, no role suffixes,
    feature named after what it enables).
11. **DPoP proof header.** The spec as released in 0.3.0 said
    Bearer only and left the proof header unconfirmed. *Decision
    (Ade, 2026-12-11): require it.* The tokens are DPoP-bound, so
    a token presented without its proof is exactly a stolen token;
    accepting it would downgrade the token's security property at
    the one endpoint built for untrusted clients. No new crypto in
    spectro: the host's `Authenticator` validates the proof with
    the server's existing DPoP validator, and the client sends a
    fresh proof per batch through the stock exporter's per-request
    header supplier (§3.1, §6, §7). Tracked as issue #42.

## Appendix A. File layout at build time

Per AGENTS.md §6 (one module per concern) and §2 (≤ 350 code lines
per file); the builder owns the final split, but the starting shape
is §3's `src/relay/` tree. New public surface is re-exported from
`relay/mod.rs` and from the crate root in `lib.rs`, next to the
`tower` re-exports. No change to `Config`, `Guard`, `init()`, or any
existing module's public API.

## Appendix B. Evidence this spec rests on

Verified on the dev VM against `auricvex-labs/spectro` main `233377c`
before writing; re-verify at build time if main has moved.

- `crates/spectro/src/lib.rs` — facade layout, feature list,
  re-export style; `tower` is `#[cfg(feature = "tower")]` with
  root re-exports of `TelemetryLayer` / `TelemetryService`.
- `crates/spectro/src/tower/mod.rs`, `tower/server.rs` — the
  Layer/Service shape, `Clone` + `Debug` services, `poll_ready`
  delegating to the inner service, `ActiveGuard` Drop-guard
  pattern, "library, not a server: never listen, bind, or run an
  event loop".
- `crates/spectro/src/transport/mod.rs` — `http_endpoint()`
  appends `/v1/{signal}`; `apply_http_credentials` (Bearer /
  Basic / Headers; rotating handled per-request); `TlsConfig`
  validation rules; `sdk_retry_policy` mapping.
- `crates/spectro/src/transport/http_client.rs` — the custom
  client is a *blocking* reqwest client built on a dedicated
  thread because building one inside a Tokio runtime can panic;
  the relay's async client has no such constraint (stated in §3.4).
- `crates/spectro/src/config/exporter.rs` — `Exporter` /
  `ExporterBuilder` (endpoint, protocol, 10 s timeout,
  credentials, compression, TLS, retry policy), `RetryPolicy`
  (recommended 3 / 100 ms / 1600 ms / 100 ms) and the retryable
  classification (429/503 + `Retry-After` capped at 30 s, 502/504,
  transport errors; 401 never retried).
- `crates/spectro/src/config/credentials.rs` — `Credentials`
  (None / Bearer / Basic / Rotating / Headers), `Debug` never
  prints secrets, `TokenCallback` invoked per attempt.
- `crates/spectro/src/config/protocol.rs` — `Protocol`
  (`HttpProtobuf` default / `Grpc` / `HttpJson`).
- `crates/spectro/src/redaction/mod.rs` — `Redactor` trait
  (`Send + Sync + Debug`), `redact_attributes` (pub, SDK types),
  `redact_any_value` (`pub(crate)`, SDK `AnyValue` — not usable
  on proto types, hence the new walk in §4 step 10),
  `default_redactor()`, `[redacted]` replacement.
- `crates/spectro/src/config/sampling/rules/mod.rs` — rules wrap
  an inner sampler; drop rules drop; `KeepErrors` force-keeps;
  `KeepSlow` / `KeepStatusRange` defer; errors via attributes /
  5xx, slow via `duration_ms`.
- `crates/spectro/src/error.rs` — non-exhaustive thiserror `Error`
  (`InvalidConfig`, `ExporterBuild`, …); "adding a variant is a
  minor, non-breaking change".
- `crates/spectro/src/diagnostics.rs` — `Stats` honesty rule
  (`Option<u64>`, unknown is `None`, never invented); contrasted
  with `RelayStats` in §3.5.
- `Cargo.toml` / `Cargo.lock` — workspace deps all in the root
  (AGENTS.md §8); `opentelemetry-proto =0.33.1` and `prost
  =0.14.6` already in the lock via `opentelemetry-otlp`;
  `http-body-util 0.1.5`, `bytes 1.12.2` already in the lock via
  axum/hyper; `opentelemetry-otlp` 0.33.1 does **not** re-export
  `opentelemetry_proto`.
- `opentelemetry-proto-0.33.1/src/proto.rs:425-460` —
  `pub mod tonic` needs `gen-tonic-messages`;
  `collector::{trace,logs}::v1` need `trace` / `logs`;
  `ExportTraceServiceRequest` /
  `ExportLogsServiceRequest` exist with those features.
- `opentelemetry-proto-0.33.1/Cargo.toml` — `rust-version =
  1.75.0`; `prost-0.14.6/Cargo.toml` — `rust-version = 1.85`
  (exactly the MSRV floor; hence the exact pin in §2.2).
- `crates/spectro/examples/axum_telemetry.rs` — the runnable
  example pattern (`.layer(...)` on a `Router`, real request,
  prints status, exits); the relay example mirrors it.
- `AGENTS.md` §2 (≤ 350 code lines), §6 (library, not
  application; facade), §10 (features), §11 (semver-checks
  before release).
