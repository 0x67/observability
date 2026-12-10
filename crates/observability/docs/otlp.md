# Shared OTLP

`OtlpConfig` is the single source of endpoint, protocol (`Grpc` or `HttpProtobuf`), headers,
resource attributes, timeout, and TLS for every OTLP signal. It builds three sibling exporters,
`span_exporter`, `metric_exporter` (under `metrics-otel`), and `log_exporter` (under
`otel-logs`), off the same transport pair. No `opentelemetry` type crosses a public
`observability` signature: the builders stay `pub(crate)` and otel-gated. `otel_resource` folds
the [instance attributes](#instance-identity), `service.name`, and every configured `resource`
pair onto whichever provider calls it, so span, metric, and log all carry identical resource
attributes with no per-signal drift.

`endpoint` is the collector base URL. HTTP export drops one trailing `/` and appends the
signal's path, so `http://collector:4318` sends spans to `/v1/traces`, log records to
`/v1/logs`, and metrics to `/v1/metrics`. gRPC uses the endpoint as given, because the service
path is part of each gRPC method. An HTTP endpoint that already ends in a signal path posts to
`/v1/traces/v1/traces`; set the base URL instead. `OtlpConfig::default()` is HTTP/protobuf to
`http://localhost:4318` with a 10 s timeout.

The span, metric, and log exporters run their I/O on one tokio runtime the crate owns, with one
worker and threads named `observability-otlp`. gRPC exporters are built inside it, and HTTP exporters send through an
async `reqwest` client whose requests are spawned onto it. The app does not need a tokio runtime
for export, so a plain `fn main()` works on either transport, and an app that runs tokio does
not share its executor with export. Both the pipeline and the metrics recorder use it, and it
stops after the last guard drops.

HTTP exporters send each configured header as an HTTP header, and gRPC exporters send it as
metadata. A header whose name or value is not valid HTTP returns `OtlpError::InvalidHeader` at
init, and the error message includes the header name and never its value.

`opentelemetry-otlp` also adds the headers in `OTEL_EXPORTER_OTLP_<SIGNAL>_HEADERS`, or in
`OTEL_EXPORTER_OTLP_HEADERS` when the signal's var is unset, to every export. Such a header
replaces a configured header of the same name. `OtlpConfig::env_headers` decides what the
crate does about it. The default, `merge`, sends them and logs a warning at init with the var
and the header names, never the values. `reject` fails init with `OtlpError::EnvHeaders`
naming the var, for a service whose OTLP credentials must come from its config only. A
rejected metrics exporter fails only the metrics install, which `init` skips with a warning
unless `MetricsConfig::required` is set.

An endpoint with a user name or password, such as `https://user:pass@collector:4318`, returns
`OtlpError::EndpointCredentials` at init before any other OTLP check, and the error leaves the
endpoint out. Send credentials in `headers`.

`endpoint` must start with `http://` or `https://`, in any case. Any other endpoint, including
`collector:4317` and `unix://` paths, returns `OtlpError::EndpointScheme` with the endpoint at
init. Each exporter uses the transport `protocol` names and ignores
`OTEL_EXPORTER_OTLP_PROTOCOL` and `OTEL_EXPORTER_OTLP_<SIGNAL>_PROTOCOL`.

An export that gets HTTP 429, 502, 503, or 504, or gRPC `Unavailable`, is retried up to 3 times
with exponential backoff from 100 ms to 1.6 s plus up to 100 ms of jitter, the opentelemetry-otlp
default policy. All attempts for one batch share `OtlpConfig::timeout`. A span or log batch
that still fails is dropped and counted as `export_failed` (see
[Delivery limits](delivery-limits.md)). The policy has no setting.

## Environment

Set the deployment environment as a `resource` pair under the semantic-convention key
`deployment.environment.name`:

```rust
use observability::OtlpConfig;

let otlp = OtlpConfig {
    endpoint: "http://collector:4318".to_owned(),
    resource: [
        ("deployment.environment.name".to_owned(), "prod".to_owned()),
        // the older key, which SigNoz filters on
        ("deployment.environment".to_owned(), "prod".to_owned()),
    ]
    .into(),
    ..Default::default()
};
```

The same pairs can come from the process environment, with no code change:
`OTEL_RESOURCE_ATTRIBUTES=deployment.environment.name=prod,deployment.environment=prod`. A key
set in `resource` replaces the same key from the variable.

SigNoz's [Services list](https://signoz.io/docs/userguide/metrics/) and
[Service Map](https://signoz.io/docs/userguide/service-map/) filter by environment on the older
`deployment.environment` key, and its docs don't mention `deployment.environment.name`. A
service that reports to SigNoz sets both keys, as above. A backend that reads the current key
needs only `deployment.environment.name`.

## Instance identity

Every OTLP resource carries three attributes that tell apart replicas sharing one config:

| Key | Value |
| --- | --- |
| `service.instance.id` | a random UUID v4, created once per process start |
| `host.name` | the OS host name, left out when the lookup fails or the name is not UTF-8 |
| `process.pid` | the process id, as an integer |

The span, log, and metric providers of one process carry the same three values, so a backend
can join a process's signals by instance, and each OTLP metric stream has one writer. A key set
in `OTEL_RESOURCE_ATTRIBUTES` replaces the detected value, and a key set in
`OtlpConfig::resource` replaces both, so an operator who assigns instance ids, such as a
StatefulSet pod name, keeps them. Detection never adds the command line, the executable path,
or an environment value.

`host.name` leaves the host with every export. Turn detection off when the collector adds
identity itself, for example with its `resource_detection` processor, or when the host name
must not leave the host:

```rust
use observability::OtlpConfig;

let otlp = OtlpConfig {
    endpoint: "http://collector:4318".to_owned(),
    detect_instance: false,
    ..Default::default()
};
```

The resource then holds only the SDK defaults, `service.name`, and the `resource` pairs. A
config file sets the same field as `detect_instance = false`.

## Compression

`OtlpConfig::compression` compresses every span, log, and metric export with gzip or zstd, on
both transports. HTTP export compresses the request body and sets `Content-Encoding`, and gRPC
export sets `grpc-encoding`. Each codec needs the cargo feature of the same name, `gzip` or
`zstd`, and neither is on by default. `zstd` builds the C library through `zstd-sys`, so the
build needs a C compiler. A codec set here whose feature is off fails init with
`OtlpError::FeatureDisabled`, so a config that asks for compression never sends uncompressed.

```rust
use observability::{OtlpCompression, OtlpConfig};

let otlp = OtlpConfig {
    endpoint: "https://collector.example:4318".to_owned(),
    compression: Some(OtlpCompression::Gzip),
    ..Default::default()
};
```

A config file sets `compression = "gzip"` or `"zstd"`. With `compression` unset,
opentelemetry-otlp reads `OTEL_EXPORTER_OTLP_TRACES_COMPRESSION`,
`OTEL_EXPORTER_OTLP_LOGS_COMPRESSION`, or `OTEL_EXPORTER_OTLP_METRICS_COMPRESSION`, then
`OTEL_EXPORTER_OTLP_COMPRESSION`, each of which takes `gzip`, `zstd`, or `none`. It ignores an
env codec whose feature is off: it logs a warning, and the export goes out uncompressed.

## TLS

TLS applies only to `https://` endpoints; `http://localhost` stays plain text. `OtlpConfig::tls`
holds an `OtlpTls`:

```rust,ignore
OtlpTls {
    roots: TlsRoots::Native,          // which roots to trust
    ca_file: None,                    // PEM file of extra CA certificates
    client_cert: None,                // Some(ClientCert { cert_file, key_file }) for mutual TLS
}
```

`OtlpTls::default()` trusts the OS store. The four `TlsRoots` choices:

| `TlsRoots` | Trusts | Needs |
| --- | --- | --- |
| `Native` (default) | the OS certificate store; init fails with `OtlpError::NoNativeRoots` when it is empty | `tls` |
| `Webpki` | Mozilla roots compiled into the binary, for images with no OS CA bundle | `tls-webpki-roots` |
| `Platform` | the OS verifier: Security.framework, the Windows certificate APIs, Android's trust manager, or webpki over the OS store elsewhere; follows corporate CAs and revocation, for desktop and mobile apps such as Tauri | `tls-platform-verifier` |
| `CaFileOnly` | only the certificates in `ca_file` | `tls` |

`ca_file` adds its CA certificates to any roots choice, and is the whole trust set for
`CaFileOnly`. With `Platform` it becomes the verifier's extra roots, which Android does not
support. `client_cert` presents a PEM certificate chain (leaf first) and a PEM private key
(PKCS#8, PKCS#1, or SEC1) to collectors that require mutual TLS. Both files are read and parsed
at init: a missing file returns `OtlpError::TlsFile` and a malformed one `OtlpError::InvalidPem`,
each with the path. The config holds paths, so `Debug` output never contains key material.

On Android, `TlsRoots::Platform` reads state the app sets up through
`rustls_platform_verifier::android::init_with_env`. Call it from the app's JNI setup before
`init`. Without it, the verifier panics inside an export task: tokio reports a failed export,
no batch is delivered, and the process keeps running.

aws-lc-rs is the crypto provider on both transports unless the app installs a process-wide
rustls provider first; both transports then use the app's provider. The HTTP client gets a
rustls config the crate builds, so each `TlsRoots` choice means the same on both transports.
The crate does not read
`OTEL_EXPORTER_OTLP_CERTIFICATE`, `OTEL_EXPORTER_OTLP_CLIENT_CERTIFICATE`, or
`OTEL_EXPORTER_OTLP_CLIENT_KEY`; TLS comes from `OtlpConfig::tls` only. No setting skips
certificate or hostname verification.
