//! A panic inside a recorded span reaches an OTLP collector as that span's exception.
#![cfg(feature = "otel")]

#[path = "support/grpc_collector.rs"]
mod grpc_collector;
#[path = "support/span_text.rs"]
mod span_text;

use std::{thread, time::Duration};

use observability::{OtlpConfig, OtlpProtocol, PipelineConfig, TracingConfig, init_pipeline};

// @lat: [[tests#Panic hook in an installed pipeline#Panic in span exports exception]]
#[test]
fn panic_in_span_exports_exception() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let (endpoint, collector) = grpc_collector::start(None, 0);
    let guard = init_pipeline(PipelineConfig {
        service_name: "panic-exception".to_owned(),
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
        .spawn(|| tracing::info_span!("panic-work").in_scope(|| panic!("exception-boom")))
        .expect("the worker starts");
    assert!(worker.join().is_err(), "the worker panics");
    drop(guard);

    let received = collector.received_text();
    assert!(
        span_text::named(&received, "panic").is_empty(),
        "{received}"
    );
    let [span] = span_text::named(&received, "panic-work")[..] else {
        panic!("one span named panic-work: {received}");
    };
    // on the span, the hook's event would carry the hook's own location instead of the panic's
    assert!(!span.contains("thread panicked"), "{span}");
    // the span and its exception event both name this file; a backtrace from `RUST_BACKTRACE`
    // also names the hook's file, so the check reads only `code.file.path` values
    let this_file = format!(
        "key: \"code.file.path\", value: Some(AnyValue {{ value: Some(StringValue({:?})) }})",
        file!()
    );
    assert_eq!(
        span.matches("key: \"code.file.path\"").count(),
        span.matches(&this_file).count(),
        "{span}"
    );
    let exception = span
        .split("name: \"exception\"")
        .nth(1)
        .and_then(|rest| rest.split("dropped_attributes_count").next())
        .unwrap_or_else(|| panic!("an exception event: {span}"));
    assert!(exception.contains(&this_file), "{exception}");
    assert!(
        exception.contains("key: \"code.line.number\""),
        "{exception}"
    );
    assert!(
        exception.contains("key: \"code.column.number\""),
        "{exception}"
    );
    assert!(
        span.contains(
            "key: \"exception.type\", value: Some(AnyValue { value: Some(StringValue(\"panic\")) })"
        ),
        "{span}"
    );
    assert!(
        span.contains(
            "key: \"exception.message\", value: Some(AnyValue { value: Some(StringValue(\"exception-boom\")) })"
        ),
        "{span}"
    );
    assert!(
        span.contains("status: Some(Status { message: \"exception-boom\", code: Error })"),
        "{span}"
    );
}
