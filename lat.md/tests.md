---
lat:
  require-code-mention: true
---
# Tests

Behavioral test specifications for the hot-path gate, sampler, counters, histogram merge, and slot retirement in `observability-core`.

In `observability` they cover the config defaults and file format, tracing level and sampling, trace context propagation, the writer sink queue, drop counters, and bounded export queues, the Prometheus recorder, the OTLP metrics recorder, the metrics recorder guard, OTLP instance identity, OTLP compression, the OTLP config debug output, exporter debug log, OTLP endpoint credentials and scheme, the level handle, the OTLP layer filters, the init contract, init end to end, the rolling file sink, OTLP headers, OTLP signal paths, export retry, TLS export, guard drop, and the README compatibility table.

## Runtime gate

The process-wide gate is one atomic that every thread reads directly, with no per-thread copy to refresh. Gate tests hold the crate's `TEST_STATE` lock, because the gate is shared by every test in the binary.

### Toggle reaches other threads without refresh

With the gate off, a spawned thread reads `metrics_enabled() == false` and waits. The main thread calls `set_metrics_enabled(true)`, and the spawned thread's next read returns `true` with no other call in between.

### Timer skips clock when gate off, captures when on

Off gate: `timer()` must not read the clock or capture a metric name, no `Instant`, no capture. On gate: `timer()` must capture the start instant and metric name for its drop-time record.

## Sampling

`should_sample` is a wraparound periodic sampler for hot-path call sites that must not fire on every message but must never miss a fresh thread's first call.

### Fires on first call and every period after

`should_sample(mask)` samples true on a thread's very first call regardless of the sampler's internal counter start value, then again exactly once per `mask + 1` consecutive calls, never twice within one period.

## Stages

Each test uses its own stage names, because stage ids live for the whole process. The tests that drain hold `TEST_STATE`, because the slot registry is process-wide.

### Two stages drain into separate windows

A thread records three 1,000 ns samples and three messages on one stage, and one 2 ms sample and one message on another, then merges. The drain gives each stage its own window with exactly its own samples and count.

### take_count resets only its stage

A thread counts four messages on each of two stages. `take_count` on the first returns 4 and then 0, and `take_count` on the second still returns 4.

### Stages with one name share a window

Two `Stage` statics named alike get the same id. A sample recorded through one and a message counted through the other go into one window.

### Concurrent first use gets one id

Eight threads released by one `Barrier` all call `Stage::id` on a new stage. They all get the same id, and the stage name list holds the name once.

### Exit hands off every stage

A thread records on one stage and counts two messages on another, then exits without merging. The next drain finds the sample and both messages, and leaves no slot behind.

### Unused stage has no window

`StageWindows::get` and `take_count` on a stage no thread has used return `None` and 0. A later drain still has no window for it, so neither call registered the stage.

### Drain during stage registration loses nothing

One thread drains in a loop while 4 threads each register 50 new stages, counting one message on each and merging. Every thread finishes, the final drain has a window for all 200 stages, and the counts across all drains add up to 200.

## Per-thread message counting

`count_msg`/`take_count` keep a plain per-thread `u64` per stage, never a shared atomic, so the hot path never pays a cross-core cache line bounce.

### take_count reads then resets

Reading via `take_count` returns the stage's accumulated count and resets it to zero in the same call; a second read immediately after returns zero.

## Cross-thread histogram and count aggregation

`merge_local` hands a thread's per-stage `hdrhistogram` and message count to its shared slot; `drain_into` resets caller-owned windows and folds every slot into them, one window per stage. Each test here uses one stage.

### merge_local and drain_into aggregate across threads with clamp

A worker's recorded latencies, plus one sample above the 60s bound, merge via `merge_local`; `drain_into` on another thread sums them with the tail sample clamped into range.

The same window contains the worker's message count, proving latency and count hand off together on one `merge_local` tick.

### Window has two sigfig bounds

A stage's window covers 1 ns to 60 s at 2 significant figures, which hdrhistogram stores in 3,840 counts (30,720 bytes). The test pins that footprint, the same for every per-thread and slot histogram.

### Drain resets the window before filling

Ten 1,000 ns samples and ten messages drain into a window. Three 2,000 ns samples then drain into the same window, which afterwards contains exactly those three, no 1,000 ns sample, and a count of 0.

## Slot retirement

Each recording thread owns one shared slot; its exit hands off unmerged data and retires the slot, and the next drain removes it. These tests hold `TEST_STATE`, because the slot registry is process-wide.

### Exited threads release their slots

50 threads each record 1,000 ns once and merge, then exit. Their 50 slots stay registered until the next drain, which reads all 50 samples and leaves no slot behind.

### Live thread keeps its slot

A thread that records, merges, and stays alive keeps its slot across a drain. After it exits, the next drain removes the slot.

### Exit hands off unmerged samples

20 threads each record three samples and count five messages without ever merging, then exit. The next drain finds all 60 samples and 100 messages and leaves no slot behind.

### Count-only thread hands off at exit

A thread counts three messages and exits without recording or merging. The next drain finds a message count of 3 and leaves no slot behind.

### Idle merge registers no slot

A thread that never records or counts calls `merge_local` three times. No slot is registered while it runs or when it exits.

### Count-only merge registers a slot

A thread that counts one message and merges registers exactly one slot. The next drain finds a message count of 1 and no samples.

### Record after teardown does not panic

A thread-local destructor that runs after the core's thread-local state is gone calls `record_latency_ns`, `count_msg`, and `merge_local`. Each call drops its data, and the thread joins without a panic.

## Tokio flusher

Flusher tests run a current-thread runtime with paused time and read metrics from a `DebuggingRecorder` set with `metrics::with_local_recorder` around the spawn and each tick. They read each series by its `stage` label and hold `TEST_STATE`.

### Publishes window quantiles in seconds

