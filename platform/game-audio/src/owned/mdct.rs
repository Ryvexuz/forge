#![allow(clippy::needless_range_loop)]

//! Inverse MDCT used by the Vorbis decoder.
//!
//! The transform is the one in the Vorbis I specification: `n/2` spectral
//! lines become `n` time samples. A radix-2 FFT keeps the cost close to
//! `n log n`. A naive cosine sum is kept for the small-n self-check.

use std::f32::consts::PI;
use std::sync::{Mutex, OnceLock};

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

/// Inverse MDCT of `input` (`n/2` bins) into `output` (`n` samples).
pub fn imdct(input: &[f32], output: &mut [f32]) {
    let n = output.len();
    debug_assert_eq!(input.len() * 2, n);
    debug_assert!(n.is_power_of_two() && n >= 4);
    imdct_fft(input, output);
}

fn planner() -> &'static Mutex<FftPlanner<f32>> {
    static PLANNER: OnceLock<Mutex<FftPlanner<f32>>> = OnceLock::new();
    PLANNER.get_or_init(|| Mutex::new(FftPlanner::new()))
}

fn fft_plan(n: usize) -> std::sync::Arc<dyn Fft<f32>> {
    planner().lock().unwrap().plan_fft_inverse(n)
}

fn imdct_fft(input: &[f32], output: &mut [f32]) {
    let n = output.len();
    let n2 = n / 2;
    let mut buf = vec![Complex32::new(0.0, 0.0); n];
    for k in 0..n2 {
        let angle = 2.0 * PI / n as f32 * (n as f32 / 4.0 + 0.5) * k as f32;
        let (s, c) = angle.sin_cos();
        buf[k] = Complex32::new(input[k] * c, input[k] * s);
    }
    fft_plan(n).process(&mut buf);
    for i in 0..n {
        let angle = PI / n as f32 * (i as f32 + n as f32 / 4.0 + 0.5);
        let (s, c) = angle.sin_cos();
        output[i] = buf[i].re * c - buf[i].im * s;
    }
}

#[cfg(test)]
fn imdct_naive(input: &[f32], output: &mut [f32]) {
    let n = output.len();
    let n2 = n / 2;
    for i in 0..n {
        let mut sum = 0.0f32;
        for k in 0..n2 {
            let angle = PI / n as f32 * (i as f32 + 0.5 + n as f32 / 4.0) * (2.0 * k as f32 + 1.0);
            sum += input[k] * angle.cos();
        }
        output[i] = sum;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_bin_is_a_tone() {
        let n = 2048usize;
        let mut input = vec![0.0f32; n / 2];
        input[19] = 1.0;
        let mut output = vec![0.0f32; n];
        imdct(&input, &mut output);
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        let freq = 19.5 * 48_000.0 / n as f64;
        for (i, &s) in output.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * freq * i as f64 / 48_000.0;
            re += f64::from(s) * ph.cos();
            im += f64::from(s) * ph.sin();
        }
        let mag = 2.0 * re.hypot(im) / n as f64;
        let peak = output.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(mag > 0.4, "mag={mag} peak={peak} freq={freq}");
    }

    #[test]
    fn fft_imdct_matches_the_cosine_sum_now() {
        fft_imdct_matches_the_cosine_sum();
    }

    fn fft_imdct_matches_the_cosine_sum() {
        for n in [64usize, 128, 256, 512] {
            let mut input = vec![0.0f32; n / 2];
            for (k, v) in input.iter_mut().enumerate() {
                *v = ((k as f32) * 0.17).sin() * 0.3;
            }
            let mut fast = vec![0.0f32; n];
            let mut slow = vec![0.0f32; n];
            imdct(&input, &mut fast);
            imdct_naive(&input, &mut slow);
            let worst = fast
                .iter()
                .zip(&slow)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(worst < 2e-3, "n={n} worst={worst}");
        }
    }
}
