use std::{
    sync::{
        Barrier, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use super::*;
use crate::gate::set_metrics_enabled;

/// Locks shared test state, turns the gate on, and drains what earlier tests left in the slots.
///
/// Stage ids live for the whole process, so each test uses stage names no other test uses.
fn setup() -> (MutexGuard<'static, ()>, StageWindows) {
    let state = crate::test_state();
    set_metrics_enabled(true);
    let mut windows = StageWindows::default();
    drain_into(&mut windows);
    (state, windows)
}

fn slot_count() -> usize {
    lock_recover(&SLOTS).len()
}

/// The window `stage` got in the last drain; fails the test when the drain gave it none.
fn window<'a>(windows: &'a StageWindows, stage: &Stage) -> &'a StageWindow {
    windows
        .get(stage)
        .unwrap_or_else(|| panic!("no window for stage {}", stage.name()))
}

/// Runs `work` on `n` threads and joins them, so every thread's exit hand-off has run on return.
fn run_threads(n: usize, work: fn()) {
    let threads: Vec<_> = (0..n).map(|_| thread::spawn(work)).collect();
    for handle in threads {
        handle.join().expect("worker thread panicked");
    }
}

/// A thread that runs its work, then stays alive until `exit`.
struct Parked {
    release: mpsc::Sender<()>,
    handle: thread::JoinHandle<()>,
}

impl Parked {
    fn spawn(work: fn()) -> Self {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            work();
            ready_tx.send(()).expect("test waits for the work");
            // the test drops `release` to let the thread exit
            let _ = release_rx.recv();
        });
        ready_rx.recv().expect("parked thread finished its work");
        Self { release, handle }
    }

    fn exit(self) {
        drop(self.release);
        self.handle.join().expect("parked thread panicked");
    }
}

/// A stage with a name made at run time, for tests that need many stages.
fn leaked_stage(name: String) -> &'static Stage {
    Box::leak(Box::new(Stage::new(Box::leak(name.into_boxed_str()))))
}

/// Samples and counts from two stages on one thread land in two windows.
// @lat: [[tests#Stages#Two stages drain into separate windows]]
#[test]
fn two_stages_drain_into_separate_windows() {
    static DECODE: Stage = Stage::new("two-stages-decode");
    static QUEUE: Stage = Stage::new("two-stages-queue");

    let (_state, mut windows) = setup();
    run_threads(1, || {
        for _ in 0..3 {
            record_latency_ns(&DECODE, 1_000);
            count_msg(&DECODE);
        }
        record_latency_ns(&QUEUE, 2_000_000);
        count_msg(&QUEUE);
        merge_local();
    });

    drain_into(&mut windows);
    let decode = window(&windows, &DECODE);
    let queue = window(&windows, &QUEUE);
    assert_eq!((decode.histogram().len(), decode.msgs()), (3, 3));
    assert_eq!((queue.histogram().len(), queue.msgs()), (1, 1));
    assert!(
        decode.histogram().max() < 1_100,
        "a queue sample leaked into decode"
    );
    assert_eq!(decode.stage(), "two-stages-decode");
}

/// `take_count` reads and resets one stage and leaves the others counting.
// @lat: [[tests#Stages#take_count resets only its stage]]
#[test]
fn take_count_resets_only_its_stage() {
    static TAKEN: Stage = Stage::new("take-one-taken");
    static KEPT: Stage = Stage::new("take-one-kept");

    thread::spawn(|| {
        for _ in 0..4 {
            count_msg(&TAKEN);
            count_msg(&KEPT);
        }
        assert_eq!(take_count(&TAKEN), 4);
        assert_eq!(take_count(&TAKEN), 0);
        assert_eq!(
            take_count(&KEPT),
            4,
            "taking one stage must not reset another"
        );
    })
    .join()
    .unwrap();
}

/// Two `Stage` statics with one name get one id and fill one window.
// @lat: [[tests#Stages#Stages with one name share a window]]
#[test]
fn stages_with_one_name_share_a_window() {
    static FIRST: Stage = Stage::new("shared-name");
    static SECOND: Stage = Stage::new("shared-name");

    let (_state, mut windows) = setup();
    run_threads(1, || {
        record_latency_ns(&FIRST, 1_000);
        count_msg(&SECOND);
        merge_local();
    });

    drain_into(&mut windows);
    assert_eq!(FIRST.registered_id(), SECOND.registered_id());
    let shared = window(&windows, &SECOND);
    assert_eq!((shared.histogram().len(), shared.msgs()), (1, 1));
}

