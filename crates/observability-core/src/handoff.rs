//! Per-thread latency and message counts, kept per [`Stage`] and handed off to one shared slot
//! per thread.
//!
//! The hot path writes only thread-local state, indexed by stage id: a bounded
//! `hdrhistogram::Histogram` (1ns..60s, `saturating_record` clamps a tail spike instead of
//! dropping it) and a plain `u64` count. `merge_local` on a worker tick, or thread exit, moves
//! every stage into the thread's `Slot`, and [`drain_into`] folds every slot into caller-owned
//! windows, one per stage. A slot whose thread has exited is removed by the first drain after the
//! exit.

use std::{
    cell::RefCell,
    mem,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use hdrhistogram::Histogram;

use crate::{
    gate::metrics_enabled,
    lock_recover,
    stage::{STAGE_NAMES, Stage},
};

const HIST_LOW_NS: u64 = 1;
const HIST_HIGH_NS: u64 = 60_000_000_000;
// buckets about 1% wide; 3,840 counts (30 KB) per histogram
const HIST_SIGFIGS: u8 = 2;

fn new_bounded_histogram() -> Histogram<u64> {
    Histogram::new_with_bounds(HIST_LOW_NS, HIST_HIGH_NS, HIST_SIGFIGS)
        .expect("fixed bounds 1ns..60s at 2 sigfigs are always valid")
}

/// Adds `source` into `target`, then clears `source`.
fn move_samples(source: &mut Histogram<u64>, target: &mut Histogram<u64>) {
    // every histogram comes from new_bounded_histogram, so the ranges match and add cannot fail
    let added = target.add(&*source);
    debug_assert!(added.is_ok(), "a histogram rejected a same-bounds add");
    source.reset();
}

/// One stage's samples and count, on a thread or in a slot.
#[derive(Default)]
struct StageLocal {
    // None until the stage's first sample, so a count-only stage never allocates a histogram
    latency_ns: Option<Histogram<u64>>,
    msgs: u64,
}

impl StageLocal {
    fn is_pending(&self) -> bool {
        self.msgs != 0 || self.latency_ns.as_ref().is_some_and(|h| !h.is_empty())
    }

    /// Moves this stage's samples and count into `target`, leaving this stage empty.
    fn move_into(&mut self, target: &mut Self) {
        if let Some(samples) = self.latency_ns.as_mut().filter(|h| !h.is_empty()) {
            move_samples(
                samples,
                target.latency_ns.get_or_insert_with(new_bounded_histogram),
            );
        }
        target.msgs = target.msgs.wrapping_add(mem::take(&mut self.msgs));
    }
}

/// One thread's shared hand-off target. Drained by [`drain_into`], retired by its thread on exit.
struct Slot {
    // index = stage id
    stages: Mutex<Vec<StageLocal>>,
    retired: AtomicBool,
}

/// Every registered slot. Locked once per new thread and once per drain.
static SLOTS: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());

fn register_slot() -> Arc<Slot> {
    let slot = Arc::new(Slot {
        stages: Mutex::new(Vec::new()),
        retired: AtomicBool::new(false),
    });
    lock_recover(&SLOTS).push(Arc::clone(&slot));
    slot
}

struct ThreadState {
    // index = stage id
    stages: Vec<StageLocal>,
    slot: Option<Arc<Slot>>,
}

thread_local! {
    static LOCAL: RefCell<ThreadState> =
        const { RefCell::new(ThreadState { stages: Vec::new(), slot: None }) };
}

impl ThreadState {
    #[inline]
    fn stage(&mut self, id: usize) -> &mut StageLocal {
        if id >= self.stages.len() {
            self.grow(id);
        }
        &mut self.stages[id]
    }

    /// Makes room for stage `id` on its first use on this thread.
    #[cold]
    fn grow(&mut self, id: usize) {
        self.stages.resize_with(id + 1, StageLocal::default);
    }

    /// Moves every stage's pending samples and count into this thread's slot, registering the
    /// slot on the first hand-off with data.
    fn hand_off(&mut self) {
        if !self.stages.iter().any(StageLocal::is_pending) {
            return;
        }

        let slot = self.slot.get_or_insert_with(register_slot);
        let mut shared = lock_recover(&slot.stages);
        // only this thread hands off into its slot, so the slot never has more stages than it
        if shared.len() < self.stages.len() {
            shared.resize_with(self.stages.len(), StageLocal::default);
        }
        for (local, shared) in self.stages.iter_mut().zip(shared.iter_mut()) {
            local.move_into(shared);
        }
    }
}

impl Drop for ThreadState {
    fn drop(&mut self) {
        self.hand_off();
        if let Some(slot) = &self.slot {
            // pairs with the Acquire load in drain_into
            slot.retired.store(true, Ordering::Release);
        }
    }
}

