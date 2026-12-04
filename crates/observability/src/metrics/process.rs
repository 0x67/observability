//! The `metrics-process` series (CPU, memory, file descriptors, threads), refreshed on a
//! thread of their own.

use std::io;

use metrics_process::Collector;

use super::refresh::RefreshThread;

/// Describes the series to the installed recorder, then refreshes them every `REFRESH`
/// until the returned thread drops.
pub(super) fn start() -> io::Result<RefreshThread> {
    RefreshThread::spawn("observability-process-metrics", process_tick())
}

/// Describes the series once, then returns the tick that collects them.
fn process_tick() -> impl FnMut() + Send + 'static {
    let collector = Collector::default();
    collector.describe();
    move || collector.collect()
}

#[cfg(test)]
mod tests {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    use super::process_tick;

    // @lat: [[tests#Metrics refresh thread#Process tick sets resident memory]]
    #[test]
    fn process_tick_sets_resident_memory() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        ::metrics::with_local_recorder(&recorder, || {
            let mut tick = process_tick();
            tick();
        });

        let resident = snapshotter.snapshot().into_vec().into_iter().find_map(
            |(key, _, _, value)| match value {
                DebugValue::Gauge(bytes) if key.key().name() == "process_resident_memory_bytes" => {
                    Some(bytes.into_inner())
                }
                _ => None,
            },
        );
        assert!(resident.is_some_and(|bytes| bytes > 0.0), "{resident:?}");
    }
}
