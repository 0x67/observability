use std::{collections::HashMap, sync::MutexGuard, thread, time::Duration};

use metrics::Unit;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::runtime::Runtime;

use super::*;
use crate::{
    DEFAULT_BUCKETS_SECONDS, Stage,
    gate::set_metrics_enabled,
    handoff::{count_msg, merge_local, record_latency_ns},
};

const WINDOW: Duration = Duration::from_secs(10);

/// Locks shared test state, turns the gate on, and drains what earlier tests left in the slots.
///
/// Stage ids live for the whole process, so each test uses stage names no other test uses.
fn setup() -> MutexGuard<'static, ()> {
    let state = crate::test_state();
    set_metrics_enabled(true);
    drain_into(&mut StageWindows::default());
    state
}

/// A current-thread runtime with paused time: an idle runtime jumps to its next timer.
fn paused_runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("current-thread runtime builds")
}

/// Starts a flusher on `rt` that publishes into `recorder` once per `WINDOW`.
fn start(rt: &Runtime, recorder: &DebuggingRecorder, bounds: &[f64]) -> Flusher {
    metrics::with_local_recorder(recorder, || {
        let _context = rt.enter();
        spawn_flusher("lat", "msgs", WINDOW, bounds)
    })
    .expect("flusher starts inside a runtime")
}

/// Runs `duration` of paused time with `recorder` set, so the ticks build their handles on it.
fn advance(rt: &Runtime, recorder: &DebuggingRecorder, duration: Duration) {
    // a current-thread runtime runs the flusher task on this thread, inside block_on
    metrics::with_local_recorder(recorder, || {
        rt.block_on(async { tokio::time::sleep(duration).await });
    });
}

/// Runs paused time just past the next window, so the flusher's tick runs first.
fn next_window(rt: &Runtime, recorder: &DebuggingRecorder) {
    advance(rt, recorder, WINDOW + Duration::from_millis(1));
}

/// Runs `work` on a thread that exits before this returns.
fn on_worker(work: fn()) {
    thread::spawn(work).join().expect("worker thread panicked");
}

type Snapshot = HashMap<String, (Option<Unit>, DebugValue)>;

/// Reads every metric once, keyed `name` or `name{label=value,...}`; the debugging recorder
/// resets each value it reports.
fn snapshot(snapshotter: &Snapshotter) -> Snapshot {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, unit, _, value)| {
            let key = key.key();
            let labels: Vec<String> = key
                .labels()
                .map(|label| format!("{}={}", label.key(), label.value()))
                .collect();
            let name = if labels.is_empty() {
                key.name().to_owned()
            } else {
                format!("{}{{{}}}", key.name(), labels.join(","))
            };
            (name, (unit, value))
        })
        .collect()
}

/// The snapshot key of `name` for `stage`.
fn series(name: &str, stage: &Stage) -> String {
    format!("{name}{{stage={}}}", stage.name())
}

fn gauge(snapshot: &Snapshot, name: &str, stage: &Stage) -> f64 {
    let key = series(name, stage);
    match snapshot.get(&key) {
        Some((_, DebugValue::Gauge(value))) => value.0,
        other => panic!("{key}: expected a gauge, got {other:?}"),
    }
}

fn counter_at(snapshot: &Snapshot, key: &str) -> u64 {
    match snapshot.get(key) {
        Some((_, DebugValue::Counter(value))) => *value,
        other => panic!("{key}: expected a counter, got {other:?}"),
    }
}

fn counter(snapshot: &Snapshot, name: &str, stage: &Stage) -> u64 {
    counter_at(snapshot, &series(name, stage))
}

fn unit(snapshot: &Snapshot, name: &str, stage: &Stage) -> Option<Unit> {
    snapshot
        .get(&series(name, stage))
        .and_then(|(unit, _)| *unit)
}

fn assert_within_1pct(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= expected * 0.01,
        "{actual} is not within 1% of {expected}"
    );
}

static QUANTILES: Stage = Stage::new("flush-quantiles");

/// 100 samples of 1 ms, one of 50 ms, and 7 messages, merged on a thread that exits.
fn first_window_work() {
    for _ in 0..100 {
        record_latency_ns(&QUANTILES, 1_000_000);
    }
    record_latency_ns(&QUANTILES, 50_000_000);
    for _ in 0..7 {
        count_msg(&QUANTILES);
    }
    merge_local();
}

