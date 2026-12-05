use super::{LevelHandle, Levels};
use crate::pipeline::filter::tests::{dispatch_lock, with_rust_log};

/// A handle over one cell per entry in `levels`, built with `RUST_LOG` unset.
fn handle(levels: &[&str]) -> LevelHandle {
    with_rust_log(None, || {
        let mut cells = Levels::default();
        for level in levels {
            cells.sink_filter(level);
        }
        cells.into_handle()
    })
}

fn cells(handle: &LevelHandle) -> Vec<String> {
    handle
        .sinks
        .lock()
        .expect("no test panics while holding the level lock")
        .iter()
        .map(|sink| sink.current.load().to_string())
        .collect()
}

// @lat: [[tests#Level handle#Level handle is Send Sync and static]]
#[test]
fn level_handle_is_send_sync_static() {
    fn assert_handle<T: Clone + Send + Sync + 'static>() {}

    assert_handle::<LevelHandle>();
}

// @lat: [[tests#Level handle#Handle clone controls same cells]]
#[test]
fn handle_clone_controls_same_cells() {
    let _dispatch = dispatch_lock();
    let handle = handle(&["info"]);

    handle.clone().set("debug").expect("debug parses");

    assert_eq!(cells(&handle), ["debug"]);
}

// @lat: [[tests#Level handle#Set stores directives in every cell]]
#[test]
fn set_stores_directives_in_every_cell() {
    let _dispatch = dispatch_lock();
    let handle = handle(&["info", "info", "info"]);

    handle.set("debug").expect("debug parses");

    assert_eq!(cells(&handle), ["debug", "debug", "debug"]);
}

// @lat: [[tests#Level handle#Invalid directives leave cells unchanged]]
#[test]
fn invalid_directives_leave_cells_unchanged() {
    let handle = handle(&["info", "warn"]);

    let error = handle
        .set("app=notalevel")
        .expect_err("a bad level after `=` fails to parse");

    assert!(error.to_string().contains("\"app=notalevel\""), "{error}");
    assert_eq!(cells(&handle), ["info", "warn"]);
}

// @lat: [[tests#Level handle#Reset restores each init directive]]
#[test]
fn reset_restores_each_init_directive() {
    let _dispatch = dispatch_lock();
    let handle = handle(&["info", "warn"]);
    handle.set("trace").expect("trace parses");
    assert_eq!(cells(&handle), ["trace", "trace"]);

    handle.reset();

    assert_eq!(cells(&handle), ["info", "warn"]);
}
