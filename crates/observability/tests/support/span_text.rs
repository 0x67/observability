//! Picks single spans out of the text the gRPC mock collector records.
//!
//! Include it with `#[path = "support/span_text.rs"] mod span_text;`.

/// The `Debug` text of every exported span named `name`, each from its own `Span {` up to
/// the next span, so a span's events and status are read apart from the other spans'.
pub fn named<'a>(received: &'a str, name: &str) -> Vec<&'a str> {
    let quoted = format!("{name:?},");
    received
        .split("Span { trace_id")
        .skip(1)
        // a span prints its own name before its events print theirs
        .filter(|span| {
            span.split_once("name: ")
                .is_some_and(|(_, rest)| rest.starts_with(&quoted))
        })
        .collect()
}
