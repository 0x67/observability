//! A pipeline without tracing logs the panic in bunyan format without opening a `panic` span,
//! so the sink prints no span lines for it.
#![cfg(all(feature = "bunyan", feature = "otel"))]

#[path = "support/log_dir.rs"]
mod log_dir;

use std::thread;

use observability::{LogFormat, LoggingConfig, PipelineConfig, init_pipeline};

// @lat: [[tests#Panic hook in an installed pipeline#Untraced panic prints no span lines]]
#[test]
fn untraced_panic_prints_no_span_lines() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let logs = log_dir::LogDir::new("panic-bunyan-untraced");
    let guard = init_pipeline(PipelineConfig {
        logging: Some(LoggingConfig {
            sinks: vec![logs.sink("app.log", LogFormat::Bunyan, None)],
            ..LoggingConfig::default()
        }),
        ..PipelineConfig::default()
    })
    .expect("pipeline installs");

    let worker = thread::Builder::new()
        .name("panic-worker".to_owned())
        .spawn(|| panic!("bunyan-boom"))
        .expect("the worker starts");
    assert!(worker.join().is_err(), "the worker panics");
    drop(guard);

    let logged = logs.read("app.log");
    assert!(logged.contains("thread panicked"), "{logged}");
    // the bunyan layer prints `[PANIC - START]` and `[PANIC - END]` for a span named `panic`
    assert!(!logged.contains("[PANIC - "), "{logged}");
}
