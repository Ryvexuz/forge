use crate::processor::DspError;

/// Interleaved `f32` audio buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    frames: usize,
    channels: usize,
    sample_rate: u32,
    samples: Vec<f32>,
}

impl Block {
    /// Creates a zero-initialized audio block.
    pub fn new(frames: usize, channels: usize, sample_rate: u32) -> Result<Self, DspError> {
        if channels == 0 {
            return Err(DspError::InvalidConfig("channels must be > 0".into()));
        }
        if sample_rate == 0 {
            return Err(DspError::InvalidConfig("sample_rate must be > 0".into()));
        }
        let len = frames
            .checked_mul(channels)
            .ok_or_else(|| DspError::InvalidConfig("frame * channel count overflows usize".into()))?;
        Ok(Self {
            frames,
            channels,
            sample_rate,
            samples: vec![0.0; len],
        })
    }

    /// Creates a block from pre-existing interleaved samples.
    pub fn from_interleaved(
        frames: usize,
        channels: usize,
        sample_rate: u32,
        samples: Vec<f32>,
    ) -> Result<Self, DspError> {
        if channels == 0 {
            return Err(DspError::InvalidConfig("channels must be > 0".into()));
        }
        if sample_rate == 0 {
            return Err(DspError::InvalidConfig("sample_rate must be > 0".into()));
        }
        let expected = frames
            .checked_mul(channels)
            .ok_or_else(|| DspError::InvalidConfig("frame * channel count overflows usize".into()))?;
        if samples.len() != expected {
            return Err(DspError::BlockMismatch(format!(
                "expected {expected} samples ({frames}x{channels}), got {}",
                samples.len()
            )));
        }
        Ok(Self {
            frames,
            channels,
            sample_rate,
            samples,
        })
    }

    /// Fills all samples with `0.0`.
    pub fn clear(&mut self) {
        self.samples.fill(0.0);
    }

    /// Number of frames in this block.
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Number of interleaved channels in this block.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Shared slice of interleaved samples.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// Mutable slice of interleaved samples.
    pub fn samples_mut(&mut self) -> &mut [f32] {
        &mut self.samples
    }

    /// Returns the sample at `(frame, ch)`.
    pub fn sample(&self, frame: usize, ch: usize) -> Result<f32, DspError> {
        if frame >= self.frames || ch >= self.channels {
            return Err(DspError::BlockMismatch(format!(
                "sample index ({frame}, {ch}) out of bounds ({}x{})",
                self.frames, self.channels
            )));
        }
        Ok(self.samples[frame * self.channels + ch])
    }

    /// Returns a mutable reference to the sample at `(frame, ch)`.
    pub fn sample_mut(&mut self, frame: usize, ch: usize) -> Result<&mut f32, DspError> {
        if frame >= self.frames || ch >= self.channels {
            return Err(DspError::BlockMismatch(format!(
                "sample index ({frame}, {ch}) out of bounds ({}x{})",
                self.frames, self.channels
            )));
        }
        Ok(&mut self.samples[frame * self.channels + ch])
    }

    /// Verifies that `other` has the exact same dimensions and sample rate.
    pub fn check_compatible(&self, other: &Self) -> Result<(), DspError> {
        if self.frames != other.frames
            || self.channels != other.channels
            || self.sample_rate != other.sample_rate
        {
            return Err(DspError::BlockMismatch(format!(
                "expected {} frames x {} ch @ {} Hz, got {} frames x {} ch @ {} Hz",
                self.frames,
                self.channels,
                self.sample_rate,
                other.frames,
                other.channels,
                other.sample_rate
            )));
        }
        Ok(())
    }
}

/// Deterministic seeded XorShift64 PRNG for audio test signal generation.
#[derive(Debug, Clone)]
pub struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    const FALLBACK_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

    /// Creates a new generator with the given seed (0 maps to a fixed non-zero seed).
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 { Self::FALLBACK_SEED } else { seed },
        }
    }

    /// Advances the generator and returns the next `u64`.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    /// Returns a uniform sample in `[-1.0, 1.0]`.
    pub fn next_f32_signed(&mut self) -> f32 {
        let top24 = self.next_u64() >> 40;
        let unit = (top24 as f64) / ((1u64 << 24) - 1) as f64;
        (unit * 2.0 - 1.0) as f32
    }

    /// Returns a signed sample guaranteed non-zero (and `|v| >= 1e-6`).
    pub fn next_f32_nonzero(&mut self) -> f32 {
        loop {
            let v = self.next_f32_signed();
            if v.abs() >= 1e-6 {
                return v;
            }
        }
    }
}
