//! Audio device backend trait and physical loopback fail-closed guard.
//!
//! Never substitutes an OS software loopback or emits microphone/speaker audio automatically
//! without explicit physical endpoint calibration approved by the operator.

use std::fmt;

use crate::config::AudioDeviceConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    UncalibratedEndpoints { input: String, output: String },
    UnsupportedBackend(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UncalibratedEndpoints { input, output } => write!(
                f,
                "refusing live audio I/O: physical loopback endpoints uncalibrated (in=`{input}`, out=`{output}`)"
            ),
            Self::UnsupportedBackend(b) => write!(f, "audio backend `{b}` requires hardware qualification"),
        }
    }
}

impl std::error::Error for BackendError {}

/// Checks that endpoints are explicitly assigned (never silently opens OS default devices).
pub fn verify_loopback_endpoints(cfg: &AudioDeviceConfig) -> Result<(), BackendError> {
    if cfg.input_endpoint.starts_with("unassigned")
        || cfg.output_endpoint.starts_with("unassigned")
        || cfg.input_endpoint == "default"
        || cfg.output_endpoint == "default"
    {
        return Err(BackendError::UncalibratedEndpoints {
            input: cfg.input_endpoint.clone(),
            output: cfg.output_endpoint.clone(),
        });
    }
    Err(BackendError::UnsupportedBackend(cfg.backend.clone()))
}
