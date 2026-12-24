//! Safety bounds enforced before and during audio file decoding and streaming.

use mediaio::limits::DecodeLimits;

use crate::error::AudioError;

/// Hard bounds on file size, decoded memory, duration, sample rate, and channel count.
///
/// Enforced before allocating full sample buffers and incrementally while decoding
/// compressed streams (protecting against decompression bombs).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioLimits {
    /// Maximum encoded file size on disk, in bytes.
    pub max_file_bytes: u64,
    /// Maximum decoded `f32` PCM buffer size in memory, in bytes.
    pub max_decoded_bytes: usize,
    /// Maximum audio duration in seconds.
    pub max_duration_secs: f64,
    /// Maximum number of decoded sample frames.
    pub max_frames: u64,
    /// Minimum accepted sample rate in Hz.
    pub min_sample_rate: u32,
    /// Maximum accepted sample rate in Hz.
    pub max_sample_rate: u32,
    /// Maximum accepted channel count (`1..=8`).
    pub max_channels: u16,
}

impl AudioLimits {
    /// Default limits for in-memory sound effects and short cues (up to 64 MiB decoded, 10 min).
    #[must_use]
    pub const fn for_memory() -> Self {
        Self {
            max_file_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 64 * 1024 * 1024,
            max_duration_secs: 600.0,
            max_frames: 48_000 * 600,
            min_sample_rate: 8_000,
            max_sample_rate: 192_000,
            max_channels: 8,
        }
    }

    /// Default limits for disk-streamed music and ambience (up to 2 hours, 512 MiB on disk).
    #[must_use]
    pub const fn for_stream() -> Self {
        Self {
            max_file_bytes: 512 * 1024 * 1024,
            max_decoded_bytes: 16 * 1024 * 1024,
            max_duration_secs: 7_200.0,
            max_frames: 192_000 * 7_200,
            min_sample_rate: 8_000,
            max_sample_rate: 192_000,
            max_channels: 8,
        }
    }

    /// Validates an encoded file's size before opening or reading it.
    pub fn check_file_size(&self, file_bytes: u64) -> Result<(), AudioError> {
        if file_bytes == 0 {
            return Err(AudioError::DamagedFile(
                "audio file is empty (0 bytes)".into(),
            ));
        }
        if file_bytes > self.max_file_bytes {
            return Err(AudioError::LimitsExceeded(format!(
                "file size {file_bytes} bytes exceeds max_file_bytes {}",
                self.max_file_bytes
            )));
        }
        Ok(())
    }

    /// Validates channel count and sample rate bounds.
    pub fn check_format(&self, sample_rate: u32, channels: u16) -> Result<(), AudioError> {
        if channels == 0 {
            return Err(AudioError::DamagedFile(
                "audio stream reports 0 channels".into(),
            ));
        }
        if channels > self.max_channels {
            return Err(AudioError::LimitsExceeded(format!(
                "channel count {channels} exceeds max_channels {}",
                self.max_channels
            )));
        }
        if sample_rate == 0 {
            return Err(AudioError::DamagedFile(
                "audio stream reports 0 Hz sample rate".into(),
            ));
        }
        if sample_rate < self.min_sample_rate || sample_rate > self.max_sample_rate {
            return Err(AudioError::LimitsExceeded(format!(
                "sample rate {sample_rate} Hz outside allowed range {}..={} Hz",
                self.min_sample_rate, self.max_sample_rate
            )));
        }
        Ok(())
    }

    /// Validates frame count, duration, and decoded `f32` byte size.
    pub fn check_decoded(
        &self,
        sample_rate: u32,
        channels: u16,
        frames: u64,
    ) -> Result<usize, AudioError> {
        self.check_format(sample_rate, channels)?;
        if frames > self.max_frames {
            return Err(AudioError::LimitsExceeded(format!(
                "frame count {frames} exceeds max_frames {}",
                self.max_frames
            )));
        }
        let duration_secs = frames as f64 / f64::from(sample_rate);
        if !duration_secs.is_finite() || duration_secs > self.max_duration_secs {
            return Err(AudioError::LimitsExceeded(format!(
                "duration {duration_secs:.3} s exceeds max_duration_secs {:.3} s",
                self.max_duration_secs
            )));
        }
        let samples = frames
            .checked_mul(u64::from(channels))
            .ok_or_else(|| AudioError::LimitsExceeded("sample count overflow".into()))?;
        let bytes_u64 = samples
            .checked_mul(size_of::<f32>() as u64)
            .ok_or_else(|| AudioError::LimitsExceeded("decoded byte count overflow".into()))?;
        let bytes = usize::try_from(bytes_u64)
            .map_err(|_| AudioError::LimitsExceeded("decoded byte count exceeds usize".into()))?;
        if bytes > self.max_decoded_bytes {
            return Err(AudioError::LimitsExceeded(format!(
                "decoded size {bytes} bytes exceeds max_decoded_bytes {}",
                self.max_decoded_bytes
            )));
        }
        Ok(bytes)
    }

    /// Converts these limits into a `mediaio::limits::DecodeLimits` struct for container/codec calls.
    #[must_use]
    pub fn to_mediaio_limits(&self) -> DecodeLimits {
        let max_bytes = self
            .max_decoded_bytes
            .max(usize::try_from(self.max_file_bytes).unwrap_or(usize::MAX));
        DecodeLimits {
            max_width: 1,
            max_height: 1,
            max_pixels: 1,
            max_bytes,
            max_frames: self.max_frames,
            max_channels: self.max_channels,
            max_sample_rate: self.max_sample_rate,
        }
    }
}

impl Default for AudioLimits {
    fn default() -> Self {
        Self::for_memory()
    }
}
