//! Headers opentelemetry-otlp reads from the environment.
//!
//! Each exporter adds the headers in `OTEL_EXPORTER_OTLP_<SIGNAL>_HEADERS`, or in
//! `OTEL_EXPORTER_OTLP_HEADERS` when the signal's var is unset, to every export, replacing a
//! configured header of the same name. No builder setting turns that off, so the crate can
//! only report it or refuse to build.

#[cfg(feature = "otel")]
use crate::error::OtlpError;

/// What to do when `OTEL_EXPORTER_OTLP_HEADERS` or a signal's
/// `OTEL_EXPORTER_OTLP_<SIGNAL>_HEADERS` would add headers to OTLP exports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum OtlpEnvHeaders {
    /// Send them, replacing a configured header of the same name. Init logs a warning with
    /// the var and the header names, never the values.
    #[default]
    Merge,
    /// Fail the exporter build with `OtlpError::EnvHeaders`, for a service whose OTLP
    /// headers must come from its config only.
    Reject,
}

#[cfg(feature = "otel")]
impl super::OtlpConfig {
    /// Under `Reject`, fails when the exporter for `signal_var` would take headers from the
    /// environment.
    pub(super) fn reject_env_headers(&self, signal_var: &'static str) -> Result<(), OtlpError> {
        match (self.env_headers, headers_from_env(signal_var)) {
            (OtlpEnvHeaders::Reject, Some((var, _))) => Err(OtlpError::EnvHeaders { var }),
            _ => Ok(()),
        }
    }

    /// Warns with the var and the names of the headers the exporter for `signal_var` takes
    /// from the environment. Under `Reject` that exporter failed to build, so this is a
    /// `Merge` warning.
    pub(crate) fn warn_env_headers(&self, signal_var: &'static str) {
        if let Some((var, names)) = headers_from_env(signal_var) {
            tracing::warn!(var, headers = ?names, "OTLP exports carry headers from the environment");
        }
    }
}

/// The var opentelemetry-otlp reads `signal_var`'s headers from and the names in it, or
/// `None` when it adds no header. As upstream does, a set signal var hides the generic one
/// even when it holds no header, and a pair with an empty name or value is skipped.
#[cfg(feature = "otel")]
fn headers_from_env(signal_var: &'static str) -> Option<(&'static str, Vec<String>)> {
    let (var, value) = [signal_var, opentelemetry_otlp::OTEL_EXPORTER_OTLP_HEADERS]
        .into_iter()
        .find_map(|var| std::env::var(var).ok().map(|value| (var, value)))?;

    let names: Vec<String> = value
        .split_terminator(',')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            let name = name.trim();
            (!name.is_empty() && !value.trim().is_empty()).then(|| name.to_owned())
        })
        .collect();
    (!names.is_empty()).then_some((var, names))
}
