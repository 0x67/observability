use std::{
    io,
    sync::{Arc, Mutex, PoisonError},
};

use ::metrics::{
    Unit, counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram,
    with_local_recorder,
};
use opentelemetry::{KeyValue, metrics::MeterProvider as _};
use opentelemetry_sdk::metrics::{
    InMemoryMetricExporter, SdkMeterProvider,
    data::{AggregatedMetrics, Metric, MetricData, ResourceMetrics, ScopeMetrics},
};
use tracing::{Dispatch, subscriber::NoSubscriber};

use super::OtelRecorder;
use crate::config::OtlpMetricsConfig;

/// Records through an `OtelRecorder` with the default config on a fresh provider and returns
/// one flush's export.
fn export(record: impl FnOnce()) -> Vec<ResourceMetrics> {
    export_with(OtlpMetricsConfig::default(), record)
}

fn export_with(config: OtlpMetricsConfig, record: impl FnOnce()) -> Vec<ResourceMetrics> {
    let exporter = InMemoryMetricExporter::default();
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(exporter.clone())
        .build();
    let recorder = OtelRecorder::new(provider.meter("observability"), config);

    with_local_recorder(&recorder, record);
    provider.force_flush().expect("in-memory flush succeeds");

    exporter
        .get_finished_metrics()
        .expect("in-memory exporter holds the flush")
}

fn metrics_named<'a>(
    exported: &'a [ResourceMetrics],
    name: &'a str,
) -> impl Iterator<Item = &'a Metric> {
    exported
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .filter(move |metric| metric.name() == name)
}

fn only_metric<'a>(exported: &'a [ResourceMetrics], name: &'a str) -> &'a Metric {
    let mut found = metrics_named(exported, name);
    let metric = found
        .next()
        .unwrap_or_else(|| panic!("no metric named {name}"));
    assert!(found.next().is_none(), "{name} exported more than once");
    metric
}

// @lat: [[tests#OTLP metrics recorder#Counter labels become attributes]]
#[test]
fn counter_labels_become_attributes() {
    let exported = export(|| {
        counter!("feed.msgs", "venue" => "x").increment(3);
        counter!("feed.msgs", "venue" => "y").increment(5);
    });

    let AggregatedMetrics::U64(MetricData::Sum(sum)) = only_metric(&exported, "feed.msgs").data()
    else {
        panic!("feed.msgs is not a u64 sum");
    };
    assert!(sum.is_monotonic());
    let mut points: Vec<_> = sum
        .data_points()
        .map(|point| {
            (
                point.value(),
                point.attributes().cloned().collect::<Vec<_>>(),
            )
        })
        .collect();
    points.sort_by_key(|(value, _)| *value);
    assert_eq!(
        points,
        [
            (3, vec![KeyValue::new("venue", "x")]),
            (5, vec![KeyValue::new("venue", "y")]),
        ]
    );
}

// @lat: [[tests#OTLP metrics recorder#Gauge reports last value after set and increment]]
#[test]
fn gauge_reports_last_value_after_set_and_increment() {
    let exported = export(|| {
        gauge!("feed.depth").set(2.5);
        gauge!("feed.depth").increment(0.5);
    });

    let AggregatedMetrics::F64(MetricData::Gauge(gauge)) =
        only_metric(&exported, "feed.depth").data()
    else {
        panic!("feed.depth is not an f64 gauge");
    };
    let values: Vec<f64> = gauge.data_points().map(|point| point.value()).collect();
    assert_eq!(values, [3.0]);
}

