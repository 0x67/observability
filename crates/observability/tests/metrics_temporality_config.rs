//! A set `OtlpMetricsConfig::temporality` overrides the env var.
#![cfg(feature = "metrics-otel")]

#[path = "support/http_collector.rs"]
mod http_collector;
#[path = "support/metric_export.rs"]
mod metric_export;

use observability::OtlpTemporality;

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

    let sums = metric_export::export_counter(Some(OtlpTemporality::Delta));
    metric_export::assert_one_delta_point(&sums);
}
