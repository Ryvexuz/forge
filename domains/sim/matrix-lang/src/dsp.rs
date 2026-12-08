//! Radix-2 Cooley-Tukey FFT, Hamming-windowed sinc FIR low-pass filter, and convolution.

#[must_use]
pub fn fft_magnitude(signal: &[f64]) -> Vec<f64> {
    let n = signal.len().next_power_of_two();
    let mut re = vec![0.0_f64; n];
    let mut im = vec![0.0_f64; n];
    re[..signal.len()].copy_from_slice(signal);

    // Bit-reversal permutation
    let mut j = 0_usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2_usize;
    while len <= n {
        let ang = -std::f64::consts::TAU / len as f64;
        let (wlen_im, wlen_re) = ang.sin_cos();
        for start in (0..n).step_by(len) {
            let (mut w_re, mut w_im) = (1.0_f64, 0.0_f64);
            for k in 0..(len / 2) {
                let u_re = re[start + k];
                let u_im = im[start + k];
                let v_re = re[start + k + len / 2] * w_re - im[start + k + len / 2] * w_im;
                let v_im = re[start + k + len / 2] * w_im + im[start + k + len / 2] * w_re;
                re[start + k] = u_re + v_re;
                im[start + k] = u_im + v_im;
                re[start + k + len / 2] = u_re - v_re;
                im[start + k + len / 2] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
        }
        len <<= 1;
    }

    let half = n / 2 + 1;
    let scale = 2.0 / signal.len().max(1) as f64;
    (0..half)
        .map(|k| {
            let s = if k == 0 { 1.0 / signal.len().max(1) as f64 } else { scale };
            (re[k] * re[k] + im[k] * im[k]).sqrt() * s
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

/// Same-length causal-centered FIR convolution.
#[must_use]
pub fn conv1d_same(signal: &[f64], kernel: &[f64]) -> Vec<f64> {
    let half = kernel.len() / 2;
    let mut out = vec![0.0_f64; signal.len()];
    for (i, dst) in out.iter_mut().enumerate() {
        let mut acc = 0.0;
        for (k, &w) in kernel.iter().enumerate() {
            let src_i = i as isize + (k as isize - half as isize);
            if src_i >= 0 && (src_i as usize) < signal.len() {
                acc += signal[src_i as usize] * w;
            }
        }
        *dst = acc;
    }
    out
}