// @lat: [[tests#OTLP metrics recorder#Histogram reports count and sum]]
#[test]
fn histogram_reports_count_and_sum() {
    let exported = export(|| {
        let latency = histogram!("feed.latency", "venue" => "x");
        latency.record(0.25);
        latency.record(0.75);
    });

    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) =
        only_metric(&exported, "feed.latency").data()
    else {
        panic!("feed.latency is not an f64 histogram");
    };
    let points: Vec<_> = histogram
        .data_points()
        .map(|point| {
            (
                point.count(),
                point.sum(),
                point.attributes().cloned().collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(points, [(2, 1.0, vec![KeyValue::new("venue", "x")])]);
}

// @lat: [[tests#OTLP metrics recorder#Histogram exports the configured bounds]]
#[test]
fn histogram_exports_the_configured_bounds() {
    let config = OtlpMetricsConfig {
        histogram_bounds: vec![1e-7, 1e-6, 1e-5],
        ..Default::default()
    };
    let exported = export_with(config, || {
        histogram!("stage.seconds").record(5e-7);
    });

    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) =
        only_metric(&exported, "stage.seconds").data()
    else {
        panic!("stage.seconds is not an f64 histogram");
    };
    let points: Vec<_> = histogram
        .data_points()
        .map(|point| {
            (
                point.bounds().collect::<Vec<_>>(),
                point.bucket_counts().collect::<Vec<_>>(),
            )
        })
        .collect();
    // 5e-7 falls in the second bucket, (1e-7, 1e-6]
    assert_eq!(points, [(vec![1e-7, 1e-6, 1e-5], vec![0, 1, 0, 0])]);
}

// @lat: [[tests#OTLP metrics recorder#Described gauge exports UCUM unit and text]]
#[test]
fn described_gauge_exports_ucum_unit_and_text() {
    let exported = export(|| {
        describe_gauge!("feed.p99", Unit::Seconds, "p99 window");
        gauge!("feed.p99").set(0.004);
    });

    let metric = only_metric(&exported, "feed.p99");
    assert_eq!((metric.unit(), metric.description()), ("s", "p99 window"));
}

// @lat: [[tests#OTLP metrics recorder#Described histogram exports UCUM unit and text]]
#[test]
fn described_histogram_exports_ucum_unit_and_text() {
    let exported = export(|| {
        describe_histogram!("payload", Unit::Bytes, "payload size");
        histogram!("payload").record(512.0);
    });

    let metric = only_metric(&exported, "payload");
    assert_eq!(
        (metric.unit(), metric.description()),
        ("By", "payload size")
    );
}

/// `fmt` output, kept in memory.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8(bytes.clone()).expect("fmt writes UTF-8")
    }
}

impl io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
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

// @lat: [[tests#OTLP metrics recorder#Undescribed metric warns once per name]]
#[test]
fn undescribed_metric_warns_once_per_name() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // With one live dispatcher, tracing-core registers a callsite against the default of the
    // thread that hits it first. Other tests here hit the same warn with a no-op default and
    // would turn it off for this one, so a second dispatcher stays live until the end.
    let _second = Dispatch::new(NoSubscriber::default());

    tracing::subscriber::with_default(subscriber, || {
        export(|| {
            counter!("feed.undescribed", "venue" => "x").increment(1);
            counter!("feed.undescribed", "venue" => "y").increment(1);
            describe_gauge!("feed.unitless", "queue depth");
            gauge!("feed.unitless").set(1.0);
            describe_gauge!("feed.described", Unit::Count, "queue depth");
            gauge!("feed.described").set(1.0);
        });
    });

    let log = captured.text();
    let lines_naming =
        |name: &str| -> Vec<&str> { log.lines().filter(|line| line.contains(name)).collect() };
    let undescribed = lines_naming("feed.undescribed");
    assert_eq!(undescribed.len(), 1, "{log}");
    assert!(
        undescribed[0].contains(r#"missing="description and unit""#),
        "{log}"
    );
    let unitless = lines_naming("feed.unitless");
    assert_eq!(unitless.len(), 1, "{log}");
    assert!(unitless[0].contains(r#"missing="unit""#), "{log}");
    assert!(lines_naming("feed.described").is_empty(), "{log}");
}

// @lat: [[tests#OTLP metrics recorder#Required description panics on a metric without a unit]]
#[test]
#[should_panic(expected = "counter `feed.unitless` has no unit")]
fn required_description_panics_on_a_metric_without_a_unit() {
    let config = OtlpMetricsConfig {
        require_described: true,
        ..Default::default()
    };
    // the described counter comes first, so a check that misfires on it fails the test
    export_with(config, || {
        describe_counter!("feed.msgs", Unit::Count, "messages received");
        counter!("feed.msgs").increment(1);
        describe_counter!("feed.unitless", "messages without a unit");
        counter!("feed.unitless").increment(1);
    });
}
