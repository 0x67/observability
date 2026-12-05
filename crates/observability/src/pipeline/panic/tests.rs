use std::{
    any::Any,
    cell::RefCell,
    collections::BTreeMap,
    fmt,
    io::{self, Write},
    panic::{self, AssertUnwindSafe},
    sync::{Arc, Mutex, Once, PoisonError},
    thread,
    time::{Duration, Instant},
};

#[cfg(feature = "otel-logs")]
use opentelemetry::logs::{Logger as _, LoggerProvider as _};
#[cfg(feature = "otel")]
use opentelemetry::trace::{Span as _, Tracer as _, TracerProvider as _};
#[cfg(feature = "otel-logs")]
use opentelemetry_sdk::logs::SdkLoggerProvider;
#[cfg(feature = "otel")]
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::{
    Dispatch, Event, Level, Subscriber, dispatcher,
    field::{Field, Visit},
};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    Layer, Registry,
    layer::{Context, SubscriberExt},
};

#[cfg(feature = "otel")]
use super::Providers;
use super::{FlushTargets, Targets, install, on_export_or_writer_thread};
#[cfg(feature = "otel-logs")]
use crate::pipeline::bounded::{bounded_log_chain, test_exporters::TestLogExporter};
use crate::pipeline::filter::tests::dispatch_lock;
#[cfg(feature = "otel")]
use crate::{
    config::ExportBatch,
    pipeline::{
        bounded::{
            bounded_span_chain,
            test_exporters::{FirstExport, Probe, TestSpanExporter},
        },
        dropped::DropCounters,
    },
};

const LINE: &str = "queued line\n";
// long enough that a line is still being written when the flush starts
const WRITE_DELAY: Duration = Duration::from_millis(100);

/// What a panic left on its thread, in the order it happened.
#[derive(Debug)]
enum Seen {
    /// An event with target `panic`, its fields by name.
    Event {
        level: Level,
        fields: BTreeMap<String, String>,
    },
    /// The hook set before `install` ran, for a panic at this location.
    EarlierHook { line: u32, column: u32 },
}

thread_local! {
    static SEEN: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
}

/// Captures every event with target `panic` into this thread's `SEEN`.
struct Capture;

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() != "panic" {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        SEEN.with_borrow_mut(|seen| {
            seen.push(Seen::Event {
                level: *event.metadata().level(),
                fields: fields.0,
            });
        });
    }
}

#[derive(Default)]
struct Fields(BTreeMap<String, String>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

/// Sets a hook that notes each panic in `SEEN`, then installs the pipeline hook over it,
/// once per test process: the hook is process-wide, so every test shares this chain.
fn install_hooks() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let default = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if let Some(location) = info.location() {
                SEEN.with_borrow_mut(|seen| {
                    seen.push(Seen::EarlierHook {
                        line: location.line(),
                        column: location.column(),
                    });
                });
            }
            default(info);
        }));
        install(Arc::new(FlushTargets::new(Targets::default())));
    });
}

/// Runs `body` on a new thread, named `name` when given, under a dispatcher that captures
/// panic events, and returns what that thread saw. Counting per thread keeps panics from
/// other tests out.
fn on_thread(name: Option<&str>, body: impl FnOnce() + Send + 'static) -> Vec<Seen> {
    install_hooks();
    let _dispatch = dispatch_lock();
    let builder = match name {
        Some(name) => thread::Builder::new().name(name.to_owned()),
        None => thread::Builder::new(),
    };
    builder
        .spawn(|| {
            let dispatch = Dispatch::new(Registry::default().with(Capture));
            dispatcher::with_default(&dispatch, body);
            SEEN.take()
        })
        .expect("the test thread starts")
        .join()
        .expect("every panic is caught on the test thread")
}

/// Panics with `payload` and catches the panic.
fn caught<P: Any + Send + 'static>(payload: P) {
    let result = panic::catch_unwind(AssertUnwindSafe(move || panic::panic_any(payload)));
    assert!(result.is_err(), "panic_any panics");
}