/// Each window publishes quantiles and max in seconds through handles built on the first tick.
// @lat: [[tests#Tokio flusher#Publishes window quantiles in seconds]]
#[test]
fn publishes_window_quantiles_in_seconds() {
    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = start(&rt, &recorder, &[]);

    on_worker(first_window_work);
    next_window(&rt, &recorder);
    let first = snapshot(&snapshotter);
    assert_within_1pct(gauge(&first, "lat.p50", &QUANTILES), 0.001);
    assert_within_1pct(gauge(&first, "lat.max", &QUANTILES), 0.05);
    assert_eq!(gauge(&first, "lat.samples", &QUANTILES), 101.0);
    assert_eq!(counter(&first, "msgs", &QUANTILES), 7);
    assert_eq!(unit(&first, "lat.p99", &QUANTILES), Some(Unit::Seconds));
    assert_eq!(unit(&first, "lat.samples", &QUANTILES), Some(Unit::Count));

    on_worker(|| {
        for _ in 0..10 {
            record_latency_ns(&QUANTILES, 2_000_000);
        }
        merge_local();
    });
    next_window(&rt, &recorder);
    let second = snapshot(&snapshotter);
    assert_within_1pct(gauge(&second, "lat.p50", &QUANTILES), 0.002);
    assert_eq!(gauge(&second, "lat.samples", &QUANTILES), 10.0);
}

/// A window with no samples sets the sample count to 0 and leaves the quantiles alone.
// @lat: [[tests#Tokio flusher#Empty window keeps last quantiles]]
#[test]
fn empty_window_keeps_last_quantiles() {
    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = start(&rt, &recorder, &[]);

    on_worker(first_window_work);
    next_window(&rt, &recorder);
    // no snapshot here: reading would reset the gauges this test checks
    next_window(&rt, &recorder);

    let after_idle = snapshot(&snapshotter);
    assert_eq!(gauge(&after_idle, "lat.samples", &QUANTILES), 0.0);
    assert_within_1pct(gauge(&after_idle, "lat.p50", &QUANTILES), 0.001);
}

/// Two stages publish their own series, told apart by the `stage` label.
// @lat: [[tests#Tokio flusher#Two stages publish separate series]]
#[test]
fn two_stages_publish_separate_series() {
    static FAST: Stage = Stage::new("flush-two-fast");
    static SLOW: Stage = Stage::new("flush-two-slow");

    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = start(&rt, &recorder, &[]);

    on_worker(|| {
        for _ in 0..4 {
            record_latency_ns(&FAST, 1_000_000);
            count_msg(&FAST);
        }
        record_latency_ns(&SLOW, 20_000_000);
        count_msg(&SLOW);
        merge_local();
    });
    next_window(&rt, &recorder);

    let published = snapshot(&snapshotter);
    assert_within_1pct(gauge(&published, "lat.p50", &FAST), 0.001);
    assert_within_1pct(gauge(&published, "lat.p50", &SLOW), 0.02);
    assert_eq!(gauge(&published, "lat.samples", &FAST), 4.0);
    assert_eq!(gauge(&published, "lat.samples", &SLOW), 1.0);
    assert_eq!(counter(&published, "msgs", &FAST), 4);
    assert_eq!(counter(&published, "msgs", &SLOW), 1);
}

/// An idle stage sets its own sample count to 0 and keeps its quantiles while another stage
/// publishes new values.
// @lat: [[tests#Tokio flusher#Idle stage keeps its quantiles beside a busy stage]]
#[test]
fn idle_stage_keeps_its_quantiles_beside_a_busy_stage() {
    static IDLE: Stage = Stage::new("flush-idle");
    static BUSY: Stage = Stage::new("flush-busy");

    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = start(&rt, &recorder, &[]);

    on_worker(|| {
        record_latency_ns(&IDLE, 1_000_000);
        record_latency_ns(&BUSY, 1_000_000);
        merge_local();
    });
    next_window(&rt, &recorder);
    on_worker(|| {
        record_latency_ns(&BUSY, 5_000_000);
        merge_local();
    });
    // no snapshot between the windows: reading would reset the gauges this test checks
    next_window(&rt, &recorder);

    let second = snapshot(&snapshotter);
    assert_eq!(gauge(&second, "lat.samples", &IDLE), 0.0);
    assert_within_1pct(gauge(&second, "lat.p50", &IDLE), 0.001);
    assert_eq!(gauge(&second, "lat.samples", &BUSY), 1.0);
    assert_within_1pct(gauge(&second, "lat.p50", &BUSY), 0.005);
}

