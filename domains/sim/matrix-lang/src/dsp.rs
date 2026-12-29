//! Signal processing for real, uniformly sampled vectors.
use numerics::fft::{Complex, FftPlan};
use std::cell::RefCell;

struct FftCache {
    plans: [(usize, Option<FftPlan>); 2],
    next_slot: usize,
    bins: Vec<Complex>,
}

impl FftCache {
    fn new() -> Self {
        Self {
            plans: [(0, None), (0, None)],
            next_slot: 0,
            bins: Vec::new(),
        }
    }
}

thread_local! {
    static FFT_CACHE: RefCell<FftCache> = RefCell::new(FftCache::new());
}

/// Single-sided amplitude spectrum, zero padded to a power of two.
/// Normalize by input length. DC and Nyquist have no mirrored partner.
#[must_use]
pub fn fft_magnitude(signal: &[f64]) -> Vec<f64> {
    let n = signal.len().next_power_of_two();
    let inv_len = 1.0 / signal.len().max(1) as f64;
    if n >= 16 {
        let m = n / 2;
        return FFT_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let FftCache {
                plans,
                next_slot,
                bins,
            } = &mut *cache;
            bins.clear();
            bins.resize(m, Complex::default());
            let pairs = signal.len() / 2;
            for k in 0..pairs {
                bins[k] = Complex::new(signal[2 * k], signal[2 * k + 1]);
            }
            if signal.len() & 1 == 1 {
                bins[pairs] = Complex::new(signal[signal.len() - 1], 0.0);
            }
            let plan = get_or_insert_plan(plans, next_slot, m);
            plan.forward_in_place(bins)
                .expect("buffer matches plan length");

            let mut out = vec![0.0_f64; m + 1];
            out[0] = (bins[0].re + bins[0].im).abs() * inv_len;
            out[m] = (bins[0].re - bins[0].im).abs() * inv_len;
            let scale2 = 2.0 * inv_len;
            let step = -std::f64::consts::TAU / n as f64;
            for k in 1..=m / 2 {
                let zk = bins[k];
                let zmk = bins[m - k];
                let xe_re = 0.5 * (zk.re + zmk.re);
                let xe_im = 0.5 * (zk.im - zmk.im);
                let xo_re = 0.5 * (zk.im + zmk.im);
                let xo_im = 0.5 * (zmk.re - zk.re);
                let (s, c) = (step * k as f64).sin_cos();
                let t_re = c * xo_re - s * xo_im;
                let t_im = c * xo_im + s * xo_re;
                out[k] = (xe_re + t_re).hypot(xe_im + t_im) * scale2;
                let mk = m - k;
                if mk != k {
                    out[mk] = (xe_re - t_re).hypot(xe_im - t_im) * scale2;
                }
            }
            out
        });
    }
    FFT_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let FftCache {
            plans,
            next_slot,
            bins,
        } = &mut *cache;
        bins.clear();
        bins.resize(n, Complex::default());
        for (bin, &sample) in bins.iter_mut().zip(signal) {
            bin.re = sample;
        }
        let plan = get_or_insert_plan(plans, next_slot, n);
        plan.forward_in_place(bins)
            .expect("buffer matches plan length");
        bins[..=n / 2]
            .iter()
            .enumerate()
            .map(|(k, bin)| {
                let scale = if k == 0 || k == n / 2 { 1.0 } else { 2.0 };
                bin.re.hypot(bin.im) * inv_len * scale
            })
            .collect()
    })
}

