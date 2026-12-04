//! The check that the process panic hook is still the one set before a pipeline init.
//!
//! Include it with `#[path = "support/panic_check.rs"] mod panic_check;`.

use std::{
    panic,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

use tracing::{Dispatch, Event, Subscriber, dispatcher};
use tracing_subscriber::{
    Layer, Registry,
    layer::{Context, SubscriberExt},
};

/// Sets a hook that counts its runs, calls `init` and keeps what it returns, then panics once
/// under a dispatcher that records every event's target. The counting hook must have run
/// once, and no event may have target `panic`.
pub fn assert_earlier_hook_kept<T>(init: impl FnOnce() -> T) {
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&runs);
    let default = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        counted.fetch_add(1, Ordering::Relaxed);
        default(info);
    }));

    let _kept = init();

    let targets = Arc::new(Mutex::new(Vec::new()));
    let dispatch = Dispatch::new(Registry::default().with(Targets(Arc::clone(&targets))));
    dispatcher::with_default(&dispatch, || {
        let caught = panic::catch_unwind(|| panic!("after-init-boom"));
        assert!(caught.is_err(), "the closure panics");
    });

    assert_eq!(runs.load(Ordering::Relaxed), 1, "the earlier hook ran once");
    let targets = targets.lock().unwrap_or_else(PoisonError::into_inner);
    assert!(
        !targets.iter().any(|target| target == "panic"),
        "{targets:?}"
    );
}

/// Records the target of every event.
struct Targets(Arc<Mutex<Vec<String>>>);

impl<S: Subscriber> Layer<S> for Targets {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.metadata().target().to_owned());
    }
}
