//! Span and log exporters for the bounded processor tests, with a probe that reads what
//! they received.

use std::sync::{
    Arc, Mutex, PoisonError, RwLock, RwLockWriteGuard,
    atomic::{AtomicUsize, Ordering},
};

#[cfg(feature = "otel-logs")]
use opentelemetry_sdk::logs::{LogBatch, LogExporter};
use opentelemetry_sdk::{
    Resource,
    error::{OTelSdkError, OTelSdkResult},
    trace::{SpanData, SpanExporter},
};

/// What an exporter's first export does; every later export succeeds.
#[derive(Clone, Copy, Debug)]
pub(in crate::pipeline) enum FirstExport {
    Succeed,
    /// Waits while the test holds [`Probe::close_gate`].
    WaitForGate,
    Fail,
}

/// The test's view of an exporter: items in successful exports and the last resource set.
#[derive(Clone, Debug, Default)]
pub(in crate::pipeline) struct Probe {
    gate: Arc<RwLock<()>>,
    exported: Arc<AtomicUsize>,
    resource: Arc<Mutex<Option<Resource>>>,
}

impl Probe {
    pub(in crate::pipeline) fn close_gate(&self) -> RwLockWriteGuard<'_, ()> {
        self.gate.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(in crate::pipeline) fn exported(&self) -> usize {
        self.exported.load(Ordering::Relaxed)
    }

    pub(in crate::pipeline) fn resource(&self) -> Option<Resource> {
        self.resource
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    // what every exporter does per export call; `Err` fails that export
    fn export(&self, first: FirstExport, calls: &AtomicUsize, items: usize) -> OTelSdkResult {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            match first {
                FirstExport::Succeed => {}
                FirstExport::WaitForGate => {
                    drop(self.gate.read().unwrap_or_else(PoisonError::into_inner));
                }
                FirstExport::Fail => {
                    return Err(OTelSdkError::InternalFailure("test export failure".into()));
                }
            }
        }
        self.exported.fetch_add(items, Ordering::Relaxed);
        Ok(())
    }

    fn set_resource(&self, resource: &Resource) {
        *self.resource.lock().unwrap_or_else(PoisonError::into_inner) = Some(resource.clone());
    }
}

#[derive(Debug)]
pub(in crate::pipeline) struct TestSpanExporter {
    first: FirstExport,
    calls: AtomicUsize,
    probe: Probe,
}

impl TestSpanExporter {
    pub(in crate::pipeline) fn new(first: FirstExport, probe: &Probe) -> Self {
        Self {
            first,
            calls: AtomicUsize::new(0),
            probe: probe.clone(),
        }
    }
}

impl SpanExporter for TestSpanExporter {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        self.probe.export(self.first, &self.calls, batch.len())
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.probe.set_resource(resource);
    }
}

#[cfg(feature = "otel-logs")]
#[derive(Debug)]
pub(in crate::pipeline) struct TestLogExporter {
    first: FirstExport,
    calls: AtomicUsize,
    probe: Probe,
}

#[cfg(feature = "otel-logs")]
impl TestLogExporter {
    pub(in crate::pipeline) fn new(first: FirstExport, probe: &Probe) -> Self {
        Self {
            first,
            calls: AtomicUsize::new(0),
            probe: probe.clone(),
        }
    }
}

#[cfg(feature = "otel-logs")]
impl LogExporter for TestLogExporter {
    async fn export(&self, batch: LogBatch<'_>) -> OTelSdkResult {
        self.probe
            .export(self.first, &self.calls, batch.iter().count())
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.probe.set_resource(resource);
    }
}
