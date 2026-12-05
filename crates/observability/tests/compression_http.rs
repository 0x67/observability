//! HTTP span export compressed with the configured codec.
//!
//! Each test installs the global subscriber, so it needs a process of its own: nextest runs
//! every test in its own process, and under `cargo test` build with one codec feature.
#![cfg(any(feature = "gzip", feature = "zstd"))]

#[path = "support/http_collector.rs"]
mod http_collector;

use std::time::Duration;

use observability::{
    OtlpCompression, OtlpConfig, OtlpProtocol, PipelineConfig, TracingConfig, init_pipeline,
};

/// Exports one span named `compressed-span` over HTTP with `compression`.
fn export_span(compression: OtlpCompression) -> http_collector::HttpCollector {
    // SAFETY: the only test in this process under nextest, and no other thread has started
    unsafe { std::env::remove_var("RUST_LOG") };
    let (base, collector) = http_collector::start(None, 0);
    let cfg = PipelineConfig {
        service_name: "compression-http".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint: base,
            protocol: OtlpProtocol::HttpProtobuf,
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

    collector
}

/// The body of the first request in `received`, cut by its `content-length`.
fn first_body(received: &[u8]) -> &[u8] {
    let head_len = received
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a request reached the collector")
        + 4;
    let head = String::from_utf8_lossy(&received[..head_len]).to_ascii_lowercase();
    let body_len: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|len| len.trim().parse().ok())
        .expect("the request has a content-length");
    &received[head_len..head_len + body_len]
}

// @lat: [[tests#OTLP compression#Gzip body decodes to the span]]
#[cfg(feature = "gzip")]
#[test]
fn gzip_body_decodes_to_the_span() {
    use std::io::Read;

    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use prost::Message;

    let collector = export_span(OtlpCompression::Gzip);

    let text = collector.received_text().to_ascii_lowercase();
    assert!(text.contains("content-encoding: gzip"), "{text}");
    let received = collector.received_bytes();
    let mut protobuf = Vec::new();
    flate2::read::GzDecoder::new(first_body(&received))
        .read_to_end(&mut protobuf)
        .expect("the body is gzip");
    let request = ExportTraceServiceRequest::decode(protobuf.as_slice()).expect("the body is OTLP");
    let names: Vec<&str> = request
        .resource_spans
        .iter()
        .flat_map(|resource| &resource.scope_spans)
        .flat_map(|scope| &scope.spans)
        .map(|span| span.name.as_str())
        .collect();
    assert_eq!(names, ["compressed-span"]);
}

// @lat: [[tests#OTLP compression#Zstd body starts with frame magic]]
#[cfg(feature = "zstd")]
#[test]
fn zstd_body_starts_with_frame_magic() {
    let collector = export_span(OtlpCompression::Zstd);

    let text = collector.received_text().to_ascii_lowercase();
    assert!(text.contains("content-encoding: zstd"), "{text}");
    let received = collector.received_bytes();
    let body = first_body(&received);
    assert!(body.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]), "{body:02x?}");
}
