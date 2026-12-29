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
    /// Never panics on mismatched or empty slices. Produces bit-identical output and
    /// delay-line state to calling [`Fir::process_sample`] on each sample in order.
    pub fn process_block(&mut self, input: &[f32], output: &mut [f32]) {
        let len = input.len().min(output.len());
        let n = self.taps.len();
        if len == 0 {
            return;
        }
        if n == 0 {
            output[..len].fill(0.0);
            return;
        }
        if len < 4 || n > MAX_TAPS {
            for (&x, y) in input[..len].iter().zip(&mut output[..len]) {
                *y = self.process_sample(f64::from(x)) as f32;
            }
            return;
        }

        #[cfg(target_arch = "x86_64")]
        let use_avx2 = std::arch::is_x86_feature_detected!("avx2");
        #[cfg(not(target_arch = "x86_64"))]
        let use_avx2 = false;

        if n <= 256 {
            let mut win = [0.0_f64; 512];
            self.process_block_with_window(&input[..len], &mut output[..len], &mut win, use_avx2);
        } else {
            self.process_block_large(&input[..len], &mut output[..len], use_avx2);
        }
    }

    #[inline(never)]
    fn process_block_large(&mut self, input: &[f32], output: &mut [f32], use_avx2: bool) {
        let mut win = [0.0_f64; MAX_TAPS + 256];
        self.process_block_with_window(input, output, &mut win, use_avx2);
    }

    fn process_block_with_window(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        win: &mut [f64],
        use_avx2: bool,
    ) {
        let n = self.taps.len();
        let hist_len = n - 1;
        let max_chunk = (win.len() - hist_len) & !3;
        debug_assert!(max_chunk >= 4);

        // Linearize existing `n - 1` previous samples into `win[..hist_len]` in chronological
        // order (oldest first, most recent at `hist_len - 1`).
        let tail_len = hist_len - self.pos;
        if tail_len > 0 {
            win[..tail_len].copy_from_slice(&self.history[self.pos + 1..]);
        }
        if self.pos > 0 {
            win[tail_len..hist_len].copy_from_slice(&self.history[..self.pos]);
        }

        let mut offset = 0usize;
        let len = input.len();
        while offset < len {
            let chunk = (len - offset).min(max_chunk);
            for (dst, &x) in win[hist_len..hist_len + chunk]
                .iter_mut()
                .zip(&input[offset..offset + chunk])
            {
                *dst = if x.is_finite() { f64::from(x) } else { 0.0 };
            }

            let out_slice = &mut output[offset..offset + chunk];
            let body = chunk & !3;
            if body > 0 {
                #[cfg(target_arch = "x86_64")]
                if use_avx2 {
                    // SAFETY: `use_avx2` verified via `is_x86_feature_detected!("avx2")`, and
                    // `win.len() >= hist_len + body` with `hist_len == taps.len() - 1`.
                    unsafe {
                        fir_convolve_4x_avx2(&self.taps, win, &mut out_slice[..body]);
                    }
                } else {
                    fir_convolve_4x_scalar(&self.taps, win, &mut out_slice[..body]);
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    let _ = use_avx2;
                    fir_convolve_4x_scalar(&self.taps, win, &mut out_slice[..body]);
                }
            }
            for (j, dst) in out_slice[body..chunk].iter_mut().enumerate() {
                let mut acc = 0.0_f64;
                let base = hist_len + body + j;
                for (k, &h) in self.taps.iter().enumerate() {
                    acc += h * win[base - k];
                }
                *dst = acc as f32;
            }

            // Write back the `chunk.min(n)` most recent new samples into `self.history` so
            // `self.history` and `self.pos` match `process_sample` bit-for-bit.
            let write_count = chunk.min(n);
            let src_start = hist_len + chunk - write_count;
            let dst_start = (self.pos + chunk - write_count) % n;
            let first = write_count.min(n - dst_start);
            self.history[dst_start..dst_start + first]
                .copy_from_slice(&win[src_start..src_start + first]);
            let second = write_count - first;
            if second > 0 {
                self.history[..second]
                    .copy_from_slice(&win[src_start + first..src_start + write_count]);
            }
            self.pos = (self.pos + chunk) % n;

            offset += chunk;
            if offset < len && hist_len > 0 {
                win.copy_within(chunk..chunk + hist_len, 0);
            }
        }
    }

    /// Clears the delay history while preserving the filter taps.
    pub fn reset(&mut self) {
        self.history.fill(0.0);
        self.pos = 0;
    }
}

