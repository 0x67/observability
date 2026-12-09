//! A `panic = "abort"` release binary delivers its last event and its panic record to the
//! collector before it aborts.
//!
//! The test runs the release example instead of cargo, so it never waits on cargo's build
//! lock. Build the example first, then run the ignored test:
//!
//! ```sh
//! cargo build --release -p observability --example panic_abort --features otel-logs
//! cargo nextest run -p observability --features otel-logs --test panic_abort --run-ignored only
//! ```
#![cfg(feature = "otel-logs")]

#[path = "support/http_collector.rs"]
mod http_collector;

use std::{env, path::PathBuf, process::Command};

/// `release/examples/panic_abort` in the target directory this test was built into, which
/// is `CARGO_TARGET_DIR` or the build config's target dir when one is set.
fn example_binary() -> PathBuf {
    let test_binary = env::current_exe().expect("the test binary's path");
    // <target>/<profile>/deps/<test binary>
    let target = test_binary
        .ancestors()
        .nth(3)
        .expect("the test binary sits in <target>/<profile>/deps");
    target.join("release/examples/panic_abort")
}

// @lat: [[tests#Panic hook in an installed pipeline#Abort build delivers panic record]]
#[test]
#[ignore = "runs the release example; build it first, as the module doc shows"]
fn abort_build_delivers_panic_record() {
    let binary = example_binary();
    assert!(
        binary.exists(),
        "{} is missing; run `cargo build --release -p observability --example panic_abort --features otel-logs`",
        binary.display()
    );
    let (base, collector) = http_collector::start(None, 0);

    let output = Command::new(&binary)
        .arg(&base)
        .env_remove("RUST_LOG")
        .output()
        .expect("the example starts");

    assert!(!output.status.success(), "the example aborts: {output:?}");
    let received = collector.received_text();
    assert!(received.contains("abort-example-event"), "{received}");
    assert!(received.contains("before-panic"), "{received}");
    assert!(received.contains("exception.message"), "{received}");
    assert!(received.contains("abort-example-boom"), "{received}");
    // only the exception span event carries this key
    assert!(received.contains("exception.type"), "{received}");
}
