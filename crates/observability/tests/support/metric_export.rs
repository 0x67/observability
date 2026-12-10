//! One counter exported over OTLP HTTP to the mock collector, read back as sum points.

use std::time::Duration;

use metrics::{Unit, counter, describe_counter};
use observability::{
    MetricsConfig, MetricsExporter, ObsConfig, OtlpConfig, OtlpMetricsConfig, OtlpProtocol,
    OtlpTemporality, PipelineConfig, init,
};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    metrics::v1::{AggregationTemporality, Sum, metric::Data, number_data_point::Value},
};
use prost::Message;

const COUNTER: &str = "records_seen";

/// Increments a counter by 5, drops the guard, and returns every sum the collector got for it.
pub fn export_counter(temporality: Option<OtlpTemporality>) -> Vec<Sum> {
    let (base, collector) = super::http_collector::start(None, 0);
    let cfg = ObsConfig {
        pipeline: PipelineConfig {
            service_name: "temporality".to_owned(),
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
            exporter: MetricsExporter::Otlp(OtlpMetricsConfig {
                temporality,
                ..Default::default()
            }),
            ..Default::default()
        }),
    };

    let guard = init(cfg).expect("observability installs");
    describe_counter!(COUNTER, Unit::Count, "records seen");
    counter!(COUNTER).increment(5);
    drop(guard);

    let sums: Vec<_> = bodies(&collector.received_bytes())
        .map(|body| ExportMetricsServiceRequest::decode(body).expect("the body is OTLP"))
        .flat_map(|request| request.resource_metrics)
        .flat_map(|resource| resource.scope_metrics)
        .flat_map(|scope| scope.metrics)
        .filter(|metric| metric.name == COUNTER)
        .filter_map(|metric| match metric.data {
            Some(Data::Sum(sum)) => Some(sum),
            _ => None,
        })
        .collect();
    assert!(!sums.is_empty(), "{}", collector.received_text());
    sums
}

/// Asserts that `sums` are delta sums with one point of 5 between them.
pub fn assert_one_delta_point(sums: &[Sum]) {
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
