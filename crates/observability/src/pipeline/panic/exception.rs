//! The panic as an `exception` span event, which trace backends list as the span's exception.

use std::{
    backtrace::{Backtrace, BacktraceStatus},
    panic::Location,
};

use observability_core::field;
use opentelemetry::{
    KeyValue,
    trace::{Status, TraceContextExt as _},
};
use tracing::Level;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

/// Adds an `exception` event to the current recorded span, or to a new root `panic` span
/// when there is none, and sets that span's status to Error with the panic message.
pub(super) fn record(message: &str, location: Option<&Location<'_>>) {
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
    span.add_event(
        "exception",
        attributes(message, location, &Backtrace::capture()),
    );
    // orders above the `Error("")` that an earlier `ERROR` event in the span set, so it
    // replaces it
    span.set_status(Status::error(message.to_owned()));
}

fn attributes(
    message: &str,
    location: Option<&Location<'_>>,
    backtrace: &Backtrace,
) -> Vec<KeyValue> {
    // a Rust panic has no exception class
    let mut attributes = vec![
        KeyValue::new(field::EXCEPTION_TYPE, "panic"),
        KeyValue::new(field::EXCEPTION_MESSAGE, message.to_owned()),
    ];
    if let Some(location) = location {
        attributes.extend([
            KeyValue::new(field::CODE_FILE_PATH, location.file().to_owned()),
            KeyValue::new(field::CODE_LINE_NUMBER, i64::from(location.line())),
            KeyValue::new(field::CODE_COLUMN_NUMBER, i64::from(location.column())),
        ]);
    }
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