A worker records 100 samples of 1 ms, one of 50 ms, and 7 messages, merges, and exits. One 10 s window later, the gauges report those values in seconds.

`lat.p50` is within 1% of 0.001, `lat.max` within 1% of 0.05, `lat.samples` is 101, and `msgs` is 7, each labelled with the stage. `lat.p99` is described with `Unit::Seconds` and `lat.samples` with `Unit::Count`. A second window of ten 2 ms samples moves `lat.p50` to within 1% of 0.002 through the same handles.

### Empty window keeps last quantiles

After the first window above, a window with no samples sets `lat.samples` to 0 and leaves `lat.p50` within 1% of 0.001.

### Two stages publish separate series

One window with four 1 ms samples and four messages on one stage and one 20 ms sample and one message on another publishes `lat.p50`, `lat.samples`, and `msgs` for each stage under its own `stage` label.

### Idle stage keeps its quantiles beside a busy stage

Both stages record 1 ms in the first window. In the second, the busy stage records 5 ms and the idle stage records nothing.

After the second, the idle stage's `lat.samples` is 0 with `lat.p50` still near 0.001, and the busy stage's `lat.p50` is near 0.005.

### New stage gets series on its first tick

A stage first used after the flusher has published another stage has no series on that tick. On the tick after its first use it has `msgs` 1 and `lat.p50` near 0.003.

### Spawn outside a runtime returns NoRuntime

With no runtime, `spawn_flusher` returns `FlusherError::NoRuntime`. A following call inside a runtime succeeds, which shows the failed call left the running flag clear.

### Second spawn while running is refused

While the first `Flusher` is alive, a second `spawn_flusher` returns `FlusherError::AlreadyRunning`.

### Dropping the handle allows a respawn

After the `Flusher` is dropped, a worker merges one sample and one message, and 30 s of paused time pass without a `msgs` series for that stage appearing. A new `spawn_flusher` then succeeds.

### Zero interval is refused

`spawn_flusher` with `Duration::ZERO` returns `FlusherError::ZeroInterval` instead of letting tokio panic.

### Bucket counters count window samples

With `DEFAULT_BUCKETS_SECONDS`, one window of 100 samples of 1 ms, 10 of 20 ms, and one of 3 s gives the cumulative `le` counts the Prometheus layout expects.

Each `lat.bucket` series has the labels `stage` and `le`. `le` reads `0.005` 100, `0.01` 100, `0.025` to `2.5` 110, `5` and `10` 111, and `+Inf` 111, with no other `le` series for the stage; the labels match `prometheus_text.txt`. `lat.count` is 111, and `lat.sum` is within 1% of 3.3e9 and described with `Unit::Nanoseconds`.

### Bucket counters add across windows

After the window above, a second window of five 1 ms samples, read once at the end, gives `le="0.005"` 105 and `lat.count` 116, so each tick adds to the counters instead of replacing them.

### Empty window leaves bucket counters

After the window above, a window with no samples leaves every `le` counter, `lat.count`, and `lat.sum` at the first window's values.

### Invalid bounds are refused

`[0.1, 0.1]`, `[0.2, 0.1]`, `[0.0]`, `[-1.0]`, `[f64::NAN]`, and `[f64::INFINITY]` each return `FlusherError::InvalidBounds`. A following call with `[0.1, 0.2]` starts a flusher, which shows the refused calls left the running flag clear.

### No bounds registers base series only

With a flusher started with `&[]`, one window of a stage registers exactly `lat.p50`, `lat.p99`, `lat.p999`, `lat.max`, `lat.samples`, and `msgs` for that stage, and no `.bucket`, `.count`, or `.sum` series.

## Hot-path allocation

`tests/hot_path_alloc.rs` installs a global allocator that counts each thread's `alloc` and `realloc` calls, so any allocation on the per-message path fails the build's tests.

### Steady-state hot path does not allocate

After a warm-up record and count on each of two stages, a merge, and a drain, 10,000 rounds of the hot-path calls on both stages don't call the allocator once.

Each round runs `metrics_enabled`, then `record_latency_ns`, `count_msg`, and `take_count` on both stages, then `should_sample`, `merge_local`, and `drain_into` into reused windows.

## Config defaults

The default config values build a working pipeline, so a caller sets only the fields that differ.

### Default ObsConfig inits without a runtime

`init(ObsConfig::default())` on a plain test thread with no tokio runtime returns `Ok`, and the guard holds no metrics recorder.

### Default OtlpConfig exports HTTP protobuf to the base URL

`OtlpConfig { endpoint: <mock base URL>, ..Default::default() }` with `TracingConfig::default()` and no app runtime sends the span in a `POST /v1/traces` with `content-type: application/x-protobuf`.

A gRPC default would send nothing the HTTP mock accepts.

## Tracing config

`TracingConfig` filters exported spans by its own level and samples root spans by its ratio.

### Sample ratio outside unit range is rejected

`build_layers` with a sample ratio of `-0.1`, `1.5`, or NaN returns `PipelineError::SampleRatio` with that ratio. Ratios `0.0` and `1.0` pass the check and fail on the missing `otlp` instead.

### Tracing level filters exported spans

With pipeline level `info`, a stdout sink at `info`, and `TracingConfig::level` `warn`, the HTTP mock receives `warn_span!("warn-span")` and not `info_span!("info-span")`.

### Zero ratio exports no root spans

With `sample_ratio` 0 the HTTP mock never receives the root span `root-span`. A span whose parent is a sampled remote span context arrives, so spans do reach the mock under this sampler.

## Span limits

`TracingConfig::span_limits` caps the attributes, events and links one span keeps, and each `None` leaves its cap to the `OTEL_SPAN_*_COUNT_LIMIT` env var. The test runs in its own binary with the gRPC collector.

### Config limits override env

With caps of 2 attributes, 1 event and 1 link in the config and 3, 2 and 2 in the env vars, a span with four fields, three events and three links reaches the collector with 2 attributes, `dropped_events_count: 2` and `dropped_links_count: 2`.

