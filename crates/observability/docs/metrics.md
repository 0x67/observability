# Metrics

The Prometheus recorder, process metrics and tokio runtime metrics of the `observability` crate.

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
