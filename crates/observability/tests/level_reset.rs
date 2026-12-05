//! `LevelHandle::reset` gives each sink back its own init filter, not one shared level.

#[path = "support/log_dir.rs"]
mod log_dir;

use observability::{LogFormat, LoggingConfig, PipelineConfig, init_pipeline};

// one callsite per level, hit while raised and again after the reset
fn emit(phase: &str) {
    tracing::info!(phase, "level-reset-info");
    tracing::warn!(phase, "level-reset-warn");
}

/// The messages a JSON sink wrote in `phase`, in order.
fn messages(logged: &str, phase: &str) -> Vec<String> {
    logged
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a JSON log line"))
        .filter(|line| line["fields"]["phase"] == phase)
        .map(|line| line["fields"]["message"].to_string())
        .collect()
}

// @lat: [[tests#Level handle in an installed pipeline#Reset restores each sink level]]
#[test]
fn reset_restores_each_sink_level() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let logs = log_dir::LogDir::new("level-reset");
    let cfg = PipelineConfig {
        level: "info".to_owned(),
        logging: Some(LoggingConfig {
            sinks: vec![
                logs.sink("pipeline-level", LogFormat::Json, None),
                logs.sink("own-level", LogFormat::Json, Some("warn")),
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    let levels = guard.level_handle();
    levels.set("trace").expect("trace parses");
    emit("while-raised");
    levels.reset();
    emit("after-reset");
    drop(guard);

    let pipeline_level = logs.read("pipeline-level");
    let own_level = logs.read("own-level");
    let both = [r#""level-reset-info""#, r#""level-reset-warn""#];
    assert_eq!(messages(&own_level, "while-raised"), both, "{own_level}");
    assert_eq!(
        messages(&own_level, "after-reset"),
        [both[1]],
        "{own_level}"
    );
    assert_eq!(
        messages(&pipeline_level, "after-reset"),
        both,
        "{pipeline_level}"
    );
}
