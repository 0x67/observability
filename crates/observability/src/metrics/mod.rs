//! Metrics recorder subsystem.
//!
//! Installs the global `metrics`-facade recorder: Prometheus pull endpoint or OTLP push
//! bridge. Flips the `observability-core` gate on successful install only; any error path
//! returns before touching it. See [`crate::config::MetricsExporter`] for the choice.
//!
//! Module named `metrics`, same as the extern facade crate. Reach the facade with a
//! leading `::metrics::`; bare `metrics::` resolves here instead.

#[cfg(feature = "metrics-otel")]
use std::sync::Arc;

#[cfg(feature = "metrics-otel")]
use opentelemetry::metrics::MeterProvider as _;
#[cfg(feature = "metrics-otel")]
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};

#[cfg(feature = "metrics-prom")]
use crate::config::PrometheusHistograms;
#[cfg(feature = "metrics-otel")]
use crate::otlp::ExportRuntime;
use crate::{
    config::{MetricsConfig, MetricsExporter, OtlpMetricsConfig, PrometheusConfig},
    error::MetricsError,
    otlp::OtlpConfig,
};

#[cfg(feature = "metrics-otel")]
mod otel_recorder;
#[cfg(feature = "process-metrics")]
mod process;
#[cfg(any(feature = "process-metrics", feature = "runtime-metrics"))]
mod refresh;
#[cfg(feature = "runtime-metrics")]
mod runtime;

#[cfg(feature = "process-metrics")]
use self::refresh::RefreshThread;
#[cfg(feature = "runtime-metrics")]
pub use self::runtime::{RuntimeMetricsGuard, observe_runtime};

/// The OTLP meter provider and the export runtime its exporter runs on.
#[cfg(feature = "metrics-otel")]
struct OtlpMeter {
    provider: SdkMeterProvider,
    // declared last so the runtime outlives the provider's shutdown
    _runtime: Arc<ExportRuntime>,
}

/// OTLP meter slot. `Option<OtlpMeter>` when the OTLP metrics backend is compiled in,
/// unit otherwise, so [`MetricsGuard`] carries no per-feature field list.
#[cfg(feature = "metrics-otel")]
type OtelMeterProvider = Option<OtlpMeter>;
#[cfg(not(feature = "metrics-otel"))]
type OtelMeterProvider = ();

/// Handle for an installed metrics recorder.
///
/// Drop flips the `observability-core` gate off and, for the OTLP backend, shuts down
/// the meter provider so its final export batch flushes before the process exits.
#[must_use = "dropping the guard turns the metrics gate off; keep it alive for the process lifetime"]
pub struct MetricsGuard {
    // read only by `shutdown_otel` and `otlp_provider` under `metrics-otel`; unit type otherwise.
    #[allow(dead_code)]
    otel: OtelMeterProvider,
    // `None` when the refresh thread failed to start
    #[cfg(feature = "process-metrics")]
    process: Option<RefreshThread>,
}

impl MetricsGuard {
    /// Flip gate on, return guard holding whatever provider state must outlive install.
    // no exporter feature -> init_metrics only ever returns Err, so `new` has no caller.
    #[cfg_attr(
        not(any(feature = "metrics-prom", feature = "metrics-otel")),
        allow(dead_code)
    )]
    fn new(otel: OtelMeterProvider) -> Self {
        observability_core::set_metrics_enabled(true);
        Self {
            otel,
            // the recorder is already installed, so a failed start only loses these series
            #[cfg(feature = "process-metrics")]
            process: process::start()
                .inspect_err(|error| {
                    tracing::warn!(%error, "process metrics thread failed to start");
                })
                .ok(),
        }
    }

    #[cfg(feature = "metrics-otel")]
    fn shutdown_otel(&self) {
        if let Some(otel) = &self.otel
            && let Err(error) = otel.provider.shutdown()
        {
            tracing::warn!(%error, "OTLP metrics provider shutdown failed");
        }
    }

    #[cfg(not(feature = "metrics-otel"))]
    fn shutdown_otel(&self) {}

    /// The OTLP meter provider; `None` for the Prometheus backend.
    #[cfg(feature = "metrics-otel")]
    pub(crate) fn otlp_provider(&self) -> Option<&SdkMeterProvider> {
        self.otel.as_ref().map(|otel| &otel.provider)
    }
}

impl Drop for MetricsGuard {
    fn drop(&mut self) {
        observability_core::set_metrics_enabled(false);
        // stopped first, so no refresh records into a provider that is shutting down
        #[cfg(feature = "process-metrics")]
        drop(self.process.take());
        self.shutdown_otel();
    }
}

/// Install the recorder chosen by `cfg.exporter`.
///
/// `otlp` only matters for the OTLP arm; pass `None` for a Prometheus-only setup.
/// Gate flips true only on success; any error path leaves it off.
pub fn init_metrics(
    cfg: MetricsConfig,
    otlp: Option<&OtlpConfig>,
    service_name: &str,
) -> Result<MetricsGuard, MetricsError> {
    match cfg.exporter {
        MetricsExporter::Prometheus(prometheus) => install_prometheus(&prometheus, service_name),
        MetricsExporter::Otlp(otlp_metrics) => install_otlp(otlp_metrics, otlp, service_name),
    }
}

