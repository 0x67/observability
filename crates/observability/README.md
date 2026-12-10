# observability

Tracing and metrics backend wiring over [`observability-core`](../observability-core): a
subscriber pipeline, a metrics recorder, and one shared OTLP config. This is where every heavy
backend dependency lives, all feature-gated. Depend on this crate in a binary or service crate.
A hot-path crate built with that binary, or pinned to the same tag, depends on
`observability-core` alone. A library published for third parties defines its own gate instead:
see [Published libraries](../../docs/published-libraries.md).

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
  in the env var) turns only histograms to delta. `export_interval` sets the time between
  exports; left `None`, it comes from `OTEL_METRIC_EXPORT_INTERVAL`, then 60 s. SigNoz computes a counter's increase between exported points, so on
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

## Documentation

| Page | What is in it |
| --- | --- |
| [docs/configuration.md](docs/configuration.md) | every config type and field, and loading the config from TOML, YAML, or JSON |
| [docs/logging.md](docs/logging.md) | the level handle, log level precedence, rolling file sinks |
| [docs/tracing.md](docs/tracing.md) | span levels, sampling, trace context propagation |
| [docs/metrics.md](docs/metrics.md) | the Prometheus recorder, process metrics, runtime metrics |
| [docs/otlp.md](docs/otlp.md) | the shared OTLP config: environment, instance identity, compression, TLS |
| [docs/delivery-limits.md](docs/delivery-limits.md) | queue bounds and drop counts |
| [docs/panic-capture.md](docs/panic-capture.md) | the panic hook |
| [docs/redaction.md](docs/redaction.md) | keeping secrets out of telemetry |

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
