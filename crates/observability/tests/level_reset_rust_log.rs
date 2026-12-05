//! `LevelHandle::reset` goes back to the `RUST_LOG` filter a sink started with, not to the
//! configured level.

#[path = "support/log_dir.rs"]
mod log_dir;

use observability::{LogFormat, LoggingConfig, PipelineConfig, init_pipeline};

// one callsite, hit while raised and again after the reset
fn emit(phase: &str) {
    tracing::info!(phase, "level-reset-rust-log");
}

// @lat: [[tests#Level handle in an installed pipeline#Reset restores RUST_LOG level]]
#[test]
fn reset_restores_rust_log_level() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::set_var("RUST_LOG", "warn") };
    let logs = log_dir::LogDir::new("level-reset-rust-log");
    let cfg = PipelineConfig {
        level: "info".to_owned(),
        logging: Some(LoggingConfig {
            sinks: vec![logs.sink("json", LogFormat::Json, None)],
            ..Default::default()
        }),
        ..Default::default()
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    let levels = guard.level_handle();
    levels.set("debug").expect("debug parses");
    emit("while-raised");
    levels.reset();
    emit("after-reset");
    drop(guard);

    let logged = logs.read("json");
    assert!(logged.contains("while-raised"), "{logged}");
    assert!(!logged.contains("after-reset"), "{logged}");
}
