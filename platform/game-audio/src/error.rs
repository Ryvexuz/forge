//! Error types for the `game-audio` engine, asset loader, streamer, and output bridge.

use std::fmt;

/// Structured errors returned by `game-audio` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    /// Underlying filesystem or OS I/O error.
    Io(String),
    /// The file or payload is truncated, malformed, corrupt, or contains non-finite samples.
    DamagedFile(String),
    /// The file format or codec is not supported by this engine.
    UnsupportedFormat(String),
    /// A configured safety limit (file size, decoded bytes, duration, sample rate, channels) was exceeded.
    LimitsExceeded(String),
    /// Invalid configuration or runtime parameter.
    InvalidConfig(String),
    /// Command queue is full (back-pressure from audio thread).
    QueueFull,
    /// Audio output device error (open, resume, write, or device loss).
    OutputDevice(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "audio I/O error: {msg}"),
            Self::DamagedFile(msg) => write!(f, "damaged audio file: {msg}"),
            Self::UnsupportedFormat(msg) => write!(f, "unsupported audio format: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "audio limit exceeded: {msg}"),
            Self::InvalidConfig(msg) => write!(f, "invalid audio configuration: {msg}"),
            Self::QueueFull => write!(f, "audio command queue is full"),
            Self::OutputDevice(msg) => write!(f, "audio output device error: {msg}"),
        }
    }
}

impl std::error::Error for AudioError {}
