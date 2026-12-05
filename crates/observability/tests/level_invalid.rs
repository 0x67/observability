//! A rejected `LevelHandle::set` leaves the installed filters as they were.

#[path = "support/log_dir.rs"]
mod log_dir;

use observability::{LogFormat, LoggingConfig, PipelineConfig, init_pipeline};

// @lat: [[tests#Level handle in an installed pipeline#Invalid directives keep filters]]
#[test]
fn invalid_directives_keep_filters() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let logs = log_dir::LogDir::new("level-invalid");
    let cfg = PipelineConfig {
        level: "info".to_owned(),
        logging: Some(LoggingConfig {
            sinks: vec![logs.sink("json", LogFormat::Json, None)],
            ..Default::default()
        }),
        ..Default::default()
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    let rejected = guard.level_handle().set("app=notalevel");
    tracing::info!("info-after-rejected-set");
    tracing::debug!("debug-after-rejected-set");
    drop(guard);

    assert!(rejected.is_err(), "{rejected:?}");
    let logged = logs.read("json");
    assert!(logged.contains("info-after-rejected-set"), "{logged}");
    assert!(!logged.contains("debug-after-rejected-set"), "{logged}");
}
