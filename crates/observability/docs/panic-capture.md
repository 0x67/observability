# Panic capture

After a successful install, `init_pipeline` sets a process panic hook. Each panic then becomes
one `error` event with target `panic` and the message `thread panicked`, sent to every sink:

| Field | Value |
| --- | --- |
| `exception.message` | the panic message: a `&str` or `String` payload, else `Box<dyn Any>` |
| `code.file.path`, `code.line.number`, `code.column.number` | where the panic happened |
| `thread.name` | the panicking thread's name, or `<unnamed>` |

With `tracing` set, the hook also records the panic as a span event named `exception`, which
trace backends list as the span's exception. It holds `exception.type` = `panic`,
`exception.message`, the panic's `code.file.path`, `code.line.number`, and `code.column.number`,
and `exception.stacktrace` when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` turns on backtrace
capture. The event goes to the span the panicking thread is in, when the trace layer records
that span, and the hook sets the span's status to Error with the panic message. A panic outside
any recorded span gets its own root span named `panic`, with target `panic`, that holds the
exception. A bunyan sink prints `[PANIC - START]` and `[PANIC - END]` lines for that span.

The `thread panicked` event is the same either way and reaches the log sinks and the OTLP log
exporter, so each panic is logged once. The trace layer leaves out every event with target
`panic`, an app's own included. On a span, the trace layer would add the hook's own
`code.file.path` and `code.line.number` after the event's fields, and backends keep the last
value, so the panic's location would be lost. The `exception` event is the span's one record of
the panic.

After the event, the hook calls the hook that was set before `init_pipeline`, so the default
stderr message and a crash reporter's hook still run. A hook set after init replaces this one.
`panic_hook: false` (`panic_hook = false` in a config file) leaves the process hook alone, and
a failed init never changes it.

```rust
use observability::{PipelineConfig, init_pipeline};

// the app's own crash reporter stays the only panic hook
let _guard = init_pipeline(PipelineConfig {
    panic_hook: false,
    ..Default::default()
})?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

In a `panic = "abort"` build the guard's drop never runs. There the hook first flushes the OTel
providers on a helper thread, waiting at most `OtlpConfig::timeout`, then flushes the log
writers, and only then calls the earlier hook, which aborts. A panic on an export or log writer
thread skips the flush, since the flush would wait on that thread's own work. An unwind build
doesn't flush in the hook: there a panic usually ends one thread or task, and a panic that ends
`main` unwinds through the guard, whose drop exports the last batch.

The flush covers the OTLP meter provider only when `init` built it. A service that calls
`init_pipeline` and `init_metrics` separately gets the span and log flush without the metric
flush.

The event goes through the sinks' level filters like any other, so `RUST_LOG=info,panic=off`
drops it from every sink, and the hook then doesn't record the exception or open a `panic` span.
The earlier hook and the abort flush still run. `EnvFilter` matches a target by prefix, so
`panic=off` also turns off targets such as a crate named `panic_report`.

Errors other than panics follow the trace layer's rules. Inside a recorded span, an event with
an `error` field and no message, such as `tracing::error!(error = %e)`, becomes an `exception`
event with `exception.message`, and the span's status becomes Error. `#[tracing::instrument(err)]`
emits that event in the function's own span when it returns `Err`. An event with a message, such
as `tracing::error!(error = %e, "load failed")`, stays an event named `load failed` with an
`error` attribute, and its `ERROR` level sets the span's status to Error. An event outside any
span is a log record only.

```rust
use std::io;

// on `Err`, an `exception` event in this function's span
#[tracing::instrument(err)]
fn load(path: &str) -> io::Result<String> {
    std::fs::read_to_string(path)
}

tracing::info_span!("refresh").in_scope(|| {
    if let Err(e) = load("app.toml") {
        // an `exception` event on `refresh`
        tracing::error!(error = %e);
    }
});

tracing::info_span!("reload").in_scope(|| {
    if let Err(e) = load("app.toml") {
        // an event named `load failed` on `reload`, which is now in error
        tracing::error!(error = %e, "load failed");
    }
});
```

`examples/panic_abort.rs` panics on a worker thread under the release profile, which sets
`panic = "abort"`, and `tests/panic_abort.rs` checks that its last event and its panic record
reach an OTLP/HTTP collector before the process aborts. Build the example first:
`cargo build --release -p observability --example panic_abort --features otel-logs`, then
`cargo nextest run -p observability --features otel-logs --test panic_abort --run-ignored only`.
