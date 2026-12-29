//! Release performance benchmark for `domains/sim/matrix-lang`.
//!
//! Covers the primary user-facing entry points:
//! 1. `ml_conv1d_same_65536x257`: 1D FIR convolution on 64K signal with 257-tap kernel
//! 2. `ml_fft_ifft_real_65536_x10`: Real FFT + IFFT round-trip on 64K samples
//! 3. `ml_matrix_transpose_360x360_x50`: Matrix transpose
//! 4. `ml_matrix_pinv_120x80_x10`: SVD Moore-Penrose pseudoinverse
//! 5. `ml_polyfit_8192_deg12_x10`: Householder QR polynomial fit
//! 6. `ml_poly_roots_deg64_x10`: Companion-matrix Francis QR polynomial roots

use matrix_lang::poly::{Poly, polyfit, roots};
use matrix_lang::{MAX_ELEMENTS, Matrix, conv1d_same, fft_real, fir_lowpass, ifft_real};
use std::f64::consts::PI;
use std::hint::black_box;
use std::time::Instant;

fn run_conv1d() -> (f64, f64) {
    let n = 65_536usize;
    let signal: Vec<f64> = (0..n)
        .map(|i| (2.0 * PI * 50.0 * i as f64 / 1000.0).sin() + 0.3 * (2.0 * PI * 220.0 * i as f64 / 1000.0).cos())
        .collect();
    let kernel = fir_lowpass(257, 100.0, 1000.0);
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..8 {
        let out = conv1d_same(&signal, &kernel);
        check += out.iter().map(|v| v * v).sum::<f64>();
        black_box(out);
    }
    (t0.elapsed().as_secs_f64() * 1e3, check)
}

fn run_fft_ifft() -> (f64, f64) {
    let n = 65_536usize;
    let signal: Vec<f64> = (0..n)
        .map(|i| (2.0 * PI * 13.0 * i as f64 / n as f64).sin() + 0.5 * (2.0 * PI * 97.0 * i as f64 / n as f64).cos())
        .collect();
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..10 {
        let (re, im) = fft_real(&signal);
        let back = ifft_real(&re, &im);
        check += back[0] + back[n / 2] + back[n - 1];
        black_box(back);
    }
    (t0.elapsed().as_secs_f64() * 1e3, check)
}

fn run_transpose() -> (f64, f64) {
    let rows = 360usize;
    let cols = 360usize;
    let data: Vec<f64> = (0..rows * cols).map(|i| ((i * 37) % 1009) as f64 * 0.001).collect();
    let m = Matrix::from_vec(rows, cols, data, MAX_ELEMENTS).expect("mat");
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..50 {
        let mt = m.transpose();
        check += mt.data[0] + mt.data[mt.data.len() - 1] + mt.data[rows * 7 + 13];
        black_box(mt);
    }
    (t0.elapsed().as_secs_f64() * 1e3, check)
}

fn run_pinv() -> (f64, f64) {
    let rows = 120usize;
    let cols = 80usize;
    let data: Vec<f64> = (0..rows * cols)
        .map(|k| {
            let r = k / cols;
            let c = k % cols;
            ((r as f64 * 0.13 + c as f64 * 0.29).sin()) + if r == c { 2.0 } else { 0.0 }
        })
        .collect();
    let m = Matrix::from_vec(rows, cols, data, MAX_ELEMENTS).expect("mat");
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..10 {
        let p = m.pinv(None, MAX_ELEMENTS).expect("pinv");
        check += p.norm();
        black_box(p);
    }
    (t0.elapsed().as_secs_f64() * 1e3, check)
}

fn run_polyfit() -> (f64, f64) {
    let n = 8192usize;
    let xs: Vec<f64> = (0..n).map(|i| -1.0 + 2.0 * i as f64 / (n - 1) as f64).collect();
    let ys: Vec<f64> = xs.iter().map(|&x| (3.0 * x).sin() + 0.2 * x * x).collect();
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..10 {
        let p = polyfit(&xs, &ys, 12).expect("polyfit");
        check += p.coeffs.iter().map(|v| v.abs()).sum::<f64>();
        black_box(p);
    }
    (t0.elapsed().as_secs_f64() * 1e3, check)
}

fn run_poly_roots() -> (f64, f64) {
    let deg = 64usize;
    let mut coeffs = Vec::with_capacity(deg + 1);
    coeffs.push(1.0);
    for k in 1..=deg {
        coeffs.push(((k as f64 * 1.37).sin()) * 0.25);
    }
    let p = Poly::new(coeffs).expect("poly");
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..10 {
        let rs = roots(&p).expect("roots");
        check += rs.iter().map(|(re, im)| re.hypot(*im)).sum::<f64>();
        black_box(rs);
    }
    (t0.elapsed().as_secs_f64() * 1e3, check)
}

type CaseFn = fn() -> (f64, f64);

fn main() {
    let cases: [(&str, CaseFn); 6] = [
        ("ml_conv1d_same_65536x257_x8", run_conv1d),
        ("ml_fft_ifft_real_65536_x10", run_fft_ifft),
        ("ml_matrix_transpose_360x360_x50", run_transpose),
        ("ml_matrix_pinv_120x80_x10", run_pinv),
        ("ml_polyfit_8192_deg12_x10", run_polyfit),
        ("ml_poly_roots_deg64_x10", run_poly_roots),
    ];
    for (name, f) in cases {
        let (ms, check) = f();
        println!("{name}: {ms:.3} ms (check={check:.9e})");
    }
}
