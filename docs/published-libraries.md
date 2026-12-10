# Published libraries

A library published for third parties defines its runtime gate in its own code and records
only through the `metrics` and `tracing` facades, which every recorder and subscriber
implements. It gives up the `observability-core` helpers (`record_latency_ns`, `count_msg`,
`merge_local`) and the `spawn_flusher` task, so it records each sample straight into a
`metrics` histogram or counter.

The library exposes a setter for its gate, and the binary calls it after `init` with whether
a recorder installed. `init` arms the `observability-core` gate itself; the binary arms each
library gate it links.

```rust,no_run
// in the published library
pub mod telemetry {
    use std::sync::atomic::{AtomicBool, Ordering};

    static ENABLED: AtomicBool = AtomicBool::new(false);

    /// Turns the library's metrics on once the binary has a recorder installed.
    pub fn set_enabled(on: bool) {
        ENABLED.store(on, Ordering::Relaxed);
    }

    pub fn record_decode(seconds: f64) {
        if ENABLED.load(Ordering::Relaxed) {
            metrics::histogram!("feed.decode.seconds").record(seconds);
        }
    }
}

// in the binary
use observability::{MetricsConfig, ObsConfig, PipelineError, init};

fn main() -> Result<(), PipelineError> {
    let guard = init(ObsConfig {
        metrics: Some(MetricsConfig::default()),
        ..Default::default()
    })?;
    telemetry::set_enabled(guard.metrics.is_some());

    // run the service while `guard` is alive
    Ok(())
}
```
