//! An `init_pipeline` that fails leaves the process panic hook as it was, with `panic_hook`
//! at its default.

#[path = "support/panic_check.rs"]
mod panic_check;

use observability::{PipelineConfig, PipelineError, TracingConfig, init_pipeline};

// @lat: [[tests#Panic hook in an installed pipeline#Failed init keeps earlier hook]]
#[test]
fn failed_init_keeps_earlier_hook() {
    panic_check::assert_earlier_hook_kept(|| {
        let Err(error) = init_pipeline(PipelineConfig {
            tracing: Some(TracingConfig {
                sample_ratio: Some(2.0),
                ..TracingConfig::default()
            }),
            ..PipelineConfig::default()
        }) else {
            panic!("a sample ratio above 1 fails");
        };
        assert!(matches!(error, PipelineError::SampleRatio(_)), "{error}");
    });
}
