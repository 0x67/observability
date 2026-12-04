use std::sync::Arc;

#[cfg(feature = "otel")]
use super::otel::OtelProviders;
use super::{
    dropped::{DropCounters, Dropped},
    level::LevelHandle,
    panic::FlushTargets,
};

/// Holds everything whose drop must outlive the process: non-blocking file writer guards,
/// the OTel providers, and the export runtime they run on.
///
/// Bind it for the process lifetime. Discarding it is a compile-time warning, because the
/// log writers stop and the exporters flush the moment it drops:
///
/// ```compile_fail
/// #![deny(unused_must_use)]
/// # use observability::{PipelineConfig, PipelineError, init_pipeline};
/// # fn main() -> Result<(), PipelineError> {
/// # let cfg = PipelineConfig { service_name: "app".into(), level: "info".into(), otlp: None, logging: None, tracing: None, panic_hook: true };
/// init_pipeline(cfg)?;
/// # Ok(())
/// # }
/// ```
///
/// ```no_run
/// #![deny(unused_must_use)]
/// # use observability::{PipelineConfig, PipelineError, init_pipeline};
/// # fn main() -> Result<(), PipelineError> {
/// # let cfg = PipelineConfig { service_name: "app".into(), level: "info".into(), otlp: None, logging: None, tracing: None, panic_hook: true };
/// let _guard = init_pipeline(cfg)?;
/// # Ok(())
/// # }
/// ```
#[must_use = "dropping the guard stops the log writers and flushes the exporters; keep it alive for the process lifetime"]
pub struct PipelineGuard {
    // the log writer guards, which flush their tail on drop, shared with the panic hook
    pub(super) flush: Arc<FlushTargets>,
    pub(super) dropped: DropCounters,
    pub(super) levels: LevelHandle,
    #[cfg(feature = "otel")]
    pub(super) otel: Option<OtelProviders>,
}

impl PipelineGuard {
    /// Spans and log records lost since init: a full queue, a failed export, or a full log
    /// line buffer. Readable without a metrics recorder.
    pub fn dropped(&self) -> Dropped {
        self.dropped.snapshot()
    }

    /// A handle that changes the level of every sink, span export included, at runtime.
    pub fn level_handle(&self) -> LevelHandle {
        self.levels.clone()
    }

    /// What the panic hook flushes, for `init` to add the meter provider to.
    #[cfg(feature = "metrics-otel")]
    pub(crate) fn flush_targets(&self) -> &FlushTargets {
        &self.flush
    }
}

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        // emptied first, so a panic during shutdown skips the flush
        let targets = self.flush.take();
        // providers shut down while the log writers can still print their warnings
        #[cfg(feature = "otel")]
        if let Some(otel) = self.otel.take() {
            otel.shutdown();
        }
        drop(targets);
    }
}
