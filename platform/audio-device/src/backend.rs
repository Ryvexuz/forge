//! Audio device backend selection and physical loopback fail-closed guard.
//!
//! Qualification never substitutes software loopback or opens uncalibrated endpoints.
//! Explicit playback opens only the default output and cannot qualify a loopback.

#[cfg(target_os = "linux")]
mod sdl;
#[cfg(target_os = "linux")]
pub use sdl::Playback;

use std::fmt;

use crate::config::AudioDeviceConfig;

/// Conservative byte ceiling for the Linux SDL3 playback ring buffer (64 MiB).
/// Kept distinct from `cfg.capture_max_bytes` (which bounds measurement capture
/// recordings) and strictly within SDL3's signed `c_int` byte-count range.
#[cfg(target_os = "linux")]
pub const PLAYBACK_RING_MAX_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_os = "linux")]
const _: () = assert!(PLAYBACK_RING_MAX_BYTES <= i32::MAX as usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    UncalibratedEndpoints { input: String, output: String },
    UnsupportedBackend(String),
    InvalidSyntheticProfile,
    InvalidPlaybackProfile,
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
            Self::InvalidPlaybackProfile => write!(f, "invalid SDL3 f32 playback profile"),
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
    /// Ordinary output only. Never opens the configured measurement endpoints.
    #[cfg(target_os = "linux")]
    Playback,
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
    let valid_f32 = cfg.sample_format == "f32"
        && (1..=32).contains(&cfg.channels)
        && cfg.sample_rate > 0
        && cfg.buffer_frames > 0
        && cfg.ring_capacity_frames / 2 >= cfg.buffer_frames as usize;
    let route = |name, input, output| Backend {
        name,
        input,
        output,
        sample_rate: cfg.sample_rate,
        channels: cfg.channels,
        buffer_frames: cfg.buffer_frames,
        ring_capacity_frames: cfg.ring_capacity_frames,
    };
    match request {
        Request::Synthetic => {
            if !valid_f32 {
                return Err(BackendError::InvalidSyntheticProfile);
            }
            return Ok(route(
                "synthetic-interleaved-f32",
                "memory-capture",
                "memory-render",
            ));
        }
        #[cfg(target_os = "linux")]
        Request::Playback => {
            // SDL3 supports 1..=8 channels and takes signed int byte counts.
            // Playback intentionally reuses `cfg.ring_capacity_frames` (4096 frames
            // in the default profile, ~93 ms at 44.1 kHz, matching WinMM's 4x735-frame
            // queue closely enough to preserve Habit's disable-on-full behavior) while
            // enforcing its own `PLAYBACK_RING_MAX_BYTES` ceiling rather than borrowing
            // `cfg.capture_max_bytes`.
            let bytes = cfg
                .ring_capacity_frames
                .checked_mul(usize::from(cfg.channels) * size_of::<f32>());
            if !valid_f32
                || cfg.channels > 8
                || cfg.sample_rate > i32::MAX as u32
                || bytes.is_none_or(|n| n > PLAYBACK_RING_MAX_BYTES)
            {
                return Err(BackendError::InvalidPlaybackProfile);
            }
            return Ok(route("sdl3-playback", "none", "default"));
        }
        Request::Configured => {}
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
