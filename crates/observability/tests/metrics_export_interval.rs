//! A set `OtlpMetricsConfig::export_interval` overrides `OTEL_METRIC_EXPORT_INTERVAL`.
#![cfg(feature = "metrics-otel")]

#[path = "support/http_collector.rs"]
mod http_collector;
#[path = "support/metric_export.rs"]
mod metric_export;

use std::{
    thread,
    time::{Duration, Instant},
};

use observability::OtlpMetricsConfig;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, number_data_point::Value};

// @lat: [[tests#OTLP metrics export interval#Config interval overrides env]]
#[test]
fn config_interval_overrides_env() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::remove_var("RUST_LOG");
        std::env::set_var("OTEL_METRIC_EXPORT_INTERVAL", "60000");
    }

    let (guard, collector) = metric_export::start_counter(OtlpMetricsConfig {
        export_interval: Some(Duration::from_millis(100)),
        ..Default::default()
    });

    // the env interval would hold the first export back for a minute
    let deadline = Instant::now() + Duration::from_secs(5);
    let points = loop {
        let points = metric_export::points(&collector);
        if !points.is_empty() {
            break points;
        }
        assert!(
            Instant::now() < deadline,
            "no export within 5 s: {}",
            collector.received_text()
        );
        thread::sleep(Duration::from_millis(20));
    };
    drop(guard);

    assert_eq!(
        points[0],
        (AggregationTemporality::Cumulative, Some(Value::AsInt(5)))
    );
}
