# Configuration

The config types of the `observability` crate and the file formats they load from.

## Config surface

`PipelineConfig` and its parts are plain data with no `opentelemetry` type in any field:
`LoggingConfig` / `LogSink` / `LogSinkKind` / `LogFormat` / `Rotation` / `LineQueue` /
`Overflow`, `TracingConfig` / `ExportBatch` / `SpanLimits`, `MetricsConfig` /
`MetricsExporter` / `PrometheusConfig` / `PrometheusHistograms` / `OtlpMetricsConfig` /
`OtlpTemporality`, and `OtlpConfig` / `OtlpProtocol` / `OtlpEnvHeaders` / `OtlpTls` /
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
