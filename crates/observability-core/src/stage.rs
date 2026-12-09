//! Named hot-path stages. A stage gets a process-wide id on its first use, and per-thread state
//! is then indexed by that id.

use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use crate::lock_recover;

/// The id of a stage before its first use.
const UNREGISTERED: usize = usize::MAX;

/// Every stage name, indexed by id. Locked on a stage's first use in the process and once per
/// drain, and never while `SLOTS` or a slot lock is held.
pub(crate) static STAGE_NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// A named hot-path stage, such as a decoder or one queue between threads.
///
/// Declare each stage once as a `static` and pass it to every call for that stage. The flusher
/// publishes each stage under the label `stage` set to its name, and stages with the same name
/// share one series.
///
/// ```
/// use observability_core::{Stage, count_msg};
///
/// static DECODE: Stage = Stage::new("decode");
///
/// count_msg(&DECODE);
/// ```
pub struct Stage {
    name: &'static str,
    // index into STAGE_NAMES; UNREGISTERED until the stage's first use
    id: AtomicUsize,
}

impl Stage {
    /// A stage named `name`, the value of its `stage` label.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            id: AtomicUsize::new(UNREGISTERED),
        }
    }

    /// The value of this stage's `stage` label.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// This stage's id, registered on the stage's first use in the process.
    #[inline]
    pub(crate) fn id(&self) -> usize {
        let id = self.id.load(Ordering::Relaxed);
        if id == UNREGISTERED {
            self.register()
        } else {
            id
        }
    }

    /// This stage's id, or `None` before its first use. Never registers the stage.
    pub(crate) fn registered_id(&self) -> Option<usize> {
        let id = self.id.load(Ordering::Relaxed);
        (id != UNREGISTERED).then_some(id)
    }

    /// Finds or adds the name under one lock, so two threads that register one stage at once
    /// get the same id.
    #[cold]
    fn register(&self) -> usize {
        let mut names = lock_recover(&STAGE_NAMES);
        let id = names
            .iter()
            .position(|&name| name == self.name)
            .unwrap_or_else(|| {
                names.push(self.name);
                names.len() - 1
            });
        self.id.store(id, Ordering::Relaxed);
        id
    }
}
