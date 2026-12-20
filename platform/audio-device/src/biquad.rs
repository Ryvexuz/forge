//! RBJ "Audio EQ Cookbook" biquad coefficient design and transposed direct-form II processing.
//!
//! [`design`] validates its inputs fail-closed and returns normalized coefficients (a0 = 1) that
//! are guaranteed to pass [`is_stable`]. [`Biquad`] runs the filter in `f64` internally with no
//! allocation, flushing the state to exactly zero once both delay elements fall below
//! [`DENORMAL_FLUSH`] so long silences decay to 0 instead of lingering in subnormal range.

use std::f64::consts::PI;
use std::fmt;

/// Magnitude below which both filter delay elements together are flushed to exactly zero.
pub const DENORMAL_FLUSH: f64 = 1e-30;

/// Largest accepted Q.
pub const MAX_Q: f64 = 1000.0;

/// Largest accepted absolute gain, in dB, for peaking and shelving filters.
pub const MAX_GAIN_DB: f64 = 48.0;

/// Filter response shape. Gains are in dB and only apply to peaking and shelving kinds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterKind {
    LowPass,
    HighPass,
    /// Constant 0 dB peak gain band-pass.
    BandPass,
    Notch,
    AllPass,
    Peaking {
        gain_db: f64,
    },
    LowShelf {
        gain_db: f64,
    },
    HighShelf {
        gain_db: f64,
    },
}

/// Biquad coefficients normalized so that a0 = 1:
/// `H(z) = (b0 + b1 z^-1 + b2 z^-2) / (1 + a1 z^-1 + a2 z^-2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

/// Reasons [`design`] rejects its inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiquadError {
    /// An input (sample rate, frequency, Q or gain) is NaN or infinite, or the design produced a
    /// non-finite coefficient.
    NonFinite,
    /// The sample rate is not strictly positive.
    BadSampleRate,
    /// The frequency is not strictly inside (0, sample_rate / 2), or is so close to DC or Nyquist
    /// that the designed filter would not be numerically stable.
    FreqOutOfRange,
    /// Q is not in (0, 1000], or is so small that the designed filter would not be numerically
    /// stable.
    BadQ,
    /// |gain_db| exceeds 48 dB.
    GainOutOfRange,
}

impl fmt::Display for BiquadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "biquad input or coefficient is not finite",
            Self::BadSampleRate => "biquad sample rate must be greater than 0",
            Self::FreqOutOfRange => "biquad frequency must be inside (0, sample_rate / 2)",
            Self::BadQ => "biquad Q must be inside (0, 1000]",
            Self::GainOutOfRange => "biquad gain must be within +/-48 dB",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for BiquadError {}

/// Designs RBJ cookbook coefficients for `kind` at `freq` Hz with quality factor `q`.
///
/// Inputs are checked in order: non-finite values, sample rate, frequency, Q, gain. The result is
/// always finite and passes [`is_stable`]; designs that would round to an unstable filter are
/// rejected with [`BiquadError::FreqOutOfRange`] (a frequency vanishingly close to DC or Nyquist)
/// or [`BiquadError::BadQ`] (a vanishingly small Q).
pub fn design(
    kind: FilterKind,
    sample_rate: f64,
    freq: f64,
    q: f64,
) -> Result<Coeffs, BiquadError> {
    let gain_db = match kind {
        FilterKind::Peaking { gain_db }
        | FilterKind::LowShelf { gain_db }
        | FilterKind::HighShelf { gain_db } => gain_db,
        _ => 0.0,
    };
    if !(sample_rate.is_finite() && freq.is_finite() && q.is_finite() && gain_db.is_finite()) {
        return Err(BiquadError::NonFinite);
    }
    if sample_rate <= 0.0 {
        return Err(BiquadError::BadSampleRate);
    }
    if freq <= 0.0 || freq >= sample_rate * 0.5 {
        return Err(BiquadError::FreqOutOfRange);
    }
    if q <= 0.0 || q > MAX_Q {
        return Err(BiquadError::BadQ);
    }
    if gain_db.abs() > MAX_GAIN_DB {
        return Err(BiquadError::GainOutOfRange);
    }

    let w0 = 2.0 * PI * freq / sample_rate;
    let (sin_w0, cos_w0) = w0.sin_cos();
    let alpha = sin_w0 / (2.0 * q);
    let amp = 10f64.powf(gain_db / 40.0);

    let (b0, b1, b2, a0, a1, a2) = match kind {
        FilterKind::LowPass => {
            let k = 1.0 - cos_w0;
            (k * 0.5, k, k * 0.5, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
        }
        FilterKind::HighPass => {
            let k = 1.0 + cos_w0;
            (
                k * 0.5,
                -k,
                k * 0.5,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            )
        }
        FilterKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha),
        FilterKind::Notch => (
            1.0,
            -2.0 * cos_w0,
            1.0,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
        FilterKind::AllPass => (
            1.0 - alpha,
            -2.0 * cos_w0,
            1.0 + alpha,
            1.0 + alpha,
            -2.0 * cos_w0,
            1.0 - alpha,
        ),
        FilterKind::Peaking { .. } => (
            1.0 + alpha * amp,
            -2.0 * cos_w0,
            1.0 - alpha * amp,
            1.0 + alpha / amp,
            -2.0 * cos_w0,
            1.0 - alpha / amp,
        ),
        FilterKind::LowShelf { .. } => {
            let s = 2.0 * amp.sqrt() * alpha;
            let ap1 = amp + 1.0;
            let am1 = amp - 1.0;
            (
                amp * (ap1 - am1 * cos_w0 + s),
                2.0 * amp * (am1 - ap1 * cos_w0),
                amp * (ap1 - am1 * cos_w0 - s),
                ap1 + am1 * cos_w0 + s,
                -2.0 * (am1 + ap1 * cos_w0),
                ap1 + am1 * cos_w0 - s,
            )
        }
        FilterKind::HighShelf { .. } => {
            let s = 2.0 * amp.sqrt() * alpha;
            let ap1 = amp + 1.0;
            let am1 = amp - 1.0;
            (
                amp * (ap1 + am1 * cos_w0 + s),
                -2.0 * amp * (am1 + ap1 * cos_w0),
                amp * (ap1 + am1 * cos_w0 - s),
                ap1 - am1 * cos_w0 + s,
                2.0 * (am1 - ap1 * cos_w0),
                ap1 - am1 * cos_w0 - s,
            )
        }
    };

    let coeffs = Coeffs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    };
    let finite = [coeffs.b0, coeffs.b1, coeffs.b2, coeffs.a1, coeffs.a2]
        .iter()
        .all(|v| v.is_finite());
    if !finite {
        return Err(BiquadError::NonFinite);
    }
    if !is_stable(&coeffs) {
        // A large alpha means Q is so small relative to sin(w0) that the poles rounded onto the
        // unit circle; otherwise the frequency sits too close to DC or Nyquist.
        return Err(if alpha > 1.0 {
            BiquadError::BadQ
        } else {
            BiquadError::FreqOutOfRange
        });
    }
    Ok(coeffs)
}