/// Evaluates `out.len()` (multiple of 4) FIR outputs 4-at-a-time in exact `k = 0..n` order
/// using `mul_pd` + `add_pd` (no FMA), guaranteeing bit-for-bit parity with `Fir::process_sample`.
fn fir_convolve_4x_scalar(taps: &[f64], win: &[f64], out: &mut [f32]) {
    let hist_len = taps.len() - 1;
    let (out_chunks, _) = out.as_chunks_mut::<4>();
    for (block_idx, dst) in out_chunks.iter_mut().enumerate() {
        let base = hist_len + block_idx * 4;
        let mut a0 = 0.0_f64;
        let mut a1 = 0.0_f64;
        let mut a2 = 0.0_f64;
        let mut a3 = 0.0_f64;
        for (k, &h) in taps.iter().enumerate() {
            let idx = base - k;
            a0 += h * win[idx];
            a1 += h * win[idx + 1];
            a2 += h * win[idx + 2];
            a3 += h * win[idx + 3];
        }
        *dst = [a0 as f32, a1 as f32, a2 as f32, a3 as f32];
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
/// # Safety
/// Caller must guarantee AVX2 is supported on the current CPU and `win.len() >= taps.len() - 1 + out.len()`.
unsafe fn fir_convolve_4x_avx2(taps: &[f64], win: &[f64], out: &mut [f32]) {
    use std::arch::x86_64::*;
    let hist_len = taps.len() - 1;
    let win_ptr = win.as_ptr();
    let (out_chunks, _) = out.as_chunks_mut::<4>();
    for (block_idx, dst) in out_chunks.iter_mut().enumerate() {
        let base = hist_len + block_idx * 4;
        let mut acc = _mm256_setzero_pd();
        for (k, &h) in taps.iter().enumerate() {
            let hv = _mm256_set1_pd(h);
            // SAFETY: `base >= hist_len`, `k <= hist_len`, and `base - k + 4 <= win.len()`.
            let xv = unsafe { _mm256_loadu_pd(win_ptr.add(base - k)) };
            acc = _mm256_add_pd(acc, _mm256_mul_pd(hv, xv));
        }
        let f32s = _mm256_cvtpd_ps(acc);
        // SAFETY: `dst` points to 4 contiguous `f32` values (`16` bytes, unaligned store).
        unsafe { _mm_storeu_ps(dst.as_mut_ptr(), f32s) };
    }
}

#[cfg(test)]
mod simd_tests {
    use super::*;

    #[test]
    fn fir_avx2_and_scalar_match_process_sample_bit_exact() {
        let taps = design(
            FirKind::LowPass { cutoff_hz: 6_000.0 },
            127,
            48_000.0,
            Window::Kaiser { beta: 6.0 },
        )
        .unwrap();
        let input: Vec<f32> = (0..1031)
            .map(|i| {
                if i == 17 {
                    f32::NAN
                } else if i == 503 {
                    f32::INFINITY
                } else {
                    ((i as f32) * 0.071).sin() * 0.8
                }
            })
            .collect();

        let mut ref_fir = Fir::new(taps.clone());
        let mut ref_out = vec![0.0_f32; input.len()];
        for (i, &x) in input.iter().enumerate() {
            ref_out[i] = ref_fir.process_sample(f64::from(x)) as f32;
        }

        // Test scalar block path explicitly
        let mut scalar_fir = Fir::new(taps.clone());
        let mut scalar_out = vec![0.0_f32; input.len()];
        let mut win = [0.0_f64; 512];
        scalar_fir.process_block_with_window(
            &input[..313],
            &mut scalar_out[..313],
            &mut win,
            false,
        );
        scalar_fir.process_block_with_window(
            &input[313..],
            &mut scalar_out[313..],
            &mut win,
            false,
        );
        for (i, (&a, &b)) in scalar_out.iter().zip(&ref_out).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "scalar mismatch at {i}");
        }
        assert_eq!(scalar_fir, ref_fir);

        // Test default process_block (AVX2 on x86_64 with AVX2)
        let mut fast_fir = Fir::new(taps);
        let mut fast_out = vec![0.0_f32; input.len()];
        fast_fir.process_block(&input[..313], &mut fast_out[..313]);
        fast_fir.process_block(&input[313..], &mut fast_out[313..]);
        for (i, (&a, &b)) in fast_out.iter().zip(&ref_out).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "avx2/fast mismatch at {i}");
        }
        assert_eq!(fast_fir, ref_fir);
    }
}
