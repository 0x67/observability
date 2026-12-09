//! Optional tokio flusher: publishes each stage's latency window and message count once per
//! interval through the `metrics` API.

use std::{
    error::Error,
    fmt,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use hdrhistogram::Histogram;
use metrics::{Counter, Gauge, Unit};
use tokio::{runtime::Handle, task::JoinHandle, time::MissedTickBehavior};

use crate::handoff::{StageWindows, drain_into};

/// Set while a [`Flusher`] is alive, so two loops never split one stream of drains.
static FLUSHER_RUNNING: AtomicBool = AtomicBool::new(false);

/// Why [`spawn_flusher`] did not start a flusher.
#[derive(Debug, PartialEq, Eq)]
pub enum FlusherError {
    /// The calling thread has no current tokio runtime.
    NoRuntime,
    /// `interval` is zero, which a tokio interval rejects.
    ZeroInterval,
    /// A [`Flusher`] from an earlier call is still alive.
    AlreadyRunning,
    /// A bucket bound is not finite, not above 0, or not above the one before it.
    InvalidBounds,
}

impl fmt::Display for FlusherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoRuntime => "spawn_flusher needs a current tokio runtime",
            Self::ZeroInterval => "spawn_flusher needs a non-zero interval",
            Self::AlreadyRunning => "a flusher is already running",
            Self::InvalidBounds => {
                "spawn_flusher needs finite bucket bounds above 0, each above the one before"
            }
        })
    }
}

impl Error for FlusherError {}

/// Running flusher task. Dropping it aborts the task and lets a later [`spawn_flusher`] start.
#[must_use = "dropping the Flusher stops the flusher task"]
pub struct Flusher {
    task: JoinHandle<()>,
}

impl Drop for Flusher {
    fn drop(&mut self) {
        self.task.abort();
        FLUSHER_RUNNING.store(false, Ordering::Release);
    }
}

/// Start a task that drains every slot once per `interval` and publishes each stage's window.
///
/// Each tick publishes every stage that any thread has used, labelled `stage` with
/// [`Stage::name`](crate::Stage::name). It adds the stage's drained message count to the
/// `msgs_name` counter and sets five gauges: `{latency_name}.p50`, `.p99`, `.p999`, and `.max` in
/// seconds, and `.samples`, the window's sample count. An empty window sets `.samples` to 0 and
/// leaves the other four unchanged. Set `interval` to the scrape or export interval, so each
/// scrape sees one whole window.
///
/// With `bucket_bounds` in seconds, such as [`DEFAULT_BUCKETS_SECONDS`](crate::DEFAULT_BUCKETS_SECONDS),
/// each tick also adds the window to cumulative counters in the Prometheus histogram layout:
/// `{latency_name}.bucket` labelled `le` with each bound and then `+Inf`, `{latency_name}.count`,
/// and `{latency_name}.sum` in nanoseconds. Unlike the quantile gauges, these add up across
/// instances. A sample counts toward the first bound at or above the highest value its
/// histogram bucket holds. With `&[]` the flusher publishes only the series above.
///
/// Call it after the global `metrics` recorder is installed (for example after
/// `observability::init`): the metric names are described here, and the task builds a stage's
/// handles on the first tick that sees the stage. Worker threads must call `merge_local` on their
/// own tick, since a drain only sees data already handed off.
///
/// # Errors
///
/// [`FlusherError::NoRuntime`] when the calling thread has no current tokio runtime,
/// [`FlusherError::ZeroInterval`] when `interval` is zero, [`FlusherError::InvalidBounds`]
/// when a bound is not finite, not above 0, or not above the bound before it, and
/// [`FlusherError::AlreadyRunning`] while a [`Flusher`] from an earlier call is alive.
///
/// # Panics
///
/// When the current runtime was built without its time driver (`enable_time`).
pub fn spawn_flusher(
    latency_name: &'static str,
    msgs_name: &'static str,
    interval: Duration,
    bucket_bounds: &[f64],
) -> Result<Flusher, FlusherError> {
    let runtime = Handle::try_current().map_err(|_| FlusherError::NoRuntime)?;
    if interval.is_zero() {
        return Err(FlusherError::ZeroInterval);
    }
    let bounds_ns = bounds_ns(bucket_bounds)?;
    // built here, not in the task, so a runtime without timers fails at the call site
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    if FLUSHER_RUNNING.swap(true, Ordering::AcqRel) {
        return Err(FlusherError::AlreadyRunning);
    }

    let mut series = Series::describe(latency_name, msgs_name, bounds_ns, bucket_bounds);
    let task = runtime.spawn(async move {
        let mut windows = StageWindows::default();
        // the first tick completes at once; skip it so every window spans a whole interval
        tick.tick().await;
        loop {
            tick.tick().await;
            drain_into(&mut windows);
            series.publish(&windows);
        }
    });

    Ok(Flusher { task })
}

