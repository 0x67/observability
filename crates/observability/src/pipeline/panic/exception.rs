//! The panic as an `exception` span event, which trace backends list as the span's exception.

use std::backtrace::{Backtrace, BacktraceStatus};

use observability_core::field;
use opentelemetry::{
    KeyValue,
    trace::{Status, TraceContextExt as _},
};
use tracing::Level;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

/// Adds an `exception` event to the current recorded span, or to a new root `panic` span
/// when there is none, and sets that span's status to Error with the panic message.
pub(super) fn record(message: &str) {
    // `add_event` skips the layer filters, so `panic=off` has to be checked here
    if !tracing::enabled!(target: "panic", Level::ERROR) {
        return;
    }
    let current = tracing::Span::current();
    // only a span the OTel layer records has a valid span context
    let span = if current.context().span().span_context().is_valid() {
        current
    } else {
        tracing::error_span!(target: "panic", parent: None, "panic")
    };
    span.add_event("exception", attributes(message, &Backtrace::capture()));
    // orders above the `Error("")` that the `thread panicked` event set, so it replaces it
    span.set_status(Status::error(message.to_owned()));
}

fn attributes(message: &str, backtrace: &Backtrace) -> Vec<KeyValue> {
    // a Rust panic has no exception class
    let mut attributes = vec![
        KeyValue::new(field::EXCEPTION_TYPE, "panic"),
        KeyValue::new(field::EXCEPTION_MESSAGE, message.to_owned()),
    ];
    if backtrace.status() == BacktraceStatus::Captured {
        attributes.push(KeyValue::new(
            field::EXCEPTION_STACKTRACE,
            backtrace.to_string(),
        ));
    }
    attributes
}

#[cfg(test)]
mod tests;
