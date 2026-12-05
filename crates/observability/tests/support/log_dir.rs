//! A temp directory for rolling file sinks, removed when the handle drops.
//!
//! Include it with `#[path = "support/log_dir.rs"] mod log_dir;`.

use std::{fs, path::PathBuf};

use observability::{LogFormat, LogSink, LogSinkKind, Rotation};

pub struct LogDir(PathBuf);

impl LogDir {
    /// An empty directory named after `test` and this process.
    pub fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("obs-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create the temp log dir");
        Self(dir)
    }

    /// A sink that writes one file named `name` in this directory and never rotates. `level`
    /// `None` leaves the sink on the pipeline level.
    pub fn sink(&self, name: &str, format: LogFormat, level: Option<&str>) -> LogSink {
        LogSink {
            kind: LogSinkKind::RollingFile {
                dir: self.0.clone(),
                prefix: name.to_owned(),
                rotation: Rotation::Never,
                max_files: None,
            },
            format,
            level: level.map(str::to_owned),
            ..Default::default()
        }
    }

    /// Everything the sink named `name` wrote. Read it after the guard drops, which flushes
    /// the writer.
    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).expect("the sink's log file reads")
    }
}

impl Drop for LogDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
