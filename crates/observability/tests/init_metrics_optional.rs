//! An optional recorder that fails to install leaves `init` running without metrics. Its own
//! binary, because `init` sets the process-wide subscriber.

use observability::{MetricsConfig, MetricsExporter, ObsConfig, OtlpMetricsConfig, init};

// @lat: [[tests#Required metrics#Optional recorder failure runs without metrics]]
#[test]
fn optional_recorder_failure_runs_without_metrics() {
    // no `otlp` in the pipeline config, so the OTLP recorder cannot install
    let cfg = ObsConfig {
        metrics: Some(MetricsConfig {
            exporter: MetricsExporter::Otlp(OtlpMetricsConfig::default()),
            required: false,
        }),
        ..Default::default()
    };

    let guard = init(cfg).expect("an optional recorder failure does not fail init");

    assert!(guard.metrics.is_none());
}
