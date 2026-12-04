//! Instance identity for the OTLP resource: `service.instance.id`, `host.name`, and
//! `process.pid`. Replicas that share one config differ in these three keys, so a backend
//! can tell their streams apart.

use std::sync::LazyLock;

use opentelemetry::KeyValue;

/// Read once, so every provider in the process carries the same values.
static INSTANCE: LazyLock<Vec<KeyValue>> = LazyLock::new(detect);

const VERSION_MASK: u128 = 0xF << 76;
const VERSION_4: u128 = 0x4 << 76;
const VARIANT_MASK: u128 = 0b11 << 62;
const VARIANT_RFC: u128 = 0b10 << 62;

/// The detected instance attributes of this process.
pub(super) fn instance_attributes() -> &'static [KeyValue] {
    &INSTANCE
}

fn detect() -> Vec<KeyValue> {
    // a failed lookup and a name that is not UTF-8 both leave the key out
    attributes(
        hostname::get()
            .ok()
            .and_then(|name| name.into_string().ok()),
    )
}

/// A fresh `service.instance.id`, the pid, and `host.name` when the lookup found one.
fn attributes(host: Option<String>) -> Vec<KeyValue> {
    let mut attributes = vec![
        KeyValue::new("service.instance.id", uuid_v4(rand::random())),
        KeyValue::new("process.pid", i64::from(std::process::id())),
    ];
    if let Some(host) = host {
        attributes.push(KeyValue::new("host.name", host));
    }
    attributes
}

/// The RFC 9562 version 4 text form of 128 random bits.
fn uuid_v4(random: u128) -> String {
    let bits = (random & !VERSION_MASK & !VARIANT_MASK) | VERSION_4 | VARIANT_RFC;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        bits >> 96,
        (bits >> 80) & 0xFFFF,
        (bits >> 64) & 0xFFFF,
        (bits >> 48) & 0xFFFF,
        bits & 0xFFFF_FFFF_FFFF,
    )
}

#[cfg(test)]
mod tests;
