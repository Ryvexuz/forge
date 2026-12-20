//! Windowed-sinc FIR filter design and direct-form streaming convolution.
//!
//! Provides symmetric window generators ([`window`], including Kaiser via a local modified Bessel
//! `I0` series [`bessel_i0`]), Type-I linear-phase windowed-sinc filter design ([`design`]),
//! direct DTFT magnitude evaluation ([`magnitude_at`]), and a direct-form streaming filter
//! ([`Fir`]).

use std::f64::consts::PI;
use std::fmt;

/// Minimum supported tap count for [`design`].
pub const MIN_TAPS: usize = 3;

/// Maximum supported tap count for [`design`].
pub const MAX_TAPS: usize = 4095;

/// Window functions for windowed-sinc FIR design.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Window {
    /// Uniform weights (`w[i] = 1`).
    Rectangular,
    /// Raised-cosine Hann window (`0.5 * (1 - cos(2*pi*i/(n-1)))`).
    Hann,
    /// Hamming window (`0.54 - 0.46 * cos(2*pi*i/(n-1))`).
    Hamming,
    /// Three-term Blackman window (`0.42 - 0.5 * cos(2*pi*i/(n-1)) + 0.08 * cos(4*pi*i/(n-1))`).
    Blackman,
    /// Kaiser window parameterized by shape parameter `beta >= 0`.
    Kaiser { beta: f64 },
}

/// Target frequency-response shape for [`design`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FirKind {
    /// Low-pass filter with passband `[0, cutoff_hz]`, normalized to unity gain at DC.
    LowPass { cutoff_hz: f64 },
    /// High-pass filter with passband `[cutoff_hz, nyquist]`, normalized to unity gain at Nyquist.
    HighPass { cutoff_hz: f64 },
    /// Band-pass filter with passband `[low_hz, high_hz]`, normalized to unity gain at band center.
    BandPass { low_hz: f64, high_hz: f64 },
    /// Band-stop (notch) filter rejecting `[low_hz, high_hz]`, normalized to unity gain at DC.
    BandStop { low_hz: f64, high_hz: f64 },
}

/// Errors returned by [`window`] and [`design`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirError {
    /// A parameter (such as cutoff or Kaiser `beta`) is NaN, infinite, negative `beta`, or caused
    /// a non-finite intermediate value.
    NonFinite,
    /// Sample rate is non-finite or `<= 0`.
    InvalidSampleRate,
    /// Tap count is invalid (zero for [`window`], or even / outside `3..=4095` for [`design`]).
    InvalidTaps,
    /// A cutoff frequency is `<= 0` or `>= sample_rate / 2`.
    CutoffOutOfRange,
    /// `low_hz >= high_hz` for a band-pass or band-stop filter.
    BandOrder,
}

impl fmt::Display for FirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::NonFinite => "FIR input or coefficient is non-finite or invalid",
            Self::InvalidSampleRate => "FIR sample rate must be finite and greater than 0",
            Self::InvalidTaps => "FIR tap count is invalid",
            Self::CutoffOutOfRange => "FIR cutoff frequency must lie strictly inside (0, Nyquist)",
            Self::BandOrder => "FIR low_hz must be strictly less than high_hz",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for FirError {}

/// Modified Bessel function of the first kind of order zero, `I0(x)`, computed via its power
/// series to relative precision better than `1e-15`.
///
/// Returns `f64::NAN` when `x` is not finite, and `f64::INFINITY` if the result overflows `f64`.
pub fn bessel_i0(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let half_x = 0.5 * x.abs();
    let half_x_sq = half_x * half_x;
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    for k in 1_u32..=1000 {
        let kf = f64::from(k);
        term *= half_x_sq / (kf * kf);
        sum += term;
        if !sum.is_finite() {
            return f64::INFINITY;
        }
        if term <= sum * 1e-16 {
            break;
        }
    }
    sum
}

