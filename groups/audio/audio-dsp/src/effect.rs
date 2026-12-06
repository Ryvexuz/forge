use crate::block::Block;
use crate::processor::{DspError, Processor};
use core::f64::consts::PI;

/// Simple linear gain effect.
#[derive(Debug, Clone, Copy)]
pub struct GainEffect {
    pub gain: f32,
}

impl GainEffect {
    pub fn new(gain: f32) -> Result<Self, DspError> {
        if !gain.is_finite() {
            return Err(DspError::InvalidConfig("gain must be finite".into()));
        }
        Ok(Self { gain })
    }
}

impl Processor for GainEffect {
    fn prepare(&mut self, _sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        if !self.gain.is_finite() {
            return Err(DspError::InvalidConfig("gain must be finite".into()));
        }
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        if !self.gain.is_finite() {
            return Err(DspError::InvalidConfig("gain must be finite".into()));
        }
        let g = self.gain;
        for sample in block.samples_mut() {
            *sample *= g;
        }
        Ok(())
    }
}

/// Exact integer-sample delay line using a pre-allocated per-channel ring buffer.
#[derive(Debug, Clone)]
pub struct DelayEffect {
    delay_samples: usize,
    channels: usize,
    buffer: Vec<f32>,
    write_pos: usize,
    prepared: bool,
}

impl DelayEffect {
    /// Creates a delay effect defaulting to 2 channels (resizes if processed with another channel count after `prepare`).
    pub fn new(delay_samples: usize) -> Self {
        Self::with_channels(delay_samples, 2)
    }

    /// Creates a delay effect configured for an explicit channel count.
    pub fn with_channels(delay_samples: usize, channels: usize) -> Self {
        Self {
            delay_samples,
            channels: channels.max(1),
            buffer: Vec::new(),
            write_pos: 0,
            prepared: false,
        }
    }

    pub fn delay_samples(&self) -> usize {
        self.delay_samples
    }
}

impl Processor for DelayEffect {
    fn prepare(&mut self, _sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        self.write_pos = 0;
        self.prepared = true;
        if self.delay_samples == 0 {
            self.buffer.clear();
            return Ok(());
        }
        let total = self.delay_samples.checked_mul(self.channels).ok_or_else(|| {
            DspError::InvalidConfig("delay buffer size overflows usize".into())
        })?;
        self.buffer.resize(total, 0.0);
        self.buffer.fill(0.0);
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        if self.delay_samples == 0 {
            return Ok(());
        }
        if !self.prepared {
            return Err(DspError::InvalidConfig(
                "DelayEffect::process called before prepare".into(),
            ));
        }
        let channels = block.channels();
        if channels != self.channels {
            let total = self.delay_samples.checked_mul(channels).ok_or_else(|| {
                DspError::InvalidConfig("delay buffer size overflows usize".into())
            })?;
            self.channels = channels;
            self.buffer.resize(total, 0.0);
            self.buffer.fill(0.0);
            self.write_pos = 0;
        }
        let frames = block.frames();
        let samples = block.samples_mut();
        let delay = self.delay_samples;
        let mut pos = self.write_pos;
        for frame in 0..frames {
            let sample_base = frame * channels;
            let ring_base = pos * channels;
            for ch in 0..channels {
                let x = samples[sample_base + ch];
                let delayed = self.buffer[ring_base + ch];
                self.buffer[ring_base + ch] = x;
                samples[sample_base + ch] = delayed;
            }
            pos += 1;
            if pos == delay {
                pos = 0;
            }
        }
        self.write_pos = pos;
        Ok(())
    }
}

