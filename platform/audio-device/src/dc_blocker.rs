//! One-pole DC-blocking high-pass filter for interleaved multichannel `f32` audio.
//!
//! [`DcBlocker`] applies the first-order difference equation
//! `y[n] = x[n] - x[n - 1] + r * y[n - 1]` independently to each interleaved channel, where the
//! pole `r = exp(-2 * pi * cutoff_hz / sample_rate_hz)` lies strictly inside `(0, 1)`.
//!
//! Construction and buffer framing validate all parameters fail-closed without mutating buffer or
//! filter state on error.

use std::fmt;

/// Errors returned by [`DcBlocker::new`] and [`DcBlocker::process_interleaved`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DcBlockerError {
    /// A parameter (`sample_rate_hz` or `cutoff_hz`) is `NaN` or infinite, or the derived pole
    /// is not finite.
    NonFinite,
    /// `sample_rate_hz` is not strictly positive (`<= 0.0`).
    BadSampleRate,
    /// `cutoff_hz` is not strictly inside `(0, sample_rate_hz / 2)`, or is so close to `0` that
    /// the pole rounds onto the unit circle (`r >= 1.0`) in `f32`.
    BadCutoff,
    /// `channels` is zero.
    ZeroChannels,
    /// The interleaved buffer length is not an exact multiple of `channels`.
    FrameMisaligned { len: usize, channels: usize },
}

impl fmt::Display for DcBlockerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => f.write_str("dc blocker parameter or pole is not finite"),
            Self::BadSampleRate => f.write_str("dc blocker sample rate must be greater than 0"),
            Self::BadCutoff => f.write_str(
                "dc blocker cutoff frequency must be strictly inside (0, sample_rate / 2)",
            ),
            Self::ZeroChannels => f.write_str("dc blocker channel count must be at least 1"),
            Self::FrameMisaligned { len, channels } => write!(
                f,
                "interleaved buffer length {len} is not a multiple of channel count {channels}"
            ),
        }
    }
}

impl std::error::Error for DcBlockerError {}

/// One-pole DC-blocking high-pass filter for interleaved multichannel `f32` audio.
///
/// Transfer function: `H(z) = (1 - z^-1) / (1 - r * z^-1)`, where
/// `r = exp(-2 * pi * cutoff_hz / sample_rate_hz)`.
#[derive(Debug, Clone, PartialEq)]
pub struct DcBlocker {
    r: f32,
    channels: usize,
    x1: Vec<f32>,
    y1: Vec<f32>,
}

impl DcBlocker {
    /// Creates a new multichannel DC blocker with pole `r = exp(-2 * pi * cutoff_hz / sample_rate_hz)`.
    ///
    /// Inputs are validated fail-closed in order:
    /// 1. `sample_rate_hz` and `cutoff_hz` must be finite ([`DcBlockerError::NonFinite`]).
    /// 2. `sample_rate_hz` must be strictly positive ([`DcBlockerError::BadSampleRate`]).
    /// 3. `cutoff_hz` must lie strictly inside `(0, sample_rate_hz / 2)` and yield a pole strictly
    ///    inside `(0, 1)` in `f32` ([`DcBlockerError::BadCutoff`]).
    /// 4. `channels` must be at least 1 ([`DcBlockerError::ZeroChannels`]).
    pub fn new(
        sample_rate_hz: f32,
        cutoff_hz: f32,
        channels: usize,
    ) -> Result<Self, DcBlockerError> {
        if !sample_rate_hz.is_finite() || !cutoff_hz.is_finite() {
            return Err(DcBlockerError::NonFinite);
        }
        if sample_rate_hz <= 0.0 {
            return Err(DcBlockerError::BadSampleRate);
        }
        let fs = f64::from(sample_rate_hz);
        let fc = f64::from(cutoff_hz);
        if fc <= 0.0 || fc >= fs * 0.5 {
            return Err(DcBlockerError::BadCutoff);
        }
        if channels == 0 {
            return Err(DcBlockerError::ZeroChannels);
        }

        let r = (-2.0 * std::f64::consts::PI * fc / fs).exp() as f32;
        if !r.is_finite() {
            return Err(DcBlockerError::NonFinite);
        }
        if !(r > 0.0 && r < 1.0) {
            return Err(DcBlockerError::BadCutoff);
        }

        Ok(Self {
            r,
            channels,
            x1: vec![0.0; channels],
            y1: vec![0.0; channels],
        })
    }

    /// Returns the filter pole `r = exp(-2 * pi * cutoff_hz / sample_rate_hz)`.
    pub fn pole(&self) -> f32 {
        self.r
    }

    /// Returns the number of interleaved audio channels.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Processes an interleaved multichannel buffer in place, applying
    /// `y[n] = x[n] - x[n - 1] + r * y[n - 1]` independently to each channel.
    ///
    /// An empty buffer succeeds without modifying filter state. If `buf.len()` is not a multiple of
    /// `channels`, returns [`DcBlockerError::FrameMisaligned`] and leaves both `buf` and internal
    /// state untouched. Non-finite samples (`NaN` / `±Inf`) propagate through their own channel
    /// without panicking or affecting other channels.
    pub fn process_interleaved(&mut self, buf: &mut [f32]) -> Result<(), DcBlockerError> {
        if !buf.len().is_multiple_of(self.channels) {
            return Err(DcBlockerError::FrameMisaligned {
                len: buf.len(),
                channels: self.channels,
            });
        }
        let r = self.r;
        for frame in buf.chunks_exact_mut(self.channels) {
            for ((sample, x1), y1) in frame
                .iter_mut()
                .zip(self.x1.iter_mut())
                .zip(self.y1.iter_mut())
            {
                let x = *sample;
                let y = x - *x1 + r * *y1;
                *x1 = x;
                *y1 = y;
                *sample = y;
            }
        }
        Ok(())
    }

    /// Resets all per-channel delay state (`x1` and `y1`) to zero, preserving `r` and `channels`.
    pub fn reset(&mut self) {
        self.x1.fill(0.0);
        self.y1.fill(0.0);
    }

    /// Evaluates the analytic magnitude response `|H(e^{jω})|` at `freq_hz` for `sample_rate_hz`,
    /// where `H(z) = (1 - z^-1) / (1 - r * z^-1)` and `ω = 2 * pi * freq_hz / sample_rate_hz`.
    ///
    /// Returns `f32::NAN` when `freq_hz` or `sample_rate_hz` is not finite or when
    /// `sample_rate_hz <= 0.0`. Never panics.
    pub fn magnitude_at(&self, freq_hz: f32, sample_rate_hz: f32) -> f32 {
        if !freq_hz.is_finite() || !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
            return f32::NAN;
        }
        let r = f64::from(self.r);
        if !r.is_finite() {
            return f32::NAN;
        }
        let half_w = std::f64::consts::PI * (f64::from(freq_hz) / f64::from(sample_rate_hz));
        let s = half_w.sin();
        let num = 2.0 * s.abs();
        let one_minus_r = 1.0 - r;
        let den = (one_minus_r * one_minus_r + 4.0 * r * s * s).sqrt();
        if den == 0.0 {
            return f32::INFINITY;
        }
        (num / den) as f32
    }
}
