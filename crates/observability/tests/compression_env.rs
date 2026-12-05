//! With `compression` unset, `OTEL_EXPORTER_OTLP_COMPRESSION` picks the codec.
#![cfg(feature = "gzip")]

#[path = "support/http_collector.rs"]
mod http_collector;

use std::time::Duration;

use observability::{OtlpConfig, OtlpProtocol, PipelineConfig, TracingConfig, init_pipeline};

// @lat: [[tests#OTLP compression#Env codec applies when config unset]]
#[test]
fn env_codec_applies_when_config_unset() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::remove_var("RUST_LOG");
        std::env::set_var("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip");
    }
    let (base, collector) = http_collector::start(None, 0);
    let cfg = PipelineConfig {
        service_name: "compression-env".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint: base,
            protocol: OtlpProtocol::HttpProtobuf,
            timeout: Duration::from_secs(5),
            compression: None,
            ..Default::default()
        }),
        logging: None,
        tracing: Some(TracingConfig::default()),
        ..Default::default()
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    tracing::info_span!("env-span").in_scope(|| {});
    drop(guard);

    let received = collector.received_text().to_ascii_lowercase();
    assert!(received.contains("content-encoding: gzip"), "{received}");
}