/// Output whose every write takes `WRITE_DELAY`.
#[derive(Clone, Default)]
struct SlowOutput(Arc<Mutex<Vec<u8>>>);

impl Write for SlowOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        thread::sleep(WRITE_DELAY);
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(feature = "otel")]
impl SlowOutput {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}

/// A non-blocking writer over `output` with `LINE` queued, as the guard that flushes it.
fn queued_line(output: &SlowOutput) -> WorkerGuard {
    let (mut writer, guard) = tracing_appender::non_blocking(output.clone());
    writer
        .write_all(LINE.as_bytes())
        .expect("the writer accepts the line");
    guard
}

/// A batch that waits an hour, so an item stays queued until a flush.
#[cfg(feature = "otel")]
fn held_batch() -> ExportBatch {
    ExportBatch {
        delay: Duration::from_secs(3600),
        ..ExportBatch::default()
    }
}

/// A tracer provider over the pipeline's bounded chain with one span queued.
#[cfg(feature = "otel")]
fn span_queued(first: FirstExport, probe: &Probe) -> SdkTracerProvider {
    let exporter = TestSpanExporter::new(first, probe);
    let provider = SdkTracerProvider::builder()
        .with_span_processor(bounded_span_chain(
            exporter,
            &held_batch(),
            &DropCounters::default(),
        ))
        .build();
    provider.tracer("panic-test").start("span").end();
    provider
}

/// A logger provider over the pipeline's bounded chain with one record queued.
#[cfg(feature = "otel-logs")]
fn record_queued(probe: &Probe) -> SdkLoggerProvider {
    let exporter = TestLogExporter::new(FirstExport::Succeed, probe);
    let provider = SdkLoggerProvider::builder()
        .with_log_processor(bounded_log_chain(
            exporter,
            &held_batch(),
            &DropCounters::default(),
        ))
        .build();
    let logger = provider.logger("panic-test");
    logger.emit(logger.create_log_record());
    provider
}

// @lat: [[tests#Panic hook#Panic payload becomes error event]]
#[test]
fn panic_payload_becomes_error_event() {
    let rows = [
        (
            "boom",
            "panic-test",
            on_thread(Some("panic-test"), || caught("boom")),
        ),
        (
            "boom",
            "panic-test",
            on_thread(Some("panic-test"), || caught(String::from("boom"))),
        ),
        (
            "Box<dyn Any>",
            "panic-test",
            on_thread(Some("panic-test"), || caught(7_u32)),
        ),
        ("boom", "<unnamed>", on_thread(None, || caught("boom"))),
    ];

    for (message, thread, seen) in rows {
        let events: Vec<_> = seen
            .iter()
            .filter_map(|seen| match seen {
                Seen::Event { level, fields } => Some((*level, fields)),
                Seen::EarlierHook { .. } => None,
            })
            .collect();
        let Some((line, column)) = seen.iter().find_map(|seen| match seen {
            Seen::EarlierHook { line, column } => Some((*line, *column)),
            Seen::Event { .. } => None,
        }) else {
            panic!("the earlier hook saw the panic: {seen:?}");
        };
        let expected = BTreeMap::from(
            [
                ("code.column.number", column.to_string()),
                ("code.file.path", file!().to_owned()),
                ("code.line.number", line.to_string()),
                ("exception.message", message.to_owned()),
                ("message", "thread panicked".to_owned()),
                ("thread.name", thread.to_owned()),
            ]
            .map(|(name, value)| (name.to_owned(), value)),
        );
        assert_eq!(events, [(Level::ERROR, &expected)], "{message} on {thread}");
    }
}

// @lat: [[tests#Panic hook#Earlier hook runs after event]]
#[test]
fn earlier_hook_runs_after_event() {
    let seen = on_thread(Some("panic-test"), || {
        caught("first");
        caught("second");
    });

    assert!(
        matches!(
            seen.as_slice(),
            [
                Seen::Event { .. },
                Seen::EarlierHook { .. },
                Seen::Event { .. },
                Seen::EarlierHook { .. },
            ]
        ),
        "{seen:?}"
    );
}

