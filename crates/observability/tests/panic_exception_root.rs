//! A panic outside any span reaches an OTLP collector on a root span named `panic`.
#![cfg(feature = "otel")]

#[path = "support/grpc_collector.rs"]
mod grpc_collector;
#[path = "support/span_text.rs"]
mod span_text;

use std::{thread, time::Duration};

use observability::{OtlpConfig, OtlpProtocol, PipelineConfig, TracingConfig, init_pipeline};

// @lat: [[tests#Panic hook in an installed pipeline#Panic outside span exports panic span]]
#[test]
fn panic_outside_span_exports_panic_span() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let (endpoint, collector) = grpc_collector::start(None, 0);
    let guard = init_pipeline(PipelineConfig {
        service_name: "panic-exception-root".to_owned(),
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

    let worker = thread::Builder::new()
        .name("panic-worker".to_owned())
        .spawn(|| panic!("root-boom"))
        .expect("the worker starts");
    assert!(worker.join().is_err(), "the worker panics");
    drop(guard);

    let received = collector.received_text();
    let [span] = span_text::named(&received, "panic")[..] else {
        panic!("one span named panic: {received}");
    };
    assert!(span.contains("parent_span_id: [],"), "{span}");
    assert!(span.contains("name: \"exception\""), "{span}");
    assert!(
        span.contains(
            "key: \"exception.type\", value: Some(AnyValue { value: Some(StringValue(\"panic\")) })"
        ),
        "{span}"
    );
    assert!(
        span.contains("status: Some(Status { message: \"root-boom\", code: Error })"),
        "{span}"
    );
}