/// Threads that use a new stage at the same moment agree on its id, and the name is listed once.
// @lat: [[tests#Stages#Concurrent first use gets one id]]
#[test]
fn concurrent_first_use_gets_one_id() {
    static RACED: Stage = Stage::new("raced-first-use");
    const THREADS: usize = 8;

    let barrier = Barrier::new(THREADS);
    let ids: Vec<usize> = thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    RACED.id()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|handle| handle.join().expect("registering thread panicked"))
            .collect()
    });

    assert!(ids.iter().all(|&id| id == ids[0]), "ids differ: {ids:?}");
    let names = lock_recover(&STAGE_NAMES);
    let listed = names
        .iter()
        .filter(|&&name| name == "raced-first-use")
        .count();
    assert_eq!(listed, 1);
}

/// A thread that exits without merging hands off every stage it used.
// @lat: [[tests#Stages#Exit hands off every stage]]
#[test]
fn exit_hands_off_every_stage() {
    static FIRST: Stage = Stage::new("exit-every-first");
    static SECOND: Stage = Stage::new("exit-every-second");

    let (_state, mut windows) = setup();
    run_threads(1, || {
        record_latency_ns(&FIRST, 1_000);
        count_msg(&SECOND);
        count_msg(&SECOND);
    });

    drain_into(&mut windows);
    assert_eq!(window(&windows, &FIRST).histogram().len(), 1);
    assert_eq!(window(&windows, &SECOND).msgs(), 2);
    assert_eq!(slot_count(), 0);
}

/// Asking for a stage nothing has used neither finds a window nor registers the stage.
// @lat: [[tests#Stages#Unused stage has no window]]
#[test]
fn unused_stage_has_no_window() {
    static UNUSED: Stage = Stage::new("never-used");

    let (_state, mut windows) = setup();
    assert!(windows.get(&UNUSED).is_none());
    assert_eq!(take_count(&UNUSED), 0);

    drain_into(&mut windows);
    assert!(
        windows.get(&UNUSED).is_none(),
        "get and take_count must not register the stage"
    );
}