/// The flusher's series for every stage it has seen.
struct Series {
    latency_name: &'static str,
    msgs_name: &'static str,
    // None without bucket bounds
    bounds: Option<Bounds>,
    // index = stage id
    stages: Vec<StageSeries>,
}

impl Series {
    /// Describes every metric name once, before any stage has handles.
    fn describe(
        latency_name: &'static str,
        msgs_name: &'static str,
        bounds_ns: Box<[u64]>,
        bounds: &[f64],
    ) -> Self {
        WindowGauges::describe(latency_name);
        let bounds = (!bounds_ns.is_empty()).then(|| {
            WindowBuckets::describe(latency_name);
            let le = bounds
                .iter()
                .map(f64::to_string)
                .chain(std::iter::once("+Inf".to_owned()))
                .collect();
            Bounds { ns: bounds_ns, le }
        });
        Self {
            latency_name,
            msgs_name,
            bounds,
            stages: Vec::new(),
        }
    }

    fn publish(&mut self, windows: &StageWindows) {
        // a window lists every stage in id order, so a new stage is always past the known ones
        for window in windows.iter().skip(self.stages.len()) {
            let stage = window.stage();
            self.stages.push(StageSeries {
                msgs: metrics::counter!(self.msgs_name, "stage" => stage),
                gauges: WindowGauges::register(self.latency_name, stage),
                buckets: self.bounds.as_ref().map(|bounds| {
                    WindowBuckets::register(self.latency_name, stage, bounds.ns.clone(), &bounds.le)
                }),
            });
        }

        for (series, window) in self.stages.iter_mut().zip(windows.iter()) {
            series.msgs.increment(window.msgs());
            series.gauges.publish(window.histogram());
            if let Some(buckets) = &mut series.buckets {
                buckets.publish(window.histogram());
            }
        }
    }
}

/// Bucket bounds in nanoseconds and their `le` label values, formatted once at spawn.
struct Bounds {
    ns: Box<[u64]>,
    // each bound, then `+Inf`
    le: Box<[String]>,
}

/// One stage's handles, built once so a tick formats no names.
struct StageSeries {
    msgs: Counter,
    gauges: WindowGauges,
    buckets: Option<WindowBuckets>,
}

/// Suffix, unit, and description of each window gauge, in `WindowGauges` field order.
const GAUGES: [(&str, Unit, &str); 5] = [
    (
        "p50",
        Unit::Seconds,
        "median latency in the last flusher window",
    ),
    (
        "p99",
        Unit::Seconds,
        "99th percentile latency in the last flusher window",
    ),
    (
        "p999",
        Unit::Seconds,
        "99.9th percentile latency in the last flusher window",
    ),
    (
        "max",
        Unit::Seconds,
        "highest latency in the last flusher window",
    ),
    (
        "samples",
        Unit::Count,
        "latency samples in the last flusher window",
    ),
];

/// Gauge handles for one stage's latency window.
struct WindowGauges {
    p50: Gauge,
    p99: Gauge,
    p999: Gauge,
    max: Gauge,
    samples: Gauge,
}

impl WindowGauges {
    fn describe(name: &'static str) {
        for (suffix, unit, description) in GAUGES {
            metrics::describe_gauge!(format!("{name}.{suffix}"), unit, description);
        }
    }