/// Evaluates |H(e^{jω})| with ω = 2π·freq/sample_rate.
///
/// Returns NaN when `sample_rate` is not a positive finite number or `freq` or a coefficient is
/// not finite; it never panics.
pub fn magnitude_at(c: &Coeffs, freq: f64, sample_rate: f64) -> f64 {
    let coeffs_finite = c.b0.is_finite()
        && c.b1.is_finite()
        && c.b2.is_finite()
        && c.a1.is_finite()
        && c.a2.is_finite();
    if !(coeffs_finite && sample_rate.is_finite() && sample_rate > 0.0 && freq.is_finite()) {
        return f64::NAN;
    }
    let w = 2.0 * PI * freq / sample_rate;
    let (s1, c1) = w.sin_cos();
    let (s2, c2) = (2.0 * w).sin_cos();
    // z^-1 = cos w - j sin w, z^-2 = cos 2w - j sin 2w.
    let num_re = c.b0 + c.b1 * c1 + c.b2 * c2;
    let num_im = -(c.b1 * s1 + c.b2 * s2);
    let den_re = 1.0 + c.a1 * c1 + c.a2 * c2;
    let den_im = -(c.a1 * s1 + c.a2 * s2);
    let num = num_re.hypot(num_im);
    let den = den_re.hypot(den_im);
    if den == 0.0 {
        return f64::INFINITY;
    }
    num / den
}

/// Stability-triangle test: both poles lie strictly inside the unit circle exactly when
/// |a2| < 1 and |a1| < 1 + a2. Non-finite coefficients are reported unstable.
pub fn is_stable(c: &Coeffs) -> bool {
    c.a1.is_finite() && c.a2.is_finite() && c.a2.abs() < 1.0 && c.a1.abs() < 1.0 + c.a2
}

/// A single biquad section in transposed direct-form II with `f64` state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    coeffs: Coeffs,
    z1: f64,
    z2: f64,
}

impl Biquad {
    /// Creates a filter with cleared state.
    pub fn new(coeffs: Coeffs) -> Self {
        Self {
            coeffs,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// The coefficients this filter runs with.
    pub fn coeffs(&self) -> &Coeffs {
        &self.coeffs
    }

    /// Filters one sample. A non-finite input sample is treated as silence so a single bad
    /// sample cannot poison the filter state.
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let x = if x.is_finite() { f64::from(x) } else { 0.0 };
        let c = &self.coeffs;
        let y = c.b0 * x + self.z1;
        let z1 = c.b1 * x - c.a1 * y + self.z2;
        let z2 = c.b2 * x - c.a2 * y;
        // Flush both delay elements together. Zeroing one alone while it crosses zero injects an
        // error that a low-frequency, high-gain recursion amplifies into a sustained limit cycle
        // just above the threshold, so the decay would never reach exactly 0.
        if z1.abs() < DENORMAL_FLUSH && z2.abs() < DENORMAL_FLUSH {
            self.z1 = 0.0;
            self.z2 = 0.0;
        } else {
            self.z1 = z1;
            self.z2 = z2;
        }
        y as f32
    }

    /// Filters `buf` in place; identical to calling [`Biquad::process`] on each sample in order.
    pub fn process_block(&mut self, buf: &mut [f32]) {
        for sample in buf.iter_mut() {
            *sample = self.process(*sample);
        }
    }

    /// Clears the delay state, keeping the coefficients.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}
