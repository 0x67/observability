#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]
//! Runtime metrics gate plus hot-path telemetry helpers.
//!
//! Dependency leaf: `metrics` facade + `hdrhistogram` (+ optional `tokio` flusher) only.
//! No `opentelemetry`, no `tracing-subscriber`, so a feed recv loop can pull it without
//! dragging in backend crates. Backend wiring lives in the `observability` crate.

mod buckets;
#[cfg(feature = "flush-tokio")]
mod flush;
mod gate;
mod handoff;
mod sample;
mod stage;
mod timer;

pub mod field;

use std::sync::{Mutex, MutexGuard, PoisonError};

pub use buckets::DEFAULT_BUCKETS_SECONDS;
#[cfg(feature = "flush-tokio")]
pub use flush::{Flusher, FlusherError, spawn_flusher};
pub use gate::{metrics_enabled, set_metrics_enabled};
pub use handoff::{
    StageWindow, StageWindows, count_msg, drain_into, merge_local, record_latency_ns, take_count,
};
pub use sample::{SAMPLE_1_IN_8192, should_sample};
pub use stage::Stage;
pub use timer::{Timer, timer};

/// Recover a poisoned mutex instead of panicking. Telemetry must survive a panicked holder.
fn lock_recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// the README's flusher snippet calls spawn_flusher, which exists only with flush-tokio
#[cfg(all(doctest, feature = "flush-tokio"))]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

/// Serializes unit tests that flip the gate or touch the shared slots; both are process-wide.
#[cfg(test)]
static TEST_STATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Takes [`TEST_STATE`], recovering it after a failed test poisoned it.
#[cfg(test)]
fn test_state() -> std::sync::MutexGuard<'static, ()> {
    TEST_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
