//! Radix-2 Cooley-Tukey Fast Fourier Transform (`fft`, `ifft`).

use crate::NumericsError;
use core::f64::consts::PI;
use core::ops::{Add, Mul, Sub};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    #[inline]
    pub const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    #[inline]
    pub fn norm_sq(self) -> f64 {
        self.re * self.re + self.im * self.im
    }

    #[inline]
    pub fn norm(self) -> f64 {
        self.norm_sq().sqrt()
    }
}

impl Add for Complex {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.re + rhs.re, self.im + rhs.im)
    }
}

impl Sub for Complex {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.re - rhs.re, self.im - rhs.im)
    }
}

impl Mul for Complex {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self::new(
            self.re * rhs.re - self.im * rhs.im,
            self.re * rhs.im + self.im * rhs.re,
        )
    }
}

pub fn fft(input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
    fft_impl(input, false)
}

pub fn ifft(input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
    let mut out = fft_impl(input, true)?;
    let scale = 1.0 / (out.len() as f64);
    for c in &mut out {
        c.re *= scale;
        c.im *= scale;
    }
    Ok(out)
}

fn fft_impl(input: &[Complex], inverse: bool) -> Result<Vec<Complex>, NumericsError> {
    let n = input.len();
    if n == 0 || !n.is_power_of_two() {
        return Err(NumericsError::InvalidInput("FFT length must be a non-zero power of two"));
    }
    let mut a = input.to_vec();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            a.swap(i, j);
        }
    }

    let sign = if inverse { 1.0 } else { -1.0 };
    let mut len = 2;
    while len <= n {
        let angle = sign * 2.0 * PI / (len as f64);
        let wlen = Complex::new(angle.cos(), angle.sin());
        for start in (0..n).step_by(len) {
            let mut w = Complex::new(1.0, 0.0);
            for k in 0..(len / 2) {
                let u = a[start + k];
                let v = a[start + k + len / 2] * w;
                a[start + k] = u + v;
                a[start + k + len / 2] = u - v;
                w = w * wlen;
            }
        }
        len *= 2;
    }
    Ok(a)
}
