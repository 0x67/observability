# Log levels and file sinks

The level handle, the order in which log levels apply, and the rolling file sinks of the `observability` crate.

## Level handle

`PipelineGuard::level_handle` returns a `LevelHandle` that changes the level of a running
pipeline: every stdout and file sink, the OTLP log bridge, the OTel span layer, and the bunyan
span storage. `set` takes directives in `RUST_LOG` syntax and applies them to every sink.
`reset` gives each sink back the filter it had right after init, so a sink with its own `level`
returns to that level, and a pipeline started under `RUST_LOG` returns to `RUST_LOG`. Invalid
directives return `LevelError` and change no sink. `set` rebuilds tracing's callsite interest
cache before it returns, so a level more verbose than the old one applies to the next event on
any thread. The handle is cheap to clone, and every clone controls the same sinks, so an admin
endpoint can keep one while `main` keeps the guard.

```rust
use observability::{PipelineConfig, init_pipeline};

let guard = init_pipeline(PipelineConfig::default())?;
let levels = guard.level_handle();

// an admin task keeps its own clone
let admin = levels.clone();
std::thread::spawn(move || admin.set("info,my_app=debug"))
    .join()
    .expect("the admin thread runs to the end")?;

// every sink back to the level it started with
levels.reset();
# Ok::<(), Box<dyn std::error::Error>>(())
```

Each sink's filter sits in an `ArcSwap` cell that every filter call reads without a lock.
`benches/level_filter.rs` compares it with a plain `EnvFilter` per sink: four sinks per
registry, two of them joined with a filter like the OTel layers' exporter thread filter, which
makes every sink's filter run on each event. A pipeline with only stdout and file sinks caches
each callsite's interest and runs no filter per event, with or without the handle. Each row
runs in its own processes on the global default dispatcher, and the bench alternates them.
Medians of 110 rounds in ns per call, with the median absolute deviation, measured on
2026-12-05 on an Apple M4 Pro (8 performance and 4 efficiency cores) with macOS 27.2.1 on AC
power, rustc 1.88.0, and the bench profile's fat LTO:

| Case | `EnvFilter` per sink | `SinkFilter` | Added per sink |
| --- | ---: | ---: | ---: |
| enabled event, 8 threads | 35.18 ±0.77 | 50.56 ±0.38 | 3.85 |
| disabled event, 8 threads | 1.02 ±0.00 | 1.02 ±0.00 | 0.00 |
| span, 8 threads | 10614 ±121 | 9275 ±123 | -334.7 |
| enabled event, 1 thread | 33.78 ±0.66 | 48.69 ±0.37 | 3.73 |

The budget is 25 ns per sink for an enabled event on 8 threads. A disabled event costs the same
in both rows, since the global max level stops it before any filter runs. Spans were faster with
`SinkFilter` in both runs of this bench. Run it with `cargo bench -p observability --bench level_filter`.

## Log level precedence

Each sink's level filter is resolved as: a valid `RUST_LOG` value first, then the sink's own
`level` (or the pipeline `level` fallback), then `"info"`. Setting `RUST_LOG` therefore overrides
**every** sink's level uniformly, since each layer builds its filter from the same env var; the
per-sink `level` applies only while `RUST_LOG` is unset. An empty `RUST_LOG=""` counts as set and
yields `EnvFilter`'s empty default, not the config level.

## Rolling file sinks

`LogSinkKind::RollingFile { dir, prefix, rotation, max_files }` writes through a non-blocking
writer. A `dir` that cannot be created or opened returns `PipelineError::RollingFile` with the
directory. `max_files: Some(n)` keeps at most `n` files with the sink's prefix in `dir`. The
oldest are pruned when the sink opens and on each rotation, which means a restart enforces the
limit too. `max_files: None` keeps every file.