// @lat: [[tests#Panic hook#Flush exports queued records and writer lines]]
#[cfg(feature = "otel-logs")]
#[test]
fn flush_exports_queued_records_and_writer_lines() {
    let (spans, logs) = (Probe::default(), Probe::default());
    // held here, so the flush's clones aren't the last and their drop doesn't export
    let (tracer, logger) = (
        span_queued(FirstExport::Succeed, &spans),
        record_queued(&logs),
    );
    let output = SlowOutput::default();
    let targets = FlushTargets::new(Targets {
        providers: Providers {
            tracer: Some(tracer.clone()),
            logger: Some(logger.clone()),
            #[cfg(feature = "metrics-otel")]
            meter: None,
        },
        timeout: Duration::from_secs(5),
        // last, so the line is still being written when the flush starts
        writers: vec![queued_line(&output)],
    });

    targets.flush();

    assert_eq!((spans.exported(), logs.exported()), (1, 1));
    assert_eq!(output.text(), LINE);
    drop((tracer, logger));
}

// @lat: [[tests#Panic hook#Flush waits at most the timeout]]
#[cfg(feature = "otel")]
#[test]
fn flush_waits_at_most_the_timeout() {
    let probe = Probe::default();
    let output = SlowOutput::default();
    let targets = FlushTargets::new(Targets {
        providers: Providers {
            tracer: Some(span_queued(FirstExport::WaitForGate, &probe)),
            #[cfg(feature = "otel-logs")]
            logger: None,
            #[cfg(feature = "metrics-otel")]
            meter: None,
        },
        // shorter than `WRITE_DELAY`, so only dropping the writer finishes the line in time
        timeout: Duration::from_millis(50),
        writers: vec![queued_line(&output)],
    });
    let gate = probe.close_gate();

    let started = Instant::now();
    targets.flush();
    let took = started.elapsed();

    assert!(took < Duration::from_millis(500), "{took:?}");
    assert_eq!(probe.exported(), 0, "the export still waits at the gate");
    assert_eq!(output.text(), LINE);
    drop(gate);
}

// @lat: [[tests#Panic hook#Flush skips while targets are locked]]
#[test]
fn flush_skips_while_targets_are_locked() {
    let output = SlowOutput::default();
    let targets = FlushTargets::new(Targets {
        writers: vec![queued_line(&output)],
        ..Targets::default()
    });

    let held = targets
        .0
        .lock()
        .expect("no test panics while holding the lock");
    targets.flush();
    drop(held);

    assert_eq!(
        targets.take().writers.len(),
        1,
        "the writer is still a target"
    );
}

// @lat: [[tests#Panic hook#Export and writer threads skip flush]]
#[test]
fn export_and_writer_threads_skip_flush() {
    let check_on = |name: &str| {
        thread::Builder::new()
            .name(name.to_owned())
            .spawn(on_export_or_writer_thread)
            .expect("the test thread starts")
            .join()
            .expect("the check doesn't panic")
    };

    #[cfg(feature = "otel")]
    for name in ["observability-otlp", "OpenTelemetry.Traces.BatchProcessor"] {
        assert!(check_on(name), "{name}");
    }
    assert!(check_on("tracing-appender"));
    assert!(!check_on("app"));
}

// @lat: [[tests#Panic hook#Flush after take returns at once]]
#[test]
fn flush_after_take_returns_at_once() {
    let output = SlowOutput::default();
    let targets = FlushTargets::new(Targets {
        writers: vec![queued_line(&output)],
        ..Targets::default()
    });
    let taken = targets.take();

    let started = Instant::now();
    targets.flush();
    let took = started.elapsed();

    assert!(took < Duration::from_millis(50), "{took:?}");
    drop(taken);
}
