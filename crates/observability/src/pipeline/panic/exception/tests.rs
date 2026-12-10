use std::backtrace::Backtrace;

use observability_core::field;
use opentelemetry::{
    KeyValue, Value,
    trace::{Event, SpanId, Status, TracerProvider as _},
};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use tracing_subscriber::{EnvFilter, Layer as _, layer::SubscriberExt as _};

use super::{attributes, record};
use crate::pipeline::filter::tests::dispatch_lock;

const MESSAGE: &str = "worker gave up";

/// Runs `body` under a subscriber whose only layer is the OTel layer, filtered by
/// `directives`, and returns the spans it exported.
fn exported(directives: &str, body: impl FnOnce()) -> Vec<SpanData> {
    let _dispatch = dispatch_lock();
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    let layer = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("panic-exception-test"))
        .with_filter(EnvFilter::new(directives));
    tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), body);
    exporter
        .get_finished_spans()
        .expect("the in-memory exporter is not shut down")
}

fn named<'a>(spans: &'a [SpanData], name: &str) -> &'a SpanData {
    spans
        .iter()
        .find(|span| span.name == name)
        .unwrap_or_else(|| panic!("no span named {name} in {spans:?}"))
}

fn exceptions(span: &SpanData) -> Vec<&Event> {
    span.events
        .iter()
        .filter(|event| event.name == "exception")
        .collect()
}

fn value<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a Value> {
    attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| &attribute.value)
}

fn assert_panic_exception(span: &SpanData) {
    let exceptions = exceptions(span);
    assert_eq!(exceptions.len(), 1, "{span:?}");
    let attributes = &exceptions[0].attributes;
    assert_eq!(
        value(attributes, field::EXCEPTION_TYPE),
        Some(&Value::from("panic"))
    );
    assert_eq!(
        value(attributes, field::EXCEPTION_MESSAGE),
        Some(&Value::from(MESSAGE))
    );
    assert_eq!(span.status, Status::error(MESSAGE));
}

// @lat: [[tests#Panic exception#In span records exception and error status]]
#[test]
fn in_span_records_exception_and_error_status() {
    let spans = exported("info", || {
        tracing::info_span!("work").in_scope(|| {
            // sets the span's status to Error with an empty description
            tracing::error!("load failed");
            record(MESSAGE, None);
        });
    });

    assert_eq!(spans.len(), 1, "{spans:?}");
    assert_panic_exception(named(&spans, "work"));
}

// @lat: [[tests#Panic exception#Outside span opens root panic span]]
#[test]
fn outside_span_opens_root_panic_span() {
    let spans = exported("info", || record(MESSAGE, None));

    assert_eq!(spans.len(), 1, "{spans:?}");
    let panic = named(&spans, "panic");
    assert_eq!(panic.parent_span_id, SpanId::INVALID);
    assert_panic_exception(panic);
}

// @lat: [[tests#Panic exception#Filtered span falls back to root span]]
#[test]
fn filtered_span_falls_back_to_root_span() {
    let spans = exported("info,skipped=off", || {
        tracing::info_span!(target: "skipped", "skipped").in_scope(|| record(MESSAGE, None));
    });

    assert_eq!(spans.len(), 1, "{spans:?}");
    let panic = named(&spans, "panic");
    assert_eq!(panic.parent_span_id, SpanId::INVALID);
    assert_panic_exception(panic);
}

// @lat: [[tests#Panic exception#Panic target off records nothing]]
#[test]
fn panic_target_off_records_nothing() {
    let spans = exported("info,panic=off", || {
        tracing::info_span!("work").in_scope(|| record(MESSAGE, None));
    });

    assert_eq!(spans.len(), 1, "{spans:?}");
    let work = named(&spans, "work");
    assert!(exceptions(work).is_empty(), "{work:?}");
    assert_eq!(work.status, Status::Unset);
}

// @lat: [[tests#Panic exception#Attributes include stacktrace only when captured]]
#[test]
fn attributes_include_stacktrace_only_when_captured() {
    let captured = attributes(MESSAGE, None, &Backtrace::force_capture());
    let disabled = attributes(MESSAGE, None, &Backtrace::disabled());

    assert!(value(&captured, field::EXCEPTION_STACKTRACE).is_some());
    assert_eq!(value(&disabled, field::EXCEPTION_STACKTRACE), None);
}
