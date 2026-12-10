//! The stable tokio scheduler metrics of one app runtime, refreshed on a thread of their own.

use tokio::runtime::{Handle, RuntimeMetrics};

use super::refresh::RefreshThread;
use crate::error::MetricsError;

/// Keeps the series that [`observe_runtime`] started up to date until dropped.
#[must_use = "dropping the guard stops the runtime metrics"]
pub struct RuntimeMetricsGuard {
    _refresh: RefreshThread,
}

/// Publishes the stable tokio metrics of `runtime` now and every 15 s until the guard drops.
///
/// Sets the gauges `tokio.workers`, `tokio.alive_tasks`, and `tokio.global_queue_depth`. On
/// targets with 64-bit atomics it also sets the counters `tokio.worker.busy_duration` (in
/// nanoseconds) and `tokio.worker.park_count`, labelled `worker` with the worker index. Each
/// refresh records into the recorder installed at that moment, so the call can come before or
/// after [`init_metrics`](crate::init_metrics).
///
/// # Errors
///
/// [`MetricsError::Thread`] when the refresh thread can't be spawned.
pub fn observe_runtime(runtime: &Handle) -> Result<RuntimeMetricsGuard, MetricsError> {
    let metrics = runtime.metrics();
    RefreshThread::spawn("observability-runtime-metrics", move || record(&metrics))
        .map(|refresh| RuntimeMetricsGuard { _refresh: refresh })
        .map_err(MetricsError::Thread)
}

fn record(runtime: &RuntimeMetrics) {
    describe();
    let workers = runtime.num_workers();
    ::metrics::gauge!("tokio.workers").set(workers as f64);
    ::metrics::gauge!("tokio.alive_tasks").set(runtime.num_alive_tasks() as f64);
    ::metrics::gauge!("tokio.global_queue_depth").set(runtime.global_queue_depth() as f64);

    // tokio counts these per worker only where it has 64-bit atomics
    #[cfg(target_has_atomic = "64")]
    for worker in 0..workers {
        // a u64 of nanoseconds lasts 584 years
        let busy = u64::try_from(runtime.worker_total_busy_duration(worker).as_nanos())
            .unwrap_or(u64::MAX);
        ::metrics::counter!("tokio.worker.busy_duration", "worker" => worker.to_string())
            .absolute(busy);
        ::metrics::counter!("tokio.worker.park_count", "worker" => worker.to_string())
            .absolute(runtime.worker_park_count(worker));
    }
}

/// Runs on every tick, so the units reach whichever recorder is installed at that moment.
fn describe() {
    use ::metrics::{Unit, describe_counter, describe_gauge};

    describe_gauge!(
        "tokio.workers",
        Unit::Count,
        "worker threads of the runtime"
    );
    describe_gauge!(
        "tokio.alive_tasks",
        Unit::Count,
        "tasks alive in the runtime"
    );
    describe_gauge!(
        "tokio.global_queue_depth",
        Unit::Count,
        "tasks waiting in the runtime's global queue"
    );
    #[cfg(target_has_atomic = "64")]
    {
        describe_counter!(
            "tokio.worker.busy_duration",
            Unit::Nanoseconds,
            "time the worker has spent busy since the runtime started"
        );
        describe_counter!(
            "tokio.worker.park_count",
            Unit::Count,
            "times the worker has parked since the runtime started"
        );
    }
}

#[cfg(test)]
mod tests {
    use metrics_util::{
        CompositeKey, MetricKind,
        debugging::{DebugValue, DebuggingRecorder},
    };

    use super::record;

    fn gauge(snapshot: &[(CompositeKey, DebugValue)], name: &str) -> Option<f64> {
        snapshot.iter().find_map(|(key, value)| match value {
            DebugValue::Gauge(value) if key.key().name() == name => Some(value.into_inner()),
            _ => None,
        })
    }

    // the sorted `worker` label values of counter `name`
    #[cfg(target_has_atomic = "64")]
    fn counter_workers(snapshot: &[(CompositeKey, DebugValue)], name: &str) -> Vec<String> {
        let mut workers: Vec<String> = snapshot
            .iter()
            .filter(|(key, _)| key.kind() == MetricKind::Counter && key.key().name() == name)
            .flat_map(|(key, _)| key.key().labels())
            .filter(|label| label.key() == "worker")
            .map(|label| label.value().to_owned())
            .collect();
        workers.sort();
        workers
    }

    // @lat: [[tests#Metrics refresh thread#Runtime tick sets gauges and worker counters]]
    #[test]
    fn runtime_tick_sets_gauges_and_worker_counters() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .expect("the test runtime builds");
        // alive until the runtime drops, so the count is exact
        runtime.spawn(std::future::pending::<()>());
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, || record(&runtime.handle().metrics()));

        let entries = snapshotter.snapshot().into_vec();
        for (key, unit, description, _) in &entries {
            assert!(
                unit.is_some() && description.is_some(),
                "{} has no unit or description",
                key.key().name()
            );
        }
        let snapshot: Vec<_> = entries
            .into_iter()
            .map(|(key, _, _, value)| (key, value))
            .collect();
        assert_eq!(gauge(&snapshot, "tokio.workers"), Some(2.0));
        assert_eq!(gauge(&snapshot, "tokio.alive_tasks"), Some(1.0));
        assert!(gauge(&snapshot, "tokio.global_queue_depth").is_some());
        #[cfg(target_has_atomic = "64")]
        for name in ["tokio.worker.busy_duration", "tokio.worker.park_count"] {
            assert_eq!(counter_workers(&snapshot, name), ["0", "1"], "{name}");
        }
    }
}
