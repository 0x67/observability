# Tracing

Span levels, sampling and trace context propagation in the `observability` crate.

## Tracing level and sampling

`TracingConfig::level` filters exported spans. Without it, the pipeline `level` applies, and a
set `RUST_LOG` overrides both, as it does for every sink.

`TracingConfig::sample_ratio` samples root spans with that probability; a child follows its
parent's decision, remote parents included. Init rejects a NaN ratio, or one outside
`0.0..=1.0`, with `PipelineError::SampleRatio`. With no ratio the SDK default sampler stays. It
reads `OTEL_TRACES_SAMPLER`, which keeps the other samplers available.

`TracingConfig::span_limits` caps the attributes, events and links one span keeps; the SDK
drops the rest and exports how many it dropped. Each cap left `None` comes from
`OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT`, `OTEL_SPAN_EVENT_COUNT_LIMIT` or `OTEL_SPAN_LINK_COUNT_LIMIT`,
and is 128 when that is unset too.

## Trace context propagation

With tracing on, `init` sets the W3C trace context propagator as the process-wide OTel text map
propagator, so OTel-aware HTTP and gRPC middleware works without setup. It replaces a
propagator set before `init`; a propagator set after `init` wins. `observability::propagation`
reads and writes `traceparent` and `tracestate` as plain string pairs, with no
`opentelemetry` dependency:

```rust,no_run
use observability::{
    PropagationError,
    propagation::{set_parent_from_headers, trace_headers},
};

fn handle(incoming: &[(&str, &str)]) -> Result<Vec<(String, String)>, PropagationError> {
    let span = tracing::info_span!("handle_request");
    // set the remote parent before the span is entered or its headers are read
    set_parent_from_headers(&span, incoming.iter().copied())?;
    let _entered = span.enter();

    // headers for an outgoing call made inside this span
    Ok(trace_headers(&span))
}
```

Header names match in any case. Without a valid `traceparent`, the span keeps its local parent
and the call returns `Ok`. Entering the span or reading its headers starts its OTel context and
fixes its parent, so a later `set_parent_from_headers` returns
`PropagationError::AlreadyStarted`. Baggage and other propagators are not covered.

For one service's call to another, open a client span around the outgoing request and a server
span around the incoming one:

```rust,no_run
use observability::{
    PropagationError,
    observability_core::field,
    propagation::{set_parent_from_headers, trace_headers},
};

// the caller; `send` is the app's HTTP client call and returns the status code
fn get_quote(url: &str, host: &str, send: impl FnOnce(&[(String, String)]) -> u16) {
    let span = tracing::info_span!(
        "GET",
        otel.kind = "client",
        { field::HTTP_REQUEST_METHOD } = "GET",
        { field::URL_FULL } = url,
        { field::SERVER_ADDRESS } = host,
        { field::HTTP_RESPONSE_STATUS_CODE } = tracing::field::Empty,
    );
    let headers = trace_headers(&span);
    let status = send(&headers);
    span.record(field::HTTP_RESPONSE_STATUS_CODE, status);
}

// the called service
fn serve_quote(incoming: &[(&str, &str)]) -> Result<(), PropagationError> {
    let span = tracing::info_span!(
        "GET /quote",
        otel.kind = "server",
        { field::HTTP_ROUTE } = "/quote",
    );
    set_parent_from_headers(&span, incoming.iter().copied())?;
    let _entered = span.enter();
    Ok(())
}
```

The trace layer reads `otel.kind` as the span kind and doesn't export it as an attribute, so
`field` has no constant for it. SigNoz lists client spans that have `server.address` and
`url.full` on its [External API](https://signoz.io/docs/external-api-monitoring/setup/) page, and
a service map links the two services through the server span's parent. A service whose HTTP
client or server middleware already opens these spans doesn't need its own.