/// A stage first used after the flusher has already published other stages gets its series on
/// the next tick.
// @lat: [[tests#Tokio flusher#New stage gets series on its first tick]]
#[test]
fn new_stage_gets_series_on_its_first_tick() {
    static EARLY: Stage = Stage::new("flush-early");
    static LATE: Stage = Stage::new("flush-late");

    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = start(&rt, &recorder, &[]);

    on_worker(|| {
        count_msg(&EARLY);
        merge_local();
    });
    next_window(&rt, &recorder);
    let first = snapshot(&snapshotter);
    assert!(!first.contains_key(&series("msgs", &LATE)));

    on_worker(|| {
        record_latency_ns(&LATE, 3_000_000);
        count_msg(&LATE);
        merge_local();
    });
    next_window(&rt, &recorder);
    let second = snapshot(&snapshotter);
    assert_eq!(counter(&second, "msgs", &LATE), 1);
    assert_within_1pct(gauge(&second, "lat.p50", &LATE), 0.003);
}

/// Without a runtime the call fails and leaves no running flag behind.
// @lat: [[tests#Tokio flusher#Spawn outside a runtime returns NoRuntime]]
#[test]
fn spawn_outside_runtime_returns_no_runtime() {
    let _state = setup();
    assert_eq!(
        spawn_flusher("lat", "msgs", WINDOW, &[]).err(),
        Some(FlusherError::NoRuntime)
    );

    let rt = paused_runtime();
    let _context = rt.enter();
    assert!(
        spawn_flusher("lat", "msgs", WINDOW, &[]).is_ok(),
        "the failed call must not leave the running flag set"
    );
}

/// A second flusher is refused while the first one's handle is alive.
// @lat: [[tests#Tokio flusher#Second spawn while running is refused]]
#[test]
fn second_spawn_while_running_is_refused() {
    let _state = setup();
    let rt = paused_runtime();
    let _context = rt.enter();
    let _first = spawn_flusher("lat", "msgs", WINDOW, &[]).expect("first flusher starts");
    assert_eq!(
        spawn_flusher("lat", "msgs", WINDOW, &[]).err(),
        Some(FlusherError::AlreadyRunning)
    );
}

/// Dropping the handle stops publishing and frees the flag for a new flusher.
// @lat: [[tests#Tokio flusher#Dropping the handle allows a respawn]]
#[test]
fn dropping_handle_allows_respawn() {
    static DROPPED: Stage = Stage::new("flush-dropped");

    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    drop(start(&rt, &recorder, &[]));

    on_worker(|| {
        record_latency_ns(&DROPPED, 1_000);
        count_msg(&DROPPED);
        merge_local();
    });
    advance(&rt, &recorder, 3 * WINDOW);
    assert!(
        !snapshot(&snapshotter).contains_key(&series("msgs", &DROPPED)),
        "an aborted flusher must not drain"
    );

    let _context = rt.enter();
    assert!(spawn_flusher("lat", "msgs", WINDOW, &[]).is_ok());
}

/// A zero interval is refused instead of panicking inside tokio.
// @lat: [[tests#Tokio flusher#Zero interval is refused]]
#[test]
fn zero_interval_is_refused() {
    let _state = setup();
    let rt = paused_runtime();
    let _context = rt.enter();
    assert_eq!(
        spawn_flusher("lat", "msgs", Duration::ZERO, &[]).err(),
        Some(FlusherError::ZeroInterval)
    );
}

static BUCKETED: Stage = Stage::new("flush-bucketed");

/// 100 samples of 1 ms, 10 of 20 ms, and one of 3 s, merged on a thread that exits.
fn bucket_window_work() {
    for _ in 0..100 {
        record_latency_ns(&BUCKETED, 1_000_000);
    }
    for _ in 0..10 {
        record_latency_ns(&BUCKETED, 20_000_000);
    }
    record_latency_ns(&BUCKETED, 3_000_000_000);
    merge_local();
}

/// The cumulative `le` counts that `bucket_window_work` gives with the default bounds, in the
/// label text the Prometheus recorder renders in `prometheus_text.txt`.
const BUCKET_WINDOW: [(&str, u64); 12] = [
    ("0.005", 100),
    ("0.01", 100),
    ("0.025", 110),
    ("0.05", 110),
    ("0.1", 110),
    ("0.25", 110),
    ("0.5", 110),
    ("1", 110),
    ("2.5", 110),
    ("5", 111),
    ("10", 111),
    ("+Inf", 111),
];

/// The `lat.bucket` counter for `BUCKETED` at `le`, keyed with both labels.
fn bucket(snapshot: &Snapshot, le: &str) -> u64 {
    counter_at(
        snapshot,
        &format!("lat.bucket{{stage={},le={le}}}", BUCKETED.name()),
    )
}

