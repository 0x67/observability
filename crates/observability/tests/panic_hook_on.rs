//! With `panic_hook` at its default, a panic on any thread reaches the pipeline's sinks.

#[path = "support/log_dir.rs"]
mod log_dir;

use std::thread;

use observability::{LogFormat, LoggingConfig, PipelineConfig, init_pipeline};

// @lat: [[tests#Panic hook in an installed pipeline#Panic reaches file sink]]
#[test]
fn panic_reaches_file_sink() {
    // SAFETY: the only test in this binary, and no other thread has started yet
    unsafe { std::env::remove_var("RUST_LOG") };
    let logs = log_dir::LogDir::new("panic-hook-on");
    let guard = init_pipeline(PipelineConfig {
        logging: Some(LoggingConfig {
            sinks: vec![logs.sink("app.log", LogFormat::Json, None)],
            ..LoggingConfig::default()
        }),
        ..PipelineConfig::default()
    })
    .expect("pipeline installs");

    let worker = thread::Builder::new()
        .name("panic-worker".to_owned())
        .spawn(|| panic!("hook-on-boom"))
        .expect("the worker starts");
    assert!(worker.join().is_err(), "the worker panics");
    drop(guard);

    let logged = logs.read("app.log");
    let panics: Vec<serde_json::Value> = logged
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("a JSON log line"))
        .filter(|line| line["target"] == "panic")
        .collect();
    let [event] = panics.as_slice() else {
        panic!("one panic event: {logged}");
    };
    assert_eq!(event["level"], "ERROR");
    let fields = &event["fields"];
    assert_eq!(fields["message"], "thread panicked");
    assert_eq!(fields["exception.message"], "hook-on-boom");
    assert_eq!(fields["code.file.path"], file!());
    assert_eq!(fields["thread.name"], "panic-worker");
}