## Writer sink queue

A stdout or rolling-file sink buffers at most its `LineQueue::lines`. These tests write 10 lines into a one-line queue whose output blocks until the test opens a gate.

### Drop overflow counts lost lines

With `Overflow::Drop`, the delivered lines plus `Dropped::logs` come to exactly 10 once the gate opens and the worker guard drops, and at least 8 lines are counted as lost.

### Block overflow delivers every line

With `Overflow::Block`, a second thread writes the 10 lines and waits on the full queue until the gate opens. All 10 arrive in order, and `Dropped::logs` stays 0.

## Drop counters

`DropCounters` keeps one pipeline's per-signal totals and mirrors each drop into the `observability.dropped` counter.

### Add updates totals and metric

Under a `DebuggingRecorder` set with `metrics::with_local_recorder`, 2 spans dropped as `QueueFull` and 3 log lines as `BufferFull` give `Dropped { traces: 2, logs: 3 }`.

`observability.dropped` reads 2 for `signal="traces"`, `reason="queue_full"` and 3 for `signal="logs"`, `reason="buffer_full"`.

## Bounded export queues

The bounded span chain runs against test exporters whose first export waits on a gate, fails, or succeeds.

### Bounded span processor drops and counts past queue size

With `queue_size` 4, `max_batch_size` 1, and the first export stalled, 10 ended spans leave `Dropped::traces` at 6. After the gate opens and the provider shuts down, the exporter has received exactly 4 spans and the count is still 6.

### Failed export frees slots and counts the batch

With `queue_size` 4 and a first export that fails, 3 spans and a flush give `Dropped::traces` 3. Four more spans then all fit, and the next flush exports all 4.

### Bounded log processor drops and counts past queue size

The log chain with `queue_size` 4, `max_batch_size` 1, and the first export stalled: 10 emitted records leave `Dropped::logs` at 6, and the exporter has received exactly 4 records after shutdown.

### Wrappers forward resource to exporter

A provider with resource `service.name=res-probe` passes it through both wrappers: after a flush, the test exporter's last `set_resource` call holds `service.name` `res-probe`.

## Prometheus recorder

A Prometheus scrape shows the configured histogram format, labels, and idle expiry.

### Scrape shows buckets service label and expiry

`init_metrics` on a free port with a 300 ms idle timeout and service `scrape-test` records a histogram, a counter, and a gauge.

The first scrape has a `req_seconds_bucket` line with `le="0.25"`, the counter, and `service_name="scrape-test"` on every series line.

One second later the second scrape has no `hits` counter and still has the `limit` gauge. The wait is real time, because the exporter's idle check reads the wall clock.

### Text render matches snapshot

The crate's builder setup renders a described counter, a gauge, and a histogram, one series each, with service `snapshot-svc`. The text equals `metrics/snapshots/prometheus_text.txt`, captured on `metrics-exporter-prometheus` 0.17.2.

One series per kind keeps the line order fixed, since the exporter renders the series of one kind in hash order.

## Trace context propagation

The string API carries W3C trace context in and out of a span without any `opentelemetry` type. The tests share one pipeline per process with `sample_ratio` 0.

### Remote parent round trips and overrides zero ratio

Header `TraceParent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01` (mixed case) on a new span, then `trace_headers`: `set_parent_from_headers` returns `Ok`.

The written `traceparent` keeps the remote trace id, has a new span id, and ends in `-01` although the ratio is 0, because the sampler follows a sampled parent.

### Set parent after headers returns already started

`trace_headers` on a span starts its OTel context, so a following `set_parent_from_headers` returns `PropagationError::AlreadyStarted`.

### Headers without traceparent keep the local parent

A child created inside a local span, given headers with no `traceparent`, gets `Ok` and keeps the local parent's trace id.

### Set parent without tracing returns no OTel layer

In a logging-only pipeline, `set_parent_from_headers` with a valid `traceparent` returns `PropagationError::NoOtelLayer`.


## Config files

With the `serde` feature, the whole config reads from a file. These tests parse JSON; TOML and YAML use the same names.

### Config file parses into expected values

A JSON document with a gRPC `otlp` table (`timeout_ms` 2500, one header, one resource attribute, `detect_instance` false), `panic_hook` false, and a stdout plus a rolling-file sink parses into those values.

Omitted fields come from each type's `Default`: level `info`, `Rotation::Daily`, and no metrics. The rolling sink keeps `max_files` 3 and `LogFormat::Pretty`.

### TLS settings parse from file

An `otlp.tls` table with `roots = "webpki"`, a `ca_file`, and a `client_cert` gives `TlsRoots::Webpki` and both paths. A `client_cert` without `key_file` fails and names the field.

### Logging otlp batch defaults to one second delay when omitted

`{"pipeline":{"logging":{"sinks":[]}}}` gives `otlp_batch.delay` of 1 s, `LoggingConfig`'s default, not the 5 s of `ExportBatch::default()`.

### Prometheus settings parse from file

A `metrics.exporter.prometheus` table with `bind`, `histograms = "summaries"`, and `idle_timeout_ms` 300000 parses into the matching `PrometheusConfig`, the idle timeout as 300 s.

### Unknown field is rejected

A misspelled `servce_name`, and a misspelled `max_file` inside a `rolling_file` sink, each fail with an error that names the unknown field.

## Metrics refresh thread

Unit tests for the refresh thread and its process and runtime ticks, under the `process-metrics` and `runtime-metrics` features.

### Drop stops thread within a second

After the first tick, dropping a `RefreshThread` with the 15 s period returns within a second. The drop runs on another thread, so a drop that hangs fails the test instead of stalling it.

### Process tick sets resident memory

One process tick under a local `DebuggingRecorder` sets the gauge `process_resident_memory_bytes` above 0, which shows `metrics-process` records through the crate's `metrics` facade.

