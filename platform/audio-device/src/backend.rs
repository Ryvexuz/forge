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
    InvalidSyntheticProfile,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UncalibratedEndpoints { input, output } => write!(
                f,
                "refusing live audio I/O: physical loopback endpoints uncalibrated (in=`{input}`, out=`{output}`)"
            ),
            Self::UnsupportedBackend(b) => {
                write!(f, "audio backend `{b}` requires hardware qualification")
            }
            Self::InvalidSyntheticProfile => {
                write!(f, "unsupported synthetic f32 transport profile")
            }
        }
    }
}

impl std::error::Error for BackendError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Configured,
    Synthetic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backend {
    pub name: &'static str,
    pub input: &'static str,
    pub output: &'static str,
    pub sample_rate: u32,
    pub channels: u16,
    pub buffer_frames: u32,
    pub ring_capacity_frames: usize,
}

/// The memory transport must be selected explicitly. A missing physical
/// backend never falls back to the synthetic path.
pub fn select(cfg: &AudioDeviceConfig, request: Request) -> Result<Backend, BackendError> {
    if request == Request::Synthetic {
        if cfg.sample_format != "f32"
            || !(1..=32).contains(&cfg.channels)
            || cfg.sample_rate == 0
            || cfg.buffer_frames == 0
            || cfg.ring_capacity_frames / 2 < cfg.buffer_frames as usize
        {
            return Err(BackendError::InvalidSyntheticProfile);
        }
        return Ok(Backend {
            name: "synthetic-interleaved-f32",
            input: "memory-capture",
            output: "memory-render",
            sample_rate: cfg.sample_rate,
            channels: cfg.channels,
            buffer_frames: cfg.buffer_frames,
            ring_capacity_frames: cfg.ring_capacity_frames,
        });
    }

    if cfg.backend != "wasapi-exclusive" {
        return Err(BackendError::UnsupportedBackend(cfg.backend.clone()));
    }
    let unavailable = |s: &str| {
        let name = s.trim().to_ascii_lowercase();
        name.is_empty() || name == "default" || name.starts_with("unassigned")
    };
    if unavailable(&cfg.input_endpoint) || unavailable(&cfg.output_endpoint) {
        return Err(BackendError::UncalibratedEndpoints {
            input: cfg.input_endpoint.clone(),
            output: cfg.output_endpoint.clone(),
        });
    }
    Err(BackendError::UnsupportedBackend(cfg.backend.clone()))
}

/// Checks the requested physical route without opening any devices.
pub fn verify_loopback_endpoints(cfg: &AudioDeviceConfig) -> Result<(), BackendError> {
    select(cfg, Request::Configured).map(|_| ())
}