    fn register(name: &'static str, stage: &'static str) -> Self {
        let [p50, p99, p999, max, samples] = GAUGES
            .map(|(suffix, _, _)| metrics::gauge!(format!("{name}.{suffix}"), "stage" => stage));
        Self {
            p50,
            p99,
            p999,
            max,
            samples,
        }
    }

    fn publish(&self, window: &Histogram<u64>) {
        self.samples.set(window.len() as f64);
        // an idle window must not read as 0 s latency
        if window.is_empty() {
            return;
        }

        self.p50.set(ns_to_secs(window.value_at_quantile(0.50)));
        self.p99.set(ns_to_secs(window.value_at_quantile(0.99)));
        self.p999.set(ns_to_secs(window.value_at_quantile(0.999)));
        self.max.set(ns_to_secs(window.max()));
    }
}

/// Cumulative counters for one stage's latency histogram in the Prometheus bucket layout, built
/// once so a tick neither formats names nor allocates.
struct WindowBuckets {
    bounds_ns: Box<[u64]>,
    // one per bound, then `le="+Inf"`
    buckets: Box<[Counter]>,
    count: Counter,
    sum_ns: Counter,
    // per-bucket sample counts of one window, reused
    scratch: Box<[u64]>,
}

impl WindowBuckets {
    fn describe(name: &'static str) {
        metrics::describe_counter!(
            format!("{name}.bucket"),
            Unit::Count,
            "latency samples at or below the `le` bound, across flusher windows"
        );
        metrics::describe_counter!(
            format!("{name}.count"),
            Unit::Count,
            "latency samples across flusher windows"
        );
        metrics::describe_counter!(
            format!("{name}.sum"),
            Unit::Nanoseconds,
            "sum of latency samples across flusher windows"
        );
    }

    fn register(
        name: &'static str,
        stage: &'static str,
        bounds_ns: Box<[u64]>,
        le: &[String],
    ) -> Self {
        let bucket = format!("{name}.bucket");
        let buckets = le
            .iter()
            .map(|le| metrics::counter!(bucket.clone(), "stage" => stage, "le" => le.clone()))
            .collect();
        Self {
            scratch: vec![0; bounds_ns.len() + 1].into_boxed_slice(),
            bounds_ns,
            buckets,
            count: metrics::counter!(format!("{name}.count"), "stage" => stage),
            sum_ns: metrics::counter!(format!("{name}.sum"), "stage" => stage),
        }
    }

    fn publish(&mut self, window: &Histogram<u64>) {
        if window.is_empty() {
            return;
        }

        self.scratch.fill(0);
        let mut sum_ns = 0_u64;
        for value in window.iter_recorded() {
            // the highest value the histogram bucket holds, so no sample counts as faster
            let highest = value.value_iterated_to();
            let count = value.count_at_value();
            self.scratch[self.bounds_ns.partition_point(|&bound| bound < highest)] += count;
            sum_ns = sum_ns.saturating_add(window.median_equivalent(highest).saturating_mul(count));
        }

        let mut at_or_below = 0;
        for (bucket, &count) in self.buckets.iter().zip(self.scratch.iter()) {
            at_or_below += count;
            bucket.increment(at_or_below);
        }
        self.count.increment(window.len());
        self.sum_ns.increment(sum_ns);
    }
}

/// Bounds in nanoseconds, or `InvalidBounds` for a bound that is not finite, not above 0, or
/// not above the one before it.
fn bounds_ns(bounds: &[f64]) -> Result<Box<[u64]>, FlusherError> {
    let mut previous = 0.0;
    bounds
        .iter()
        .map(|&bound| {
            // also false for NaN
            if !(bound.is_finite() && bound > previous) {
                return Err(FlusherError::InvalidBounds);
            }
            previous = bound;
            Ok((bound * 1e9).round() as u64)
        })
        .collect()
}

fn ns_to_secs(ns: u64) -> f64 {
    ns as f64 / 1e9
}

#[cfg(test)]
mod tests;
