# observability-core

The runtime metrics gate plus hot-path telemetry helpers. A dependency leaf: `metrics`,
`hdrhistogram`, and an optional `tokio` flusher, nothing else. No `opentelemetry`, no
`tracing-subscriber`, so a feed receive loop can pull it without dragging in backend crates. All
backend wiring lives one crate up, in [`observability`](../observability).

The crate is distributed by git tag, not published to crates.io. It fits binaries and crates
built in the same workspace or pinned to the same tag, since Cargo builds one copy per tag and
each copy has its own gate. A library published for third parties defines its own gate instead:
see
[Published libraries](../../README.md#published-libraries).

## Why a separate crate

The hot path writes only thread-local state. Its one shared read is the gate flag, which is
written rarely and so stays in each core's cache. Everything sampled per-message lives in
thread-local state and moves to one shared slot per thread only on a periodic tick or at thread
exit. A flusher on another thread sees only data a worker already handed off, never a worker's
live local state.

## Runtime gate

One private process-wide `AtomicBool`, off at start. Every thread reads it directly, and a
`set_metrics_enabled` call is visible on every thread without per-thread setup or a refresh call.

```rust,ignore
pub fn set_metrics_enabled(on: bool);   // flip the process-wide gate (Relaxed; advisory)
pub fn metrics_enabled() -> bool;       // hot-path check: one Relaxed load
```

`observability::init_metrics` turns the gate on after a successful recorder install, so a
binary rarely calls `set_metrics_enabled` directly.

## Latency, counts, sampling

```rust,ignore
pub struct Stage(/* ... */);                       // a named stage; declare it as a `static`
impl Stage {
    pub const fn new(name: &'static str) -> Self;  // `name` is the `stage` label value
    pub fn name(&self) -> &'static str;
}
pub struct Timer(/* ... */);
pub fn timer(metric: &'static str) -> Timer;       // RAII; records elapsed secs on drop
pub fn record_latency_ns(stage: &Stage, ns: u64);  // thread-local histogram per stage; no-op if gate off
pub fn count_msg(stage: &Stage);                   // thread-local u64 per stage, wrapping
pub fn take_count(stage: &Stage) -> u64;           // read + reset this thread's count for `stage`
pub fn should_sample(mask: u64) -> bool;           // 1-in-(mask+1) per-thread sampler
pub const SAMPLE_1_IN_8192: u64;                   // mask = 8192 - 1
```

A `Stage` names one part of the hot path, such as a decoder or one queue between threads, and
keeps its latency samples and message count apart from every other stage's.

- Declare each stage once as a `static` and pass it to every call for that stage. Its name is the
  value of the `stage` label on the flusher's series. Two `Stage` values with the same name share
  one id, one window, and one series.
- A stage takes a process-wide id on its first use, under a lock. Its first use on a thread grows
  that thread's state once, and its first sample there allocates its histogram. After that,
  recording and counting neither lock nor allocate.
- `record_latency_ns` records into the stage's thread-local `hdrhistogram::Histogram`, bounded
  1ns..60s at 2 significant figures: buckets about 1% wide, 30 KB per histogram. It uses
  `saturating_record`, which clamps a tail spike into range instead of panicking.
- `count_msg` counts whether or not the gate is on; `record_latency_ns` records only while it is
  on.
- `timer` reads the clock only when the gate is on; the `None` variant records nothing on drop.
- `should_sample` requires `mask == 2^n - 1`. It returns true on a fresh thread's very first
  call, then exactly once per `mask + 1` consecutive calls.

```rust
use observability_core::{record_latency_ns, count_msg, should_sample, Stage, SAMPLE_1_IN_8192};

static DECODE: Stage = Stage::new("decode");

let t0 = std::time::Instant::now();
// decode ...
count_msg(&DECODE);
record_latency_ns(&DECODE, t0.elapsed().as_nanos() as u64);

if should_sample(SAMPLE_1_IN_8192) {
    // periodic, not every message
}
```

## Cross-thread aggregation

Each thread hands every stage's samples and message count to one shared slot, on a worker tick or
when the thread exits. A reader drains every slot into windows it owns, one per stage.

```rust,ignore
pub fn merge_local();                           // hand every stage of this thread to its slot
pub struct StageWindows;                        // Default; one window per stage, reused across drains
impl StageWindows {
    pub fn iter(&self) -> impl Iterator<Item = &StageWindow>; // every stage, in first-use order
    pub fn get(&self, stage: &Stage) -> Option<&StageWindow>; // None for a stage no thread used
}
pub struct StageWindow;                         // stage() -> &'static str, histogram() in ns, msgs()
pub fn drain_into(windows: &mut StageWindows);  // reset, add new stages, fill from every slot
```

```rust
use observability_core::{
    Stage, StageWindows, count_msg, drain_into, merge_local, record_latency_ns,
    set_metrics_enabled,
};

static DECODE: Stage = Stage::new("decode");

// `observability::init_metrics` turns the gate on after a recorder install
set_metrics_enabled(true);
std::thread::spawn(|| {
    record_latency_ns(&DECODE, 1_200);
    count_msg(&DECODE);
    merge_local(); // on the worker's tick
})
.join()
.unwrap();

let mut windows = StageWindows::default();
drain_into(&mut windows);
let decode = windows.get(&DECODE).expect("a thread used the stage");
assert_eq!(decode.msgs(), 1);
assert_eq!(decode.histogram().len(), 1);
```

A thread registers its slot on its first hand-off with data. A merge with nothing pending
doesn't touch shared state. When a thread exits, it hands off whatever it has not merged and
retires its slot, and the first drain after that removes the slot. Short-lived threads therefore
do not grow memory, and the next drain reads the samples a thread recorded before it exited. A stage first used after a drain added its
windows waits in its slot for the next drain.

`drain_into` sees only data already handed off, never a thread's live local state. Reuse one
`StageWindows` across drains: a periodic reader then allocates only for stages it has not seen.
Poisoned mutexes are recovered rather than propagated, so a panic while a lock is held doesn't
stop telemetry.

## Optional tokio flusher

<!-- x-release-please-start-version -->
```toml
observability-core = { git = "...", tag = "observability-core-v0.4.1", features = ["flush-tokio"] }
```
<!-- x-release-please-end -->

```rust,no_run
use std::time::Duration;

use observability_core::{DEFAULT_BUCKETS_SECONDS, Flusher, FlusherError};

// inside a tokio runtime, after `observability::init` or another `metrics` recorder install
fn start_flusher() -> Result<Flusher, FlusherError> {
    let flusher = observability_core::spawn_flusher(
        "feed.decode_latency",
        "feed.msgs",
        Duration::from_secs(15), // the scrape or export interval
        &DEFAULT_BUCKETS_SECONDS, // or &[] for the gauges and the message counter only
    )?;
    // dropping `flusher` stops the task
    Ok(flusher)
}
```

Once per `interval` the flusher drains every slot into one window per stage and publishes every
stage that any thread has used. Each series has the label `stage`, set to the stage's name:

| Series | Kind | Unit | Labels |
| --- | --- | --- | --- |
| `feed.msgs` | counter | not described | `stage` |
| `feed.decode_latency.p50`, `.p99`, `.p999`, `.max` | gauge | `Unit::Seconds` | `stage` |
| `feed.decode_latency.samples` | gauge | `Unit::Count` | `stage` |
| `feed.decode_latency.bucket` | counter | `Unit::Count` | `stage`, and `le` = each bound as Rust prints the `f64` (`0.005`, `1`, `2.5`), then `+Inf` |
| `feed.decode_latency.count` | counter | `Unit::Count` | `stage` |
| `feed.decode_latency.sum` | counter | `Unit::Nanoseconds` | `stage` |

Each tick adds a stage's drained message count to `feed.msgs` and sets its five gauges: the
latency quantiles and maximum in seconds, and `.samples`, the number of samples in the window. A
window with no samples sets that stage's `.samples` to 0 and leaves its latency gauges at their
last value, so an idle period never reads as 0 s.

The `.bucket`, `.count`, and `.sum` counters exist only with bucket bounds. Each tick adds the
stage's window to them in the Prometheus histogram layout. `DEFAULT_BUCKETS_SECONDS` holds the
Prometheus client default bounds, `0.005` to `10`, the same ones the `observability` crate's
Prometheus recorder uses by default. A sample counts toward the first bound at or above the
highest value its histogram bucket holds. The counts are as precise as the histogram, about 1%.
A window with no samples leaves every counter as it was.

Call `spawn_flusher` after the recorder install. It describes the metric names when called, and
the task builds a stage's handles on the first tick that sees the stage. Set `interval` to the
scrape or export interval: each scrape then reads one whole window, and no window falls between
two scrapes.

`spawn_flusher` returns `FlusherError::NoRuntime` outside a tokio runtime, `ZeroInterval` for a
zero interval, `InvalidBounds` for a bound that is not finite, not above 0, or not above the
bound before it, and `AlreadyRunning` while a `Flusher` from an earlier call is alive. It panics
when the runtime was built without its time driver.

The quantile gauges describe one stage in one process: averaging p99 across processes is wrong
math. The bucket counters add up across instances, so a fleet-wide p99 per stage comes from them,
for example `histogram_quantile(0.99, sum by (stage, le) (rate(feed_decode_latency_bucket[5m])))`
once the Prometheus recorder has turned the dots into underscores.

`flush-tokio` is the only feature and the only thing that pulls in `tokio`, and it enables only
tokio's `rt` and `time` features.

### Upgrading from 0.4

Declare a `static` `Stage` for each part of the hot path you measured, and pass it to each call:

| 0.4 | Now |
| --- | --- |
| `record_latency_ns(ns)` | `record_latency_ns(&STAGE, ns)` |
| `count_msg()` | `count_msg(&STAGE)` |
| `take_count()` | `take_count(&STAGE)`, this thread's count for that stage |
| `LatencyWindow` and `drain_into(&mut window) -> u64` | `StageWindows` and `drain_into(&mut windows)`, with one `StageWindow` per stage; each stage's count is `StageWindow::msgs` |
| `spawn_flusher(latency_name, msgs_name, interval, bucket_bounds)` | the same call; every series gains the `stage` label, so dashboards and alerts on these series must filter or group by `stage` |

From 0.3, `spawn_flusher` also takes the fourth argument, `bucket_bounds`. Pass `&[]` to leave
out the bucket counters, or `&DEFAULT_BUCKETS_SECONDS` to add them.

## Performance

`cargo bench -p observability-core --bench hot_path --features flush-tokio` times each hot-path
call and prints batch means in ns per call (1,000 calls per batch, or 1 for the drain and merge
rows). The numbers below come from an Apple M4 Pro on macOS 27.2.1 with rustc 1.100.1 in the
bench profile. Base is `observability-core` 0.4.1, the API without stages; stages is this
release, where the rows without a stage count record into one stage. Base and stages ran in turn
on the same machine, and each cell shows run 1 / run 2.

| Row                             | Base p50          | Base p99          | Stages p50        | Stages p99        |
| ------------------------------- | ----------------- | ----------------- | ----------------- | ----------------- |
| drain, 1 live slot              | 1,167 / 1,083     | 3,251 / 2,000     | 1,375 / 1,083     | 3,875 / 2,085     |
| drain, 8 live slots             | 13,255 / 13,711   | 20,303 / 19,503   | 13,839 / 13,839   | 21,471 / 22,015   |
| drain, 64 live slots            | 90,815 / 91,263   | 135,551 / 135,039 | 92,095 / 90,431   | 138,367 / 130,623 |
| drain, 1 slot x 8 stages        | n/a               | n/a               | 11,631 / 11,751   | 13,335 / 13,591   |
| drain, 8 slots x 8 stages       | n/a               | n/a               | 89,343 / 89,535   | 133,759 / 130,623 |
| drain, 64 slots x 8 stages      | n/a               | n/a               | 703,999 / 705,023 | 932,351 / 947,199 |
| `metrics_enabled`               | 0.25 / 0.25       | 0.29 / 0.38       | 0.25 / 0.25       | 0.29 / 0.33       |
| `record_latency_ns`             | 2.12 / 2.12       | 2.54 / 2.62       | 1.92 / 2.00       | 2.33 / 2.42       |
| `count_msg`                     | 0.88 / 0.96       | 1.17 / 1.25       | 0.71 / 0.71       | 0.92 / 0.88       |
| `should_sample`                 | 0.75 / 0.75       | 0.92 / 0.92       | 0.75 / 0.75       | 0.96 / 0.88       |
| `merge_local`, idle             | under 42 (1 tick) | 42 / 42           | under 42 (1 tick) | 42 / 42           |
| `merge_local`, 1 pending        | 1,167 / 1,250     | 1,625 / 1,542     | 1,250 / 1,292     | 1,667 / 1,666     |
| `record_latency_ns`, 8 stages   | n/a               | n/a               | 1.96 / 2.00       | 2.46 / 2.46       |
| `count_msg`, 8 stages           | n/a               | n/a               | 0.75 / 0.75       | 0.92 / 0.96       |
| `merge_local`, 8 pending        | n/a               | n/a               | 10,087 / 10,215   | 12,583 / 12,215   |

The 8-stage rows use eight stages. `record_latency_ns` and `count_msg` move to the next stage on
each call. `merge_local, 8 pending` hands off one sample in each stage. The 1-stage rows run
before the 8-stage rows, while the main thread has used only one stage. Each drain row refills
every live slot with one sample per stage before the timed drain. A drain then reads one
histogram per slot and stage: 512 for the 64-slot, 8-stage row, at about 1.4 us each, the same
as the 64-slot, 1-stage row. `record_latency_ns` records `1_000 + (i & 1023)`, so about 8 consecutive
samples increment the same histogram count.

On the repository's pinned rustc 1.88.0, the same runs give `record_latency_ns` 4.46 / 4.96 ns
at base and 4.25 / 4.25 ns with stages, and `count_msg` 1.12 / 1.25 ns at base and 2.25 / 2.25
ns with stages. Rust 1.88.0 takes about 2.3 ns longer to reach a thread-local that has a
destructor. At base only `record_latency_ns` reached that thread-local. With stages, `count_msg`
reaches it too, because a stage's count is kept in the same thread-local as its samples.

The churn case runs 40 rounds of 50 short-lived threads that each record one sample and merge,
with one drain per round. Resident memory grew by 128 and 128 KiB at base and by 96 and 64 KiB
with stages, and the last drain took 59 and 61 us at base and 62 and 62 us with stages.

## Field keys

`field::*` exposes OTel-standard dotted attribute keys (`http.request.method`, `url.full`,
`rpc.service`, `error.type`, and so on) for structured log, span, and metric fields. The
exception keys `exception.type`, `exception.message`, and `exception.stacktrace` name the
attributes of an exception event. No project-invented `myapp.*` prefixes.

## License

MIT OR Apache-2.0.
