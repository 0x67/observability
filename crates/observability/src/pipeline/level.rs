//! Runtime level changes: one swappable `EnvFilter` per sink, and the handle that swaps them.

use std::sync::{Arc, Mutex, PoisonError};

use arc_swap::ArcSwap;
use tracing::{Metadata, span, subscriber::Interest};
use tracing_core::callsite::rebuild_interest_cache;
use tracing_subscriber::{
    EnvFilter, Registry,
    filter::LevelFilter,
    layer::{Context, Filter},
};

use super::filter::init_directives;
use crate::error::LevelError;

/// One sink's `EnvFilter`, which a [`LevelHandle`] replaces at runtime. Every `Filter` call
/// reads the current filter through `ArcSwap::load`, which takes no lock.
pub struct SinkFilter(Arc<ArcSwap<EnvFilter>>);

impl SinkFilter {
    /// A filter that starts as `init`.
    pub fn new(init: EnvFilter) -> Self {
        Self(Arc::new(ArcSwap::from_pointee(init)))
    }
}

// forwards the eight methods EnvFilter's own Filter impl overrides; event_enabled keeps the
// trait default, as it does for EnvFilter. load takes no lock, so a nested call on the same
// thread (a field's Debug impl that logs) is safe.
impl Filter<Registry> for SinkFilter {
    #[inline]
    fn enabled(&self, meta: &Metadata<'_>, cx: &Context<'_, Registry>) -> bool {
        Filter::enabled(&**self.0.load(), meta, cx)
    }

    fn callsite_enabled(&self, meta: &'static Metadata<'static>) -> Interest {
        <EnvFilter as Filter<Registry>>::callsite_enabled(&self.0.load(), meta)
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        <EnvFilter as Filter<Registry>>::max_level_hint(&self.0.load())
    }

    #[inline]
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, cx: Context<'_, Registry>) {
        Filter::on_new_span(&**self.0.load(), attrs, id, cx);
    }

    #[inline]
    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, cx: Context<'_, Registry>) {
        Filter::on_record(&**self.0.load(), id, values, cx);
    }

    #[inline]
    fn on_enter(&self, id: &span::Id, cx: Context<'_, Registry>) {
        Filter::on_enter(&**self.0.load(), id, cx);
    }

    #[inline]
    fn on_exit(&self, id: &span::Id, cx: Context<'_, Registry>) {
        Filter::on_exit(&**self.0.load(), id, cx);
    }

    #[inline]
    fn on_close(&self, id: span::Id, cx: Context<'_, Registry>) {
        Filter::on_close(&**self.0.load(), id, cx);
    }
}

/// Changes the filter of every sink, span export included, in a running process.
///
/// Cheap to clone, and every clone controls the same sinks, so an admin endpoint can keep
/// one while `main` keeps the [`PipelineGuard`](crate::PipelineGuard).
#[derive(Clone)]
pub struct LevelHandle {
    // the mutex serializes set and reset, so two callers never leave the sinks mixed
    sinks: Arc<Mutex<Vec<SinkLevel>>>,
}

/// One sink's filter cell and the directives it started with.
struct SinkLevel {
    // the cell this sink's SinkFilter reads
    current: Arc<ArcSwap<EnvFilter>>,
    // EnvFilter is not Clone, so reset rebuilds the init filter from its directives
    init: String,
}

impl LevelHandle {
    /// Applies `directives`, in `RUST_LOG` syntax, to every sink. Callsite interest and the
    /// global max level follow before this returns, so a more verbose level takes effect
    /// for the next event on any thread.
    ///
    /// # Errors
    ///
    /// [`LevelError`] when `directives` don't parse; no sink changes.
    pub fn set(&self, directives: &str) -> Result<(), LevelError> {
        EnvFilter::try_new(directives).map_err(|source| LevelError::new(directives, source))?;

        let sinks = self.sinks.lock().unwrap_or_else(PoisonError::into_inner);
        for sink in sinks.iter() {
            sink.current.store(Arc::new(EnvFilter::new(directives)));
        }
        // still under the lock, so the interest matches the filters the last caller stored
        rebuild_interest_cache();
        Ok(())
    }

    /// Restores the filter each sink had right after init.
    pub fn reset(&self) {
        let sinks = self.sinks.lock().unwrap_or_else(PoisonError::into_inner);
        for sink in sinks.iter() {
            sink.current.store(Arc::new(EnvFilter::new(&sink.init)));
        }
        rebuild_interest_cache();
    }
}

/// Collects one cell per sink while `build_layers` runs.
#[derive(Default)]
pub(super) struct Levels(Vec<SinkLevel>);

impl Levels {
    /// A filter for one sink, starting at `init_directives(level)`.
    pub(super) fn sink_filter(&mut self, level: &str) -> SinkFilter {
        let init = init_directives(level);
        let filter = SinkFilter::new(EnvFilter::new(&init));
        self.0.push(SinkLevel {
            current: Arc::clone(&filter.0),
            init,
        });
        filter
    }

    pub(super) fn into_handle(self) -> LevelHandle {
        LevelHandle {
            sinks: Arc::new(Mutex::new(self.0)),
        }
    }
}

#[cfg(test)]
mod tests;