fn get_or_insert_plan<'a>(
    plans: &'a mut [(usize, Option<FftPlan>); 2],
    next_slot: &mut usize,
    n: usize,
) -> &'a FftPlan {
    if plans[0].0 == n && plans[0].1.is_some() {
        return plans[0].1.as_ref().expect("checked");
    }
    if plans[1].0 == n && plans[1].1.is_some() {
        return plans[1].1.as_ref().expect("checked");
    }
    let slot = *next_slot;
    *next_slot ^= 1;
    plans[slot] = (
        n,
        Some(FftPlan::new(n).expect("transform length is positive")),
    );
    plans[slot].1.as_ref().expect("just inserted")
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

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn conv1d_interior_avx2_fma(
    signal: &[f64],
    k_rev: &[f64],
    out: &mut [f64],
    base0: usize,
) {
    use std::arch::x86_64::*;

    let m = k_rev.len();
    let n_out = out.len();
    let m4 = m & !3;
    let mut i = 0usize;

    // 4 output samples x 4-wide FMA: each kernel vector is loaded once and reused 4x.
    while i + 4 <= n_out {
        let b = base0 + i;
        let mut a0 = _mm256_setzero_pd();
        let mut a1 = _mm256_setzero_pd();
        let mut a2 = _mm256_setzero_pd();
        let mut a3 = _mm256_setzero_pd();
        let mut j = 0usize;
        while j < m4 {
            // SAFETY: b + 3 + m4 <= base0 + n_out - 1 + m <= signal.len(), and j + 4 <= m.
            unsafe {
                let kv = _mm256_loadu_pd(k_rev.as_ptr().add(j));
                let s0 = _mm256_loadu_pd(signal.as_ptr().add(b + j));
                let s1 = _mm256_loadu_pd(signal.as_ptr().add(b + 1 + j));
                let s2 = _mm256_loadu_pd(signal.as_ptr().add(b + 2 + j));
                let s3 = _mm256_loadu_pd(signal.as_ptr().add(b + 3 + j));
                a0 = _mm256_fmadd_pd(s0, kv, a0);
                a1 = _mm256_fmadd_pd(s1, kv, a1);
                a2 = _mm256_fmadd_pd(s2, kv, a2);
                a3 = _mm256_fmadd_pd(s3, kv, a3);
            }
            j += 4;
        }
        // Horizontal sum of 4 __m256d accumulators into 4 scalar sums.
        let t01 = _mm256_hadd_pd(a0, a1);
        let t23 = _mm256_hadd_pd(a2, a3);
        let lo01 = _mm256_castpd256_pd128(t01);
        let hi01 = _mm256_extractf128_pd::<1>(t01);
        let s01 = _mm_add_pd(lo01, hi01);
        let lo23 = _mm256_castpd256_pd128(t23);
        let hi23 = _mm256_extractf128_pd::<1>(t23);
        let s23 = _mm_add_pd(lo23, hi23);

        let mut sums = [0.0_f64; 4];
        // SAFETY: sums holds 4 f64 values (two 128-bit stores).
        unsafe {
            _mm_storeu_pd(sums.as_mut_ptr(), s01);
            _mm_storeu_pd(sums.as_mut_ptr().add(2), s23);
        }
        while j < m {
            let w = k_rev[j];
            sums[0] += signal[b + j] * w;
            sums[1] += signal[b + 1 + j] * w;
            sums[2] += signal[b + 2 + j] * w;
            sums[3] += signal[b + 3 + j] * w;
            j += 1;
        }
        out[i] = sums[0];
        out[i + 1] = sums[1];
        out[i + 2] = sums[2];
        out[i + 3] = sums[3];
        i += 4;
    }
    while i < n_out {
        let b = base0 + i;
        let mut a0 = _mm256_setzero_pd();
        let mut j = 0usize;
        while j < m4 {
            // SAFETY: b + m4 <= signal.len() and j + 4 <= m.
            unsafe {
                let kv = _mm256_loadu_pd(k_rev.as_ptr().add(j));
                let sv = _mm256_loadu_pd(signal.as_ptr().add(b + j));
                a0 = _mm256_fmadd_pd(sv, kv, a0);
            }
            j += 4;
        }
        let mut tmp = [0.0_f64; 4];
        // SAFETY: tmp holds 4 f64 values.
        unsafe {
            _mm256_storeu_pd(tmp.as_mut_ptr(), a0);
        }
        let mut acc = (tmp[0] + tmp[1]) + (tmp[2] + tmp[3]);
        while j < m {
            acc += signal[b + j] * k_rev[j];
            j += 1;
        }
        out[i] = acc;
        i += 1;
    }
}

fn conv1d_interior_scalar(signal: &[f64], k_rev: &[f64], out: &mut [f64], base0: usize) {
    let m = k_rev.len();
    let n_out = out.len();
    let mut i = 0usize;
    while i + 4 <= n_out {
        let b = base0 + i;
        let mut s0 = 0.0_f64;
        let mut s1 = 0.0_f64;
        let mut s2 = 0.0_f64;
        let mut s3 = 0.0_f64;
        let sig = &signal[b..b + m + 3];
        for j in 0..m {
            let w = k_rev[j];
            s0 += sig[j] * w;
            s1 += sig[j + 1] * w;
            s2 += sig[j + 2] * w;
            s3 += sig[j + 3] * w;
        }
        out[i] = s0;
        out[i + 1] = s1;
        out[i + 2] = s2;
        out[i + 3] = s3;
        i += 4;
    }
    while i < n_out {
        let b = base0 + i;
        let mut acc = 0.0_f64;
        for (&s, &w) in signal[b..b + m].iter().zip(k_rev) {
            acc += s * w;
        }
        out[i] = acc;
        i += 1;
    }
}

