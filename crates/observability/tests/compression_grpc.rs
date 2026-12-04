//! gRPC span export compressed with the configured codec.
//!
//! Each test installs the global subscriber, so it needs a process of its own: nextest runs
//! every test in its own process, and under `cargo test` build with one codec feature.
#![cfg(any(feature = "gzip", feature = "zstd"))]

#[path = "support/grpc_collector.rs"]
mod grpc_collector;

use std::time::Duration;

use observability::{
    OtlpCompression, OtlpConfig, OtlpProtocol, PipelineConfig, TracingConfig, init_pipeline,
};

/// Exports one span named `compressed-span` over gRPC with `compression`, and returns what
/// the collector recorded: the metadata, then the decoded request.
fn export_span(compression: OtlpCompression) -> String {
    // SAFETY: the only test in this process under nextest, and no other thread has started
    unsafe { std::env::remove_var("RUST_LOG") };
    let (endpoint, collector) = grpc_collector::start(None, 0);
    let cfg = PipelineConfig {
        service_name: "compression-grpc".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint,
            protocol: OtlpProtocol::Grpc,
            timeout: Duration::from_secs(5),
            compression: Some(compression),
            ..Default::default()
        }),
        logging: None,
        tracing: Some(TracingConfig::default()),
        ..Default::default()
    };

    let guard = init_pipeline(cfg).expect("pipeline installs");
    tracing::info_span!("compressed-span").in_scope(|| {});
    drop(guard);

    collector.received_text()
}

// @lat: [[tests#OTLP compression#Gzip export sets grpc encoding]]
#[cfg(feature = "gzip")]
#[test]
fn gzip_export_sets_grpc_encoding() {
    let received = export_span(OtlpCompression::Gzip);

    assert!(received.contains("grpc-encoding: gzip"), "{received}");
    assert!(received.contains("name: \"compressed-span\""), "{received}");
}

// @lat: [[tests#OTLP compression#Zstd export sets grpc encoding]]
#[cfg(feature = "zstd")]
#[test]
fn zstd_export_sets_grpc_encoding() {
    let received = export_span(OtlpCompression::Zstd);

    assert!(received.contains("grpc-encoding: zstd"), "{received}");
    assert!(received.contains("name: \"compressed-span\""), "{received}");
}
