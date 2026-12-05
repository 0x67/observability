//! Optional tokio flusher: publishes one latency window per interval through the `metrics` API.

use std::{
    error::Error,
    fmt,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use hdrhistogram::Histogram;
use metrics::{Counter, Gauge, Unit};
use tokio::{runtime::Handle, task::JoinHandle, time::MissedTickBehavior};

use crate::handoff::{LatencyWindow, drain_into};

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

/// Start a task that drains every slot once per `interval` and publishes the window.
///
/// Each tick adds the drained message count to the `msgs_name` counter and sets five gauges:
/// `{latency_name}.p50`, `.p99`, `.p999`, and `.max` in seconds, and `.samples`, the window's
/// sample count. An empty window sets `.samples` to 0 and leaves the other four unchanged.
/// Set `interval` to the scrape or export interval, so each scrape sees one whole window.
///
/// With `bucket_bounds` in seconds, such as [`DEFAULT_BUCKETS_SECONDS`](crate::DEFAULT_BUCKETS_SECONDS),
/// each tick also adds the window to cumulative counters in the Prometheus histogram layout:
/// `{latency_name}.bucket` labelled `le` with each bound and then `+Inf`, `{latency_name}.count`,
/// and `{latency_name}.sum` in nanoseconds. Unlike the quantile gauges, these add up across
/// instances. A sample counts toward the first bound at or above the highest value its
/// histogram bucket holds. With `&[]` the flusher publishes only the series above.
///
/// Call it after the global `metrics` recorder is installed (for example after
/// `observability::init`): the metric handles are built once, here, and handles built before
/// the install are no-ops. Worker threads must call `merge_local` on their own tick, since a
/// drain only sees data already handed off.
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

    let gauges = WindowGauges::register(latency_name);
    let mut buckets = (!bounds_ns.is_empty())
        .then(|| WindowBuckets::register(latency_name, bounds_ns, bucket_bounds));
    let msgs = metrics::counter!(msgs_name);
    let task = runtime.spawn(async move {
        let mut window = LatencyWindow::default();
        // the first tick completes at once; skip it so every window spans a whole interval
        tick.tick().await;
        loop {
            tick.tick().await;
            msgs.increment(drain_into(&mut window));
            gauges.publish(window.histogram());
            if let Some(buckets) = &mut buckets {
                buckets.publish(window.histogram());
            }
        }
    });

    Ok(Flusher { task })
}

/// Gauge handles for one latency window, built once so a tick formats no names.
struct WindowGauges {
    p50: Gauge,
    p99: Gauge,
    p999: Gauge,
    max: Gauge,
    samples: Gauge,
}

impl WindowGauges {
    fn register(name: &'static str) -> Self {
        let gauge = |suffix: &str, unit: Unit, description: &'static str| {
            let key = format!("{name}.{suffix}");
            metrics::describe_gauge!(key.clone(), unit, description);
            metrics::gauge!(key)
        };
        Self {
            p50: gauge(
                "p50",
                Unit::Seconds,
                "median latency in the last flusher window",
            ),
            p99: gauge(
                "p99",
                Unit::Seconds,
                "99th percentile latency in the last flusher window",
            ),
            p999: gauge(
                "p999",
                Unit::Seconds,
                "99.9th percentile latency in the last flusher window",
            ),
            max: gauge(
                "max",
                Unit::Seconds,
                "highest latency in the last flusher window",
            ),
            samples: gauge(
                "samples",
                Unit::Count,
                "latency samples in the last flusher window",
            ),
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

/// Cumulative counters for one latency histogram in the Prometheus bucket layout, built once
/// so a tick neither formats names nor allocates.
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
    fn register(name: &'static str, bounds_ns: Box<[u64]>, bounds: &[f64]) -> Self {
        let bucket = format!("{name}.bucket");
        metrics::describe_counter!(
            bucket.clone(),
            Unit::Count,
            "latency samples at or below the `le` bound, across flusher windows"
        );
        let buckets = bounds
            .iter()
            .map(f64::to_string)
            .chain(std::iter::once("+Inf".to_owned()))
            .map(|le| metrics::counter!(bucket.clone(), "le" => le))
            .collect();
        let counter = |suffix: &str, unit: Unit, description: &'static str| {
            let key = format!("{name}.{suffix}");
            metrics::describe_counter!(key.clone(), unit, description);
            metrics::counter!(key)
        };
        Self {
            scratch: vec![0; bounds_ns.len() + 1].into_boxed_slice(),
            bounds_ns,
            buckets,
            count: counter(
                "count",
                Unit::Count,
                "latency samples across flusher windows",
            ),
            sum_ns: counter(
                "sum",
                Unit::Nanoseconds,
                "sum of latency samples across flusher windows",
            ),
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
