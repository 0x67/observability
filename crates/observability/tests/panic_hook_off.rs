//! With `panic_hook` off, `init_pipeline` leaves the process panic hook as it was.

#[path = "support/panic_check.rs"]
mod panic_check;

use observability::{PipelineConfig, init_pipeline};

// @lat: [[tests#Panic hook in an installed pipeline#Disabled hook keeps earlier hook]]
#[test]
fn disabled_hook_keeps_earlier_hook() {
    panic_check::assert_earlier_hook_kept(|| {
        init_pipeline(PipelineConfig {
            logging: None,
            panic_hook: false,
            ..PipelineConfig::default()
        })
        .expect("pipeline installs")
    });
}
