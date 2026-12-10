//! Subscriber subsystem: one `tracing_subscriber::Registry` fusing a logging fan-out
//! (N sinks at once) with a single tracing OTLP sink.
//!
//! Logging fans out to every configured sink (stdout, rolling file, OTLP-log bridge),
//! each with its own format and level filter; every non-blocking file sink hands back a
//! `WorkerGuard` retained in `PipelineGuard` so tail lines flush on shutdown. Tracing is a
//! single OTLP span sink by design, never fanned out, never on disk. Both read transport
//! from the shared `OtlpConfig`; that is the only runtime coupling with the metrics recorder.

use std::{sync::Arc, time::Duration};

use tracing_subscriber::{Layer, Registry, layer::SubscriberExt, util::SubscriberInitExt};

#[cfg(feature = "otel")]
use self::otel::otel_layers;
#[cfg(feature = "bunyan")]
use self::sinks::bunyan_storage_layer;
use self::{
    dropped::DropCounters,
    level::Levels,
    panic::{FlushTargets, Targets},
    sinks::{log_layer, rolling_appender},
    writer::sink_writer,
};
use crate::{
    config::{LogSink, LogSinkKind, PipelineConfig},
    error::PipelineError,
};

#[cfg(feature = "otel")]
mod bounded;
mod dropped;
mod filter;
mod guard;
mod level;
#[cfg(feature = "otel")]
mod otel;
mod panic;
mod sinks;
mod writer;

pub use dropped::Dropped;
pub use guard::PipelineGuard;
pub use level::{LevelHandle, SinkFilter};

type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync>;

/// Build every layer, then install them as the global default via `try_init`.
///
/// With `panic_hook` on, a successful install also sets a process panic hook that records
/// each panic as an `error` event and then calls the hook set before it.
///
/// With tracing on, a successful install also sets the W3C trace context propagator as the
/// process-wide OTel text map propagator, replacing one set earlier; one set after this
/// call replaces it in turn.
///
/// # Errors
///
/// Every check runs before install, so an error leaves no subscriber set.
/// [`PipelineError::SampleRatio`] for a trace sample ratio that is NaN or outside
/// `0.0..=1.0`, [`PipelineError::FeatureDisabled`] when the config needs a cargo feature
/// this build lacks, [`PipelineError::MissingOtlp`] when tracing or an OTLP log sink has no
/// `otlp`, and [`PipelineError::Exporter`] when the export runtime or an exporter fails to
/// build.
/// A second call returns [`PipelineError::AlreadyInit`].
pub fn init_pipeline(cfg: PipelineConfig) -> Result<PipelineGuard, PipelineError> {
    let (layers, guard) = build_layers(&cfg)?;

    Registry::default()
        .with(layers)
        .try_init()
        .map_err(|_| PipelineError::AlreadyInit)?;

    // logged only now, because no subscriber existed while the exporters were built
    #[cfg(feature = "otel")]
    if let (Some(otel), Some(otlp)) = (&guard.otel, &cfg.otlp) {
        otel.warn_env_headers(otlp);
    }

    // other OTel-aware libraries read the global propagator; a failed init leaves it alone
    #[cfg(feature = "otel")]
    if cfg.tracing.is_some() {
        opentelemetry::global::set_text_map_propagator(
            opentelemetry_sdk::propagation::TraceContextPropagator::new(),
        );
    }
    if cfg.panic_hook {
        panic::install(Arc::clone(&guard.flush));
    }
    Ok(guard)
}