/// Stages registered while another thread drains in a loop lose no count, and every one of them
/// has a window once the registering threads have joined.
// @lat: [[tests#Stages#Drain during stage registration loses nothing]]
#[test]
fn drain_during_stage_registration_loses_nothing() {
    const WORKERS: usize = 4;
    const STAGES_EACH: usize = 50;
    const PREFIX: &str = "registered-while-draining";

    fn counted(windows: &StageWindows) -> u64 {
        windows
            .iter()
            .filter(|window| window.stage().starts_with(PREFIX))
            .map(StageWindow::msgs)
            .sum()
    }

    let (_state, mut windows) = setup();
    let stop = AtomicBool::new(false);
    let (stages, drained) = thread::scope(|scope| {
        let drainer = scope.spawn(|| {
            let mut windows = StageWindows::default();
            let mut drained = 0;
            while !stop.load(Ordering::Relaxed) {
                drain_into(&mut windows);
                drained += counted(&windows);
            }
            drained
        });
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                thread::spawn(move || {
                    (0..STAGES_EACH)
                        .map(|i| {
                            let stage = leaked_stage(format!("{PREFIX}-{worker}-{i}"));
                            count_msg(stage);
                            merge_local();
                            stage
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let stages: Vec<_> = workers
            .into_iter()
            .flat_map(|handle| handle.join().expect("registering thread panicked"))
            .collect();
        stop.store(true, Ordering::Relaxed);
        (stages, drainer.join().expect("draining thread panicked"))
    });

    drain_into(&mut windows);
    assert_eq!(stages.len(), WORKERS * STAGES_EACH);
    for stage in &stages {
        assert!(
            windows.get(stage).is_some(),
            "no window for {}",
            stage.name()
        );
    }
    assert_eq!(drained + counted(&windows), (WORKERS * STAGES_EACH) as u64);
}

/// take_count reads then resets this thread's count; second read is zero.
// @lat: [[tests#Per-thread message counting#take_count reads then resets]]
#[test]
fn take_count_reads_then_resets() {
    static TAKE: Stage = Stage::new("take-reads-then-resets");

    std::thread::spawn(|| {
        const K: u64 = 5;
        for _ in 0..K {
            count_msg(&TAKE);
        }
        assert_eq!(take_count(&TAKE), K);
        assert_eq!(take_count(&TAKE), 0, "second read after take must be zero");
    })
    .join()
    .unwrap();
}

/// Cross-thread merge and drain plus the saturating clamp on a sample above the bound.
// @lat: [[tests#Cross-thread histogram and count aggregation#merge_local and drain_into aggregate across threads with clamp]]
#[test]
fn merge_local_and_drain_into_aggregate_across_threads_with_clamp() {
    static AGGREGATE: Stage = Stage::new("aggregate-with-clamp");
    const KNOWN: [u64; 5] = [10, 1_000, 50_000, 2_000_000, 999_999_999];
    const OVER_BOUND_NS: u64 = 70_000_000_000; // above HIST_HIGH_NS, must clamp not panic
    const MSG_COUNT: u64 = 7;

    let (_state, mut windows) = setup();
    run_threads(1, || {
        for &ns in &KNOWN {
            record_latency_ns(&AGGREGATE, ns);
        }
        record_latency_ns(&AGGREGATE, OVER_BOUND_NS);
        for _ in 0..MSG_COUNT {
            count_msg(&AGGREGATE);
        }
        merge_local();
    });

    drain_into(&mut windows);
    let drained = window(&windows, &AGGREGATE);
    let merged = drained.histogram();
    assert_eq!(merged.len(), KNOWN.len() as u64 + 1);
    let p50 = merged.value_at_quantile(0.5);
    assert!((HIST_LOW_NS..=HIST_HIGH_NS).contains(&p50));
    // hdrhistogram buckets: max() reports the occupied bucket's representative value,
    // which can round up past the raw high bound. Compare against that bucket's own
    // upper edge instead, still proving the clamp landed in-range, not at raw 70e9.
    let clamp_bound = merged.highest_equivalent(HIST_HIGH_NS);
    assert!(
        merged.max() <= clamp_bound,
        "saturating_record must clamp tail spike into bound, not panic or overrun"
    );
    assert_eq!(drained.msgs(), MSG_COUNT);
}

/// Pins the histogram footprint: 1ns..60s at 2 significant figures is 3,840 counts (30 KB).
// @lat: [[tests#Cross-thread histogram and count aggregation#Window has two sigfig bounds]]
#[test]
fn window_has_two_sigfig_bounds() {
    static BOUNDS: Stage = Stage::new("window-bounds");

    let (_state, mut windows) = setup();
    run_threads(1, || count_msg(&BOUNDS));
    drain_into(&mut windows);

    let hist = window(&windows, &BOUNDS).histogram();
    assert_eq!(hist.sigfig(), 2);
    assert_eq!(hist.high(), 60_000_000_000);
    assert_eq!(hist.distinct_values(), 3_840);
}

/// A second drain into the same windows holds only what arrived after the first.
// @lat: [[tests#Cross-thread histogram and count aggregation#Drain resets the window before filling]]
#[test]
fn drain_resets_window_before_filling() {
    static RESET: Stage = Stage::new("drain-resets");

    let (_state, mut windows) = setup();
    run_threads(1, || {
        for _ in 0..10 {
            record_latency_ns(&RESET, 1_000);
            count_msg(&RESET);
        }
        merge_local();
    });
    drain_into(&mut windows);
    assert_eq!(window(&windows, &RESET).histogram().len(), 10);

    run_threads(1, || {
        for _ in 0..3 {
            record_latency_ns(&RESET, 2_000);
        }
        merge_local();
    });
    drain_into(&mut windows);
    let second = window(&windows, &RESET);
    assert_eq!(
        second.histogram().len(),
        3,
        "second drain must hold only the second batch"
    );
    assert!(second.histogram().min() >= 1_990, "first batch leaked");
    assert_eq!(second.msgs(), 0, "first batch's count leaked");
}

/// Slots of exited threads stay until the next drain, which reads them and removes them.
// @lat: [[tests#Slot retirement#Exited threads release their slots]]
#[test]
fn exited_threads_release_their_slots() {
    static EXITED: Stage = Stage::new("exited-release");

    let (_state, mut windows) = setup();
    run_threads(50, || {
        record_latency_ns(&EXITED, 1_000);
        merge_local();
    });
    assert_eq!(slot_count(), 50, "retired slots wait for the next drain");

    drain_into(&mut windows);
    assert_eq!(window(&windows, &EXITED).histogram().len(), 50);
    assert_eq!(slot_count(), 0, "the drain must remove every retired slot");
}

/// A drain keeps the slot of a thread that is still running.
// @lat: [[tests#Slot retirement#Live thread keeps its slot]]
#[test]
fn live_thread_keeps_its_slot() {
    static LIVE: Stage = Stage::new("live-keeps-slot");

    let (_state, mut windows) = setup();
    let worker = Parked::spawn(|| {
        record_latency_ns(&LIVE, 1_000);
        merge_local();
    });
    drain_into(&mut windows);
    assert_eq!(slot_count(), 1, "a live thread's slot must survive a drain");

    worker.exit();
    drain_into(&mut windows);
    assert_eq!(slot_count(), 0);
}

/// Samples and counts a thread never merged reach the next drain after it exits.
// @lat: [[tests#Slot retirement#Exit hands off unmerged samples]]
#[test]
fn exit_hands_off_unmerged_samples() {
    static UNMERGED: Stage = Stage::new("exit-unmerged");

    let (_state, mut windows) = setup();
    run_threads(20, || {
        for ns in [1_000, 2_000, 3_000] {
            record_latency_ns(&UNMERGED, ns);
        }
        for _ in 0..5 {
            count_msg(&UNMERGED);
        }
    });

    drain_into(&mut windows);
    let drained = window(&windows, &UNMERGED);
    assert_eq!(drained.histogram().len(), 60);
    assert_eq!(drained.msgs(), 100);
    assert_eq!(slot_count(), 0);
}

/// A thread that only counts, and never records or merges, still hands its count off at exit.
// @lat: [[tests#Slot retirement#Count-only thread hands off at exit]]
#[test]
fn count_only_thread_hands_off_at_exit() {
    static COUNT_ONLY: Stage = Stage::new("count-only-exit");

    let (_state, mut windows) = setup();
    run_threads(1, || {
        for _ in 0..3 {
            count_msg(&COUNT_ONLY);
        }
    });

    drain_into(&mut windows);
    assert_eq!(window(&windows, &COUNT_ONLY).msgs(), 3);
    assert_eq!(slot_count(), 0);
}

/// A merge with nothing pending registers no slot, during the thread's life or at its exit.
// @lat: [[tests#Slot retirement#Idle merge registers no slot]]
#[test]
fn idle_merge_registers_no_slot() {
    let (_state, _windows) = setup();
    let worker = Parked::spawn(|| {
        for _ in 0..3 {
            merge_local();
        }
    });
    assert_eq!(slot_count(), 0, "an idle merge must not register a slot");

    worker.exit();
    assert_eq!(
        slot_count(),
        0,
        "an idle thread must not register a slot at exit"
    );
}

/// A merge with only a message count registers one slot and carries no samples.
// @lat: [[tests#Slot retirement#Count-only merge registers a slot]]
#[test]
fn count_only_merge_registers_a_slot() {
    static COUNT_MERGE: Stage = Stage::new("count-only-merge");

    let (_state, mut windows) = setup();
    run_threads(1, || {
        count_msg(&COUNT_MERGE);
        merge_local();
    });
    assert_eq!(slot_count(), 1);

    drain_into(&mut windows);
    let drained = window(&windows, &COUNT_MERGE);
    assert_eq!(drained.msgs(), 1);
    assert_eq!(drained.histogram().len(), 0);
}

static LATE_STAGE: Stage = Stage::new("after-teardown");

struct CallsAfterTeardown;

impl Drop for CallsAfterTeardown {
    fn drop(&mut self) {
        record_latency_ns(&LATE_STAGE, 5);
        count_msg(&LATE_STAGE);
        merge_local();
    }
}

thread_local! {
    static LATE: CallsAfterTeardown = const { CallsAfterTeardown };
}

/// Calls from a thread-local destructor that runs after `LOCAL` is gone drop their data.
// @lat: [[tests#Slot retirement#Record after teardown does not panic]]
#[test]
fn record_after_teardown_does_not_panic() {
    let (_state, _windows) = setup();
    // a panic in a thread-local destructor aborts the test binary instead of failing the join
    thread::spawn(|| {
        LATE.with(|_| {});
        // LOCAL registers after LATE; destructors run in reverse order, so LOCAL goes first
        record_latency_ns(&LATE_STAGE, 1_000);
    })
    .join()
    .expect("calls after thread-local teardown must not panic");
}