/// Box a plain message as the install-error source, for feature-disabled arms.
#[cfg(any(not(feature = "metrics-prom"), not(feature = "metrics-otel")))]
fn disabled(feature: &str, exporter: &str) -> MetricsError {
    MetricsError::Install(
        format!("{exporter} exporter requested but crate built without feature \"{feature}\"")
            .into(),
    )
}

#[cfg(feature = "metrics-prom")]
fn install_prometheus(
    cfg: &PrometheusConfig,
    service_name: &str,
) -> Result<MetricsGuard, MetricsError> {
    prometheus_builder(cfg, service_name)?
        .install()
        .map_err(map_prometheus_build_error)?;
    // prometheus path holds no otel provider; the empty state is `()` without `metrics-otel`.
    #[allow(clippy::unit_arg)]
    Ok(MetricsGuard::new(Default::default()))
}

/// Every series gets a `service_name` label, the Prometheus spelling of OTLP's
/// `service.name`. An empty bucket list is an install error.
#[cfg(feature = "metrics-prom")]
fn prometheus_builder(
    cfg: &PrometheusConfig,
    service_name: &str,
) -> Result<metrics_exporter_prometheus::PrometheusBuilder, MetricsError> {
    use metrics_util::MetricKindMask;

    let builder = metrics_exporter_prometheus::PrometheusBuilder::new()
        .with_http_listener(cfg.bind)
        .add_global_label("service_name", service_name)
        // gauges stay: one set once, such as a configured limit, would vanish
        .idle_timeout(
            MetricKindMask::COUNTER | MetricKindMask::HISTOGRAM,
            cfg.idle_timeout,
        );
    match &cfg.histograms {
        PrometheusHistograms::Buckets(bounds) => builder
            .set_buckets(bounds)
            .map_err(map_prometheus_build_error),
        PrometheusHistograms::Summaries => Ok(builder),
    }
}

/// `FailedToCreateHTTPListener` is the only bind-shaped variant; the crate stringifies
/// the source `io::Error` before handing it back, so rewrap the message as `io::Error`
/// rather than lose the `Bind` classification.
#[cfg(feature = "metrics-prom")]
fn map_prometheus_build_error(err: metrics_exporter_prometheus::BuildError) -> MetricsError {
    match err {
        metrics_exporter_prometheus::BuildError::FailedToCreateHTTPListener(msg) => {
            MetricsError::Bind(std::io::Error::other(msg))
        }
        other => MetricsError::Install(Box::new(other)),
    }
}

#[cfg(not(feature = "metrics-prom"))]
fn install_prometheus(
    _cfg: &PrometheusConfig,
    _service_name: &str,
) -> Result<MetricsGuard, MetricsError> {
    Err(disabled("metrics-prom", "prometheus"))
}

#[cfg(feature = "metrics-otel")]
fn install_otlp(
    cfg: OtlpMetricsConfig,
    otlp: Option<&OtlpConfig>,
    service_name: &str,
) -> Result<MetricsGuard, MetricsError> {
    check_histogram_bounds(&cfg.histogram_bounds)?;
    if cfg
        .export_interval
        .is_some_and(|interval| interval.is_zero())
    {
        return Err(MetricsError::Install(
            "OtlpMetricsConfig::export_interval must be above zero".into(),
        ));
    }
    let otlp = otlp.ok_or_else(|| {
        MetricsError::Install("otlp exporter requested but no OtlpConfig was provided".into())
    })?;
    let runtime = ExportRuntime::shared().map_err(MetricsError::Exporter)?;
    let exporter = otlp
        .metric_exporter(&runtime, cfg.temporality)
        .map_err(MetricsError::Exporter)?;
    // without an interval set, the reader keeps the one it read from OTEL_METRIC_EXPORT_INTERVAL
    let reader = PeriodicReader::builder(exporter);
    let reader = match cfg.export_interval {
        Some(interval) => reader.with_interval(interval),
        None => reader,
    };
    let provider = SdkMeterProvider::builder()
        .with_reader(reader.build())
        .with_resource(otlp.otel_resource(service_name))
        .build();
    let recorder = otel_recorder::OtelRecorder::new(provider.meter("observability"), cfg);
    ::metrics::set_global_recorder(recorder).map_err(|e| MetricsError::Install(Box::new(e)))?;
    otlp.warn_env_headers(opentelemetry_otlp::OTEL_EXPORTER_OTLP_METRICS_HEADERS);
    Ok(MetricsGuard::new(Some(OtlpMeter {
        provider,
        _runtime: runtime,
    })))
}

/// The OTel SDK turns bounds that hold NaN, an infinity, or a value not above the one before
/// it into a histogram that drops every sample, so they fail the install instead.
#[cfg(feature = "metrics-otel")]
fn check_histogram_bounds(bounds: &[f64]) -> Result<(), MetricsError> {
    let mut previous = f64::NEG_INFINITY;
    for (index, &value) in bounds.iter().enumerate() {
        if !value.is_finite() || value <= previous {
            return Err(MetricsError::HistogramBounds { index, value });
        }
        previous = value;
    }
    Ok(())
}