/// Generates a symmetric window of length `n`.
///
/// Fails with [`FirError::NonFinite`] if `kind` is `Window::Kaiser { beta }` with non-finite,
/// negative, or overflowing `beta`, and with [`FirError::InvalidTaps`] if `n == 0`.
pub fn window(kind: Window, n: usize) -> Result<Vec<f64>, FirError> {
    let kaiser_denom = match kind {
        Window::Kaiser { beta } => {
            if !beta.is_finite() || beta < 0.0 {
                return Err(FirError::NonFinite);
            }
            let d = bessel_i0(beta);
            if !d.is_finite() || d <= 0.0 {
                return Err(FirError::NonFinite);
            }
            d
        }
        _ => 1.0,
    };

    if n == 0 {
        return Err(FirError::InvalidTaps);
    }
    if n == 1 {
        return Ok(vec![1.0]);
    }

    let mut w = vec![0.0; n];
    let m = (n - 1) as f64;
    let half = (n - 1) / 2;

    for i in 0..=half {
        let val = match kind {
            Window::Rectangular => 1.0,
            Window::Hann => {
                let phase = 2.0 * PI * (i as f64) / m;
                0.5 * (1.0 - phase.cos())
            }
            Window::Hamming => {
                let phase = 2.0 * PI * (i as f64) / m;
                0.54 - 0.46 * phase.cos()
            }
            Window::Blackman => {
                let phase = 2.0 * PI * (i as f64) / m;
                let v = 0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos();
                if v < 0.0 && v > -1e-15 { 0.0 } else { v }
            }
            Window::Kaiser { beta } => {
                if beta == 0.0 {
                    1.0
                } else {
                    let ratio = (2.0 * (i as f64)) / m - 1.0;
                    let radicand = (1.0 - ratio * ratio).max(0.0);
                    let num = bessel_i0(beta * radicand.sqrt());
                    if !num.is_finite() {
                        return Err(FirError::NonFinite);
                    }
                    num / kaiser_denom
                }
            }
        };
        if !val.is_finite() {
            return Err(FirError::NonFinite);
        }
        w[i] = val;
        w[n - 1 - i] = val;
    }

    Ok(w)
}

#[inline]
fn ideal_lowpass_sample(k: isize, fc: f64) -> f64 {
    if k == 0 {
        2.0 * fc
    } else {
        let kf = k as f64;
        (2.0 * PI * fc * kf).sin() / (PI * kf)
    }
}

/// Evaluates the zero-phase real amplitude `A(w)` of an odd-length symmetric FIR filter at radial
/// frequency `w` (radians/sample).
fn zero_phase_gain(taps: &[f64], omega: f64) -> f64 {
    let center = taps.len() / 2;
    let mut acc = taps[center];
    for k in 1..=center {
        acc += 2.0 * taps[center + k] * (omega * (k as f64)).cos();
    }
    acc
}

/// Designs a symmetric (Type-I linear-phase) windowed-sinc FIR filter.
///
/// `num_taps` must be odd and within `3..=4095`. Passband gain is normalized to unity at:
/// - DC (`0 Hz`) for [`FirKind::LowPass`] and [`FirKind::BandStop`],
/// - Nyquist (`sample_rate / 2`) for [`FirKind::HighPass`],
/// - band center (`(low_hz + high_hz) / 2`) for [`FirKind::BandPass`].
pub fn design(
    kind: FirKind,
    num_taps: usize,
    sample_rate: f64,
    win: Window,
) -> Result<Vec<f64>, FirError> {
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return Err(FirError::InvalidSampleRate);
    }
    if !(MIN_TAPS..=MAX_TAPS).contains(&num_taps) || num_taps.is_multiple_of(2) {
        return Err(FirError::InvalidTaps);
    }

    let nyquist = 0.5 * sample_rate;
    match kind {
        FirKind::LowPass { cutoff_hz } | FirKind::HighPass { cutoff_hz } => {
            if !cutoff_hz.is_finite() {
                return Err(FirError::NonFinite);
            }
            if cutoff_hz <= 0.0 || cutoff_hz >= nyquist {
                return Err(FirError::CutoffOutOfRange);
            }
        }
        FirKind::BandPass { low_hz, high_hz } | FirKind::BandStop { low_hz, high_hz } => {
            if !low_hz.is_finite() || !high_hz.is_finite() {
                return Err(FirError::NonFinite);
            }
            if low_hz <= 0.0 || low_hz >= nyquist || high_hz <= 0.0 || high_hz >= nyquist {
                return Err(FirError::CutoffOutOfRange);
            }
            if low_hz >= high_hz {
                return Err(FirError::BandOrder);
            }
        }
    }

    let w = window(win, num_taps)?;
    let center = num_taps / 2;
    let mut taps = vec![0.0; num_taps];

    for i in 0..=center {
        let k = (i as isize) - (center as isize);
        let ideal = match kind {
            FirKind::LowPass { cutoff_hz } => ideal_lowpass_sample(k, cutoff_hz / sample_rate),
            FirKind::HighPass { cutoff_hz } => {
                let lp = ideal_lowpass_sample(k, cutoff_hz / sample_rate);
                if k == 0 { 1.0 - lp } else { -lp }
            }
            FirKind::BandPass { low_hz, high_hz } => {
                ideal_lowpass_sample(k, high_hz / sample_rate)
                    - ideal_lowpass_sample(k, low_hz / sample_rate)
            }
            FirKind::BandStop { low_hz, high_hz } => {
                let bp = ideal_lowpass_sample(k, high_hz / sample_rate)
                    - ideal_lowpass_sample(k, low_hz / sample_rate);
                if k == 0 { 1.0 - bp } else { -bp }
            }
        };
        let val = ideal * w[i];
        taps[i] = val;
        taps[num_taps - 1 - i] = val;
    }

    let norm_omega = match kind {
        FirKind::LowPass { .. } | FirKind::BandStop { .. } => 0.0,
        FirKind::HighPass { .. } => PI,
        FirKind::BandPass { low_hz, high_hz } => PI * (low_hz + high_hz) / sample_rate,
    };

    let gain = zero_phase_gain(&taps, norm_omega);
    if !gain.is_finite() || gain == 0.0 {
        return Err(FirError::NonFinite);
    }

    for i in 0..=center {
        let normalized = taps[i] / gain;
        if !normalized.is_finite() {
            return Err(FirError::NonFinite);
        }
        taps[i] = normalized;
        taps[num_taps - 1 - i] = normalized;
    }

    Ok(taps)
}