/// Record one latency sample (ns) for `stage` on this thread. No-op if gate off.
#[inline]
pub fn record_latency_ns(stage: &Stage, ns: u64) {
    if !metrics_enabled() {
        return;
    }
    let id = stage.id();
    // after thread-local teardown the sample is dropped
    let _ = LOCAL.try_with(|state| {
        state
            .borrow_mut()
            .stage(id)
            .latency_ns
            .get_or_insert_with(new_bounded_histogram)
            .saturating_record(ns);
    });
}

/// Increment this thread's message count for `stage`. Wrapping: overflow wraps, never panics.
#[inline]
pub fn count_msg(stage: &Stage) {
    let id = stage.id();
    // after thread-local teardown the count is dropped
    let _ = LOCAL.try_with(|state| {
        let mut state = state.borrow_mut();
        let local = state.stage(id);
        local.msgs = local.msgs.wrapping_add(1);
    });
}

/// Read this thread's count for `stage`, then reset it to zero. Per-thread primitive;
/// for cross-thread totals use merge_local on the worker tick plus drain_into.
#[inline]
pub fn take_count(stage: &Stage) -> u64 {
    let Some(id) = stage.registered_id() else {
        return 0;
    };
    LOCAL
        .try_with(|state| {
            state
                .borrow_mut()
                .stages
                .get_mut(id)
                .map_or(0, |local| mem::take(&mut local.msgs))
        })
        .unwrap_or(0)
}

/// Hand every stage's pending samples and message count on this thread to its shared slot.
///
/// The first hand-off with data registers the slot; a merge with nothing pending returns without
/// touching any shared state. A thread that exits without merging hands off on exit instead.
pub fn merge_local() {
    // after thread-local teardown the exit hand-off already ran, so there is nothing to merge
    let _ = LOCAL.try_with(|state| state.borrow_mut().hand_off());
}

/// One stage's samples and message count from the last [`drain_into`] call.
pub struct StageWindow {
    stage: &'static str,
    latency_ns: Histogram<u64>,
    msgs: u64,
}

impl StageWindow {
    /// The stage's name, as passed to [`Stage::new`].
    #[must_use]
    pub fn stage(&self) -> &'static str {
        self.stage
    }

    /// The stage's latency samples, in nanoseconds.
    #[must_use]
    pub fn histogram(&self) -> &Histogram<u64> {
        &self.latency_ns
    }

    /// The stage's message count.
    #[must_use]
    pub fn msgs(&self) -> u64 {
        self.msgs
    }

    /// Moves one slot's samples and count for this stage into the window.
    fn take_from(&mut self, shared: &mut StageLocal) {
        if let Some(samples) = shared.latency_ns.as_mut().filter(|h| !h.is_empty()) {
            move_samples(samples, &mut self.latency_ns);
        }
        self.msgs = self.msgs.wrapping_add(mem::take(&mut shared.msgs));
    }
}

/// One window per stage, filled by [`drain_into`].
///
/// Each window is built with the same bounds as every per-thread histogram, so draining into it
/// cannot fail.
#[derive(Default)]
pub struct StageWindows(Vec<StageWindow>);

impl StageWindows {
    /// Every stage the last [`drain_into`] call saw registered, in the order the stages were
    /// first used.
    pub fn iter(&self) -> impl Iterator<Item = &StageWindow> {
        self.0.iter()
    }

    /// The window for `stage`, or `None` for a stage no thread had used by the last drain.
    #[must_use]
    pub fn get(&self, stage: &Stage) -> Option<&StageWindow> {
        self.0.get(stage.registered_id()?)
    }

    /// Adds a window for each stage registered since the last call.
    fn grow_to_registered(&mut self) {
        let names = lock_recover(&STAGE_NAMES);
        let new = names.iter().skip(self.0.len()).map(|&stage| StageWindow {
            stage,
            latency_ns: new_bounded_histogram(),
            msgs: 0,
        });
        self.0.extend(new);
    }
}

/// Reset every window in `windows`, add one for each newly registered stage, and fill them all
/// from every slot.
///
/// Each slot is cleared as it is read. A slot whose thread has exited is removed after its final
/// hand-off is drained. Only data already handed off is seen, never a thread's live local state.
/// Reuse one `StageWindows` across drains, so a periodic reader allocates only for new stages.
pub fn drain_into(windows: &mut StageWindows) {
    // releases STAGE_NAMES before any slot lock is taken
    windows.grow_to_registered();
    for window in &mut windows.0 {
        window.latency_ns.reset();
        window.msgs = 0;
    }

    lock_recover(&SLOTS).retain(|slot| {
        // read before draining: once true, the owner's final hand-off is complete and visible
        let retired = slot.retired.load(Ordering::Acquire);
        let mut stages = lock_recover(&slot.stages);
        for (shared, window) in stages.iter_mut().zip(&mut windows.0) {
            window.take_from(shared);
        }
        // a stage registered after the windows grew stays in the slot for the next drain
        let unread = stages.len() > windows.0.len();
        !retired || unread
    });
}

#[cfg(test)]
mod tests;
