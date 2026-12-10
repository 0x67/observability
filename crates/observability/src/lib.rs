#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]
//! Tracing + metrics backend wiring over the `observability-core` gate.
//!
//! Two independent subsystems that share nothing at runtime except one `OtlpConfig`:
//!
//! - subscriber pipeline: one `tracing_subscriber::Registry`, logging fan-out over N sinks
//!   plus a single tracing OTLP sink (`pipeline`).
//! - metrics recorder: a separate `metrics` global recorder, Prometheus pull or OTLP bridge,
//!   flipping the `observability-core` gate on install (`metrics`).
//!
//! `init` is the thin convenience that runs both. See module docs for each subsystem.

mod config;
mod error;
mod metrics;
mod otlp;
mod pipeline;
#[cfg(feature = "otel")]
pub mod propagation;
mod redact;

pub use config::{
    ExportBatch, LineQueue, LogFormat, LogSink, LogSinkKind, LoggingConfig, MetricsConfig,
    MetricsExporter, OtlpMetricsConfig, Overflow, PipelineConfig, PrometheusConfig,
    PrometheusHistograms, Rotation, SpanLimits, TracingConfig,
};
#[cfg(feature = "otel")]
pub use error::PropagationError;
pub use error::{LevelError, MetricsError, OtlpError, PipelineError, Signal};
pub use metrics::{MetricsGuard, init_metrics};
#[cfg(feature = "runtime-metrics")]
pub use metrics::{RuntimeMetricsGuard, observe_runtime};
// hot-path gate lives in the leaf crate; re-export so a binary drives it through `observability`.
pub use observability_core;
pub use observability_core::{metrics_enabled, set_metrics_enabled};
pub use otlp::{
    ClientCert, OtlpCompression, OtlpConfig, OtlpEnvHeaders, OtlpProtocol, OtlpTemporality,
    OtlpTls, TlsRoots,
};
pub use pipeline::{Dropped, LevelHandle, PipelineGuard, init_pipeline};

/// Internals that `benches/level_filter.rs` measures. Not public API, and no semver promise.
#[doc(hidden)]
pub mod __bench {
    pub use crate::pipeline::SinkFilter;
}

#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
pub struct RootReadmeDoctests;

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

// the pages the READMEs link to; each Rust example in them compiles as a doctest
#[cfg(doctest)]
#[doc = include_str!("../../../docs/published-libraries.md")]
#[doc = include_str!("../docs/configuration.md")]
#[doc = include_str!("../docs/delivery-limits.md")]
#[doc = include_str!("../docs/logging.md")]
#[doc = include_str!("../docs/metrics.md")]
#[doc = include_str!("../docs/otlp.md")]
#[doc = include_str!("../docs/panic-capture.md")]
#[doc = include_str!("../docs/redaction.md")]
#[doc = include_str!("../docs/tracing.md")]
pub struct DocsPageDoctests;

/// Both subsystems in one value. `metrics` is optional so a build can run logging + tracing
/// without a recorder. The default is the default pipeline with no metrics recorder.
#[derive(Default)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, deny_unknown_fields))]
pub struct ObsConfig {
    pub pipeline: PipelineConfig,
    pub metrics: Option<MetricsConfig>,
}

/// Held for the process lifetime. Drop shuts the metrics recorder down first (gate off,
/// final metric export), then the pipeline (final span and log export, file writer flush).
#[must_use = "dropping the guard stops the log writers and flushes the exporters; keep it alive for the process lifetime"]
pub struct ObsGuard {
    // declared first so it drops first: the log sinks still print metric shutdown warnings
    pub metrics: Option<MetricsGuard>,
    pub pipeline: PipelineGuard,
}

/// Bring up both subsystems: pipeline first (so a metrics warning is itself logged), then
/// metrics sharing the pipeline's `OtlpConfig` and service name.
///
/// A pipeline failure is fatal and returned. A metrics failure is downgraded to a
/// `tracing::warn!` and `metrics: None`, never taking down logging or tracing, unless
/// [`MetricsConfig::required`] is set.
///
/// # Errors
///
/// Returns the [`PipelineError`] of a pipeline that fails to come up, and
/// [`PipelineError::Metrics`] for a required recorder that fails to install.
pub fn init(cfg: ObsConfig) -> Result<ObsGuard, PipelineError> {
    // clone the two values metrics needs before the pipeline config is moved into init.
    let service_name = cfg.pipeline.service_name.clone();
    let otlp = cfg.pipeline.otlp.clone();

    let pipeline = init_pipeline(cfg.pipeline)?;

    let metrics = match cfg.metrics {
        Some(mcfg) => {
            let required = mcfg.required;
            match init_metrics(mcfg, otlp.as_ref(), &service_name) {
                Ok(guard) => Some(guard),
                Err(e) if required => {
                    // logged here while the pipeline guard still holds the sinks; the return
                    // drops it, which flushes and stops them
                    tracing::error!(error = %e, "required metrics recorder failed to install");
                    return Err(PipelineError::Metrics(e));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "metrics init failed, running without metrics");
                    None
                }
            }
        }
        None => None,
    };

    // the panic hook flushes the meter provider too, which only exists from here on
    #[cfg(feature = "metrics-otel")]
    if let Some(meter) = metrics.as_ref().and_then(MetricsGuard::otlp_provider) {
        pipeline.flush_targets().set_meter(meter.clone());
    }

    Ok(ObsGuard { metrics, pipeline })
}
