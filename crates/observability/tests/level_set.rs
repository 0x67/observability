//! A level raised at runtime opens every sink and span export from the next call on, for the
//! same callsites the old level dropped.
#![cfg(feature = "otel")]

#[path = "support/http_collector.rs"]
mod http_collector;
#[path = "support/log_dir.rs"]
mod log_dir;

use std::time::Duration;

use observability::{
    LogFormat, LoggingConfig, OtlpConfig, OtlpProtocol, PipelineConfig, TracingConfig,
    init_pipeline,
};

// one span callsite and one event callsite, hit before and after the change
fn emit(phase: &str) {
    tracing::debug_span!("level-set-span", phase)
        .in_scope(|| tracing::debug!(phase, "level-set-event"));
}

// @lat: [[tests#Level handle in an installed pipeline#Debug reaches every sink after set]]
#[test]
fn debug_reaches_every_sink_after_set() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let (base, collector) = http_collector::start(None, 0);
    let logs = log_dir::LogDir::new("level-set");
    // the bunyan sink exercises the bunyan span storage layer's filter too
    let sinks = [
        Some(logs.sink("json", LogFormat::Json, None)),
        cfg!(feature = "bunyan").then(|| logs.sink("bunyan", LogFormat::Bunyan, None)),
    ];
    let cfg = PipelineConfig {
        service_name: "level-set".to_owned(),
        level: "info".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint: base,
            protocol: OtlpProtocol::HttpProtobuf,
            timeout: Duration::from_secs(5),
            ..Default::default()
        }),
        logging: Some(LoggingConfig {
            sinks: sinks.into_iter().flatten().collect(),
            ..Default::default()
        }),
        tracing: Some(TracingConfig::default()),
        panic_hook: true,
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    emit("before-set");
    guard.level_handle().set("debug").expect("debug parses");
    emit("after-set");
    drop(guard);

    let mut outputs = vec![("collector", collector.received_text())];
    outputs.push(("json", logs.read("json")));
    if cfg!(feature = "bunyan") {
        // bunyan prints span names upper case in its START and END lines
        outputs.push(("bunyan", logs.read("bunyan").to_lowercase()));
    }
    for (sink, text) in outputs {
        assert!(text.contains("level-set-span"), "{sink}: {text}");
        assert!(text.contains("level-set-event"), "{sink}: {text}");
        assert!(text.contains("after-set"), "{sink}: {text}");
        assert!(!text.contains("before-set"), "{sink}: {text}");
    }
}