/// Starts a flusher with the default bounds and publishes one `bucket_window_work` window.
fn first_bucket_window(rt: &Runtime, recorder: &DebuggingRecorder) -> Flusher {
    let flusher = start(rt, recorder, &DEFAULT_BUCKETS_SECONDS);
    on_worker(bucket_window_work);
    next_window(rt, recorder);
    flusher
}

/// One window fills the cumulative `le` counters, the count, and the sum in nanoseconds, each
/// labelled with the stage.
// @lat: [[tests#Tokio flusher#Bucket counters count window samples]]
#[test]
fn bucket_counters_count_window_samples() {
    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = first_bucket_window(&rt, &recorder);

    let published = snapshot(&snapshotter);
    for (le, count) in BUCKET_WINDOW {
        assert_eq!(bucket(&published, le), count, "le={le}");
    }
    let prefix = format!("lat.bucket{{stage={},", BUCKETED.name());
    let buckets = published
        .keys()
        .filter(|name| name.starts_with(&prefix))
        .count();
    assert_eq!(buckets, BUCKET_WINDOW.len());
    assert_eq!(counter(&published, "lat.count", &BUCKETED), 111);
    assert_within_1pct(counter(&published, "lat.sum", &BUCKETED) as f64, 3.3e9);
    assert_eq!(
        unit(&published, "lat.sum", &BUCKETED),
        Some(Unit::Nanoseconds)
    );
}

/// A second window adds to the counters instead of replacing them.
// @lat: [[tests#Tokio flusher#Bucket counters add across windows]]
#[test]
fn bucket_counters_add_across_windows() {
    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = first_bucket_window(&rt, &recorder);

    // no snapshot between the windows: reading resets the counters
    on_worker(|| {
        for _ in 0..5 {
            record_latency_ns(&BUCKETED, 1_000_000);
        }
        merge_local();
    });
    next_window(&rt, &recorder);

    let both = snapshot(&snapshotter);
    assert_eq!(bucket(&both, "0.005"), 105);
    assert_eq!(counter(&both, "lat.count", &BUCKETED), 116);
}

/// A window with no samples leaves every bucket counter, the count, and the sum as they were.
// @lat: [[tests#Tokio flusher#Empty window leaves bucket counters]]
#[test]
fn empty_window_leaves_bucket_counters() {
    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = first_bucket_window(&rt, &recorder);

    next_window(&rt, &recorder);

    let after_idle = snapshot(&snapshotter);
    for (le, count) in BUCKET_WINDOW {
        assert_eq!(bucket(&after_idle, le), count, "le={le}");
    }
    assert_eq!(counter(&after_idle, "lat.count", &BUCKETED), 111);
    assert_within_1pct(counter(&after_idle, "lat.sum", &BUCKETED) as f64, 3.3e9);
}

/// Bad bounds are refused before the running flag is taken.
// @lat: [[tests#Tokio flusher#Invalid bounds are refused]]
#[test]
fn invalid_bounds_are_refused() {
    let _state = setup();
    let rt = paused_runtime();
    let _context = rt.enter();
    let invalid: [&[f64]; 6] = [
        &[0.1, 0.1],
        &[0.2, 0.1],
        &[0.0],
        &[-1.0],
        &[f64::NAN],
        &[f64::INFINITY],
    ];
    for bounds in invalid {
        assert_eq!(
            spawn_flusher("lat", "msgs", WINDOW, bounds).err(),
            Some(FlusherError::InvalidBounds),
            "{bounds:?}"
        );
    }

    assert!(
        spawn_flusher("lat", "msgs", WINDOW, &[0.1, 0.2]).is_ok(),
        "a refused call must not leave the running flag set"
    );
}

/// With no bounds a stage gets the base series and nothing else.
// @lat: [[tests#Tokio flusher#No bounds registers base series only]]
#[test]
fn no_bounds_registers_base_series_only() {
    static BASE_ONLY: Stage = Stage::new("flush-base-only");

    let _state = setup();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let rt = paused_runtime();
    let _flusher = start(&rt, &recorder, &[]);

    on_worker(|| {
        record_latency_ns(&BASE_ONLY, 1_000);
        merge_local();
    });
    next_window(&rt, &recorder);

    let label = format!("stage={}", BASE_ONLY.name());
    let mut names: Vec<String> = snapshot(&snapshotter)
        .into_keys()
        .filter(|name| name.contains(&label))
        .collect();
    names.sort();
    let mut expected: Vec<String> = [
        "lat.max",
        "lat.p50",
        "lat.p99",
        "lat.p999",
        "lat.samples",
        "msgs",
    ]
    .into_iter()
    .map(|name| series(name, &BASE_ONLY))
    .collect();
    expected.sort();
    assert_eq!(names, expected);
}
