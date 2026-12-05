//! Cost of the swappable per-sink filter against a plain `EnvFilter` per sink, std only.
//!
//! Two rows per case, both starting at `info` with four sinks per `Registry`: `base` gives
//! each sink an `EnvFilter`, as the pipeline did before the level handle, and `SinkFilter`
//! gives each sink the filter the pipeline uses now. Each sink only passes the event to
//! `black_box`, so sink work is the same in both rows and the difference is filter cost.
//!
//! The four sinks follow a pipeline with tracing and an OTLP log sink: two fmt sinks, then
//! two OTel layers whose filter is joined with a stand-in for `ExporterThreadFilter`. Its
//! `Interest::sometimes` makes the registry ask every sink's filter on each event, which is
//! what the level handle adds to. With fmt sinks alone, each callsite caches
//! `Interest::always` from the `EnvFilter`, and no filter runs per event in either row.
//!
//! Each row runs in a child process of this bench on the global default dispatcher, as
//! `init_pipeline` installs it. A scoped `dispatcher::with_default` with both rows in one
//! process measured about twice the added cost at 8 threads, a path a pipeline never takes.
//! The parent alternates the two rows' processes, so both see the same machine state. In a
//! round, the threads wait on a `Barrier`, then each times one batch of calls; the round's
//! value is the per-call mean across threads. A batch is far longer than one clock tick
//! (about 42 ns on Apple silicon). Each row prints the median of its rounds and the median
//! absolute deviation as the spread, and a `SinkFilter` row adds `(SinkFilter - base) / 4`,
//! the cost added per sink.
//!
//! Run: `cargo bench -p observability --bench level_filter`.

use std::{
    hint::black_box,
    process::Command,
    sync::{Arc, Barrier},
    thread,
    time::Instant,
};

use observability::__bench::SinkFilter;
use tracing::{Dispatch, Event, Metadata, Subscriber, dispatcher};
use tracing_subscriber::{
    EnvFilter, Layer, Registry,
    filter::{FilterExt, LevelFilter},
    layer::{Context, Filter, SubscriberExt},
};

const SINKS: usize = 4;
// the last two sinks stand for the OTel span layer and the OTLP log bridge
const FMT_SINKS: usize = 2;
const INIT: &str = "info";
const ROWS: [&str; 2] = ["base", "SinkFilter"];
// set on a child process: the row it runs
const ROW_VAR: &str = "LEVEL_FILTER_ROW";
const PASSES: usize = 10;
const ROUNDS_PER_PASS: usize = 11;

type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync>;

/// One benchmark case: the call each thread repeats, on how many threads, how many times.
struct Case {
    name: &'static str,
    threads: usize,
    batch: u64,
    call: fn(u64),
}

const CASES: [Case; 4] = [
    Case {
        name: "enabled_event/8t",
        threads: 8,
        batch: 100_000,
        call: enabled_event,
    },
    Case {
        name: "disabled_event/8t",
        threads: 8,
        batch: 1_000_000,
        call: disabled_event,
    },
    // a span on 8 threads costs microseconds, mostly in the registry's span slab
    Case {
        name: "span/8t",
        threads: 8,
        batch: 2_000,
        call: span,
    },
    Case {
        name: "enabled_event/1t",
        threads: 1,
        batch: 100_000,
        call: enabled_event,
    },
];

struct BlackBox;

impl<S: Subscriber> Layer<S> for BlackBox {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        black_box(event);
    }
}

/// Stands in for the OTel layers' `ExporterThreadFilter`: it passes every thread, and keeps
/// the trait's default `Interest::sometimes` and the same `TRACE` hint.
struct ExporterThreadStandIn;

impl<S> Filter<S> for ExporterThreadStandIn {
    fn enabled(&self, _: &Metadata<'_>, _: &Context<'_, S>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::TRACE)
    }
}

fn enabled_event(i: u64) {
    tracing::info!(target: "bench", i, "event");
}

fn disabled_event(i: u64) {
    tracing::debug!(target: "bench", i, "event");
}

fn span(i: u64) {
    tracing::info_span!("bench", i).in_scope(|| {});
}

fn main() {
    match std::env::var(ROW_VAR) {
        Ok(row) => run_row(&row),
        Err(_) => compare_rows(),
    }
}

