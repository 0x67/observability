//! `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` picks the temporality of OTLP metrics.
#![cfg(feature = "metrics-otel")]

#[path = "support/http_collector.rs"]
mod http_collector;

use std::time::Duration;

use metrics::{Unit, counter, describe_counter};
use observability::{
    MetricsConfig, MetricsExporter, ObsConfig, OtlpConfig, OtlpMetricsConfig, OtlpProtocol,
    PipelineConfig, init,
};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    metrics::v1::{AggregationTemporality, metric::Data, number_data_point::Value},
};
use prost::Message;

// @lat: [[tests#OTLP metrics temporality#Env preference exports delta sums]]
#[test]
fn env_preference_exports_delta_sums() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::remove_var("RUST_LOG");
        std::env::set_var("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE", "delta");
    }
    let (base, collector) = http_collector::start(None, 0);
    let cfg = ObsConfig {
        pipeline: PipelineConfig {
            service_name: "temporality-env".to_owned(),
            otlp: Some(OtlpConfig {
                endpoint: base,
                protocol: OtlpProtocol::HttpProtobuf,
                timeout: Duration::from_secs(5),
                ..Default::default()
            }),
            logging: None,
            tracing: None,
            ..Default::default()
        },
        metrics: Some(MetricsConfig {
            exporter: MetricsExporter::Otlp(OtlpMetricsConfig::default()),
            ..Default::default()
        }),
    };

    let guard = init(cfg).expect("observability installs");
    describe_counter!("delta_counter", Unit::Count, "records seen");
    counter!("delta_counter").increment(5);
    drop(guard);

    let received = collector.received_bytes();
    let sums: Vec<_> = bodies(&received)
        .map(|body| ExportMetricsServiceRequest::decode(body).expect("the body is OTLP"))
        .flat_map(|request| request.resource_metrics)
        .flat_map(|resource| resource.scope_metrics)
        .flat_map(|scope| scope.metrics)
        .filter(|metric| metric.name == "delta_counter")
        .filter_map(|metric| match metric.data {
            Some(Data::Sum(sum)) => Some(sum),
            _ => None,
        })
        .collect();
    assert!(!sums.is_empty(), "{}", collector.received_text());
    assert!(
        sums.iter()
            .all(|sum| sum.aggregation_temporality == AggregationTemporality::Delta as i32),
        "{sums:?}"
    );
    // the first delta point holds everything counted before the first export
    let values: Vec<_> = sums
        .iter()
        .flat_map(|sum| &sum.data_points)
        .map(|point| point.value)
        .collect();
    assert_eq!(values, [Some(Value::AsInt(5))], "{sums:?}");
}

/// The body of each request in `received`, cut by its `content-length`.
fn bodies(mut received: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let head_len = received
            .windows(4)
            .position(|window| window == b"\r\n\r\n")?
            + 4;
        let head = String::from_utf8_lossy(&received[..head_len]).to_ascii_lowercase();
        let body_len: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|len| len.trim().parse().ok())
            .expect("the request has a content-length");
        let (body, rest) = received[head_len..].split_at(body_len);
        received = rest;
        Some(body)
    })
}
