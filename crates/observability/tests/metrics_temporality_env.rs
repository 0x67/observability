//! `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` picks the temporality of OTLP metrics
//! when the config leaves it `None`.
#![cfg(feature = "metrics-otel")]

#[path = "support/http_collector.rs"]
mod http_collector;
#[path = "support/metric_export.rs"]
mod metric_export;

use observability::OtlpMetricsConfig;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, number_data_point::Value};

// @lat: [[tests#OTLP metrics temporality#Env preference exports delta sums]]
#[test]
fn env_preference_exports_delta_sums() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::remove_var("RUST_LOG");
        std::env::set_var("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE", "delta");
    }

    let (guard, collector) = metric_export::start_counter(OtlpMetricsConfig::default());
    drop(guard);

    // the first delta point holds everything counted before the first export
    assert_eq!(
        metric_export::points(&collector),
        [(AggregationTemporality::Delta, Some(Value::AsInt(5)))],
        "{}",
        collector.received_text()
    );
}