/// Every layer and the guard that owns their writers, providers, and export runtime.
fn build_layers(cfg: &PipelineConfig) -> Result<(Vec<BoxedLayer>, PipelineGuard), PipelineError> {
    let sinks = cfg
        .logging
        .as_ref()
        .map_or(&[][..], |logging| logging.sinks.as_slice());
    reject_invalid(cfg, sinks)?;

    let mut layers: Vec<BoxedLayer> = Vec::new();
    let mut flush = Targets {
        timeout: cfg
            .otlp
            .as_ref()
            .map_or(Duration::ZERO, |otlp| otlp.timeout),
        ..Targets::default()
    };
    let dropped = DropCounters::default();
    let mut levels = Levels::default();

    // bunyan needs one JsonStorageLayer in the registry, added once ahead of any bunyan sink.
    #[cfg(feature = "bunyan")]
    layers.extend(bunyan_storage_layer(sinks, &cfg.level, &mut levels));

    for sink in sinks {
        let (writer, worker) = match &sink.kind {
            LogSinkKind::Stdout => sink_writer(std::io::stdout(), sink.queue, &dropped),
            LogSinkKind::RollingFile {
                dir,
                prefix,
                rotation,
                max_files,
            } => sink_writer(
                rolling_appender(dir, prefix, *rotation, *max_files)?,
                sink.queue,
                &dropped,
            ),
            // the OTLP log bridge is built with the other OTel layers below
            LogSinkKind::Otlp => continue,
        };
        let level = sink.level.as_deref().unwrap_or(&cfg.level);
        let filter = levels.sink_filter(level);
        layers.push(log_layer(&sink.format, &cfg.service_name, writer, filter)?);
        flush.writers.push(worker);
    }

    #[cfg(feature = "otel")]
    let otel = otel_layers(
        cfg,
        &mut layers,
        &dropped,
        &mut levels,
        &mut flush.providers,
    )?;
    #[cfg(not(feature = "otel"))]
    reject_otlp_signals(cfg, sinks)?;

    let guard = PipelineGuard {
        flush: Arc::new(FlushTargets::new(flush)),
        dropped,
        levels: levels.into_handle(),
        #[cfg(feature = "otel")]
        otel,
    };
    Ok((layers, guard))
}

/// Values no build can honor, checked before any sink or provider is built.
fn reject_invalid(cfg: &PipelineConfig, sinks: &[LogSink]) -> Result<(), PipelineError> {
    // the SDK would clamp a bad ratio; in a config file it is a typo, so reject it
    if let Some(ratio) = cfg
        .tracing
        .as_ref()
        .and_then(|tracing| tracing.sample_ratio)
        .filter(|ratio| !(0.0..=1.0).contains(ratio))
    {
        return Err(PipelineError::SampleRatio(ratio));
    }
    // two bridges on one logger provider would export every record twice
    let otlp_sinks = sinks
        .iter()
        .filter(|sink| matches!(sink.kind, LogSinkKind::Otlp))
        .count();
    if otlp_sinks > 1 {
        return Err(PipelineError::DuplicateOtlpLogSink);
    }
    Ok(())
}

/// Without `otel`, every OTLP signal in the config needs a feature this build lacks.
#[cfg(not(feature = "otel"))]
fn reject_otlp_signals(cfg: &PipelineConfig, sinks: &[LogSink]) -> Result<(), PipelineError> {
    if cfg.tracing.is_some() {
        return Err(PipelineError::FeatureDisabled { feature: "otel" });
    }
    if sinks
        .iter()
        .any(|sink| matches!(sink.kind, LogSinkKind::Otlp))
    {
        return Err(PipelineError::FeatureDisabled {
            feature: "otel-logs",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::build_layers;
    use crate::{
        config::{PipelineConfig, TracingConfig},
        error::PipelineError,
    };

    fn with_ratio(ratio: f64) -> PipelineConfig {
        PipelineConfig {
            logging: None,
            tracing: Some(TracingConfig {
                sample_ratio: Some(ratio),
                ..TracingConfig::default()
            }),
            ..PipelineConfig::default()
        }
    }

    // @lat: [[tests#Tracing config#Sample ratio outside unit range is rejected]]
    #[test]
    fn sample_ratio_outside_unit_range_is_rejected() {
        for ratio in [-0.1, 1.5, f64::NAN] {
            let result = build_layers(&with_ratio(ratio));

            assert!(
                matches!(result, Err(PipelineError::SampleRatio(r)) if r.to_bits() == ratio.to_bits()),
                "{ratio}: {:?}",
                result.err()
            );
        }

        // otlp is unset, so a ratio that passes this check fails the next one
        for ratio in [0.0, 1.0] {
            let result = build_layers(&with_ratio(ratio));

            assert!(
                matches!(result, Err(ref e) if !matches!(e, PipelineError::SampleRatio(_))),
                "{ratio}: {:?}",
                result.err()
            );
        }
    }
}