/// Evaluates the exact DTFT magnitude `|H(e^{j*w})|` of `taps` at `freq_hz` for `sample_rate`.
///
/// Returns `f64::NAN` if `sample_rate` is non-finite or `<= 0`, if `freq_hz` is non-finite, or if
/// any tap is non-finite. Returns `0.0` when `taps` is empty. Never panics.
pub fn magnitude_at(taps: &[f64], freq_hz: f64, sample_rate: f64) -> f64 {
    if !sample_rate.is_finite() || sample_rate <= 0.0 || !freq_hz.is_finite() {
        return f64::NAN;
    }
    if taps.is_empty() {
        return 0.0;
    }
    if taps.iter().any(|t| !t.is_finite()) {
        return f64::NAN;
    }

    let omega = 2.0 * PI * freq_hz / sample_rate;
    let mut re = 0.0;
    let mut im = 0.0;
    for (k, &h) in taps.iter().enumerate() {
        let (s, c) = (omega * (k as f64)).sin_cos();
        re += h * c;
        im -= h * s;
    }
    re.hypot(im)
}

/// Direct-form streaming FIR filter using a circular delay buffer in `f64`.
#[derive(Debug, Clone, PartialEq)]
pub struct Fir {
    taps: Vec<f64>,
    history: Vec<f64>,
    pos: usize,
}

impl Fir {
    /// Creates a new FIR filter with the given `taps` and zeroed delay history.
    pub fn new(taps: Vec<f64>) -> Self {
        let history = vec![0.0; taps.len()];
        Self {
            taps,
            history,
            pos: 0,
        }
    }

    /// Returns the filter's impulse-response taps.
    pub fn taps(&self) -> &[f64] {
        &self.taps
    }

    /// Filters a single sample in `f64`.
    ///
    /// Non-finite inputs are treated as `0.0` so a bad sample cannot poison the delay line.
    /// Returns `0.0` if the filter has no taps.
    #[inline]
    pub fn process_sample(&mut self, x: f64) -> f64 {
        let n = self.taps.len();
        if n == 0 {
            return 0.0;
        }
        let sample = if x.is_finite() { x } else { 0.0 };
        self.history[self.pos] = sample;

        let mut acc = 0.0;
        for (&h, &s) in self.taps[..=self.pos]
            .iter()
            .zip(self.history[..=self.pos].iter().rev())
        {
            acc += h * s;
        }
        for (&h, &s) in self.taps[self.pos + 1..]
            .iter()
            .zip(self.history[self.pos + 1..].iter().rev())
        {
            acc += h * s;
        }

        self.pos += 1;
        if self.pos == n {
            self.pos = 0;
        }
        acc
    }

    /// Filters `min(input.len(), output.len())` samples from `input` into `output`.
    ///
    /// Never panics on mismatched or empty slices.
    pub fn process_block(&mut self, input: &[f32], output: &mut [f32]) {
        for (&x, y) in input.iter().zip(output.iter_mut()) {
            *y = self.process_sample(f64::from(x)) as f32;
        }
    }

    /// Clears the delay history while preserving the filter taps.
    pub fn reset(&mut self) {
        self.history.fill(0.0);
        self.pos = 0;
    }
}
