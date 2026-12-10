//! One counter exported over OTLP HTTP to the mock collector, read back as sum points.

use std::time::Duration;

use metrics::{Unit, counter, describe_counter};
use observability::{
    MetricsConfig, MetricsExporter, ObsConfig, ObsGuard, OtlpConfig, OtlpMetricsConfig,
    OtlpProtocol, PipelineConfig, init,
};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    metrics::v1::{AggregationTemporality, metric::Data, number_data_point::Value},
};
use prost::Message;

use super::http_collector::{self, HttpCollector};

const COUNTER: &str = "records_seen";

/// Installs OTLP metrics with `metrics` and increments a counter by 5. The collector gets it
/// at the next export, and at the latest when the guard drops.
pub fn start_counter(metrics: OtlpMetricsConfig) -> (ObsGuard, HttpCollector) {
    let (base, collector) = http_collector::start(None, 0);
    let cfg = ObsConfig {
        pipeline: PipelineConfig {
            service_name: "metric-export".to_owned(),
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
            exporter: MetricsExporter::Otlp(metrics),
            ..Default::default()
        }),
    };

    let guard = init(cfg).expect("observability installs");
    describe_counter!(COUNTER, Unit::Count, "records seen");
    counter!(COUNTER).increment(5);
    (guard, collector)
}

/// The temporality and value of every counter point the collector has received so far.
pub fn points(collector: &HttpCollector) -> Vec<(AggregationTemporality, Option<Value>)> {
    bodies(&collector.received_bytes())
        .map(|body| ExportMetricsServiceRequest::decode(body).expect("the body is OTLP"))
        .flat_map(|request| request.resource_metrics)
        .flat_map(|resource| resource.scope_metrics)
        .flat_map(|scope| scope.metrics)
        .filter(|metric| metric.name == COUNTER)
        .filter_map(|metric| match metric.data {
            Some(Data::Sum(sum)) => Some(sum),
            _ => None,
        })
        .flat_map(|sum| {
            let temporality = AggregationTemporality::try_from(sum.aggregation_temporality)
                .expect("a known temporality");
            sum.data_points
                .into_iter()
                .map(move |point| (temporality, point.value))
        })
        .collect()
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
