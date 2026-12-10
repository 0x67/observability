//! The panic hook: each panic becomes one `error` event and, with a tracer provider, an
//! `exception` span event. A `panic = "abort"` build flushes the OTel providers and log
//! writers before the process ends.

use std::{
    mem,
    panic::{self, Location, PanicHookInfo},
    sync::{Arc, Mutex, PoisonError, TryLockError, mpsc},
    thread,
    time::Duration,
};

use observability_core::field;
#[cfg(feature = "otel-logs")]
use opentelemetry_sdk::logs::SdkLoggerProvider;
#[cfg(feature = "metrics-otel")]
use opentelemetry_sdk::metrics::SdkMeterProvider;
#[cfg(feature = "otel")]
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::Level;
use tracing_appender::non_blocking::WorkerGuard;

#[cfg(feature = "otel")]
use super::filter::EXPORTER_THREADS;
#[cfg(feature = "otel")]
use crate::error::Signal;

/// The worker thread name `tracing-appender` gives every non-blocking writer.
const WRITER_THREAD: &str = "tracing-appender";

/// Runs the providers' flush, so the panicking thread can stop waiting at the timeout.
const FLUSH_THREAD: &str = "observability-panic-flush";

/// What a panic in a `panic = "abort"` build flushes. The pipeline guard empties it on
/// drop, so a later panic finds nothing to flush.
pub(crate) struct FlushTargets(Mutex<Targets>);

/// The log writers, clones of the OTel providers, and how long a flush waits for them.
#[derive(Default)]
pub(super) struct Targets {
    pub(super) writers: Vec<WorkerGuard>,
    pub(super) providers: Providers,
    /// `OtlpConfig::timeout`, zero without OTLP
    pub(super) timeout: Duration,
}

#[derive(Default)]
pub(super) struct Providers {
    #[cfg(feature = "otel")]
    pub(super) tracer: Option<SdkTracerProvider>,
    #[cfg(feature = "otel-logs")]
    pub(super) logger: Option<SdkLoggerProvider>,
    #[cfg(feature = "metrics-otel")]
    meter: Option<SdkMeterProvider>,
}

impl Providers {
    /// Exports what each provider holds. The SDK bounds each call at 5 s.
    fn force_flush(&self) {
        #[cfg(feature = "otel")]
        if let Some(tracer) = &self.tracer
            && let Err(error) = tracer.force_flush()
        {
            tracing::warn!(signal = %Signal::Traces, %error, "OTLP provider flush failed");
        }
        #[cfg(feature = "otel-logs")]
        if let Some(logger) = &self.logger
            && let Err(error) = logger.force_flush()
        {
            tracing::warn!(signal = %Signal::Logs, %error, "OTLP provider flush failed");
        }
        #[cfg(feature = "metrics-otel")]
        if let Some(meter) = &self.meter
            && let Err(error) = meter.force_flush()
        {
            tracing::warn!(%error, "OTLP metrics provider flush failed");
        }
    }
}

impl FlushTargets {
    pub(super) fn new(targets: Targets) -> Self {
        Self(Mutex::new(targets))
    }

    /// Adds the meter provider, which `init` builds after the pipeline.
    #[cfg(feature = "metrics-otel")]
    pub(crate) fn set_meter(&self, meter: SdkMeterProvider) {
        let mut targets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        targets.providers.meter = Some(meter);
    }

    /// Whether the pipeline built a tracer provider.
    #[cfg(feature = "otel")]
    fn has_tracer(&self) -> bool {
        let targets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        targets.providers.tracer.is_some()
    }

    /// Empties the targets and returns what they held.
    pub(super) fn take(&self) -> Targets {
        mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Flushes the providers on a helper thread, waiting at most the timeout, then drops the
    /// writer guards on this thread, which writes their queued lines.
    fn flush(&self) {
        let targets = match self.0.try_lock() {
            Ok(mut targets) => mem::take(&mut *targets),
            Err(TryLockError::Poisoned(poisoned)) => mem::take(&mut *poisoned.into_inner()),
            // held by this thread, which panicked inside `take` or `set_meter`, or by a guard
            // drop on another thread; waiting could deadlock
            Err(TryLockError::WouldBlock) => return,
        };
        let Targets {
            writers,
            providers,
            timeout,
        } = targets;

        let (done, finished) = mpsc::channel();
        let helper = thread::Builder::new()
            .name(FLUSH_THREAD.to_owned())
            .spawn(move || {
                providers.force_flush();
                // fails only when the panicking thread stopped waiting
                let _ = done.send(());
            });
        // without a helper the providers stay unflushed, and the writers still flush
        if helper.is_ok() {
            // a timeout or a panic on the helper ends the wait the same way
            let _ = finished.recv_timeout(timeout);
        }
        drop(writers);
    }
}

/// Records each panic as an event, flushes in an abort build, then calls the earlier hook.
pub(super) fn install(targets: Arc<FlushTargets>) {
    // exceptions go to spans only when the pipeline built a tracer provider
    #[cfg(feature = "otel")]
    let traced = targets.has_tracer();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let message = panic_message(info);
        record(info, message);
        #[cfg(feature = "otel")]
        if traced {
            exception::record(message, info.location());
        }
        // an unwinding panic usually ends one thread or task, and the guard's drop still
        // exports the last batch; an abort never reaches that drop
        if cfg!(panic = "abort") && !on_export_or_writer_thread() {
            targets.flush();
        }
        previous(info);
    }));
}

/// The `&str` or `String` payload, else `Box<dyn Any>`.
fn panic_message<'a>(info: &'a PanicHookInfo<'_>) -> &'a str {
    let payload = info.payload();
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Box<dyn Any>")
}

fn record(info: &PanicHookInfo<'_>, message: &str) {
    let location = info.location();
    let thread = thread::current();
    // `error!` with a target reads a leading `{ CONST } = value` as format arguments;
    // `event!` passes it on as a field
    tracing::event!(
        target: "panic",
        Level::ERROR,
        { field::EXCEPTION_MESSAGE } = message,
        { field::CODE_FILE_PATH } = location.map(Location::file),
        { field::CODE_LINE_NUMBER } = location.map(Location::line),
        { field::CODE_COLUMN_NUMBER } = location.map(Location::column),
        { field::THREAD_NAME } = thread.name().unwrap_or("<unnamed>"),
        "thread panicked",
    );
}

/// Whether this thread exports or writes logs. A flush there would wait on the thread's own
/// work until the timeout.
fn on_export_or_writer_thread() -> bool {
    let current = thread::current();
    let Some(name) = current.name() else {
        return false;
    };
    #[cfg(feature = "otel")]
    if EXPORTER_THREADS.contains(&name) {
        return true;
    }
    name == WRITER_THREAD
}

#[cfg(feature = "otel")]
mod exception;
#[cfg(test)]
mod tests;
