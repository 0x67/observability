//! A required recorder that fails to install fails `init`. Its own binary, because `init`
//! sets the process-wide subscriber.

use observability::{
    MetricsConfig, MetricsError, MetricsExporter, ObsConfig, OtlpMetricsConfig, PipelineError, init,
};

// @lat: [[tests#Required metrics#Required recorder failure returns the install error]]
#[test]
fn required_recorder_failure_returns_the_install_error() {
    // no `otlp` in the pipeline config, so the OTLP recorder cannot install
    let cfg = ObsConfig {
        metrics: Some(MetricsConfig {
            exporter: MetricsExporter::Otlp(OtlpMetricsConfig::default()),
            required: true,
        }),
        ..Default::default()
    };

    let result = init(cfg);

    assert!(
        matches!(
            result,
            Err(PipelineError::Metrics(MetricsError::Install(_)))
        ),
        "{:?}",
        result.err()
    );
}
