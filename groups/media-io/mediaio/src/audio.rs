//! Plain interleaved audio buffer types.

/// Supported WAV/PCM sample formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSampleFormat {
    U8,
    I16,
    I24,
    I32,
    F32,
}

impl AudioSampleFormat {
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
        }
    }

    #[must_use]
    pub const fn bits_per_sample(self) -> u16 {
        (self.bytes_per_sample() * 8) as u16
    }
}

/// Interleaved sample storage (`data` uses little-endian packed representation matching `format`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: AudioSampleFormat,
    /// Little-endian raw sample bytes (`frame_count * channels * format.bytes_per_sample()`).
    pub data: Vec<u8>,
}

impl AudioBuffer {
    #[must_use]
    pub fn frame_count(&self) -> usize {
        let step = (self.channels as usize) * self.format.bytes_per_sample();
        self.data.len().checked_div(step).unwrap_or(0)
    }
}
