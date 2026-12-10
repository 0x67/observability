# Contributing

## Checks

```bash
cargo nextest run --workspace          # tests
cargo clippy --workspace -- -D warnings # lints
cargo hack --feature-powerset --depth 2 check   # feature-combo build guard (mirrors CI)
lat check                               # docs graph integrity
```

CI runs the shared `0x67/ci` reusable Rust workflows plus a feature-matrix job that
powersets both crates' features and asserts `observability-core` never pulls in
`opentelemetry` or `tracing-subscriber`.

The `compat_table` test checks the last row of the [compatibility table](README.md#compatibility)
against `Cargo.lock` and the manifests. When a pull request moves a listed crate to another
minor version or changes the MSRV, update the last row, or add a row for the next release if
the last row's tag is already out. A release pull request fails until the last row is for its
version. The test does not check the `observability-core` cell, so set it by hand to the core
version that release builds with.

## Where documentation goes

| Content | File |
| --- | --- |
| what the library is, which crate to depend on, the feature list, a first setup, the compatibility table | `README.md` |
| what one crate is and how to use it | `crates/<crate>/README.md` |
| reference pages of the `observability` crate, one per topic | `crates/observability/docs/` |
| running in production, and gates in a library published for third parties | `docs/operations.md`, `docs/published-libraries.md` |
| measured cost of the hot-path calls | `crates/observability-core/BENCHMARKS.md` |
| checks and the compatibility table rule | this file |
| design intent and test specs | `lat.md/` |

A fact has one home. Other files link to it and do not repeat it. A Markdown page with a Rust example is included in `crates/observability/src/lib.rs` under `cfg(doctest)`, so `cargo test --doc` compiles the example.
