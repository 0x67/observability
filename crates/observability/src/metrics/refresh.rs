//! A named thread that refreshes metric values on a fixed period until dropped.

use std::{
    io,
    sync::mpsc::{self, RecvTimeoutError},
    thread::{self, JoinHandle},
    time::Duration,
};

/// How often a refresh thread ticks.
pub(super) const REFRESH: Duration = Duration::from_secs(15);

/// A named thread that runs `tick` now and every `REFRESH` after, until dropped.
pub(super) struct RefreshThread {
    stop: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl RefreshThread {
    pub(super) fn spawn(name: &str, mut tick: impl FnMut() + Send + 'static) -> io::Result<Self> {
        let (stop, stopped) = mpsc::channel();
        let thread = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                loop {
                    tick();
                    if stopped.recv_timeout(REFRESH) != Err(RecvTimeoutError::Timeout) {
                        return;
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for RefreshThread {
    // the stop message ends the thread's wait at once, so the join waits at most for a tick
    // in progress
    fn drop(&mut self) {
        // fails only when a panicking tick already ended the thread
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            // Err carries that tick's panic, which the panic hook already reported
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread, time::Duration};

    use super::RefreshThread;

    // @lat: [[tests#Metrics refresh thread#Drop stops thread within a second]]
    #[test]
    fn drop_stops_thread_within_a_second() {
        let (ticked, ticks) = mpsc::channel();
        let refresh = RefreshThread::spawn("refresh-test", move || {
            // the receiver outlives the thread
            let _ = ticked.send(());
        })
        .expect("the refresh thread starts");
        ticks.recv().expect("the first tick runs at once");

        // dropped on another thread, so a drop that hangs fails here instead of hanging
        let (dropped, done) = mpsc::channel();
        thread::spawn(move || {
            drop(refresh);
            let _ = dropped.send(());
        });

        done.recv_timeout(Duration::from_secs(1))
            .expect("the drop returns within a second");
    }
}
