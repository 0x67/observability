//! A `panic = "abort"` app whose last event and panic record still reach the collector.
//!
//! The release profile sets `panic = "abort"`, so the panic hook flushes the exporters before
//! the process aborts. `tests/panic_abort.rs` runs this binary against a mock collector:
//!
//! ```sh
//! cargo build --release -p observability --example panic_abort --features otel-logs
//! target/release/examples/panic_abort http://127.0.0.1:4318
//! ```
//!
//! The only argument is the collector's OTLP/HTTP base URL.

use std::{env, thread, time::Duration};

use observability::{
    LogSink, LogSinkKind, LoggingConfig, ObsConfig, OtlpConfig, PipelineConfig, TracingConfig, init,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = env::args()
        .nth(1)
        .ok_or("usage: panic_abort <collector base URL>")?;
    let _guard = init(ObsConfig {
        pipeline: PipelineConfig {
            service_name: "panic-abort".into(),
            otlp: Some(OtlpConfig {
                endpoint,
                timeout: Duration::from_secs(5),
                ..Default::default()
            }),
            logging: Some(LoggingConfig {
                sinks: vec![LogSink {
                    kind: LogSinkKind::Otlp,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            tracing: Some(TracingConfig::default()),
            ..Default::default()
        },
        metrics: None,
    })?;

    // both wait in their batch queues when the worker panics
    tracing::info_span!("before-panic").in_scope(|| tracing::info!("abort-example-event"));

    let worker = thread::Builder::new()
        .name("app-worker".into())
        .spawn(|| panic!("abort-example-boom"))?;
    // an abort ends the process inside the worker's panic; an unwind build gets here and
    // exits 0, which the test rejects
    let _ = worker.join();
    Ok(())
}