/// Zero-extended linear convolution, retaining signal.len() samples beginning
/// at index floor(kernel.len() / 2) of the full convolution, even for even taps.
#[must_use]
pub fn conv1d_same(signal: &[f64], kernel: &[f64]) -> Vec<f64> {
    let n = signal.len();
    let m = kernel.len();
    let mut out = vec![0.0_f64; n];
    if n == 0 || m == 0 {
        return out;
    }
    let half = m / 2;
    let mut k_rev = Vec::with_capacity(m);
    for &w in kernel.iter().rev() {
        k_rev.push(w);
    }

    // Interior indices where all m taps lie strictly inside [0, n):
    // src_i = i + half - k in [0, n) for all k in 0..m
    // <=> i + half >= m - 1  AND  i + half < n.
    let i_start = (m - 1).saturating_sub(half).min(n);
    let i_end = n.saturating_sub(half);

    let eval_border = |i: usize| -> f64 {
        let ih = i + half;
        // src_i = ih - k in [0, n)  <=>  k <= ih  AND  k > ih - n  (i.e. k >= ih + 1 - n)
        let k_lo = (ih + 1).saturating_sub(n);
        let k_hi = (ih + 1).min(m);
        let mut acc = 0.0_f64;
        for k in k_lo..k_hi {
            acc += signal[ih - k] * kernel[k];
        }
        acc
    };

    if i_start < i_end {
        for (i, dst) in out.iter_mut().enumerate().take(i_start) {
            *dst = eval_border(i);
        }
        let base0 = i_start + half - (m - 1);
        let interior = &mut out[i_start..i_end];
        #[cfg(target_arch = "x86_64")]
        let used_simd = if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: runtime-checked AVX2+FMA; base0 + interior.len() - 1 + m <= signal.len().
            unsafe {
                conv1d_interior_avx2_fma(signal, &k_rev, interior, base0);
            }
            true
        } else {
            false
        };
        #[cfg(not(target_arch = "x86_64"))]
        let used_simd = false;
        if !used_simd {
            conv1d_interior_scalar(signal, &k_rev, interior, base0);
        }
        for (i, dst) in out.iter_mut().enumerate().skip(i_end) {
            *dst = eval_border(i);
        }
    } else {
        for (i, dst) in out.iter_mut().enumerate() {
            *dst = eval_border(i);
        }
    }
    out
}

/// Unnormalized `N`-point DFT of a real signal (no padding, any `N >= 1`):
/// `X[k] = sum_n x[n] e^{-2 pi i k n / N}`. Returns `(re, im)`, each length `N`.
#[must_use]
pub fn fft_real(signal: &[f64]) -> (Vec<f64>, Vec<f64>) {
    let n = signal.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    if n >= 16 && (n & 1) == 0 {
        let m = n / 2;
        return FFT_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            let FftCache {
                plans,
                next_slot,
                bins,
            } = &mut *cache;
            bins.clear();
            bins.reserve(m);
            for k in 0..m {
                bins.push(Complex::new(signal[2 * k], signal[2 * k + 1]));
            }
            let plan = get_or_insert_plan(plans, next_slot, m);
            plan.forward_in_place(bins)
                .expect("buffer matches plan length");

            let mut re = vec![0.0_f64; n];
            let mut im = vec![0.0_f64; n];
            re[0] = bins[0].re + bins[0].im;
            im[0] = 0.0;
            re[m] = bins[0].re - bins[0].im;
            im[m] = 0.0;
            let step = -std::f64::consts::TAU / n as f64;
            for k in 1..=m / 2 {
                let zk = bins[k];
                let zmk = bins[m - k];
                let xe_re = 0.5 * (zk.re + zmk.re);
                let xe_im = 0.5 * (zk.im - zmk.im);
                let xo_re = 0.5 * (zk.im + zmk.im);
                let xo_im = 0.5 * (zmk.re - zk.re);
                let (s, c) = (step * k as f64).sin_cos();
                let t_re = c * xo_re - s * xo_im;
                let t_im = c * xo_im + s * xo_re;

                let xk_re = xe_re + t_re;
                let xk_im = xe_im + t_im;
                re[k] = xk_re;
                im[k] = xk_im;
                re[n - k] = xk_re;
                im[n - k] = -xk_im;

                let xmk_re = xe_re - t_re;
                let xmk_im = xe_im - t_im;
                re[m + k] = xmk_re;
                im[m + k] = xmk_im;
                re[m - k] = xmk_re;
                im[m - k] = -xmk_im;
            }
            (re, im)
        });
    }

    FFT_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let FftCache {
            plans,
            next_slot,
            bins,
        } = &mut *cache;
        bins.clear();
        bins.extend(signal.iter().map(|&re| Complex::new(re, 0.0)));
        let plan = get_or_insert_plan(plans, next_slot, n);
        plan.forward_in_place(bins)
            .expect("buffer matches plan length");
        let mut re = Vec::with_capacity(n);
        let mut im = Vec::with_capacity(n);
        for b in bins.iter() {
            re.push(b.re);
            im.push(b.im);
        }
        (re, im)
    })
}

/// Real part of the `1/N`-scaled inverse DFT of the spectrum `re + i im`.
/// For a Hermitian spectrum (the DFT of a real signal) this is the exact inverse.
/// Returns an empty vector when `re` and `im` differ in length.
#[must_use]
pub fn ifft_real(re: &[f64], im: &[f64]) -> Vec<f64> {
    let n = re.len();
    if n != im.len() || n == 0 {
        return Vec::new();
    }
    FFT_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let FftCache {
            plans,
            next_slot,
            bins,
        } = &mut *cache;
        bins.clear();
        bins.extend(re.iter().zip(im).map(|(&r, &i)| Complex::new(r, i)));
        let plan = get_or_insert_plan(plans, next_slot, n);
        plan.inverse_in_place(bins)
            .expect("buffer matches plan length");
        let mut out = Vec::with_capacity(n);
        for b in bins.iter() {
            out.push(b.re);
        }
        out
    })
}