### Runtime tick sets gauges and worker counters

One tick for a 2-worker runtime with one pending task, under a local `DebuggingRecorder`, sets `tokio.workers` to 2 and `tokio.alive_tasks` to 1.

It also sets `tokio.global_queue_depth`, and on 64-bit targets each of the two counters has the `worker` labels `0` and `1`. Every series it records has a unit and a description, so the tick passes a recorder that requires them.

## Metrics recorder guard drop behavior

`MetricsGuard` is the RAII handle for an installed metrics recorder; its `Drop` impl must flip the `observability-core` gate off so a torn-down recorder never leaves the hot path believing metrics are still live.

### Drop flips the gate off

Constructing a `MetricsGuard` flips the `observability-core` gate on; dropping that guard flips it back off, proving the recorder lifecycle and the hot-path gate stay in sync.

## OTLP metrics recorder

[[crates/observability/src/metrics/otel_recorder/mod.rs#OtelRecorder]] is checked through `metrics::with_local_recorder` on an `SdkMeterProvider` over the SDK's in-memory exporter, read after one `force_flush`. No test installs a global recorder.

### Counter labels become attributes

`counter!("feed.msgs", "venue" => "x")` incremented by 3 and the same name with `"venue" => "y"` incremented by 5 export as one monotonic `u64` sum named `feed.msgs` with two points: 3 with `venue=x` and 5 with `venue=y`.

### Gauge reports last value after set and increment

`set(2.5)` then `increment(0.5)` on one gauge exports a single `f64` gauge point of 3.0, which fails if the stored f64 bits are written or read as an integer.

### Histogram reports count and sum

`record(0.25)` and `record(0.75)` on a histogram labelled `venue=x` export one `f64` histogram point with count 2, sum 1.0, and the label as its only attribute.

### Histogram exports the configured bounds

A recorder built with bounds `[1e-7, 1e-6, 1e-5]` exports a histogram point with those bounds, and one `record(5e-7)` counts in the second bucket, `(1e-7, 1e-6]`. Without `with_boundaries` the point has the SDK default bounds and the test fails.

### Described gauge exports UCUM unit and text

`describe_gauge!` with `Unit::Seconds` and `"p99 window"` before the gauge's first use exports unit `s` and that description, through the observable instrument builder.

### Described histogram exports UCUM unit and text

`describe_histogram!` with `Unit::Bytes` and `"payload size"` before the histogram's first use exports unit `By` and that description, through the histogram builder.

### Undescribed metric warns once per name

Under a `fmt` subscriber, a counter used with two label sets and no `describe_counter!` logs exactly one `warn` for both keys, with `missing="description and unit"`.

A gauge described without a unit logs one with `missing="unit"`, and a gauge described with a unit doesn't log one.

### Required description panics on a metric without a unit

With `require_described` on, a counter described with `Unit::Count` records without a panic, then a counter described with no unit panics on first use with a message that names it and the missing unit.

## OTLP instance identity

Every OTLP resource carries `service.instance.id`, `host.name`, and `process.pid`, read once per process, unless `OtlpConfig::detect_instance` is off.

### UUID v4 sets version and variant

`uuid_v4` prints 128 bits as lowercase hex in 8-4-4-4-12 groups, with version digit `4` and a variant digit from `8` to `b`.

All zero bits give `00000000-0000-4000-8000-000000000000`, all one bits give `ffffffff-ffff-4fff-bfff-ffffffffffff`, and `0x0123456789abcdef0123456789abcdef` gives `01234567-89ab-4def-8123-456789abcdef`, which pins the group order.

### Failed host lookup leaves host name out

Given no host name, the attribute builder returns only `service.instance.id` and `process.pid`, so a failed or non-UTF-8 lookup never stops init.

### Detected keys are exactly the three

Given host `h`, the attribute builder returns exactly `service.instance.id`, `process.pid`, and `host.name`. No command line, executable path, or environment value reaches the resource.

### Resource has instance attributes

`otel_resource("svc")` on the default config holds a version 4 UUID text in `service.instance.id`, a non-empty `host.name`, and `process.pid` equal to `std::process::id()` as an `i64`.

### Instance attributes match across providers

Two `otel_resource` calls on different configs, the default HTTP one and a gRPC one with an extra resource pair, return the same three instance values.

### Configured instance id wins

With `resource` set to `service.instance.id = "x"`, the resource holds `x` in place of the detected id.

### Resource attributes env wins over detection

With `OTEL_RESOURCE_ATTRIBUTES=host.name=from-env`, the resource holds `from-env` in place of the detected host name.

### Detection off matches base resource

With `detect_instance = false`, `otel_resource` equals `Resource::builder()` plus the service name and the configured pair.

## OTLP compression

`OtlpConfig::compression` compresses every export with gzip or zstd on both transports, and the env vars still apply when it is unset. These tests run under the codec's feature, with the collectors from `tests/support/`.

### Compression without codec feature fails

With default features, `compression` set to gzip or zstd fails `span_exporter` on both gRPC and HTTP with `OtlpError::FeatureDisabled` naming the codec. Each row compiles only while its codec feature is off.

### Gzip body decodes to the span

An HTTP span export with gzip has `content-encoding: gzip`, and its body gunzips with `flate2` and decodes with `prost` as an `ExportTraceServiceRequest` holding exactly the span `compressed-span`.

### Zstd body starts with frame magic

An HTTP span export with zstd has `content-encoding: zstd`, and its body starts with the zstd frame magic `28 B5 2F FD`.

### Gzip export sets grpc encoding

A gRPC span export with gzip reaches the collector with `grpc-encoding: gzip` in its metadata and the span `compressed-span` in the decoded request.

### Zstd export sets grpc encoding

A gRPC span export with zstd reaches the collector with `grpc-encoding: zstd` in its metadata and the span `compressed-span` in the decoded request.

### Env codec applies when config unset

With `OTEL_EXPORTER_OTLP_COMPRESSION=gzip` set and `compression` left `None`, an HTTP span export arrives with `content-encoding: gzip`.

## OTLP env headers

`OtlpConfig::env_headers` decides what happens to headers opentelemetry-otlp reads from `OTEL_EXPORTER_OTLP_*HEADERS`. Each test sets the vars in its own binary.

### Reject fails init and names the signal var

With both header vars set and `env_headers` at `Reject`, `init_pipeline` with tracing fails with `OtlpError::EnvHeaders` naming `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, the var upstream reads first.

The error is `PipelineError::Exporter` for traces. No subscriber is set, and neither header value appears in the error chain.

### Merge sends env headers and logs their names

With `OTEL_EXPORTER_OTLP_HEADERS=x-from-env=env-secret` and the default `Merge`, an HTTP span export carries `x-from-env: env-secret`. The log sink holds a warning naming the var and `x-from-env`, and `env-secret` appears nowhere in the log.

## OTLP metrics temporality

`OtlpMetricsConfig::temporality` picks the temporality of OTLP metrics, and `None` leaves it to `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE`. Each test runs in its own binary with the HTTP collector from `tests/support/`.

### Env preference exports delta sums

With `temporality` left `None` and `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE=delta`, a counter incremented by 5 before the guard drops reaches the collector as a delta sum, decoded with `prost`.

Its one point is 5: the first delta point holds everything counted before the first export.

### Config temporality overrides env

With `temporality: Some(OtlpTemporality::Delta)` and the env var set to `cumulative`, the same counter still reaches the collector as one delta point of 5.

## OTLP metrics export interval

`OtlpMetricsConfig::export_interval` sets the time between metric exports, and `None` leaves it to `OTEL_METRIC_EXPORT_INTERVAL`. The test runs in its own binary with the HTTP collector from `tests/support/`.

### Config interval overrides env

With `export_interval` at 100 ms and `OTEL_METRIC_EXPORT_INTERVAL=60000`, a counter incremented by 5 reaches the collector within 5 s, while the guard is still alive, as a cumulative point of 5.

## OTLP config debug output

`OtlpConfig` holds header values that are usually credentials, so its hand-written `Debug` must never print them.

### Debug prints header names and hides values

Formatting an `OtlpConfig` that has header `("x-api-key", "s3cr3t-value")` shows the header name paired with `[REDACTED]`, never the value, and still shows endpoint, protocol, resource, and timeout.

## Exporter debug log

opentelemetry-otlp logs a `TonicChannelBuilt` debug event on the thread that builds a gRPC exporter. `init` builds the metric exporter after it installs the subscriber, on the app thread, so the exporter-thread filter does not drop that event.

### gRPC exporter build logs header keys without values

With `OTEL_EXPORTER_OTLP_HEADERS=x-api-key=sentinel-7c1f`, `init_metrics` over gRPC runs under a debug fmt subscriber that writes to a buffer. The buffer holds `TonicChannelBuilt` and `x-api-key`, and never `sentinel-7c1f`.

## OTLP endpoint credentials

A user name or password in the endpoint would reach error text, upstream URI errors included, so exporter setup rejects it before any other step.

### Endpoint credentials are rejected before other checks

`https://user:pa55word@collector:4318` over HTTP, `http://user:pa55word@collector:4317` and `http://token@collector:4317` over gRPC, and the scheme-less `user:pa55word@collector:4318` over HTTP each return `OtlpError::EndpointCredentials`.

Each config also has a header that the next check rejects, so only a credential check that runs first passes. Neither the error's `Display` nor its `Debug` contains the password or the host.

### At sign outside authority is not a credential

An `@` in the path or query (`http://collector:4318/v1/traces?x=a@b`, `http://collector:4318/users/a@b/traces`) is not a credential, and neither is an endpoint without one (`collector:4317`).

## OTLP endpoint scheme

Exporter setup accepts only `http://` and `https://` endpoints and pins the transport to `OtlpConfig::protocol`, whatever the OTLP protocol variables say.

### Endpoint without scheme is rejected on both protocols

`collector.example:4317` and `unix:///tmp/otel.sock` over gRPC and `collector.example:4318` over HTTP return `OtlpError::EndpointScheme` with that endpoint in its `endpoint` field.

`HTTP://127.0.0.1:4318` over HTTP builds, because the scheme is compared without case.

### Exporter follows configured protocol over env

An HTTP exporter builds with `OTEL_EXPORTER_OTLP_PROTOCOL=grpc` or `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL=grpc` set, and a gRPC exporter builds with `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf` set. Each variable is restored after its build.

## Level handle

`LevelHandle` changes every sink's filter cell at runtime and restores each one's init directives. These unit tests read each cell through `load().to_string()`.

A test whose `set` or `reset` rebuilds the callsite interest cache holds the pipeline test dispatch lock, as does every unit test that holds a dispatcher of its own. While only one dispatcher is registered, tracing-core rebuilds against the calling thread's default alone, which can turn off the callsites a parallel test needs.

### Level handle is Send Sync and static

`LevelHandle` satisfies `Clone + Send + Sync + 'static`, so an admin endpoint or another thread can keep a clone.

### Handle clone controls same cells

`set("debug")` called on a clone changes the cell that the original handle reads to `debug`.

### Set stores directives in every cell

With three cells at `info`, `set("debug")` leaves every cell at `debug`.

### Invalid directives leave cells unchanged

`set("app=notalevel")` returns a `LevelError` whose `Display` quotes `"app=notalevel"`, and the cells keep `info` and `warn`.

### Reset restores each init directive

Cells built at `info` and `warn` read `trace` after `set("trace")`, and `info` and `warn` again after `reset()`.

## Panic hook

Unit tests for the panic hook and its flush. The hook is process-wide, so the tests install it once over a hook that notes each panic, and each test counts only its own thread's panics.

The thread that captures panic events holds the pipeline test dispatch lock while its dispatcher is set, for the reason [[tests#Level handle]] gives.

### Panic payload becomes error event

A caught panic with a `&str`, a `String`, and a `u32` payload, and one on an unnamed thread, each give one `error` event with target `panic`.

The fields hold the message or `Box<dyn Any>`, this file, the line and column the earlier hook saw, and the thread name or `<unnamed>`.

### Earlier hook runs after event

Two panics on one thread give, in order, the event, the earlier hook, the event, and the earlier hook.

### Flush exports queued records and writer lines

A span and a log record queued behind an hour-long batch delay, plus a line still being written: after `flush`, each test exporter reports one item and the output holds the line.

The test keeps its own provider clones, so only `force_flush` can export.

### Flush waits at most the timeout

With the span exporter blocked at its gate and a 50 ms timeout, `flush` returns in under 500 ms while the export still waits, and the 100 ms line write has finished.

### Flush skips while targets are locked

With the targets' lock held on the calling thread, `flush` returns, and the writer is still a target afterwards.

### Export and writer threads skip flush

`on_export_or_writer_thread` is true on threads named `observability-otlp` and `OpenTelemetry.Traces.BatchProcessor` (with `otel`) and `tracing-appender`, and false on `app`.

### Flush after take returns at once

After `take`, `flush` returns in under 50 ms although the taken writer still has a 100 ms line write in progress.

## Panic exception

Unit tests for the `exception` span event, each running the OTel layer under a scoped dispatcher with an in-memory span exporter and the pipeline test dispatch lock.

### In span records exception and error status

Inside span `work`, after an `error` event that sets the status to `Error("")`, the span holds one `exception` event with `exception.type` = `panic` and the message, and its status is Error with the message.

### Outside span opens root panic span

With no current span, one span named `panic` with no parent is exported, holding the `exception` event and the Error status.

### Filtered span falls back to root span

Inside a span whose target the OTel layer's filter turns off, the exception goes to a root `panic` span, and the filtered span is not exported.

### Panic target off records nothing

With `info,panic=off` on the OTel layer, span `work` is exported without an `exception` event and with status Unset, and no `panic` span is exported.

### Attributes include stacktrace only when captured

The attributes hold `exception.stacktrace` for `Backtrace::force_capture()` and leave it out for `Backtrace::disabled()`.

## Panic hook in an installed pipeline

Integration tests for when `init_pipeline` sets the panic hook and for the abort flush in a real process. Each runs in its own binary, because the hook and the subscriber are process-wide.

### Panic reaches file sink

With `panic_hook` at its default and a JSON file sink, a panic on a worker thread named `panic-worker` writes one `ERROR` line with target `panic`, `thread panicked`, `exception.message`, this file, and the thread name.

### Disabled hook keeps earlier hook

A counting hook is set, then `init_pipeline` runs with `panic_hook` off. A caught panic under a dispatcher that records event targets runs the counting hook once and records no target `panic`.

### Failed init keeps earlier hook

The same check after `init_pipeline` fails with `PipelineError::SampleRatio` for a ratio of 2.0, with `panic_hook` at its default.

### Abort build delivers panic record

`#[ignore]`: the release `panic_abort` example, built beforehand, runs against the HTTP mock collector. It exits unsuccessfully, and the collector holds the earlier event, its span, `exception.message`, and the panic message.

The collector also has `exception.type`, a key that only the exception span event sets. The abort flush exports the exception too.

### Panic in span exports exception

With tracing over gRPC and no log sinks, a worker panics with `exception-boom` inside span `panic-work`. The gRPC mock receives that span and no span named `panic`.

The span holds an `exception` event with `exception.type` = `panic`, `exception.message` = `exception-boom`, and `code.file.path` = this file with `code.line.number` and `code.column.number`, and status Error with message `exception-boom`. It holds no `thread panicked` event, and every `code.file.path` in it names this file, so the trace layer added no `panic.rs` location. A backtrace under `RUST_BACKTRACE` names `panic.rs` too, so the check reads only `code.file.path` values. The support file `span_text.rs` cuts each span's text out of the collector's record. Each check reads one span's events and status.

### Panic outside span exports panic span

The same pipeline, with a worker that panics with `root-boom` outside any span. The collector receives one span named `panic` with an empty parent span id.

That span holds the `exception` event with `exception.type` = `panic`, and status Error with message `root-boom`.

### Panic off exports no panic span

With `RUST_LOG=info,panic=off`, span `control-span` closes on the main thread, then a worker panics outside any span. The collector receives `control-span`, no span named `panic`, and no `exception` event.

`control-span` has target `control`: `EnvFilter` matches targets by prefix, so `panic=off` would also turn off this test crate's own target, `panic_exception_off`.

### Untraced panic prints no span lines

A pipeline with one bunyan file sink and no tracing logs a worker's panic outside any span. The log has `thread panicked` and no `[PANIC - ` line. Without a tracer provider the hook doesn't open a `panic` span.

## Level handle in an installed pipeline

Each test installs a real pipeline with `init_pipeline`, one test per file, and drops the guard before it reads the rolling file sinks in a temp dir or the HTTP mock collector.

### Debug reaches every sink after set

At `info`, a `debug_span!` and a `debug!` inside it created before `set("debug")` are missing from a JSON file sink, a bunyan file sink (under `bunyan`), and the collector. The same callsites hit after it appear in all three.

### Invalid directives keep filters

After `set("app=notalevel")` returns an error, an `info!` still reaches the JSON file sink at `info` and a `debug!` still doesn't.

### Reset restores each sink level

A sink at the pipeline `level` (`info`) and one with its own `warn` both log an `info!` and a `warn!` after `set("trace")`. After `reset()`, the same callsites reach the first sink with both and the second with the `warn!` only.

### Reset restores RUST_LOG level

With `RUST_LOG=warn` set before init and the pipeline `level` at `info`, an `info!` reaches the file sink after `set("debug")` and is dropped again after `reset()`.

### Raised level still drops exporter threads

With tracing and an OTLP log sink on and the level set to `trace`, a span and an event from a thread named `observability-otlp` never reach the collector, and the same callsites on the test thread do.

### Max level follows set

`LevelFilter::current()` is `INFO` after init, `DEBUG` after `set("debug")`, and `WARN` after `set("warn")`.

## OTLP layer filters

The OTel span layer, the OTLP log bridge, and the bunyan span storage each carry a filter, so the global max level stays at the configured level and exporter threads produce no OTLP telemetry.

### Tracing on keeps global max level and drops debug spans

With tracing on at `level = "info"` against the HTTP mock collector, `LevelFilter::current()` is `INFO`; after a `debug_span!("below")`, an `info_span!("kept")`, and the guard drop, the collector received `kept` and not `below`.

### Log bridge drops exporter thread events

With an OTLP log sink at `info`, a `warn!` with target `tonic::transport` from the test thread reaches the HTTP mock collector, and a `warn!` from a thread named `OpenTelemetry.Logs.BatchProcessor` does not.

### Exporter thread filter drops only exporter thread events

A capture layer behind a `SinkFilter` at `info` joined with `ExporterThreadFilter` records a `tonic::transport` warning from the test thread and from a thread named `app-worker`, and nothing from the four exporter threads.

The exporter threads are `observability-otlp`, `OpenTelemetry.Traces.BatchProcessor`, `OpenTelemetry.Logs.BatchProcessor`, and `OpenTelemetry.Metrics.PeriodicReader`.

### Bunyan storage layer hint follows most verbose bunyan sink

Sinks bunyan `info`, bunyan `debug`, and json `trace` give the bunyan storage layer a max level hint of `DEBUG`: the json sink's `trace` does not count.

## Init contract

Config the build cannot honor returns a typed error before any subscriber or recorder is installed; each case runs in the feature set that makes it reachable.

### Tracing without otlp returns missing otlp traces

`tracing: Some` with `otlp: None` returns `PipelineError::MissingOtlp(Signal::Traces)` and leaves no global subscriber set.

### OTLP log sink without otlp returns missing otlp logs

An OTLP log sink with `otlp: None` returns `PipelineError::MissingOtlp(Signal::Logs)` and leaves no global subscriber set.

### Tracing without otel feature returns feature disabled

Without the `otel` feature, `tracing: Some` returns `PipelineError::FeatureDisabled { feature: "otel" }` and leaves no global subscriber set.

### OTLP log sink without otel-logs returns feature disabled

Without the `otel-logs` feature, an OTLP log sink returns `PipelineError::FeatureDisabled { feature: "otel-logs" }` and leaves no global subscriber set.

### Two OTLP log sinks return duplicate error

Two `LogSinkKind::Otlp` sinks return `PipelineError::DuplicateOtlpLogSink` and leave no global subscriber set. `otlp` is unset, so the check runs before the provider setup, which would fail on it first.

### Bunyan sink without feature returns feature disabled

Without the `bunyan` feature, a bunyan stdout sink returns `PipelineError::FeatureDisabled { feature: "bunyan" }` instead of falling back to json, and leaves no global subscriber set.

### Invalid endpoint returns exporter error

Tracing over HTTP to `http://exa mple:4318` returns `PipelineError::Exporter` with `Signal::Traces` and an `OtlpError::Build` source, and leaves no global subscriber set.

### OTLP metrics with invalid endpoint returns exporter error

`init_metrics` with the OTLP exporter over gRPC to `http://exa mple:4317` returns `MetricsError::Exporter(OtlpError::Build(_))` and leaves the metrics gate off.

### Invalid OTLP histogram bounds fail before the OTLP config check

`init_metrics` with OTLP bounds `[1.0, NaN]` returns `MetricsError::HistogramBounds` at index 1 with a NaN value, and `[2.0, 1.0]` returns it at index 1 with value 1.0.

Both calls pass no `OtlpConfig`, which returns `MetricsError::Install` when the bounds check does not run first. The metrics gate is off after both calls.

### Zero OTLP export interval fails the install

`init_metrics` with an `export_interval` of zero returns `MetricsError::Install` naming `export_interval`, where the SDK would fall back to `OTEL_METRIC_EXPORT_INTERVAL` or 60 s. The metrics gate stays off.

### Endpoint with credentials returns exporter error without the secret

Tracing over HTTP to `http://user:s3cret@127.0.0.1:1` returns `PipelineError::Exporter` with `Signal::Traces` and an `OtlpError::EndpointCredentials` source. Neither the error's `Debug` nor any `Display` in its source chain contains `s3cret`.

## Init end to end

`init_pipeline` and `init_metrics` run through the public API, one global install per test binary, with the mock collector where a test exports.

### Span reaches mock collector with resource

An HTTP/protobuf pipeline with service `compat-probe` and resource `deployment.environment=compat-ci` exports `info_span!("export-probe")` with no app runtime.

After the guard drops, the mock holds a `POST /v1/traces` whose payload names the span, both resource keys, and both values.

### Second init pipeline returns already init

With `logging`, `tracing`, and `otlp` all `None`, a first `init_pipeline` succeeds and a second one in the same process returns `PipelineError::AlreadyInit`, not a panic.

### Unbindable Prometheus address maps to Bind and leaves gate off

`init_metrics` with a Prometheus listener on `192.0.2.1:0` (TEST-NET-1, which no CI host owns) returns `MetricsError::Bind`, and `metrics_enabled()` is still `false` afterwards.

## Required metrics

`MetricsConfig::required` decides whether a recorder that fails to install fails `init`. Each test is its own binary, since `init` sets the global subscriber.

### Required recorder failure returns the install error

`init` with the OTLP exporter, no `otlp` in the pipeline config, and `required: true` returns `PipelineError::Metrics` with a `MetricsError::Install` source.

### Optional recorder failure runs without metrics

The same config with `required: false` returns `Ok`, and the guard's `metrics` is `None`.

## Rolling file sink

A rolling file sink fails init with a typed error instead of a panic, and keeps at most `max_files` files with its prefix.

### Rolling appender prunes to max files

A temp dir holding `app.2020-01-01` to `app.2020-01-04`, opened as a daily `app` sink with `max_files = 2`, holds at most 2 files with prefix `app` once the appender is built.

### Rolling file in unwritable dir returns err

A rolling sink whose `dir` sits below a regular file returns `PipelineError::RollingFile` with that `dir`, without a panic and without setting a subscriber.

## OTLP headers

Configured headers reach the collector on both transports, and an invalid header fails init without leaking its value.

### gRPC export without app runtime sends headers as metadata

From a plain test thread with no tokio runtime, headers `x-api-key: k1` and `X-Tenant: t1` over gRPC reach the gRPC mock collector as metadata `x-api-key: k1` and `x-tenant: t1`, along with the span.

### HTTP export sends configured headers

From a test thread with no tokio runtime, header `x-api-key: k1` over HTTP reaches the HTTP mock collector with the span.

### Invalid header is rejected on both protocols

A header named `x api`, or `x-api-key` with value `k1` plus a newline, returns `OtlpError::InvalidHeader` with that name on gRPC and HTTP, and the error text omits the value.

## OTLP signal paths

`OtlpConfig::endpoint` is the collector base URL, and HTTP export appends each signal's path to it.

### Signal URL appends the signal path

`http://c:4318` with `/v1/traces` gives `http://c:4318/v1/traces`. `http://c:4318/` with `/v1/logs` gives `http://c:4318/v1/logs`, with one slash. `https://c/otlp` with `/v1/metrics` gives `https://c/otlp/v1/metrics`.

### One endpoint sends each signal to its path

One HTTP/protobuf `OtlpConfig` at the HTTP mock's base URL drives tracing, an OTLP log sink, and OTLP metrics through `init`.

After one span, one `info!`, one counter, and the guard drop, the span arrived in a `POST /v1/traces`, the log record in a `POST /v1/logs`, and the counter in a `POST /v1/metrics`. Every traces request carries the configured `service.name`.

## Export retry

opentelemetry-otlp retries a transient export failure with its default policy within `OtlpConfig::timeout`. The mock collectors answer the first export with a failure, record every request, and accept the rest.

### HTTP export retries after 503

With the HTTP mock failing one request with 503 and a 5 s timeout, one span and a guard drop produce two `POST /v1/traces` requests, each carrying the span, so the batch was sent again and accepted.

### gRPC export retries after Unavailable

With the gRPC mock answering one export with `Unavailable` and a 5 s timeout, one span and a guard drop produce two trace exports, each carrying the span, so the batch was sent again and accepted.

## TLS export

Export over TLS to the mock collectors, which serve certificates from a PKI that `rcgen` generates at test time.

### Custom CA and client cert export on both transports

With `TlsRoots::CaFileOnly`, the test CA as `ca_file`, and the test client certificate, traces over gRPC and metrics over HTTP reach TLS mocks that require a client certificate from the test CA.

### Platform verifier with extra root exports on both transports

With `TlsRoots::Platform`, the test CA as `ca_file` (extra roots for the OS verifier), and the test client certificate, traces over gRPC and metrics over HTTP reach the TLS mocks.

### Export without client cert is rejected

The same mocks receive nothing from a config without `client_cert`, on either transport, and dropping both guards still returns.

### Real collector export, run by hand

Ignored by default. It runs when `OBS_TEST_OTLP_HTTPS_ENDPOINT` names a collector reachable over TLS, with `OTEL_EXPORTER_OTLP_HEADERS` for one that needs a key.

Service `real-collector-test` sends one span with one log record inside it over gRPC and one counter over HTTP. The test fails when the SDK writes an `ERROR` line to its file sink; whether the collector stored the data is checked in the collector's own UI.

## Guard drop

Dropping `ObsGuard` inside an app runtime delivers the final span and metric without a panic, whatever the runtime flavor.

### ObsGuard drop inside current_thread runtime delivers final batch

Inside a current_thread runtime, `init` with gRPC tracing and gRPC metrics, a final span and counter, then dropping `ObsGuard` in the async block: the drop returns within 2 s, and the gRPC mock received the span and the counter.

### ObsGuard drop inside async context delivers over HTTP

The same steps on a multi-thread runtime over HTTP: the drop inside the async block does not panic, and the HTTP mock received the span and the counter.

## Compatibility table

The README `## Compatibility` table is read with `include_str!` and checked against `Cargo.lock` and the manifests, so a stale row or a second locked otel stack fails `cargo test`.

### Newest row matches the lockfile

The header lists the ten columns in order. The last row holds each listed crate's locked major.minor, `in-crate` while `metrics-exporter-otel` is not locked, and the workspace `rust-version`.

The `observability-core` cell is not checked. Core releases on its own, so after a core-only release the core manifest no longer matches the row of the last `observability` tag.

Each failure line gives the column, the README value, and the value in the build.

### Newest row covers the crate version

The last row's tag version is at least `CARGO_PKG_VERSION`, so the release pull request fails until the table has a row for the version it releases.

### Tracked crates have one locked version

Each crate behind a version column has exactly one version in `Cargo.lock`, and `metrics-exporter-otel` at most one. Two `opentelemetry` versions would mean two stacks with separate globals.

### Lock parser reports every version

A synthetic lock with two `tonic` blocks and a `tonic-build` block between them yields both `tonic` versions, so a parser that stops at the first match cannot hide a duplicate.
