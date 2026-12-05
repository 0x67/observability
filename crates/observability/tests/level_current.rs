//! `LevelHandle::set` moves the global max level before it returns, in both directions.

use observability::{PipelineConfig, init_pipeline};
use tracing::level_filters::LevelFilter;

// @lat: [[tests#Level handle in an installed pipeline#Max level follows set]]
#[test]
fn max_level_follows_set() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let guard = init_pipeline(PipelineConfig::default()).expect("pipeline installs");
    let levels = guard.level_handle();
    let at_init = LevelFilter::current();

    levels.set("debug").expect("debug parses");
    let after_debug = LevelFilter::current();
    levels.set("warn").expect("warn parses");
    let after_warn = LevelFilter::current();
    drop(guard);

    assert_eq!(at_init, LevelFilter::INFO);
    assert_eq!(after_debug, LevelFilter::DEBUG);
    assert_eq!(after_warn, LevelFilter::WARN);
}
