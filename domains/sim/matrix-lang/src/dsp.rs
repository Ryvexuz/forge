//! Signal processing for real, uniformly sampled vectors.
use numerics::fft::{Complex, FftPlan};

/// Single-sided amplitude spectrum, zero padded to a power of two.
/// Normalize by input length. DC and Nyquist have no mirrored partner.
#[must_use]
pub fn fft_magnitude(signal: &[f64]) -> Vec<f64> {
    let n = signal.len().next_power_of_two();
    let mut bins = vec![Complex::default(); n];
    for (bin, sample) in bins.iter_mut().zip(signal) {
        bin.re = *sample;
    }
    FftPlan::new(n)
        .expect("power-of-two transform length is positive")
        .forward_in_place(&mut bins)
        .expect("buffer matches plan length");
    bins[..=n / 2]
        .iter()
        .enumerate()
        .map(|(k, bin)| {
            let scale = if k == 0 || k == n / 2 { 1.0 } else { 2.0 };
            bin.re.hypot(bin.im) / signal.len().max(1) as f64 * scale
        })
        .collect()
}

/// Designs a normalized Hamming-windowed sinc FIR low-pass filter (`taps` odd recommended).
#[must_use]
pub fn fir_lowpass(taps: usize, cutoff_hz: f64, sample_rate: f64) -> Vec<f64> {
    let m = taps.max(3) | 1;
    let half = (m - 1) as f64 * 0.5;
    let fc = (cutoff_hz / sample_rate).clamp(1e-4, 0.49);
    let mut h = Vec::with_capacity(m);
    let mut sum = 0.0_f64;
    for i in 0..m {
        let n = i as f64 - half;
        let sinc = if n.abs() < 1e-12 {
            2.0 * fc
        } else {
            (std::f64::consts::TAU * fc * n).sin() / (std::f64::consts::PI * n)
        };
        let win = 0.54 - 0.46 * (std::f64::consts::TAU * i as f64 / (m - 1) as f64).cos();
        let v = sinc * win;
        h.push(v);
        sum += v;
    }
    if sum.abs() > 1e-12 {
        for v in &mut h {
            *v /= sum;
        }
    }
    h
}

/// Zero-extended linear convolution, retaining signal.len() samples beginning
/// at index floor(kernel.len() / 2) of the full convolution, even for even taps.
#[must_use]
pub fn conv1d_same(signal: &[f64], kernel: &[f64]) -> Vec<f64> {
    let half = kernel.len() / 2;
    let mut out = vec![0.0_f64; signal.len()];
    for (i, dst) in out.iter_mut().enumerate() {
        let mut acc = 0.0;
        for (k, &w) in kernel.iter().enumerate() {
            let src_i = i as isize + half as isize - k as isize;
            if src_i >= 0 && (src_i as usize) < signal.len() {
                acc += signal[src_i as usize] * w;
            }
        }
        *dst = acc;
    }
    out
}

/// Unnormalized `N`-point DFT of a real signal (no padding, any `N >= 1`):
/// `X[k] = sum_n x[n] e^{-2 pi i k n / N}`. Returns `(re, im)`, each length `N`.
#[must_use]
pub fn fft_real(signal: &[f64]) -> (Vec<f64>, Vec<f64>) {
    if signal.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut bins: Vec<Complex> = signal.iter().map(|&re| Complex::new(re, 0.0)).collect();
    FftPlan::new(bins.len())
        .expect("transform length is positive")
        .forward_in_place(&mut bins)
        .expect("buffer matches plan length");
    bins.iter().map(|b| (b.re, b.im)).unzip()
}

/// Real part of the `1/N`-scaled inverse DFT of the spectrum `re + i im`.
/// For a Hermitian spectrum (the DFT of a real signal) this is the exact inverse.
/// Returns an empty vector when `re` and `im` differ in length.
#[must_use]
pub fn ifft_real(re: &[f64], im: &[f64]) -> Vec<f64> {
    if re.len() != im.len() || re.is_empty() {
        return Vec::new();
    }
    let mut bins: Vec<Complex> = re
        .iter()
        .zip(im)
        .map(|(&r, &i)| Complex::new(r, i))
        .collect();
    FftPlan::new(bins.len())
        .expect("transform length is positive")
        .inverse_in_place(&mut bins)
        .expect("buffer matches plan length");
    bins.iter().map(|b| b.re).collect()
}
