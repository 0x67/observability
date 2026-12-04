use opentelemetry::KeyValue;

use super::{attributes, uuid_v4};

fn keys(attributes: &[KeyValue]) -> Vec<&str> {
    attributes.iter().map(|kv| kv.key.as_str()).collect()
}

// @lat: [[tests#OTLP instance identity#UUID v4 sets version and variant]]
#[test]
fn uuid_v4_sets_version_and_variant() {
    for (random, want) in [
        (0, "00000000-0000-4000-8000-000000000000"),
        (u128::MAX, "ffffffff-ffff-4fff-bfff-ffffffffffff"),
        (
            0x0123_4567_89ab_cdef_0123_4567_89ab_cdef,
            "01234567-89ab-4def-8123-456789abcdef",
        ),
    ] {
        assert_eq!(uuid_v4(random), want, "{random:032x}");
    }
}

// @lat: [[tests#OTLP instance identity#Failed host lookup leaves host name out]]
#[test]
fn failed_host_lookup_leaves_host_name_out() {
    assert_eq!(
        keys(&attributes(None)),
        ["service.instance.id", "process.pid"]
    );
}

// @lat: [[tests#OTLP instance identity#Detected keys are exactly the three]]
#[test]
fn detected_keys_are_exactly_the_three() {
    let detected = attributes(Some("h".to_owned()));

    assert_eq!(
        keys(&detected),
        ["service.instance.id", "process.pid", "host.name"]
    );
}
