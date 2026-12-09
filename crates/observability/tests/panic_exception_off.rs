//! `RUST_LOG=info,panic=off` keeps the panic's exception and its root span away from the
//! OTLP collector, while other spans still arrive.
#![cfg(feature = "otel")]

#[path = "support/grpc_collector.rs"]
mod grpc_collector;
#[path = "support/span_text.rs"]
mod span_text;

use std::{thread, time::Duration};

use observability::{OtlpConfig, OtlpProtocol, PipelineConfig, TracingConfig, init_pipeline};

// @lat: [[tests#Panic hook in an installed pipeline#Panic off exports no panic span]]
#[test]
fn panic_off_exports_no_panic_span() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::set_var("RUST_LOG", "info,panic=off") };
    let (endpoint, collector) = grpc_collector::start(None, 0);
    let guard = init_pipeline(PipelineConfig {
        service_name: "panic-exception-off".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint,
            protocol: OtlpProtocol::Grpc,
            timeout: Duration::from_secs(5),
            ..Default::default()
        }),
        logging: None,
        tracing: Some(TracingConfig::default()),
        ..Default::default()
    })
    .expect("pipeline installs");

    // EnvFilter matches targets by prefix, so `panic=off` also covers this crate,
    // `panic_exception_off`
    tracing::info_span!(target: "control", "control-span").in_scope(|| {});
    let worker = thread::Builder::new()
        .name("panic-worker".to_owned())
        .spawn(|| panic!("off-boom"))
        .expect("the worker starts");
    assert!(worker.join().is_err(), "the worker panics");
    drop(guard);

    let received = collector.received_text();
    assert_eq!(
        span_text::named(&received, "control-span").len(),
        1,
        "{received}"
    );
    assert!(
        span_text::named(&received, "panic").is_empty(),
        "{received}"
    );
    assert!(!received.contains("name: \"exception\""), "{received}");
}
