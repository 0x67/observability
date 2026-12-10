# Delivery limits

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
[Shared OTLP](otlp.md). `PipelineGuard::dropped()` counts every drop, and so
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
