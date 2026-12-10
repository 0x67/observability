//! `TracingConfig::span_limits` overrides the `OTEL_SPAN_*_COUNT_LIMIT` env vars.
#![cfg(feature = "otel")]

#[path = "support/grpc_collector.rs"]
mod grpc_collector;
#[path = "support/span_text.rs"]
mod span_text;

use std::time::Duration;

use observability::{
    OtlpConfig, OtlpProtocol, PipelineConfig, SpanLimits, TracingConfig, init_pipeline,
};
use opentelemetry::trace::{SpanContext, SpanId, TraceFlags, TraceId, TraceState};
use tracing_opentelemetry::OpenTelemetrySpanExt;

// @lat: [[tests#Span limits#Config limits override env]]
#[test]
fn config_limits_override_env() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe {
        std::env::remove_var("RUST_LOG");
        std::env::set_var("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "3");
        std::env::set_var("OTEL_SPAN_EVENT_COUNT_LIMIT", "2");
        std::env::set_var("OTEL_SPAN_LINK_COUNT_LIMIT", "2");
    }
    let (endpoint, collector) = grpc_collector::start(None, 0);
    let guard = init_pipeline(PipelineConfig {
        service_name: "span-limits".to_owned(),
        otlp: Some(OtlpConfig {
            endpoint,
            protocol: OtlpProtocol::Grpc,
            timeout: Duration::from_secs(5),
            ..Default::default()
        }),
        logging: None,
        tracing: Some(TracingConfig {
            span_limits: SpanLimits {
                attributes: Some(2),
                events: Some(1),
                links: Some(1),
            },
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("pipeline installs");

    let span = tracing::info_span!("limited", a = 1, b = 2, c = 3, d = 4);
    span.in_scope(|| {
        for step in 0..3 {
            tracing::info!(step, "step done");
        }
    });
    for id in 1..=3_u64 {
        span.add_link(SpanContext::new(
            TraceId::from(u128::from(id)),
            SpanId::from(id),
            TraceFlags::SAMPLED,
            true,
            TraceState::default(),
        ));
    }
    drop(span);
    drop(guard);

    let received = collector.received_text();
    let [span] = span_text::named(&received, "limited")[..] else {
        panic!("one span named limited: {received}");
    };
    // the span's own attributes print before its events and links
    let attributes = span
        .split("dropped_attributes_count")
        .next()
        .unwrap_or_default();
    assert_eq!(attributes.matches("KeyValue {").count(), 2, "{span}");
    assert!(span.contains("dropped_events_count: 2"), "{span}");
    assert!(span.contains("dropped_links_count: 2"), "{span}");
}
