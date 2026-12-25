//! Audio device backend selection and physical loopback fail-closed guard.
//!
//! Qualification never substitutes software loopback or opens uncalibrated endpoints.
//! Explicit playback opens only the default output and cannot qualify a loopback.

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod sdl;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use sdl::{Capture, Playback, Sdl3Backend, sdl3_files, sdl3_library_file};

use std::fmt;

use crate::config::AudioDeviceConfig;

/// Conservative byte ceiling for the SDL3 playback ring buffer (64 MiB).
/// Kept distinct from `cfg.capture_max_bytes` (which bounds measurement capture
/// recordings) and strictly within SDL3's signed `c_int` byte-count range.
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub const PLAYBACK_RING_MAX_BYTES: usize = 64 * 1024 * 1024;
#[cfg(any(target_os = "linux", target_os = "windows"))]
const _: () = assert!(PLAYBACK_RING_MAX_BYTES <= i32::MAX as usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    UncalibratedEndpoints { input: String, output: String },
    UnsupportedBackend(String),
    InvalidSyntheticProfile,
    InvalidPlaybackProfile,
    InvalidCaptureProfile,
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
            Self::InvalidCaptureProfile => write!(f, "invalid SDL3 f32 capture profile"),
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
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Playback,
    /// Ordinary default input only. Never opens the configured measurement
    /// endpoints and cannot qualify a loopback.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Capture,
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
        #[cfg(any(target_os = "linux", target_os = "windows"))]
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
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        Request::Capture => {
            // Same SDL3 channel, rate and byte-count limits as playback.
            let bytes = cfg
                .ring_capacity_frames
                .checked_mul(usize::from(cfg.channels) * size_of::<f32>());
            if !valid_f32
                || cfg.channels > 8
                || cfg.sample_rate > i32::MAX as u32
                || bytes.is_none_or(|n| n > PLAYBACK_RING_MAX_BYTES)
            {
                return Err(BackendError::InvalidCaptureProfile);
            }
            return Ok(route("sdl3-capture", "default", "none"));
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

/// Stream direction of an enumerated endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceDirection {
    Playback,
    Recording,
}

/// One endpoint as reported by the host audio driver. Formats are the
/// driver's preferred device format, not a negotiated stream format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Driver-assigned instance ID. Valid only while the driver stays loaded.
    pub id: u32,
    pub name: String,
    pub direction: DeviceDirection,
    /// SDL's physical-device flag: false for the logical default entries.
    /// Headless drivers report their stand-in endpoints as physical too, so
    /// check [`Inventory::is_headless_driver`] before treating one as hardware.
    pub physical: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub buffer_frames: u32,
}

/// Snapshot of the active driver and its endpoints. `defaults` holds the
/// logical default playback and recording entries when the driver exposes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inventory {
    pub backend: &'static str,
    pub driver: String,
    pub compiled_drivers: Vec<String>,
    pub devices: Vec<DeviceInfo>,
    pub defaults: Vec<DeviceInfo>,
}

impl Inventory {
    /// Endpoints in one direction, in driver order.
    pub fn devices(&self, direction: DeviceDirection) -> impl Iterator<Item = &DeviceInfo> {
        self.devices
            .iter()
            .filter(move |d| d.direction == direction)
    }

    /// True only for the SDL headless drivers. Their endpoints are not hardware.
    #[must_use]
    pub fn is_headless_driver(&self) -> bool {
        matches!(self.driver.as_str(), "dummy" | "disk")
    }
}

/// A host audio API that can list endpoints and open ordinary default
/// playback and capture streams. Implementations never open the calibrated
/// loopback measurement endpoints. Those stay behind [`verify_loopback_endpoints`].
pub trait AudioDeviceBackend {
    type Playback;
    type Capture;

    /// Stable backend identifier, such as `sdl3`.
    fn name(&self) -> &'static str;
    /// Lists endpoints without opening any stream.
    fn enumerate(&self) -> Result<Inventory, String>;
    /// Opens the default output paused. See [`Request::Playback`].
    fn open_playback(&self, cfg: &AudioDeviceConfig) -> Result<Self::Playback, String>;
    /// Opens the default input paused. See [`Request::Capture`].
    fn open_capture(&self, cfg: &AudioDeviceConfig) -> Result<Self::Capture, String>;
}

/// Lists endpoints through the platform backend. On Linux and Windows this is
/// SDL3 (PipeWire, PulseAudio, ALSA, WASAPI, DirectSound, or a headless
/// `dummy`/`disk` driver selected via `SDL_AUDIO_DRIVER`). Other platforms
/// report an unsupported backend.
pub fn enumerate_devices() -> Result<Inventory, String> {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    {
        Sdl3Backend.enumerate()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(BackendError::UnsupportedBackend("sdl3".into()).to_string())
    }
}
