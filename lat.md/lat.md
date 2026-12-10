# observability

Two-crate observability lib, reusable by any Rust project. [[crates/observability-core/src/lib.rs]] is the hot-path metrics core; [[crates/observability/src/lib.rs]] wires tracing and metrics backends on top of it.

`observability-core` depends only on `metrics` + `hdrhistogram` (+ optional `tokio` flusher), so a hot-path recv loop can pull it without dragging in `opentelemetry` or `tracing-subscriber`. All backend wiring lives one crate up, in `observability`.

Both crates are distributed by git tag, not published to crates.io, and Cargo builds one copy of `observability-core` per tag, each with its own gate. The core fits binaries and crates built in the same workspace or pinned to the same tag. A library published for third parties defines its own gate, records through the `metrics` and `tracing` facades, and exposes a setter the binary calls after `init`.

## Two-subsystem split

[[crates/observability/src/lib.rs#init]] brings up two subsystems that share nothing at runtime except one `OtlpConfig`.

[[crates/observability/src/pipeline/mod.rs#init_pipeline]] builds a single `tracing_subscriber::Registry`: a logging fan-out over every configured sink (stdout, rolling file, OTLP-log bridge), each with its own format and level filter, fused with exactly one tracing OTLP span sink. Tracing is never fanned out and never written to disk, by design; only logging fans out.

`init_pipeline` builds every layer in `build_layers` before `try_init`, so a config the build cannot honor returns `Err` with no subscriber set: `FeatureDisabled` for a missing cargo feature, `MissingOtlp` for tracing or an OTLP log sink without `otlp`, and `Exporter` (with the `Signal`) when the export runtime or an exporter fails to build. The crate prints nothing to stderr. At most one sink may be `LogSinkKind::Otlp`: a second one returns `PipelineError::DuplicateOtlpLogSink` before anything is built, because two bridges on one logger provider would export every record twice.

[[crates/observability/src/config.rs#TracingConfig]] has its own `level` for exported spans, falling back to the pipeline `level`, and an optional `sample_ratio`. A ratio makes the tracer sample roots with that probability through `ParentBased(TraceIdRatioBased)`, so a child follows its parent, remote ones included. A NaN ratio or one outside `0.0..=1.0` returns `PipelineError::SampleRatio` before anything is built, where the SDK would clamp it. With no ratio the SDK default sampler stays, and it reads `OTEL_TRACES_SAMPLER`. Its `span_limits` cap the attributes, events and links one span keeps. A cap left `None` keeps the value the SDK read from its `OTEL_SPAN_*_COUNT_LIMIT` var, 128 by default.

A rolling file sink whose directory cannot be created or opened returns `PipelineError::RollingFile` with the directory. `max_files` caps the files with the sink's prefix. `tracing-appender` prunes the oldest when the sink opens and on each rotation, which means a restart enforces the cap too.

Each layer in the registry has a filter. One unfiltered layer would leave the registry without a max level hint, which lifts the global max level to `trace`. Every sink's filter is a [[crates/observability/src/pipeline/level.rs#SinkFilter]] ([[lat#Runtime level change]]). Both OTel layers, spans and the OTLP log bridge, combine it with [[crates/observability/src/pipeline/filter.rs#ExporterThreadFilter]], which drops events and spans created on the export runtime's threads and the SDK's batch and periodic threads, so exporting never produces more telemetry for the same exporter. The span layer also takes [[crates/observability/src/pipeline/filter.rs#PanicEventFilter]], which drops events with target `panic` and passes spans and `tracing::enabled!` hints, so the panic hook's event stays out of traces ([[lat#Panic hook]]). Fmt sinks keep only their level filter, and export errors still show in local logs. Bunyan span storage takes the filter of the most verbose bunyan sink.

`ObsGuard`, [[crates/observability/src/pipeline/guard.rs#PipelineGuard]], and `MetricsGuard` are `#[must_use]`. A statement like `init_pipeline(cfg)?;` drops the guard at once, which stops the log writers and turns the metrics gate off, so the lint makes that mistake a compile-time warning.

[[crates/observability/src/metrics/mod.rs#init_metrics]] installs the `metrics`-facade global recorder (Prometheus pull or OTLP push) and flips the `observability-core` gate on success only; any error path leaves the gate untouched. It runs independently of the pipeline: `init` calls `init_pipeline` first (so a metrics failure is itself logged), and a metrics install failure downgrades to a `tracing::warn!` plus `metrics: None`, never taking down logging or tracing. With `required` set on [[crates/observability/src/config.rs#MetricsConfig]], `init` logs the failure with `tracing::error!` and returns it as `PipelineError::Metrics`; the pipeline stays the global subscriber, so a second `init` returns `AlreadyInit`.

The OTLP arm installs [[crates/observability/src/metrics/otel_recorder/mod.rs#OtelRecorder]] on the meter `observability`. It registers one OTel instrument per `metrics::Key`, with the key's labels as attributes: an observable `u64` counter, an observable `f64` gauge, or an `f64` histogram. A unit and text from `describe_*` before a key's first use become the instrument's UCUM unit and description. A key whose name has no unit or no description at that point logs a `warn` once per name, with the missing part in the field `missing`. With `require_described` set in [[crates/observability/src/config.rs#OtlpMetricsConfig]], it panics instead, for tests and CI: a backend such as SigNoz can keep the first metadata it sees for a name, so a metric exported once without a unit may keep showing none after the code adds one. `Counter::absolute` keeps the larger value, so a counter never goes down. Histograms get the explicit bucket bounds in [[crates/observability/src/config.rs#OtlpMetricsConfig]], by default [[crates/observability-core/src/buckets.rs#DEFAULT_BUCKETS_SECONDS]] like the Prometheus arm. The SDK would turn bounds with NaN, an infinity, or a value not above the one before it into a histogram that drops every sample, so `init_metrics` checks the list before it reads the `OtlpConfig` and returns `MetricsError::HistogramBounds` with the first bad index.

[[crates/observability/src/otlp/mod.rs#OtlpConfig#metric_exporter]] passes `temporality` from [[crates/observability/src/config.rs#OtlpMetricsConfig]] to opentelemetry-otlp, which then ignores `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE`. Left `None`, the env var decides (`cumulative`, `delta` or `lowmemory`), with cumulative as the fallback. `LowMemory` turns only histograms to delta, because the SDK keeps observable counters cumulative under it. Delta suits a backend that computes a counter's increase between exported points, such as SigNoz: on a cumulative series it has no point before the first export, so everything counted before that export is missing from the increase. A failed delta export loses its interval, while the next cumulative export would still hold the totals.

`export_interval` on the same config sets the periodic reader's interval. Left `None`, the reader keeps `OTEL_METRIC_EXPORT_INTERVAL`, then 60 s. Zero returns `MetricsError::Install`, because the SDK reads a zero interval as unset.

The Prometheus recorder takes a [[crates/observability/src/config.rs#PrometheusConfig]]: a listen address (`127.0.0.1:9000` by default), bucketed histograms with the Prometheus client default seconds buckets, [[crates/observability-core/src/buckets.rs#DEFAULT_BUCKETS_SECONDS]] (or quantile summaries), and an optional idle timeout. Every series gets a `service_name` label with the service name `init_metrics` receives, the Prometheus spelling of `service.name`. The idle timeout drops counter and histogram series not updated for that long and keeps gauges, so a gauge set once stays. The exporter builds with only its `http-listener` feature, which leaves out the push-gateway client.

The subsystems are coupled at runtime in two places. One is the `OtlpConfig` value `init` clones out of `PipelineConfig` before calling `init_pipeline`, then hands to `init_metrics` alongside the service name. The other is the export runtime, which both get from `ExportRuntime::shared`.

## Runtime level change

`PipelineGuard::level_handle` returns a [[crates/observability/src/pipeline/level.rs#LevelHandle]] that changes the filter of every sink, span export included, in a running process, and can put each sink back to its init filter.

Each sink's filter is a [[crates/observability/src/pipeline/level.rs#SinkFilter]]: one `ArcSwap<EnvFilter>` cell that every `Filter` call reads through `load`, which takes no lock. `SinkFilter` forwards the eight `Filter` methods that `EnvFilter`'s own impl overrides. Each sink keeps its own `EnvFilter`, because `EnvFilter` keeps per-span state for span directives.

`LevelHandle::set` parses its directives once and returns `LevelError` before any cell changes. It then stores a new `EnvFilter` in every cell under the handle's mutex and calls `tracing_core::callsite::rebuild_interest_cache`, so callsite interest and `LevelFilter::current()` follow before it returns. `reset` rebuilds each cell from the string [[crates/observability/src/pipeline/filter.rs#init_directives]] gave that sink at init: a valid `RUST_LOG`, else the sink's `level`, else `info`. The handle keeps strings because `EnvFilter` is not `Clone`.

With one dispatcher registered, the rebuild asks only the calling thread's default dispatcher. `init_pipeline` installs the global default, so `set` on any thread without a scoped dispatcher rebuilds the pipeline's interest.

[[crates/observability/benches/level_filter.rs#main]] compares `SinkFilter` with a plain `EnvFilter` per sink and reaches `SinkFilter` through the `#[doc(hidden)]` module `observability::__bench`, which re-exports that one type and carries no semver promise. Two of its four sinks join their filter with a stand-in for `ExporterThreadFilter`, whose default `Interest::sometimes` makes the registry run every sink's filter on each event; with `EnvFilter`s alone each callsite caches `Interest::always` and no filter runs per event. Each row runs in child processes on the global default dispatcher, alternating, since a scoped `with_default` in one process doubled the measured cost at 8 threads. The crate README holds the latest numbers; the budget is 25 ns per sink for an enabled event on 8 threads.

## Panic hook

With `panic_hook` on, a successful `init_pipeline` sets a process panic hook that records each panic as one `error` event, adds an `exception` span event when the pipeline traces, and then calls the hook set before it.

[[crates/observability/src/pipeline/panic.rs#install]] wraps the earlier hook. The event has target `panic`, the message `thread panicked`, and five fields named through `observability_core::field`: `exception.message` (the `&str` or `String` payload, else `Box<dyn Any>`), `code.file.path`, `code.line.number`, `code.column.number`, and `thread.name` (`<unnamed>` without a name). It goes through `tracing::event!` with `Level::ERROR`, since `error!` with a target reads a leading `{ CONST } = value` as format arguments. A failed init or `panic_hook` off leaves the process hook as it was.

When the pipeline built a tracer provider, which [[crates/observability/src/pipeline/panic.rs#FlushTargets#has_tracer]] reads once at install, the hook then calls [[crates/observability/src/pipeline/panic/exception.rs#record]]. It returns at once when `tracing::enabled!` says target `panic` at `ERROR` is off, since `OpenTelemetrySpanExt::add_event` skips the layer filters and `RUST_LOG=panic=off` would otherwise still reach a span. It adds an event named `exception` with `exception.type` = `panic`, `exception.message`, the panic's `code.file.path`, `code.line.number`, and `code.column.number` from `PanicHookInfo::location`, and `exception.stacktrace` when `Backtrace::capture` captured one. The event goes to the current span when the OTel layer records it, which a valid span context from `OpenTelemetrySpanExt::context` shows, and otherwise to a new root span `panic` with target `panic` that the hook never enters. It then sets that span's status to Error with the panic message, which orders above an `Error("")` that an earlier `ERROR` event in the span set. The `thread panicked` event reaches the log sinks and the OTLP log bridge only: `tracing-opentelemetry` appends the macro site's `code.file.path` and `code.line.number` after an event's fields, so on a span the hook's own location in `panic.rs` would replace the panic's. A bunyan sink prints `[PANIC - START]` and `[PANIC - END]` for the root span.

A `panic = "abort"` build never runs the guard's drop, so there the hook also calls [[crates/observability/src/pipeline/panic.rs#FlushTargets#flush]] before the earlier hook, unless the panicking thread is an export thread or a `tracing-appender` writer thread, whose own work the flush would wait on. An unwinding panic skips the flush: it usually ends one thread or task, and the guard's drop still exports the last batch. The check is `cfg!(panic = "abort")`, so the flush code compiles and is tested in every build.

`FlushTargets` holds the log writer guards, clones of the span and log providers, the meter provider that `init` adds after `init_metrics`, and `OtlpConfig::timeout`. `flush` takes them with `try_lock` and returns at once when the lock is held, runs `force_flush` on each provider on a thread named `observability-panic-flush`, waits at most the timeout for it, then drops the writer guards on the panicking thread so their queued lines reach the output. `PipelineGuard`'s drop empties the targets first, so a panic during or after shutdown flushes nothing.

[[crates/observability/examples/panic_abort.rs#main]] runs `init` with tracing and an OTLP log sink, logs an event inside a span, and panics on a worker thread. Built with the release profile, which sets `panic = "abort"`, it shows the abort flush end to end; an `#[ignore]` test runs the built binary against the HTTP mock collector rather than through cargo, so it never waits on cargo's build lock.

## Process metrics

With the `process-metrics` feature, every `MetricsGuard` refreshes the `metrics-process` series (CPU seconds, resident and virtual memory, open and max file descriptors, threads, start time) every 15 s until it drops.

[[crates/observability/src/metrics/refresh.rs#RefreshThread]] runs a tick on a named plain thread at once and then every `REFRESH` (15 s), so it needs no tokio runtime and works in a Prometheus-only build. Its drop sends a stop message that ends the wait at once, then joins the thread, so the drop waits at most for a tick in progress.

[[crates/observability/src/metrics/process.rs#start]] describes the series to the installed recorder once, then collects them on a thread named `observability-process-metrics`. `MetricsGuard::new` starts it after the recorder install; a failed spawn logs a `warn` and the guard runs without process metrics. The guard's drop stops the thread before it shuts the OTLP meter provider down. `metrics-process` builds with only its `metrics-rs` feature, so it records through the same `metrics` 0.24 facade as the crate's recorders.

## Runtime metrics

With the `runtime-metrics` feature, [[crates/observability/src/metrics/runtime.rs#observe_runtime]] publishes the stable tokio scheduler metrics of a runtime the app passes in, every 15 s until the guard drops.

The guard, [[crates/observability/src/metrics/runtime.rs#RuntimeMetricsGuard]], holds a [[crates/observability/src/metrics/refresh.rs#RefreshThread]] named `observability-runtime-metrics`. Its tick describes the five series with their units first, so they reach whichever recorder is installed at the time, then reads `RuntimeMetrics` and sets the gauges `tokio.workers`, `tokio.alive_tasks`, and `tokio.global_queue_depth`. On targets with 64-bit atomics it also calls `absolute` on the counters `tokio.worker.busy_duration` (nanoseconds) and `tokio.worker.park_count` for each worker, labelled `worker`, since tokio reports running totals.

The `metrics` macros look the recorder up on every tick, so `observe_runtime` works before or after `init_metrics`. A failed spawn returns `MetricsError::Thread`. Only the handle the app passes in is read, so the crate's own export runtime never shows up in these series. Metrics that need `--cfg tokio_unstable` stay out.

## Config surface

Every config type has a `Default` that builds a working pipeline with no tokio runtime, so a caller sets only the fields that differ with `..Default::default()`.

[[crates/observability/src/config.rs#PipelineConfig]] defaults to stdout JSON logging at `info` for service `unknown_service`, the SDK's fallback name, with no OTLP, no tracing, and the panic hook on ([[lat#Panic hook]]). [[crates/observability/src/lib.rs#ObsConfig]] adds no metrics recorder. `OtlpConfig` defaults to HTTP/protobuf at `http://localhost:4318` with a 10 s timeout, the OTLP defaults. `MetricsExporter` defaults to Prometheus on `127.0.0.1:9000`, loopback so a default build does not serve metrics on every interface. OTLP headers and resource attributes are `BTreeMap`s, one entry per key, iterated in key order.

The `serde` feature derives `Deserialize` for every config type, TLS settings included, so a service reads its config from a TOML, YAML, or JSON file. Names are snake_case, an unknown field fails (struct variants of `LogSinkKind` and `MetricsExporter` too), omitted fields come from the type's `Default`, and a `Duration` is integer milliseconds in a field ending in `_ms`, such as `timeout_ms`. Enums use serde's external tagging: `kind = "stdout"`, or `kind = { rolling_file = { ... } }`. There is no `Serialize`, because it would write header values, usually credentials, back out.

## Hot-path memory model (observability-core)

`observability-core` writes only thread-local state on the hot path; its one shared read is the gate flag. Everything sampled per-message lives in thread-local state, handed to one shared slot per thread only on a periodic tick or at thread exit.

The runtime gate is one private process-wide `AtomicBool`. [[crates/observability-core/src/gate.rs#set_metrics_enabled]] writes it and [[crates/observability-core/src/gate.rs#metrics_enabled]] reads it with a `Relaxed` load on every call, with no per-thread copy. The flag is written rarely and stays in each core's cache, so the load costs the same as a thread-local read. A write is visible on every thread without a refresh call.

Every sample and count belongs to a [[crates/observability-core/src/stage.rs#Stage]], a `static` with a name such as `decode` or one queue between threads. A stage takes a process-wide id on its first use, from a name list locked only then and once per drain, and two stages with one name share an id. After that the hot path indexes per-thread state by the id in O(1): a `Relaxed` load, a `RefCell` borrow, and a bounds check.

Latency samples go into a thread-local bounded `hdrhistogram::Histogram` per stage (1ns..60s, 2 sig figs so each histogram is 30 KB with buckets about 1% wide, `saturating_record` so a tail spike clamps into range instead of panicking) via [[crates/observability-core/src/handoff.rs#record_latency_ns]]. A stage's first use on a thread grows the thread's stage list, and its first sample allocates its histogram; after that the hot path neither locks nor allocates. Message counts are a plain `u64` per stage in the same thread-local state (`count_msg`/`take_count`), never a shared atomic.

[[crates/observability-core/src/handoff.rs#merge_local]] hands every pending stage of the thread to the thread's one shared slot under one lock, registering the slot on the first hand-off with data; a merge with nothing pending doesn't touch shared state. When the thread exits, its thread-local destructor hands off whatever it has not merged, counts included, and marks the slot retired.

[[crates/observability-core/src/handoff.rs#drain_into]] first grows caller-owned [[crates/observability-core/src/handoff.rs#StageWindows]] to every registered stage and releases the name list, so it never holds that lock with a slot lock. It then resets every window, adds each slot's per-stage histogram and count into it, and clears the slot in place. It removes a slot once it has read the retired flag before draining that slot. A retired slot with a stage registered after the windows grew stays until the next drain. Thread churn does not grow memory. A flusher sees only data a worker has already handed off.

Under `flush-tokio`, [[crates/observability-core/src/flush.rs#spawn_flusher]] runs one task that drains into one reused set of windows once per caller-chosen interval and publishes each stage with the label `stage`. Per stage, a tick adds the drained count to a counter and sets `.p50`, `.p99`, `.p999`, and `.max` gauges in seconds plus a `.samples` gauge. An empty window updates only `.samples`, and idle time never reads as 0 s. Metric names are described at spawn, which must follow the recorder install; the task builds a stage's handles on the first tick that sees it. It returns a [[crates/observability-core/src/flush.rs#FlusherError]] outside a runtime, for a zero interval, for invalid bucket bounds, or while another flusher runs, and dropping the returned [[crates/observability-core/src/flush.rs#Flusher]] aborts the task.

[[crates/observability-core/src/sample.rs#should_sample]] is a per-thread wraparound sampler (`mask` must be `2^n - 1`, e.g. `SAMPLE_1_IN_8192`) for hot-path call sites that need periodic-not-every-message sampling. It samples true on a fresh thread's very first call, then exactly once per `mask + 1` consecutive calls after that.

[[crates/observability-core/benches/hot_path.rs]] measures these calls with std and `hdrhistogram` only. It prints batch-mean nanoseconds per call (p50, p99, p999, max) for each hot-path call on one stage and on eight stages in turn, for merges with one and eight stages pending, and for drains over 1, 8, and 64 live slots with one and eight stages each. It ends with the RSS growth and drain time after 2,000 short-lived recording threads. Run it with `cargo bench -p observability-core --bench hot_path`.

## Flusher bucket counters

With bucket bounds, the flusher also publishes cumulative counters in the Prometheus histogram layout, which add up across instances where the quantile gauges can't.

`spawn_flusher` takes the bounds in seconds, usually [[crates/observability-core/src/buckets.rs#DEFAULT_BUCKETS_SECONDS]]. [[crates/observability-core/src/flush.rs#bounds_ns]] converts them to nanoseconds and returns `FlusherError::InvalidBounds` for a bound that is not finite, not above 0, or not above the one before it. The check runs before the running flag is taken, so a refused call leaves it clear. With `&[]` no counter is registered, and the flusher publishes only the base series.

[[crates/observability-core/src/flush.rs#WindowBuckets]] registers, for each stage, `{latency_name}.bucket` once per bound, labelled `stage` and `le` with the bound's `f64` `Display` text and then `+Inf`, plus `{latency_name}.count` and `{latency_name}.sum` in nanoseconds, labelled `stage`. The `le` texts are formatted once at spawn, and the rest of the allocation happens when a stage's counters are registered.

Each tick, [[crates/observability-core/src/flush.rs#WindowBuckets#publish]] returns at once for an empty window. Otherwise one pass over `iter_recorded` adds each histogram bucket's count to the first bound at or above the bucket's highest value, and its count times its median value to the sum. It then increments each `le` counter with the running total, `count` with the window's length, and `sum` with the sum. The counters only grow, so a scrape between ticks never sees one go backwards.

## Shared OTLP, three sibling exporters

[[crates/observability/src/otlp/mod.rs#OtlpConfig]] is the single source of endpoint, protocol, headers, resource attrs, timeout, TLS, and compression for every OTLP signal.

`endpoint` is the collector base URL. HTTP export drops one trailing `/` and appends `/v1/traces`, `/v1/logs`, or `/v1/metrics`, because opentelemetry-otlp sends to a programmatic HTTP endpoint as given. gRPC uses the endpoint unchanged, since the service path is part of each gRPC method.

Its `Debug` output prints each header name with `[REDACTED]` in place of the value, because header values usually carry API keys. `PipelineConfig` derives `Debug` and embeds the `OtlpConfig`, so `?cfg` in a log line is safe for both.

An endpoint with a user name or password (an `@` before the first `/` after the scheme) returns `OtlpError::EndpointCredentials` as the first step of every exporter setup. Later errors, opentelemetry-otlp's `InvalidUri` among them, print the endpoint, and this check runs before any of them. Its own message leaves the endpoint out and tells the user to pass credentials in `headers`.

The second step requires an `http://` or `https://` prefix, compared without case, and returns `OtlpError::EndpointScheme` with the endpoint otherwise. opentelemetry-otlp can treat a scheme-less gRPC endpoint as `https://` with no trusted roots, while `is_https` would skip the crate's TLS setup for it. Both setups then pin the upstream protocol in code (`Protocol::Grpc` or `Protocol::HttpBinary`), so `OTEL_EXPORTER_OTLP_PROTOCOL` and its per-signal variables cannot change the transport. Neither setup calls `with_retry_policy`: opentelemetry-otlp's default retries HTTP 429, 502, 503, and 504 and gRPC `Unavailable` up to 3 times, all within `OtlpConfig::timeout`.

`pipeline/otel.rs` and `metrics.rs` each call its exporter builders directly: `span_exporter` for tracing, `metric_exporter` (under `metrics-otel`) for the metrics bridge, `log_exporter` (under `otel-logs`) for the log bridge layer, all off the same endpoint/timeout/headers pair. No `opentelemetry` type crosses into a public `observability` signature; the builders stay `pub(crate)` and otel-gated.

[[crates/observability/src/otlp/runtime.rs#ExportRuntime]] is the one tokio runtime (multi-thread, 1 worker, threads named `observability-otlp`) that runs every exporter's I/O, so OTLP export works with or without an app runtime. gRPC exporters are built inside its context, so tonic spawns its channel worker there. HTTP exporters send through [[crates/observability/src/otlp/http_client.rs#RuntimeHttpClient]], an async reqwest client whose requests are spawned onto that runtime.

Dropping a guard shuts its OTel providers down, which exports the final batch, and logs a failed shutdown as a warning. Export runs on the export runtime, so this works from a thread with no runtime and from inside a current_thread or multi-thread app runtime, async context included. `ObsGuard` declares `metrics` before `pipeline`. The metrics recorder therefore shuts down first, while the log sinks can still print its warnings.

`ExportRuntime::shared` hands out the live runtime through a `Weak` slot, so the pipeline and metrics guards share one export thread, and an init after every guard dropped starts a fresh one. Each guard declares its `Arc` after its providers, which keeps the runtime running through their final flush. The last `Arc` to drop calls `shutdown_background`, which is safe inside an async context.

Every configured header goes out on both transports: as HTTP headers, or as gRPC metadata through `MetadataMap::from_headers`. A header whose name or value is not valid HTTP returns `OtlpError::InvalidHeader` at init, naming the header and never its value, because opentelemetry-otlp would drop it without a word.

opentelemetry-otlp also adds the headers in `OTEL_EXPORTER_OTLP_<SIGNAL>_HEADERS`, or in `OTEL_EXPORTER_OTLP_HEADERS` when the signal's var is unset, to every export, replacing a configured header of the same name, and no builder setting turns that off. [[crates/observability/src/otlp/env_headers.rs#OtlpEnvHeaders]] picks the crate's answer. `Merge`, the default, keeps that behavior and logs a warning with the var and the header names, never the values. The pipeline logs it after `try_init` and the metrics recorder after its install, since no subscriber records an event sent while the exporters are built. `Reject` fails each exporter build that would take such a header with `OtlpError::EnvHeaders` naming the var, for a service whose OTLP credentials must come from its config only. A rejected metrics exporter follows the metrics rule: `init` runs on without metrics unless `MetricsConfig::required` is set.

TLS applies only to `https://` endpoints, so `http://localhost` stays plain text. [[crates/observability/src/otlp/tls.rs#OtlpTls]] holds the TLS settings, and the default `tls` feature turns TLS on. `OtlpTls::roots` selects the OS store (`Native`, checked at init for at least one certificate so both transports fail the same way when it is empty), the bundled Mozilla set (`Webpki`, under `tls-webpki-roots`), only `ca_file` (`CaFileOnly`), or the OS verifier through `rustls-platform-verifier` (`Platform`, under `tls-platform-verifier`, for desktop and mobile apps). HTTP hands reqwest a finished rustls config through `tls_backend_preconfigured` for every roots choice, because reqwest 0.13 has no root store features and fails its build on an OS certificate rustls cannot parse; the crate skips those, as tonic does. For `Platform`, gRPC builds its own tonic `Channel` with `Endpoint::tls_config_with_verifier` and hands it to opentelemetry-otlp's `with_channel`. `ca_file` adds its CA certificates to any roots choice, and `client_cert` presents a certificate for mutual TLS. Both files are read and parsed at init, so a missing or malformed file returns `OtlpError::TlsFile` or `OtlpError::InvalidPem` with its path on either transport. Without `tls`, an `https://` endpoint returns `OtlpError::FeatureDisabled`. aws-lc-rs is the crypto provider on both transports unless the app installs a process-wide one first.

`otel_resource` folds the instance attributes ([[lat#Instance identity]]), the SDK detectors with `OTEL_RESOURCE_ATTRIBUTES`, `service.name`, and every configured `resource` attribute onto whichever provider calls it, each overriding the ones before. Span, metric, and log therefore carry identical resource attributes from one config, with no per-signal drift.

## Instance identity

Every OTLP resource carries `service.instance.id`, `host.name`, and `process.pid`, so replicas that share one config send different resources and each metric stream has one writer.

[[crates/observability/src/otlp/instance.rs#instance_attributes]] reads the three once per process through a `LazyLock`, so the span, log, and metric providers carry the same values. `service.instance.id` is a UUID v4 printed from `rand::random::<u128>()`, `host.name` comes from the `hostname` crate, and `process.pid` is an `i64`. A failed host lookup or a name that is not UTF-8 leaves `host.name` out, and init goes on. Detection adds no command line, executable path, or environment value, since those can hold secrets.

The detected values merge first, so `OTEL_RESOURCE_ATTRIBUTES` and then `OtlpConfig::resource` replace any of them. `OtlpConfig::detect_instance` (default `true`) turns detection off, and the resource then equals the plain `Resource::builder()` result plus `service.name` and the configured pairs.

## OTLP compression

`OtlpConfig::compression` picks gzip or zstd for every OTLP export on both transports; each codec needs the cargo feature of the same name.

[[crates/observability/src/otlp/mod.rs#OtlpCompression]] maps to opentelemetry-otlp's `Compression`. A codec whose feature is off returns `OtlpError::FeatureDisabled` at exporter setup, so a config that asks for compression never runs uncompressed. The gRPC and HTTP setups call `with_compression` only when the field is set. HTTP export compresses the body itself, so the crate's reqwest client needs no change, and opentelemetry-otlp applies the codec to the `tls-platform-verifier` channel as well. With the field unset, nothing reaches the builder, and opentelemetry-otlp reads the per-signal `OTEL_EXPORTER_OTLP_*_COMPRESSION` variable, then `OTEL_EXPORTER_OTLP_COMPRESSION`; it skips an env codec whose feature is off with a warning.

## Redaction

The crate redacts only its own config: `OtlpConfig`'s `Debug` hides header values, and init rejects an endpoint with credentials. Application values are left to secret types in the app and to an OTel Collector.

[[crates/observability/docs/redaction.md]] covers `secrecy::SecretString` and `veil::Redact`, the collector config in `docs/otel-collector-redaction.yaml`, and why an `http://` endpoint suits only a collector on the same host. It also lists what the crate never redacts: log messages, OTLP log bodies, span names, span event names, metric labels, and resource attributes.

## Bounded delivery and drop counters

Every queue between the app and a sink has a fixed bound, and every item lost to a full queue is counted.

Each stdout and rolling-file sink writes through [[crates/observability/src/pipeline/writer.rs#sink_writer]], a `tracing-appender` `NonBlocking` sized by the sink's `LineQueue`: 128,000 lines and `Overflow::Drop` by default, the `tracing-appender` defaults. `Overflow::Block` makes the logging thread wait for space instead, which loses nothing and stalls that thread on a slow disk.

A lossy `NonBlocking` returns `Ok` for a dropped line and only bumps its `ErrorCounter`, and it has no callback. [[crates/observability/src/pipeline/writer.rs#CountingWriter]] therefore reads that counter after each write and reports any growth, so the write that lost a line reports it. The fast path is two relaxed loads per line.

[[crates/observability/src/pipeline/dropped.rs#DropCounters]] holds one pipeline's totals per signal. `add` updates the total and increments the `observability.dropped` counter with `signal` and `reason` labels, which Prometheus writes as `observability_dropped`. A drop before a metrics recorder is installed reaches only the total. `PipelineGuard::dropped` returns the totals as a [[crates/observability/src/pipeline/dropped.rs#Dropped]], so a service without a recorder can read them too.

Span export goes through [[crates/observability/src/pipeline/bounded/traces.rs#BoundedSpanProcessor]] in front of the SDK's `BatchSpanProcessor`, whose exporter is wrapped by a counter. The bound is `TracingConfig::batch.queue_size`, an [[crates/observability/src/config.rs#ExportBatch]] set explicitly, so `OTEL_BSP_*` is not read: the SDK keeps its resolved queue size private, and exact counting needs it.

The SDK drops on a full channel with only a log line, so the bounded processor decides first. A span takes a slot in a shared `InFlight` count when it ends and frees it when its batch's export returns. That count never falls below the spans in the SDK channel of the same capacity, so the SDK never finds the channel full and every drop is counted here, as `queue_full`. A failed export counts its batch as `export_failed` and still frees its slots. Spans in the worker's pending batch and in a running export count against the bound too, so memory stays under `queue_size` spans in total. Both wrappers forward `set_resource`, the only way the provider's resource reaches the OTLP exporter.

The OTLP log sink has the same chain, [[crates/observability/src/pipeline/bounded/logs.rs#BoundedLogProcessor]] in front of `BatchLogProcessor`, bounded by `LoggingConfig::otlp_batch`, whose default delay is 1 s, the SDK log default. `OTEL_BLRP_*` is not read either. The log exporter counts a batch with `batch.iter().count()`, since `LogBatch` has no `len()`.

The crate doesn't spool to disk or retry beyond the exporter's default policy, so a batch that still fails after that policy is lost. Delivery across a collector or backend outage is left to a collector agent next to the service: `docs/otel-collector-agent.yaml` keeps the agent's export queue and its `file_log` offsets on disk, and [[docs/operations.md]] shows what an outage costs each signal. The same agent collects host metrics with the `host_metrics` receiver (cpu, memory, load, filesystem, disk, and network scrapers), and its `resource_detection` processor fills `host.name` from the OS, the source the crate's instance detection reads, on every pipeline without overriding attributes the app sent.

## Trace context propagation

With tracing on, a successful [[crates/observability/src/pipeline/mod.rs#init_pipeline]] sets the W3C `TraceContextPropagator` as the process-wide OTel text map propagator, so OTel-aware HTTP and gRPC middleware works without setup.

It replaces a propagator set before `init`, and one set after `init` wins. A failed init leaves the global alone.

[[crates/observability/src/propagation.rs#trace_headers]] and [[crates/observability/src/propagation.rs#set_parent_from_headers]] carry `traceparent` and `tracestate` as plain string pairs, so no `opentelemetry` type reaches the public API. Header names match without regard to case. Without a valid `traceparent`, `set_parent_from_headers` returns `Ok` and leaves the span's local parent in place, because handing `set_parent` an empty context would make the span a root. Misuse maps `tracing-opentelemetry`'s `SetParentError` one to one onto [[crates/observability/src/error.rs#PropagationError]]: no OTel layer, span already started, span filtered out.

A span's OTel context starts when it is first entered or its headers are read, and its parent is fixed from then on, so callers set the remote parent first.

## Feature model

`otel` is the grouping feature. Per-signal features layer on top of it.

`otel` pulls in `opentelemetry`/`opentelemetry_sdk`/`opentelemetry-otlp`/`tracing-opentelemetry`, plus `tokio` and `reqwest` for the export runtime and `hostname` and `rand` for the instance attributes, and gates every `#[cfg(feature = "otel")]` block. `tls` (default) adds rustls with aws-lc-rs for tonic and reqwest and the OS store check; `tls-webpki-roots` adds the bundled Mozilla roots; `tls-platform-verifier` adds `rustls-platform-verifier`. `otel-traces` is a plain alias for `otel`. `otel-logs` adds the OTLP log bridge (`opentelemetry-appender-tracing`). `gzip` and `zstd` each turn on one codec for both OTLP transports (`opentelemetry-otlp`'s `*-http` and `*-tonic` features) and imply `otel`; `zstd` builds the C library through `zstd-sys`. `metrics-prom` adds the Prometheus pull exporter and `metrics-util` for its `MetricKindMask`. `metrics-otel` adds the OTLP metrics recorder, [[crates/observability/src/metrics/otel_recorder/mod.rs#OtelRecorder]] over `metrics-util`'s registry, and implies `otel`. `process-metrics` adds `metrics-process` for the process series ([[lat#Process metrics]]); on macOS its `libproc` dependency builds through bindgen, which needs libclang. `runtime-metrics` adds `tokio` for `observe_runtime` ([[lat#Runtime metrics]]). `bunyan` adds the bunyan-format log sink. `serde` adds `Deserialize` to the config types.

No feature is named `tracing` or `metrics`; those names stay reserved for the extern facade crate deps themselves, so a feature flag never shadows `tracing::` or `metrics::` path resolution.

The opentelemetry crates (0.33), `tracing-opentelemetry` (0.34), `opentelemetry-http`, and `opentelemetry-proto` move as one family: all three OTLP signal exporters and the metrics recorder share one `opentelemetry` version.

## See also

Related sections outside this file:

- [[tests]] documents test specifications for the runtime gate, sampler, per-thread counters, and histogram merge.
- User documentation is outside this directory. The root `README.md` has the crate choice, the feature list, a first setup and the compatibility table. [[crates/observability/README.md]] describes the two subsystems, the feature model and the errors, and links one page per topic under `crates/observability/docs/`. `docs/operations.md` covers running in production, `crates/observability-core/BENCHMARKS.md` the cost of the hot-path calls, and `CONTRIBUTING.md` the checks. `crates/observability/src/lib.rs` includes every page that has a Rust example under `cfg(doctest)`.
