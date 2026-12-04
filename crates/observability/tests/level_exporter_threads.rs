//! A level raised to `trace` still drops spans and events created on exporter threads, on
//! both OTLP layers.
#![cfg(feature = "otel-logs")]

#[path = "support/http_collector.rs"]
mod http_collector;

use std::time::Duration;

use observability::{
    LogFormat, LogSink, LogSinkKind, LoggingConfig, OtlpConfig, OtlpProtocol, PipelineConfig,
    TracingConfig, init_pipeline,
};

// one span callsite and one event callsite, shared by the app thread and the exporter thread
fn emit(origin: &str) {
    let span_origin = format!("{origin}-span");
    let event_origin = format!("{origin}-event");
    tracing::trace_span!("thread-span", origin = span_origin).in_scope(|| {});
    tracing::trace!(origin = event_origin, "thread-event");
}

// @lat: [[tests#Level handle in an installed pipeline#Raised level still drops exporter threads]]
#[test]
fn raised_level_still_drops_exporter_threads() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let (base, collector) = http_collector::start(None, 0);
    let cfg = PipelineConfig {
        service_name: "level-exporter-threads".to_owned(),
        level: "info".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint: base,
            protocol: OtlpProtocol::HttpProtobuf,
            timeout: Duration::from_secs(5),
            ..Default::default()
        }),
        logging: Some(LoggingConfig {
            sinks: vec![LogSink {
                kind: LogSinkKind::Otlp,
                format: LogFormat::Json,
                ..Default::default()
            }],
            ..Default::default()
        }),
        tracing: Some(TracingConfig::default()),
        panic_hook: true,
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    guard.level_handle().set("trace").expect("trace parses");
    emit("app-thread");
    std::thread::Builder::new()
        .name("observability-otlp".to_owned())
        .spawn(|| emit("exporter-thread"))
        .expect("spawn the exporter-named thread")
        .join()
        .expect("exporter-named thread panicked");
    drop(guard);

    let received = collector.received_text();
    assert!(received.contains("app-thread-span"), "{received}");
    assert!(received.contains("app-thread-event"), "{received}");
    assert!(!received.contains("exporter-thread-span"), "{received}");
    assert!(!received.contains("exporter-thread-event"), "{received}");
}
