//! A set `OtlpMetricsConfig::temporality` overrides the env var.
#![cfg(feature = "metrics-otel")]

#[path = "support/http_collector.rs"]
mod http_collector;
#[path = "support/metric_export.rs"]
mod metric_export;

use observability::{OtlpMetricsConfig, OtlpTemporality};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, number_data_point::Value};

// @lat: [[tests#OTLP metrics temporality#Config temporality overrides env]]
#[test]
fn config_temporality_overrides_env() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::remove_var("RUST_LOG");
        std::env::set_var(
            "OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE",
            "cumulative",
        );
    }

    let (guard, collector) = metric_export::start_counter(OtlpMetricsConfig {
        temporality: Some(OtlpTemporality::Delta),
        ..Default::default()
    });
    drop(guard);

    assert_eq!(
        metric_export::points(&collector),
        [(AggregationTemporality::Delta, Some(Value::AsInt(5)))],
        "{}",
        collector.received_text()
    );
}
