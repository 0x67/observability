//! With `env_headers` at reject, a header from the environment fails init and names the var.
#![cfg(feature = "otel")]

use std::error::Error;

use observability::{
    OtlpConfig, OtlpEnvHeaders, OtlpError, PipelineConfig, PipelineError, Signal, TracingConfig,
    init_pipeline,
};

// @lat: [[tests#OTLP env headers#Reject fails init and names the signal var]]
#[test]
fn reject_fails_init_and_names_the_signal_var() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::set_var("OTEL_EXPORTER_OTLP_HEADERS", "x-generic=generic-secret");
        std::env::set_var("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "x-from-env=env-secret");
    }
    let cfg = PipelineConfig {
        otlp: Some(OtlpConfig {
            env_headers: OtlpEnvHeaders::Reject,
            ..Default::default()
        }),
        logging: None,
        tracing: Some(TracingConfig::default()),
        ..Default::default()
    };

    let err = init_pipeline(cfg)
        .err()
        .expect("a header from the environment fails init");
    assert!(!tracing::dispatcher::has_been_set(), "a subscriber was set");

    // the signal var is the one upstream reads when both are set
    assert!(
        matches!(
            err,
            PipelineError::Exporter {
                signal: Signal::Traces,
                source: OtlpError::EnvHeaders {
                    var: "OTEL_EXPORTER_OTLP_TRACES_HEADERS"
                },
            }
        ),
        "{err:?}"
    );
    let chain: Vec<String> = std::iter::successors(Some(&err as &dyn Error), |&e| e.source())
        .map(ToString::to_string)
        .collect();
    let text = format!("{err:?} {}", chain.join(": "));
    assert!(!text.contains("secret"), "{text}");
}
