# observability

Tracing and metrics backend wiring over [`observability-core`](../observability-core): a
subscriber pipeline, a metrics recorder, and one shared OTLP config. This is where every heavy
backend dependency lives, all feature-gated. Depend on this crate in a binary or service crate.
A hot-path crate built with that binary, or pinned to the same tag, depends on
`observability-core` alone. A library published for third parties defines its own gate instead:
see [Published libraries](../../README.md#published-libraries).

## Two subsystems, one coupling

`init` brings up two subsystems that share nothing at runtime except a single `OtlpConfig`.

### Subscriber pipeline (`init_pipeline`)

Builds one `tracing_subscriber::Registry` and installs it as the global default via `try_init`
(a second call returns `PipelineError::AlreadyInit` instead of panicking).

- **Logging fans out** across every configured `LogSink`: stdout, rolling file, or the OTLP-log
  bridge, each with its own `LogFormat` (`Json`, `Bunyan`, `Pretty`) and its own level filter.
  Every non-blocking file sink hands back a `WorkerGuard` retained in `PipelineGuard`, so tail
  lines flush on shutdown.
- **Tracing is a single OTLP span sink** by design: never fanned out, never written to disk.

Each layer has a filter. The OTel span layer and the OTLP log bridge use the sink's level
filter plus a thread filter that drops events and spans created on the exporter's own threads
(`observability-otlp` and the SDK's batch and periodic threads). Exporting therefore never
produces more telemetry for the same exporter. App events with a `tonic`, `hyper`, or `reqwest`
target still export. The stdout and file sinks keep only their level filter, and export errors
still show in local logs.

`init_pipeline` builds every layer before it installs anything, and returns `Err` for config the
build cannot honor: tracing or an OTLP log sink without `otlp`, a sink that needs a cargo feature
the build lacks, an exporter that fails to build, or a log directory that cannot be created. The
crate prints nothing to stderr.

### Metrics recorder (`init_metrics`)

Installs the `metrics`-facade global recorder chosen by `MetricsExporter`:

- `Prometheus(PrometheusConfig)`: a pull endpoint, by default on `127.0.0.1:9000` with bucketed
  histograms and a `service_name` label on every series.
- `Otlp(OtlpMetricsConfig)`: OTLP push over the shared `OtlpConfig`, through the crate's own
  recorder, `OtelRecorder`. It creates one OTel instrument per metric key with the key's labels
  as attributes, and a unit given to `describe_*` before first use goes out as its UCUM string
  (`s`, `By`, `1`). Histograms use the bucket bounds in `histogram_bounds`, by default
  the same seconds buckets as the Prometheus arm. A service that times sub-millisecond work
  sets its own list, such as `[1e-7, 2.5e-7, 5e-7, 1e-6, ..., 5.0, 10.0]`. Counters and
  histograms export cumulative totals unless `temporality` is `delta`, or, with `temporality`
  left `None`, `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` is. `low_memory` (`lowmemory`
  in the env var) turns only histograms to delta. SigNoz computes a counter's increase between exported points, so on
  a cumulative series it misses what was counted before the first export; delta sends each
  interval's increase instead.

The `observability-core` gate flips true only on a successful install; any error path returns
before touching it. An OTLP exporter that fails to build returns `MetricsError::Exporter`.
Before the exporter is built, a histogram bound that is NaN, infinite, or not above the one
before it fails the install with `MetricsError::HistogramBounds` and its index.

### `init`: both at once

```rust,ignore
pub fn init(cfg: ObsConfig) -> Result<ObsGuard, PipelineError>;
```

`ObsConfig { pipeline, metrics }` where `metrics` is `Option`, so a build can run logging plus
tracing with no recorder. The pipeline comes up first (so a metrics warning is itself logged),
then metrics reuse the pipeline's cloned `OtlpConfig` and service name. A pipeline failure is
fatal and returned; a metrics failure downgrades to `tracing::warn!` plus `metrics: None`, never
taking down logging or tracing. A binary that must not run without metrics sets
`MetricsConfig::required`: `init` then logs the failure as an error and returns it as
`PipelineError::Metrics`. Hold the returned `ObsGuard` for the process lifetime.

### Guard lifetime

`ObsGuard`, `PipelineGuard`, and `MetricsGuard` are `#[must_use]`: a statement such as
`init_pipeline(cfg)?;` or `let _ = init(cfg)?;` drops the guard at once, which stops the log
writers and turns the metrics gate off. Bind it, as in `let _guard = init(cfg)?;`, and keep it
until the process ends.

Dropping a guard shuts its OTel providers down, which exports the final batch, then flushes the
file writers. `ObsGuard` drops its metrics guard first, while the log sinks can still print
metric shutdown warnings. Export runs on the crate's own runtime. The drop therefore works from a
thread with no runtime and from inside a current_thread or multi-thread tokio runtime, async
context included. Inside an async context the drop blocks the calling thread for at most the
export timeout while the final batch goes out.

`process::exit` skips every `Drop`, so the final batch never leaves. Tauri apps often end that
way: drop `ObsGuard` in the `RunEvent::Exit` handler, before the process exits.

### Level handle

`PipelineGuard::level_handle` returns a `LevelHandle` that changes the level of a running
pipeline: every stdout and file sink, the OTLP log bridge, the OTel span layer, and the bunyan
span storage. `set` takes directives in `RUST_LOG` syntax and applies them to every sink.
`reset` gives each sink back the filter it had right after init, so a sink with its own `level`
returns to that level, and a pipeline started under `RUST_LOG` returns to `RUST_LOG`. Invalid
directives return `LevelError` and change no sink. `set` rebuilds tracing's callsite interest
cache before it returns, so a level more verbose than the old one applies to the next event on
any thread. The handle is cheap to clone, and every clone controls the same sinks, so an admin
endpoint can keep one while `main` keeps the guard.

```rust
use observability::{PipelineConfig, init_pipeline};

let guard = init_pipeline(PipelineConfig::default())?;
let levels = guard.level_handle();

// an admin task keeps its own clone
let admin = levels.clone();
std::thread::spawn(move || admin.set("info,my_app=debug"))
    .join()
    .expect("the admin thread runs to the end")?;

// every sink back to the level it started with
levels.reset();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Each sink's filter sits in an `ArcSwap` cell that every filter call reads without a lock.
`benches/level_filter.rs` compares it with a plain `EnvFilter` per sink: four sinks per
registry, two of them joined with a filter like the OTel layers' exporter thread filter, which
makes every sink's filter run on each event. A pipeline with only stdout and file sinks caches
each callsite's interest and runs no filter per event, with or without the handle. Each row
runs in its own processes on the global default dispatcher, and the bench alternates them.
Medians of 110 rounds in ns per call, with the median absolute deviation, measured on
2026-12-05 on an Apple M4 Pro (8 performance and 4 efficiency cores) with macOS 27.2.1 on AC
power, rustc 1.88.0, and the bench profile's fat LTO:

| Case | `EnvFilter` per sink | `SinkFilter` | Added per sink |
| --- | ---: | ---: | ---: |
| enabled event, 8 threads | 35.18 ±0.77 | 50.56 ±0.38 | 3.85 |
| disabled event, 8 threads | 1.02 ±0.00 | 1.02 ±0.00 | 0.00 |
| span, 8 threads | 10614 ±121 | 9275 ±123 | -334.7 |
| enabled event, 1 thread | 33.78 ±0.66 | 48.69 ±0.37 | 3.73 |

The budget is 25 ns per sink for an enabled event on 8 threads. A disabled event costs the same
in both rows, since the global max level stops it before any filter runs. Spans were faster with
`SinkFilter` in both runs of this bench. Run it with `cargo bench -p observability --bench level_filter`.

### Panic capture

After a successful install, `init_pipeline` sets a process panic hook. Each panic then becomes
one `error` event with target `panic` and the message `thread panicked`, sent to every sink:

| Field | Value |
| --- | --- |
| `exception.message` | the panic message: a `&str` or `String` payload, else `Box<dyn Any>` |
| `code.file.path`, `code.line.number`, `code.column.number` | where the panic happened |
| `thread.name` | the panicking thread's name, or `<unnamed>` |

With `tracing` set, the hook also records the panic as a span event named `exception`, which
trace backends list as the span's exception. It holds `exception.type` = `panic`,
`exception.message`, the panic's `code.file.path`, `code.line.number`, and `code.column.number`,
and `exception.stacktrace` when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` turns on backtrace
capture. The event goes to the span the panicking thread is in, when the trace layer records
that span, and the hook sets the span's status to Error with the panic message. A panic outside
any recorded span gets its own root span named `panic`, with target `panic`, that holds the
exception. A bunyan sink prints `[PANIC - START]` and `[PANIC - END]` lines for that span.

The `thread panicked` event is the same either way and reaches the log sinks and the OTLP log
exporter, so each panic is logged once. The trace layer leaves out every event with target
`panic`, an app's own included. On a span, the trace layer would add the hook's own
`code.file.path` and `code.line.number` after the event's fields, and backends keep the last
value, so the panic's location would be lost. The `exception` event is the span's one record of
the panic.

After the event, the hook calls the hook that was set before `init_pipeline`, so the default
stderr message and a crash reporter's hook still run. A hook set after init replaces this one.
`panic_hook: false` (`panic_hook = false` in a config file) leaves the process hook alone, and
a failed init never changes it.

```rust
use observability::{PipelineConfig, init_pipeline};

// the app's own crash reporter stays the only panic hook
let _guard = init_pipeline(PipelineConfig {
    panic_hook: false,
    ..Default::default()
})?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

In a `panic = "abort"` build the guard's drop never runs. There the hook first flushes the OTel
providers on a helper thread, waiting at most `OtlpConfig::timeout`, then flushes the log
writers, and only then calls the earlier hook, which aborts. A panic on an export or log writer
thread skips the flush, since the flush would wait on that thread's own work. An unwind build
doesn't flush in the hook: there a panic usually ends one thread or task, and a panic that ends
`main` unwinds through the guard, whose drop exports the last batch.

The flush covers the OTLP meter provider only when `init` built it. A service that calls
`init_pipeline` and `init_metrics` separately gets the span and log flush without the metric
flush.

The event goes through the sinks' level filters like any other, so `RUST_LOG=info,panic=off`
drops it from every sink, and the hook then doesn't record the exception or open a `panic` span.
The earlier hook and the abort flush still run. `EnvFilter` matches a target by prefix, so
`panic=off` also turns off targets such as a crate named `panic_report`.

Errors other than panics follow the trace layer's rules. Inside a recorded span, an event with
an `error` field and no message, such as `tracing::error!(error = %e)`, becomes an `exception`
event with `exception.message`, and the span's status becomes Error. `#[tracing::instrument(err)]`
emits that event in the function's own span when it returns `Err`. An event with a message, such
as `tracing::error!(error = %e, "load failed")`, stays an event named `load failed` with an
`error` attribute, and its `ERROR` level sets the span's status to Error. An event outside any
span is a log record only.

```rust
use std::io;

// on `Err`, an `exception` event in this function's span
#[tracing::instrument(err)]
fn load(path: &str) -> io::Result<String> {
    std::fs::read_to_string(path)
}

tracing::info_span!("refresh").in_scope(|| {
    if let Err(e) = load("app.toml") {
        // an `exception` event on `refresh`
        tracing::error!(error = %e);
    }
});

tracing::info_span!("reload").in_scope(|| {
    if let Err(e) = load("app.toml") {
        // an event named `load failed` on `reload`, which is now in error
        tracing::error!(error = %e, "load failed");
    }
});
```

`examples/panic_abort.rs` panics on a worker thread under the release profile, which sets
`panic = "abort"`, and `tests/panic_abort.rs` checks that its last event and its panic record
reach an OTLP/HTTP collector before the process aborts. Build the example first:
`cargo build --release -p observability --example panic_abort --features otel-logs`, then
`cargo nextest run -p observability --features otel-logs --test panic_abort --run-ignored only`.

## Shared OTLP

`OtlpConfig` is the single source of endpoint, protocol (`Grpc` or `HttpProtobuf`), headers,
resource attributes, timeout, and TLS for every OTLP signal. It builds three sibling exporters,
`span_exporter`, `metric_exporter` (under `metrics-otel`), and `log_exporter` (under
`otel-logs`), off the same transport pair. No `opentelemetry` type crosses a public
`observability` signature: the builders stay `pub(crate)` and otel-gated. `otel_resource` folds
the [instance attributes](#instance-identity), `service.name`, and every configured `resource`
pair onto whichever provider calls it, so span, metric, and log all carry identical resource
attributes with no per-signal drift.

`endpoint` is the collector base URL. HTTP export drops one trailing `/` and appends the
signal's path, so `http://collector:4318` sends spans to `/v1/traces`, log records to
`/v1/logs`, and metrics to `/v1/metrics`. gRPC uses the endpoint as given, because the service
path is part of each gRPC method. An HTTP endpoint that already ends in a signal path posts to
`/v1/traces/v1/traces`; set the base URL instead. `OtlpConfig::default()` is HTTP/protobuf to
`http://localhost:4318` with a 10 s timeout.

The span, metric, and log exporters run their I/O on one tokio runtime the crate owns, with one
worker and threads named `observability-otlp`. gRPC exporters are built inside it, and HTTP exporters send through an
async `reqwest` client whose requests are spawned onto it. The app does not need a tokio runtime
for export, so a plain `fn main()` works on either transport, and an app that runs tokio does
not share its executor with export. Both the pipeline and the metrics recorder use it, and it
stops after the last guard drops.

HTTP exporters send each configured header as an HTTP header, and gRPC exporters send it as
metadata. A header whose name or value is not valid HTTP returns `OtlpError::InvalidHeader` at
init, and the error message includes the header name and never its value.
`opentelemetry-otlp` still merges `OTEL_EXPORTER_OTLP_HEADERS` on top.

An endpoint with a user name or password, such as `https://user:pass@collector:4318`, returns
`OtlpError::EndpointCredentials` at init before any other OTLP check, and the error leaves the
endpoint out. Send credentials in `headers`.

`endpoint` must start with `http://` or `https://`, in any case. Any other endpoint, including
`collector:4317` and `unix://` paths, returns `OtlpError::EndpointScheme` with the endpoint at
init. Each exporter uses the transport `protocol` names and ignores
`OTEL_EXPORTER_OTLP_PROTOCOL` and `OTEL_EXPORTER_OTLP_<SIGNAL>_PROTOCOL`.

An export that gets HTTP 429, 502, 503, or 504, or gRPC `Unavailable`, is retried up to 3 times
with exponential backoff from 100 ms to 1.6 s plus up to 100 ms of jitter, the opentelemetry-otlp
default policy. All attempts for one batch share `OtlpConfig::timeout`. A span or log batch
that still fails is dropped and counted as `export_failed` (see
[Delivery limits](#delivery-limits)). The policy has no setting.

### Environment

Set the deployment environment as a `resource` pair under the semantic-convention key
`deployment.environment.name`:

```rust
use observability::OtlpConfig;

let otlp = OtlpConfig {
    endpoint: "http://collector:4318".to_owned(),
    resource: [
        ("deployment.environment.name".to_owned(), "prod".to_owned()),
        // the older key, which SigNoz filters on
        ("deployment.environment".to_owned(), "prod".to_owned()),
    ]
    .into(),
    ..Default::default()
};
```

The same pairs can come from the process environment, with no code change:
`OTEL_RESOURCE_ATTRIBUTES=deployment.environment.name=prod,deployment.environment=prod`. A key
set in `resource` replaces the same key from the variable.

SigNoz's [Services list](https://signoz.io/docs/userguide/metrics/) and
[Service Map](https://signoz.io/docs/userguide/service-map/) filter by environment on the older
`deployment.environment` key, and its docs don't mention `deployment.environment.name`. A
service that reports to SigNoz sets both keys, as above. A backend that reads the current key
needs only `deployment.environment.name`.

### Instance identity

Every OTLP resource carries three attributes that tell apart replicas sharing one config:

| Key | Value |
| --- | --- |
| `service.instance.id` | a random UUID v4, created once per process start |
| `host.name` | the OS host name, left out when the lookup fails or the name is not UTF-8 |
| `process.pid` | the process id, as an integer |

The span, log, and metric providers of one process carry the same three values, so a backend
can join a process's signals by instance, and each OTLP metric stream has one writer. A key set
in `OTEL_RESOURCE_ATTRIBUTES` replaces the detected value, and a key set in
`OtlpConfig::resource` replaces both, so an operator who assigns instance ids, such as a
StatefulSet pod name, keeps them. Detection never adds the command line, the executable path,
or an environment value.

`host.name` leaves the host with every export. Turn detection off when the collector adds
identity itself, for example with its `resource_detection` processor, or when the host name
must not leave the host:

```rust
use observability::OtlpConfig;

let otlp = OtlpConfig {
    endpoint: "http://collector:4318".to_owned(),
    detect_instance: false,
    ..Default::default()
};
```

The resource then holds only the SDK defaults, `service.name`, and the `resource` pairs. A
config file sets the same field as `detect_instance = false`.

### Compression

`OtlpConfig::compression` compresses every span, log, and metric export with gzip or zstd, on
both transports. HTTP export compresses the request body and sets `Content-Encoding`, and gRPC
export sets `grpc-encoding`. Each codec needs the cargo feature of the same name, `gzip` or
`zstd`, and neither is on by default. `zstd` builds the C library through `zstd-sys`, so the
build needs a C compiler. A codec set here whose feature is off fails init with
`OtlpError::FeatureDisabled`, so a config that asks for compression never sends uncompressed.

```rust
use observability::{OtlpCompression, OtlpConfig};

let otlp = OtlpConfig {
    endpoint: "https://collector.example:4318".to_owned(),
    compression: Some(OtlpCompression::Gzip),
    ..Default::default()
};
```

A config file sets `compression = "gzip"` or `"zstd"`. With `compression` unset,
opentelemetry-otlp reads `OTEL_EXPORTER_OTLP_TRACES_COMPRESSION`,
`OTEL_EXPORTER_OTLP_LOGS_COMPRESSION`, or `OTEL_EXPORTER_OTLP_METRICS_COMPRESSION`, then
`OTEL_EXPORTER_OTLP_COMPRESSION`, each of which takes `gzip`, `zstd`, or `none`. It ignores an
env codec whose feature is off: it logs a warning, and the export goes out uncompressed.

### TLS

TLS applies only to `https://` endpoints; `http://localhost` stays plain text. `OtlpConfig::tls`
holds an `OtlpTls`:

```rust,ignore
OtlpTls {
    roots: TlsRoots::Native,          // which roots to trust
    ca_file: None,                    // PEM file of extra CA certificates
    client_cert: None,                // Some(ClientCert { cert_file, key_file }) for mutual TLS
}
```

`OtlpTls::default()` trusts the OS store. The four `TlsRoots` choices:

| `TlsRoots` | Trusts | Needs |
| --- | --- | --- |
| `Native` (default) | the OS certificate store; init fails with `OtlpError::NoNativeRoots` when it is empty | `tls` |
| `Webpki` | Mozilla roots compiled into the binary, for images with no OS CA bundle | `tls-webpki-roots` |
| `Platform` | the OS verifier: Security.framework, the Windows certificate APIs, Android's trust manager, or webpki over the OS store elsewhere; follows corporate CAs and revocation, for desktop and mobile apps such as Tauri | `tls-platform-verifier` |
| `CaFileOnly` | only the certificates in `ca_file` | `tls` |

`ca_file` adds its CA certificates to any roots choice, and is the whole trust set for
`CaFileOnly`. With `Platform` it becomes the verifier's extra roots, which Android does not
support. `client_cert` presents a PEM certificate chain (leaf first) and a PEM private key
(PKCS#8, PKCS#1, or SEC1) to collectors that require mutual TLS. Both files are read and parsed
at init: a missing file returns `OtlpError::TlsFile` and a malformed one `OtlpError::InvalidPem`,
each with the path. The config holds paths, so `Debug` output never contains key material.

On Android, `TlsRoots::Platform` reads state the app sets up through
`rustls_platform_verifier::android::init_with_env`. Call it from the app's JNI setup before
`init`. Without it, the verifier panics inside an export task: tokio reports a failed export,
no batch is delivered, and the process keeps running.

aws-lc-rs is the crypto provider on both transports unless the app installs a process-wide
rustls provider first; both transports then use the app's provider. The HTTP client gets a
rustls config the crate builds, so each `TlsRoots` choice means the same on both transports.
The crate does not read
`OTEL_EXPORTER_OTLP_CERTIFICATE`, `OTEL_EXPORTER_OTLP_CLIENT_CERTIFICATE`, or
`OTEL_EXPORTER_OTLP_CLIENT_KEY`; TLS comes from `OtlpConfig::tls` only. No setting skips
certificate or hostname verification.

## Redaction

Secrets get into logs, spans, and exports from two sources: the crate's own config and the
values the application records.

1. The crate redacts its own config. `OtlpConfig`'s `Debug` prints each header name with
   `[REDACTED]` in place of its value, so `?cfg` on an `OtlpConfig` or a `PipelineConfig` never
   prints an API key. An endpoint with a user name or password fails init with
   `OtlpError::EndpointCredentials`, as described under [Shared OTLP](#shared-otlp).

2. The application keeps its secrets in secret types. Hold a credential in
   `secrecy::SecretString`: its `Debug` prints `SecretBox<str>([REDACTED])`, and
   `expose_secret()` returns the value where the code needs it, such as an OTLP header.

   ```rust,ignore
   // application Cargo.toml: secrecy = "0.10"
   use std::collections::BTreeMap;

   use observability::OtlpConfig;
   use secrecy::{ExposeSecret, SecretString};

   let api_key = SecretString::from(std::env::var("BACKEND_API_KEY")?);
   tracing::info!(api_key = ?api_key, "connecting"); // prints SecretBox<str>([REDACTED])
   let otlp = OtlpConfig {
       headers: BTreeMap::from([("x-api-key".into(), api_key.expose_secret().to_owned())]),
       ..OtlpConfig::default()
   };
   ```

   For a struct that is logged whole, derive `veil::Redact` and mark each secret field with
   `#[redact(fixed = N)]`, which always prints N asterisks. A plain `#[redact]` writes `*` for
   each letter and digit but keeps the value's length and punctuation.

   ```rust,ignore
   // application Cargo.toml: veil = "0.3"
   #[derive(veil::Redact)]
   struct Login {
       user: String,
       #[redact(fixed = 8)]
       password: String,
   }
   // `?login` prints the password as ********; a plain #[redact] would keep its length and punctuation
   ```

3. An OTel Collector scrubs what the application still records, such as a token in a URL query
   or an email address in a log message.
   [`docs/otel-collector-redaction.yaml`](../../docs/otel-collector-redaction.yaml) runs three
   contrib processors in the traces and logs pipelines, ahead of `batch`:
   1. `redaction` masks the values of keys that look like credentials (password, secret,
      token, authorization, API key) and card numbers in any value, and `summary: info` adds
      counts of what it masked.
   2. `attributes/scrub` deletes `http.request.header.cookie` and replaces `enduser.id` with
      its hash.
   3. `transform/scrub` rewrites `token=` values in a span's `url.query` attribute and
      replaces email addresses in log bodies with `[EMAIL]`.

   `redaction` is first in each pipeline, and `attributes/scrub` and `transform/scrub` see the
   masked values. Use the file as is, or copy its processors, in the same pipeline order, into
   the collector config you already run, such as the agent config in
   [`docs/otel-collector-agent.yaml`](../../docs/otel-collector-agent.yaml).

4. Collector-side scrubbing runs after the data leaves the process, so unscrubbed values are sent
   over the OTLP connection to the collector. The default `tls` feature encrypts that connection
   only for an `https://` endpoint. Use `https://` unless the collector runs on the same host.

5. The crate never redacts log messages, OTLP log bodies, span names, span event names, metric
   labels, or resource attributes, so keep secrets and personal data out of them. Record
   `observability_core::field::ENDUSER_ID` on spans and logs only, never as a metric label: a
   per-user label exposes the user and grows the label set without bound.

## Feature model

`otel` is the grouping feature; per-signal features layer on top of it. No feature is named
`tracing` or `metrics`, so a flag never shadows `tracing::` or `metrics::` path resolution.

| Feature | Default | Pulls in | Effect |
| --- | :---: | --- | --- |
| `logging` | yes | none | stdout / rolling-file log sinks |
| `otel` | yes | `opentelemetry`, `opentelemetry_sdk`, `opentelemetry-otlp`, `tracing-opentelemetry`, `tokio`, `reqwest`, `hostname`, `rand` | gates every OTLP block; backs the tracing span sink; runs the `observability-otlp` export runtime; detects the instance attributes |
| `tls` | yes | `otel` + rustls (aws-lc-rs) for tonic and reqwest, `rustls-native-certs` | TLS for `https://` endpoints with `TlsRoots::Native` or `CaFileOnly` |
| `tls-webpki-roots` | no | `tls` + bundled Mozilla roots | `TlsRoots::Webpki` |
| `tls-platform-verifier` | no | `tls` + `rustls-platform-verifier` | `TlsRoots::Platform` |
| `otel-traces` | no | `otel` | plain alias for `otel` |
| `otel-logs` | no | `otel` + `opentelemetry-appender-tracing` | OTLP log-bridge sink |
| `gzip` | no | `otel` + `flate2` through opentelemetry-otlp's `gzip-http` and `gzip-tonic` | `OtlpCompression::Gzip` |
| `zstd` | no | `otel` + `zstd` through opentelemetry-otlp's `zstd-http` and `zstd-tonic` (`zstd` and `zstd-safe` licensed `BSD-3-Clause`, `zstd-sys` `BSD-3-Clause AND BSD-2-Clause`); builds the C library, so it needs a C compiler | `OtlpCompression::Zstd` |
| `metrics-prom` | yes | `metrics-exporter-prometheus` 0.18.3 (licensed `MIT AND Apache-2.0`), `metrics-util` | Prometheus pull recorder |
| `metrics-otel` | no | `otel` + `metrics-util` | OTLP metrics push through the crate's `OtelRecorder` |
| `process-metrics` | no | `metrics-process` 2.4.3 with only `metrics-rs`; on macOS its `libproc` builds through bindgen (licensed `BSD-3-Clause`, with `libloading` `ISC`), which needs libclang at build time and isn't linked into the binary | process CPU, memory, file descriptor, and thread series while a `MetricsGuard` lives |
| `runtime-metrics` | no | `tokio` | `observe_runtime` for the app runtime's scheduler metrics |
| `bunyan` | no | `tracing-bunyan-formatter` | bunyan-format log sink |

`default = ["logging", "otel", "tls", "metrics-prom"]`.

The OTLP stack is on opentelemetry 0.33 and `tracing-opentelemetry` 0.34. The opentelemetry
crates, `tracing-opentelemetry`, `opentelemetry-http`, and `opentelemetry-proto` move as one
family: every OTLP signal exporter and `OtelRecorder` share one `opentelemetry` version.

## Errors

```rust,ignore
pub enum PipelineError {
    AlreadyInit,
    MissingOtlp(Signal),                                  // tracing or an OTLP log sink without `otlp`
    FeatureDisabled { feature: &'static str },            // config needs a cargo feature the build lacks
    RollingFile { dir: PathBuf, source: Box<dyn Error + Send + Sync> },
    Exporter { signal: Signal, source: OtlpError },
    SampleRatio(f64),                                     // NaN or outside 0.0..=1.0
    DuplicateOtlpLogSink,                                 // more than one `LogSinkKind::Otlp`
}
pub enum Signal { Traces, Logs }
pub enum OtlpError {
    Runtime(io::Error),                                   // the export runtime did not start
    FeatureDisabled { feature: &'static str },            // `tls`, `tls-webpki-roots`, `tls-platform-verifier`
    NoNativeRoots,
    NoTrustAnchors,                                       // `CaFileOnly` without `ca_file`
    TlsFile { path: PathBuf, source: io::Error },
    InvalidPem { path: PathBuf, source: Box<dyn Error + Send + Sync> },
    PlatformVerifier(Box<dyn Error + Send + Sync>),
    EndpointCredentials,                                  // a user or password in `endpoint`
    EndpointScheme { endpoint: String },                  // no `http://` or `https://` prefix
    InvalidHeader { name: String },
    Build(Box<dyn Error + Send + Sync>),                  // the exporter or HTTP client did not build
}
pub enum MetricsError {
    Bind(io::Error),
    Install(Box<dyn Error + Send + Sync>),                // an empty bucket list lands here too
    Exporter(OtlpError),
    Thread(io::Error),                                    // `observe_runtime` could not spawn its thread
}
pub enum PropagationError {                               // `otel` only
    NoOtelLayer,                                          // the pipeline has no tracing
    AlreadyStarted,                                       // set the parent before entering the span
    SpanDisabled,                                         // filters drop the span
}
```

Upstream errors are boxed, so no `opentelemetry`, `reqwest`, `tonic`, or `tracing-appender`
type appears in a public signature; the install site picks the source.

## Config surface

`PipelineConfig` and its parts are plain data with no `opentelemetry` type in any field:
`LoggingConfig` / `LogSink` / `LogSinkKind` / `LogFormat` / `Rotation` / `LineQueue` /
`Overflow`, `TracingConfig` / `ExportBatch`, `MetricsConfig` / `MetricsExporter` /
`PrometheusConfig` / `PrometheusHistograms` / `OtlpMetricsConfig`, and `OtlpConfig` /
`OtlpProtocol` / `OtlpTls` /
`TlsRoots` / `ClientCert`. The runtime gate helpers (`metrics_enabled`,
`set_metrics_enabled`) and the whole `observability_core` crate are re-exported, so a binary
drives the hot-path gate through `observability` without a second dependency line.

Each config type implements `Default`. Together the defaults build a working pipeline that
doesn't need a tokio runtime: `ObsConfig::default()` logs JSON to stdout at `info` for service
`unknown_service`, leaves `otlp`, `tracing`, and `metrics` unset, and sets the panic hook. Set the fields that differ
and end the literal with `..Default::default()`. The types have no `#[non_exhaustive]`, which
keeps struct literals working outside the crate; a minor release before 1.0 may still add
fields.

### Config files

With the `serde` feature, each config type also implements `Deserialize`. A service can then
read its whole config from TOML, YAML, or JSON:

```toml
[pipeline]
service_name = "feed-handler"

[pipeline.otlp]
endpoint = "https://collector.example:4318"
timeout_ms = 5000
headers = { authorization = "Bearer <token>" }
resource = { "deployment.environment.name" = "prod" }

[[pipeline.logging.sinks]]
kind = "stdout"

[[pipeline.logging.sinks]]
kind = { rolling_file = { dir = "/var/log/feed", prefix = "feed", max_files = 7 } }
queue = { lines = 50000, overflow = "block" }

[pipeline.tracing]
sample_ratio = 0.1
batch = { queue_size = 4096, delay_ms = 2000 }

[metrics.exporter.prometheus]
bind = "0.0.0.0:9000"
idle_timeout_ms = 300000
```

1. Names are snake_case, and an unknown field fails with its name, inside a `rolling_file` or
   `prometheus` table too.
2. An omitted field takes its type's `Default`. A partial table, such as `otlp_batch` with only
   `queue_size`, fills the rest from that table type's `Default`.
3. A `Duration` is integer milliseconds in a field ending in `_ms`: `timeout_ms`, `delay_ms`,
   `idle_timeout_ms`.
4. An enum is a string for a unit variant (`kind = "stdout"`) and a one-key table otherwise
   (`kind = { rolling_file = { ... } }`).
5. Headers and resource attributes are tables, one entry per key.
6. There is no `Serialize`, because it would write header values, usually credentials, back
   out.

Parse the file with the format crate of your choice, for example
`toml::from_str::<ObsConfig>(&text)?`, then pass the value to `init`.

## Tracing level and sampling

`TracingConfig::level` filters exported spans. Without it, the pipeline `level` applies, and a
set `RUST_LOG` overrides both, as it does for every sink.

`TracingConfig::sample_ratio` samples root spans with that probability; a child follows its
parent's decision, remote parents included. Init rejects a NaN ratio, or one outside
`0.0..=1.0`, with `PipelineError::SampleRatio`. With no ratio the SDK default sampler stays. It
reads `OTEL_TRACES_SAMPLER`, which keeps the other samplers available.

## Trace context propagation

With tracing on, `init` sets the W3C trace context propagator as the process-wide OTel text map
propagator, so OTel-aware HTTP and gRPC middleware works without setup. It replaces a
propagator set before `init`; a propagator set after `init` wins. `observability::propagation`
reads and writes `traceparent` and `tracestate` as plain string pairs, with no
`opentelemetry` dependency:

```rust,no_run
use observability::{
    PropagationError,
    propagation::{set_parent_from_headers, trace_headers},
};

fn handle(incoming: &[(&str, &str)]) -> Result<Vec<(String, String)>, PropagationError> {
    let span = tracing::info_span!("handle_request");
    // set the remote parent before the span is entered or its headers are read
    set_parent_from_headers(&span, incoming.iter().copied())?;
    let _entered = span.enter();

    // headers for an outgoing call made inside this span
    Ok(trace_headers(&span))
}
```

Header names match in any case. Without a valid `traceparent`, the span keeps its local parent
and the call returns `Ok`. Entering the span or reading its headers starts its OTel context and
fixes its parent, so a later `set_parent_from_headers` returns
`PropagationError::AlreadyStarted`. Baggage and other propagators are not covered.

For one service's call to another, open a client span around the outgoing request and a server
span around the incoming one:

```rust,no_run
use observability::{
    PropagationError,
    observability_core::field,
    propagation::{set_parent_from_headers, trace_headers},
};

// the caller; `send` is the app's HTTP client call and returns the status code
fn get_quote(url: &str, host: &str, send: impl FnOnce(&[(String, String)]) -> u16) {
    let span = tracing::info_span!(
        "GET",
        otel.kind = "client",
        { field::HTTP_REQUEST_METHOD } = "GET",
        { field::URL_FULL } = url,
        { field::SERVER_ADDRESS } = host,
        { field::HTTP_RESPONSE_STATUS_CODE } = tracing::field::Empty,
    );
    let headers = trace_headers(&span);
    let status = send(&headers);
    span.record(field::HTTP_RESPONSE_STATUS_CODE, status);
}

// the called service
fn serve_quote(incoming: &[(&str, &str)]) -> Result<(), PropagationError> {
    let span = tracing::info_span!(
        "GET /quote",
        otel.kind = "server",
        { field::HTTP_ROUTE } = "/quote",
    );
    set_parent_from_headers(&span, incoming.iter().copied())?;
    let _entered = span.enter();
    Ok(())
}
```

The trace layer reads `otel.kind` as the span kind and doesn't export it as an attribute, so
`field` has no constant for it. SigNoz lists client spans that have `server.address` and
`url.full` on its [External API](https://signoz.io/docs/external-api-monitoring/setup/) page, and
a service map links the two services through the server span's parent. A service whose HTTP
client or server middleware already opens these spans doesn't need its own.

## Log level precedence

Each sink's level filter is resolved as: a valid `RUST_LOG` value first, then the sink's own
`level` (or the pipeline `level` fallback), then `"info"`. Setting `RUST_LOG` therefore overrides
**every** sink's level uniformly, since each layer builds its filter from the same env var; the
per-sink `level` applies only while `RUST_LOG` is unset. An empty `RUST_LOG=""` counts as set and
yields `EnvFilter`'s empty default, not the config level.

## Rolling file sinks

`LogSinkKind::RollingFile { dir, prefix, rotation, max_files }` writes through a non-blocking
writer. A `dir` that cannot be created or opened returns `PipelineError::RollingFile` with the
directory. `max_files: Some(n)` keeps at most `n` files with the sink's prefix in `dir`. The
oldest are pruned when the sink opens and on each rotation, which means a restart enforces the
limit too. `max_files: None` keeps every file.

## Delivery limits

Every queue between the app and a sink has a fixed bound, and every item lost to a full queue or
a failed export is counted.

Each stdout and rolling-file sink buffers at most `LogSink::queue.lines` lines (a `LineQueue`,
128,000 by default). With `Overflow::Drop`, the default, a line that finds the buffer full is
dropped and counted. `Overflow::Block` makes the logging thread wait for space and loses
nothing; never use it on a latency-sensitive thread, since a slow disk or stdout then stalls
that thread.

From span end to the end of its export, a span takes one of `TracingConfig::batch.queue_size`
slots (an `ExportBatch`, 2048 by default). The span that finds them all taken is dropped. So is
each span in a batch whose export still fails after the retries in
[Shared OTLP](#shared-otlp). `PipelineGuard::dropped()` counts every drop, and so
does the `observability.dropped` counter, labeled by `signal` and `reason`. The SDK's
`OTEL_BSP_*` env vars are not read: `ExportBatch::queue_size`, `max_batch_size`, and `delay`
replace them, because counting drops exactly needs the queue size the crate sets.

The OTLP log sink works the same way with `LoggingConfig::otlp_batch`, whose default exports a
partial batch after 1 s, and the SDK's `OTEL_BLRP_*` env vars are not read either. A config
may have at most one `LogSinkKind::Otlp` sink; a second one returns
`PipelineError::DuplicateOtlpLogSink`.

| SDK env var, not read | Set instead |
| --- | --- |
| `OTEL_BSP_MAX_QUEUE_SIZE`, `OTEL_BLRP_MAX_QUEUE_SIZE` | `ExportBatch::queue_size` |
| `OTEL_BSP_MAX_EXPORT_BATCH_SIZE`, `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE` | `ExportBatch::max_batch_size` |
| `OTEL_BSP_SCHEDULE_DELAY`, `OTEL_BLRP_SCHEDULE_DELAY` | `ExportBatch::delay` |
| `OTEL_BSP_EXPORT_TIMEOUT`, `OTEL_BLRP_EXPORT_TIMEOUT` | `OtlpConfig::timeout` |

The counter's `reason` label is `queue_full`, `export_failed`, or `buffer_full`, and Prometheus
writes it as `observability_dropped`. A drop that happens before `init_metrics` installs a
recorder is counted only in the guard's totals, which a service without a recorder can read
directly:

```rust,no_run
fn report_drops(guard: &observability::PipelineGuard) {
    let lost = guard.dropped();
    tracing::info!(traces = lost.traces, logs = lost.logs, "telemetry dropped since init");
}
```

## Prometheus recorder

`MetricsExporter::Prometheus(PrometheusConfig)` serves a pull endpoint:

1. `bind` defaults to `127.0.0.1:9000`, so a default build does not serve metrics on every
   interface. A container scraped from outside sets `0.0.0.0:9000`.
2. `histograms` defaults to `PrometheusHistograms::Buckets` with the Prometheus client default
   seconds buckets, `[0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0]`, which
   combine across instances in PromQL. `PrometheusHistograms::Summaries` exports quantile
   summaries instead.
3. `idle_timeout` (`idle_timeout_ms` in a file) drops a counter or histogram series not updated
   for that long, so changing label values do not grow memory until exit. Gauges are kept. A
   counter that comes back starts at zero, which `rate()` reads as a reset. The default is
   `None`.
4. Each series has a `service_name` label set to the service name passed to `init_metrics`.

The exporter builds with only its `http-listener` feature, without the push-gateway client.

## Process metrics

The `process-metrics` feature, off by default, adds the `metrics-process` series to the recorder
that `init_metrics` installs. A thread named `observability-process-metrics` refreshes them at
once and then every 15 s until the `MetricsGuard` drops:

1. `process_cpu_seconds_total`
2. `process_open_fds` and `process_max_fds`
3. `process_virtual_memory_bytes` and `process_virtual_memory_max_bytes`
4. `process_resident_memory_bytes`
5. `process_start_time_seconds`
6. `process_threads`

Windows reports neither `process_virtual_memory_max_bytes` nor `process_threads`. The feature
needs no code: with it on, every successful `init_metrics` starts the thread. A thread that
fails to start logs a `warn`, and the recorder runs without these series. On macOS,
`metrics-process` reads the process through `libproc`, which builds through bindgen, so the
build needs libclang; Xcode provides it.

## Runtime metrics

The `runtime-metrics` feature, off by default, adds `observe_runtime`. It takes a handle to the
app's tokio runtime and publishes that runtime's stable scheduler metrics, from a thread named
`observability-runtime-metrics`, at once and then every 15 s until the returned
`RuntimeMetricsGuard` drops:

| Series | Kind | Value |
| --- | --- | --- |
| `tokio.workers` | gauge | worker threads |
| `tokio.alive_tasks` | gauge | tasks spawned and not yet finished |
| `tokio.global_queue_depth` | gauge | tasks waiting in the runtime's global queue |
| `tokio.worker.busy_duration` | counter, label `worker` | nanoseconds the worker spent busy |
| `tokio.worker.park_count` | counter, label `worker` | times the worker parked |

The two counters exist only on targets with 64-bit atomics. The Prometheus exporter writes the
dots as underscores, as in `tokio_workers`. Each refresh records into the recorder installed at
that moment, so `observe_runtime` can run before or after `init_metrics`. The crate's own
`observability-otlp` export runtime never shows up in these series, since only the handle the
app passes in is read.

```rust
# #[cfg(feature = "runtime-metrics")]
#[tokio::main]
async fn main() -> Result<(), observability::MetricsError> {
    let _runtime_metrics = observability::observe_runtime(&tokio::runtime::Handle::current())?;
    // serve here; dropping the guard stops the refresh
    Ok(())
}
# #[cfg(not(feature = "runtime-metrics"))]
# fn main() {}
```

`observe_runtime` returns `MetricsError::Thread` when the refresh thread can't be spawned.
Metrics that need `--cfg tokio_unstable`, such as per-worker poll and steal counts, local queue
depths, blocking thread counts, and poll time histograms, are left out, so the feature works in
an ordinary build.

## Building without backends

With `--no-default-features`, the otel and recorder wiring is compiled out. Config that needs a
disabled feature returns `PipelineError::FeatureDisabled` naming it: tracing without `otel`, an
OTLP log sink without `otel-logs`, a bunyan sink without `bunyan`, or an `https://` endpoint
without `tls` (`OtlpError::FeatureDisabled` inside `PipelineError::Exporter`). The
`--feature-powerset --depth 2` CI job builds the combinations.

## MSRV

Rust 1.88.0. The MSRV is the highest `rust-version` among the packages Cargo resolves for the CI
platforms, with all features and targets, and the CI MSRV cell builds and tests on it. The
workspace uses `resolver = "3"`, so `cargo update` keeps dependencies at versions that fit.

## License

MIT OR Apache-2.0.