#[cfg(not(feature = "metrics-otel"))]
fn install_otlp(
    _cfg: OtlpMetricsConfig,
    _otlp: Option<&OtlpConfig>,
    _service_name: &str,
) -> Result<MetricsGuard, MetricsError> {
    Err(disabled("metrics-otel", "otlp"))
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    // every test here reads or flips the process-wide metrics gate
    static GATE_LOCK: Mutex<()> = Mutex::new(());

    // @lat: [[tests#Metrics recorder guard drop behavior#Drop flips the gate off]]
    #[test]
    fn drop_flips_gate_off() {
        let _lock = GATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        // `OtelMeterProvider` is `()` without `metrics-otel`; keep the feature-agnostic
        // `Default::default()` and silence the unit-arg lint that only fires in that build.
        #[allow(clippy::unit_arg)]
        let guard = MetricsGuard::new(Default::default());
        assert!(observability_core::metrics_enabled());
        drop(guard);
        assert!(!observability_core::metrics_enabled());
    }

    // @lat: [[tests#Prometheus recorder#Text render matches snapshot]]
    #[cfg(feature = "metrics-prom")]
    #[test]
    fn prometheus_text_render_matches_snapshot() {
        use ::metrics::{Unit, counter, describe_counter, gauge, histogram, with_local_recorder};

        // one series per kind: the exporter renders series of one kind in hash order
        let recorder = prometheus_builder(&PrometheusConfig::default(), "snapshot-svc")
            .expect("default buckets are valid")
            .build_recorder();
        let handle = recorder.handle();
        with_local_recorder(&recorder, || {
            describe_counter!("feed.msgs", Unit::Count, "messages received");
            counter!("feed.msgs", "venue" => "x").increment(3);
            gauge!("feed.depth", "venue" => "x").set(2.5);
            let latency = histogram!("feed.latency", "venue" => "x");
            latency.record(0.004);
            latency.record(0.25);
        });

        assert_eq!(
            handle.render(),
            include_str!("snapshots/prometheus_text.txt")
        );
    }

    // @lat: [[tests#Init contract#OTLP metrics with invalid endpoint returns exporter error]]
    #[cfg(feature = "metrics-otel")]
    #[test]
    fn otlp_metrics_with_invalid_endpoint_returns_exporter_error() {
        use std::time::Duration;

        use crate::{error::OtlpError, otlp::OtlpProtocol};

        let _lock = GATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let otlp = OtlpConfig {
            endpoint: "http://exa mple:4317".to_owned(),
            protocol: OtlpProtocol::Grpc,
            timeout: Duration::from_secs(1),
            ..Default::default()
        };
        let cfg = MetricsConfig {
            exporter: MetricsExporter::Otlp(OtlpMetricsConfig::default()),
            ..Default::default()
        };

        let result = init_metrics(cfg, Some(&otlp), "metrics-test");

        assert!(
            matches!(result, Err(MetricsError::Exporter(OtlpError::Build(_)))),
            "{:?}",
            result.err()
        );
        assert!(!observability_core::metrics_enabled());
    }

    // @lat: [[tests#Init contract#Zero OTLP export interval fails the install]]
    #[cfg(feature = "metrics-otel")]
    #[test]
    fn zero_otlp_export_interval_fails_the_install() {
        use std::time::Duration;

        let _lock = GATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let otlp = OtlpConfig::default();
        let cfg = MetricsConfig {
            exporter: MetricsExporter::Otlp(OtlpMetricsConfig {
                export_interval: Some(Duration::ZERO),
                ..Default::default()
            }),
            ..Default::default()
        };

        let result = init_metrics(cfg, Some(&otlp), "metrics-test");

        assert!(
            matches!(&result, Err(MetricsError::Install(e)) if e.to_string().contains("export_interval")),
            "{:?}",
            result.err()
        );
        assert!(!observability_core::metrics_enabled());
    }

    // @lat: [[tests#Init contract#Invalid OTLP histogram bounds fail before the OTLP config check]]
    #[cfg(feature = "metrics-otel")]
    #[test]
    fn invalid_otlp_histogram_bounds_fail_before_the_otlp_config_check() {
        let _lock = GATE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        // no OtlpConfig, so only the bounds check can return HistogramBounds
        let install = |histogram_bounds| {
            let cfg = MetricsConfig {
                exporter: MetricsExporter::Otlp(OtlpMetricsConfig {
                    histogram_bounds,
                    ..Default::default()
                }),
                ..Default::default()
            };
            init_metrics(cfg, None, "metrics-test")
        };

        let nan = install(vec![1.0, f64::NAN]);
        let unordered = install(vec![2.0, 1.0]);

        assert!(
            matches!(nan, Err(MetricsError::HistogramBounds { index: 1, value }) if value.is_nan()),
            "{:?}",
            nan.err()
        );
        assert!(
            matches!(
                unordered,
                Err(MetricsError::HistogramBounds { index: 1, value }) if value == 1.0
            ),
            "{:?}",
            unordered.err()
        );
        assert!(!observability_core::metrics_enabled());
    }
}