/// Child process: installs one row as the global default and prints a line per case, the
/// case name followed by its round values.
fn run_row(row: &str) {
    let dispatch = match row {
        "base" => registry(|| EnvFilter::new(INIT)),
        "SinkFilter" => registry(|| SinkFilter::new(EnvFilter::new(INIT))),
        other => panic!("unknown {ROW_VAR} {other:?}"),
    };
    dispatcher::set_global_default(dispatch).expect("the only dispatcher in this process");

    for case in &CASES {
        // warm-up, untimed
        round(case);
        let rounds: Vec<String> = (0..ROUNDS_PER_PASS)
            .map(|_| round(case).to_string())
            .collect();
        println!("{} {}", case.name, rounds.join(" "));
    }
}

/// Parent process: alternates the rows' child processes and prints the table.
fn compare_rows() {
    let bench = std::env::current_exe().expect("the bench binary's path");
    // rounds[case][row]
    let mut rounds = vec![[Vec::<f64>::new(), Vec::new()]; CASES.len()];
    for _ in 0..PASSES {
        for (row_index, row) in ROWS.into_iter().enumerate() {
            let output = Command::new(&bench)
                .env(ROW_VAR, row)
                .output()
                .expect("start a row process");
            assert!(
                output.status.success(),
                "{row} process failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).expect("row output is UTF-8");
            for line in stdout.lines() {
                let mut fields = line.split_whitespace();
                let name = fields.next().expect("a case name");
                let case = CASES
                    .iter()
                    .position(|case| case.name == name)
                    .expect("a known case");
                rounds[case][row_index]
                    .extend(fields.map(|value| value.parse::<f64>().expect("a round value")));
            }
        }
    }

    println!(
        "profile: debug_assertions={} sinks={SINKS} rounds per row={} init={INIT}",
        cfg!(debug_assertions),
        PASSES * ROUNDS_PER_PASS
    );
    println!(
        "\n{:<18} {:<11} {:>9} {:>10} {:>8} {:>10}",
        "case (ns/call)", "row", "batch", "median", "mad", "per sink"
    );
    for (case, [base, swappable]) in CASES.iter().zip(&rounds) {
        let per_sink = (median(swappable) - median(base)) / SINKS as f64;
        print_row(case, ROWS[0], base, None);
        print_row(case, ROWS[1], swappable, Some(per_sink));
    }
}

/// A `Registry` with `SINKS` sinks, each filtered by a new `filter()`, the OTel ones joined
/// with the stand-in.
fn registry<F>(filter: impl Fn() -> F) -> Dispatch
where
    F: Filter<Registry> + Send + Sync + 'static,
{
    let layers: Vec<BoxedLayer> = (0..SINKS)
        .map(|sink| {
            if sink < FMT_SINKS {
                BlackBox.with_filter(filter()).boxed()
            } else {
                BlackBox
                    .with_filter(filter().and(ExporterThreadStandIn))
                    .boxed()
            }
        })
        .collect();
    Dispatch::new(Registry::default().with(layers))
}

/// The per-call mean across `case.threads` threads that call at once.
fn round(case: &Case) -> f64 {
    let start = Arc::new(Barrier::new(case.threads));
    let workers: Vec<_> = (0..case.threads)
        .map(|_| {
            let start = Arc::clone(&start);
            let (batch, call) = (case.batch, case.call);
            thread::spawn(move || {
                start.wait();
                let began = Instant::now();
                for i in 0..batch {
                    call(black_box(i));
                }
                began.elapsed()
            })
        })
        .collect();

    let total_ns: f64 = workers
        .into_iter()
        .map(|worker| worker.join().expect("bench thread panicked").as_nanos() as f64)
        .sum();
    total_ns / (case.threads as f64 * case.batch as f64)
}

fn median(rounds: &[f64]) -> f64 {
    let mut sorted = rounds.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[sorted.len() / 2]
}

fn print_row(case: &Case, row: &str, rounds: &[f64], per_sink: Option<f64>) {
    let mid = median(rounds);
    let deviations: Vec<f64> = rounds.iter().map(|value| (value - mid).abs()).collect();
    let per_sink = per_sink.map_or_else(String::new, |ns| format!("{ns:.2}"));
    println!(
        "{:<18} {row:<11} {:>9} {mid:>10.2} {:>8.2} {per_sink:>10}",
        case.name,
        case.batch,
        median(&deviations),
    );
}
