//! Latency bucket bounds shared by the Prometheus recorder default and services.

/// The Prometheus client default latency buckets, in seconds.
///
/// Histograms that use the same bounds on every instance can be summed across instances in
/// PromQL.
pub const DEFAULT_BUCKETS_SECONDS: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];