/// Normalized RBJ biquad filter coefficients (`a0 = 1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl BiquadCoeffs {
    /// Computes Robert Bristow-Johnson (Audio EQ Cookbook) 2nd-order low-pass coefficients.
    pub fn lowpass_rbj(sample_rate: f64, cutoff_hz: f64, q: f64) -> Result<Self, DspError> {
        if !sample_rate.is_finite() || !cutoff_hz.is_finite() || !q.is_finite() {
            return Err(DspError::InvalidConfig(
                "biquad parameters must be finite".into(),
            ));
        }
        if sample_rate <= 0.0 {
            return Err(DspError::InvalidConfig(
                "biquad sample_rate must be > 0".into(),
            ));
        }
        if cutoff_hz <= 0.0 || cutoff_hz >= sample_rate * 0.5 {
            return Err(DspError::InvalidConfig(format!(
                "biquad cutoff_hz ({cutoff_hz}) must be in (0, sample_rate/2)"
            )));
        }
        if q <= 0.0 {
            return Err(DspError::InvalidConfig("biquad Q must be > 0".into()));
        }

        let w0 = 2.0 * PI * cutoff_hz / sample_rate;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        let b0 = ((1.0 - cos_w0) * 0.5) / a0;
        let b1 = (1.0 - cos_w0) / a0;
        let b2 = b0;
        let a1 = (-2.0 * cos_w0) / a0;
        let a2 = (1.0 - alpha) / a0;

        Ok(Self { b0, b1, b2, a1, a2 })
    }

    /// Evaluates magnitude response at DC (`z = 1`).
    pub fn dc_gain(&self) -> f64 {
        (self.b0 + self.b1 + self.b2) / (1.0 + self.a1 + self.a2)
    }

    /// Evaluates magnitude response at Nyquist (`z = -1`).
    pub fn nyquist_gain(&self) -> f64 {
        (self.b0 - self.b1 + self.b2) / (1.0 - self.a1 + self.a2)
    }
}

/// 2nd-order RBJ low-pass biquad filter using `f64` Transposed Direct Form II state.
#[derive(Debug, Clone)]
pub struct BiquadEffect {
    cutoff_hz: f64,
    q: f64,
    sample_rate: f64,
    coeffs: Option<BiquadCoeffs>,
    states: Vec<[f64; 2]>,
}

impl BiquadEffect {
    pub fn new(cutoff_hz: f64, q: f64) -> Result<Self, DspError> {
        if !cutoff_hz.is_finite() || cutoff_hz <= 0.0 {
            return Err(DspError::InvalidConfig(
                "biquad cutoff_hz must be finite and > 0".into(),
            ));
        }
        if !q.is_finite() || q <= 0.0 {
            return Err(DspError::InvalidConfig(
                "biquad Q must be finite and > 0".into(),
            ));
        }
        Ok(Self {
            cutoff_hz,
            q,
            sample_rate: 0.0,
            coeffs: None,
            states: vec![[0.0; 2]; 2],
        })
    }

    pub fn coeffs(&self) -> Option<BiquadCoeffs> {
        self.coeffs
    }

    pub fn cutoff_hz(&self) -> f64 {
        self.cutoff_hz
    }

    pub fn q(&self) -> f64 {
        self.q
    }
}

impl Processor for BiquadEffect {
    fn prepare(&mut self, sample_rate: u32, _max_frames: usize) -> Result<(), DspError> {
        let sr = sample_rate as f64;
        let coeffs = BiquadCoeffs::lowpass_rbj(sr, self.cutoff_hz, self.q)?;
        self.sample_rate = sr;
        self.coeffs = Some(coeffs);
        self.states.fill([0.0, 0.0]);
        Ok(())
    }

    fn process(&mut self, block: &mut Block) -> Result<(), DspError> {
        let c = self.coeffs.ok_or_else(|| {
            DspError::InvalidConfig("BiquadEffect::process called before prepare".into())
        })?;
        if (block.sample_rate() as f64 - self.sample_rate).abs() > f64::EPSILON {
            return Err(DspError::BlockMismatch(format!(
                "BiquadEffect prepared for {} Hz, got {} Hz",
                self.sample_rate,
                block.sample_rate()
            )));
        }
        let channels = block.channels();
        if self.states.len() != channels {
            self.states.resize(channels, [0.0, 0.0]);
        }
        let frames = block.frames();
        let samples = block.samples_mut();
        for frame in 0..frames {
            let base = frame * channels;
            for (ch, st) in self.states.iter_mut().enumerate().take(channels) {
                let x = samples[base + ch] as f64;
                let y = c.b0 * x + st[0];
                st[0] = c.b1 * x - c.a1 * y + st[1];
                st[1] = c.b2 * x - c.a2 * y;
                samples[base + ch] = y as f32;
            }
        }
        Ok(())
    }
}
