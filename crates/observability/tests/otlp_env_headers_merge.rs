//! With `env_headers` left at merge, a header from the environment still goes out, and init
//! logs its name without its value.
#![cfg(feature = "otel")]

#[path = "support/http_collector.rs"]
mod http_collector;
#[path = "support/log_dir.rs"]
mod log_dir;

use std::time::Duration;

use observability::{
    LogFormat, LoggingConfig, OtlpConfig, PipelineConfig, TracingConfig, init_pipeline,
};

// @lat: [[tests#OTLP env headers#Merge sends env headers and logs their names]]
#[test]
fn merge_sends_env_headers_and_logs_their_names() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::remove_var("RUST_LOG");
        std::env::set_var("OTEL_EXPORTER_OTLP_HEADERS", "x-from-env=env-secret");
    }
    let (base, collector) = http_collector::start(None, 0);
    let logs = log_dir::LogDir::new("env-headers-merge");
    let cfg = PipelineConfig {
        service_name: "env-headers-merge".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint: base,
            timeout: Duration::from_secs(5),
            ..Default::default()
        }),
        logging: Some(LoggingConfig {
            sinks: vec![logs.sink("json", LogFormat::Json, None)],
            ..Default::default()
        }),
        tracing: Some(TracingConfig::default()),
        ..Default::default()
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    tracing::info_span!("env-span").in_scope(|| {});
    drop(guard);

    let received = collector.received_text().to_ascii_lowercase();
    assert!(received.contains("x-from-env: env-secret"), "{received}");
    let logged = logs.read("json");
    let warning = logged
        .lines()
        .find(|line| line.contains("headers from the environment"))
        .unwrap_or_else(|| panic!("no env headers warning in {logged}"));
    assert!(
        warning.contains("OTEL_EXPORTER_OTLP_HEADERS") && warning.contains("x-from-env"),
        "{warning}"
    );
    assert!(!logged.contains("env-secret"), "{logged}");
}
