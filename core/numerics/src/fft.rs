//! Fast Fourier Transform (`rustfft`-backed `FftPlan` / `FftPlanF32` + `fft` / `ifft`,
//! alongside `std`-only radix-2 Cooley-Tukey `fft_std` / `ifft_std`).

use crate::NumericsError;
use core::f64::consts::PI;
use core::ops::{Add, Mul, Sub};
use rustfft::{Fft, FftPlanner, num_complex::Complex as RustFftComplex};
use std::sync::Arc;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

const _: () = {
    assert!(core::mem::size_of::<Complex>() == core::mem::size_of::<RustFftComplex<f64>>());
    assert!(core::mem::align_of::<Complex>() == core::mem::align_of::<RustFftComplex<f64>>());
    assert!(
        core::mem::offset_of!(Complex, re) == core::mem::offset_of!(RustFftComplex<f64>, re)
    );
    assert!(
        core::mem::offset_of!(Complex, im) == core::mem::offset_of!(RustFftComplex<f64>, im)
    );
};

#[inline]
fn as_rustfft_slice_mut(buf: &mut [Complex]) -> &mut [RustFftComplex<f64>] {
    // SAFETY: Both `Complex` and `rustfft::num_complex::Complex<f64>` are `#[repr(C)]`
    // structs with identical size, alignment, and `(re, im)` `f64` field offsets,
    // verified by the compile-time assertions above. The returned slice preserves
    // length, exclusivity, and lifetime.
    unsafe {
        core::slice::from_raw_parts_mut(
            buf.as_mut_ptr().cast::<RustFftComplex<f64>>(),
            buf.len(),
        )
    }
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

mod prepared;
pub use prepared::PreparedFft;

fn check_len(expected: usize, got: usize) -> Result<(), NumericsError> {
    if expected != got {
        return Err(NumericsError::DimensionMismatch {
            expected: expected.to_string(),
            got: got.to_string(),
        });
    }
    Ok(())
}

/// Reusable `f64` FFT plan powered by `rustfft` (supports arbitrary non-zero sizes).
/// Use [`PreparedFft::rustfft`] to reuse the conversion buffer as well as scratch.
pub struct FftPlan {
    len: usize,
    fwd: Arc<dyn Fft<f64>>,
    inv: Arc<dyn Fft<f64>>,
    scratch_len: usize,
}

impl FftPlan {
    pub fn new(len: usize) -> Result<Self, NumericsError> {
        if len == 0 {
            return Err(NumericsError::InvalidInput("FFT length must be > 0"));
        }
        let mut planner = FftPlanner::<f64>::new();
        let fwd = planner.plan_fft_forward(len);
        let inv = planner.plan_fft_inverse(len);
        let scratch_len = fwd
            .get_inplace_scratch_len()
            .max(inv.get_inplace_scratch_len());
        Ok(Self {
            len,
            fwd,
            inv,
            scratch_len,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the plan length is zero (always `false` for any constructed plan).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn scratch_len(&self) -> usize {
        self.scratch_len
    }

    pub fn forward(&self, input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
        let mut buf = input.to_vec();
        self.forward_in_place(&mut buf)?;
        Ok(buf)
    }

    pub fn inverse(&self, input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
        let mut buf = input.to_vec();
        self.inverse_in_place(&mut buf)?;
        Ok(buf)
    }

    pub fn forward_in_place(&self, buf: &mut [Complex]) -> Result<(), NumericsError> {
        let mut scratch = vec![RustFftComplex::new(0.0, 0.0); self.scratch_len];
        self.forward_in_place_with_scratch(buf, &mut scratch)
    }

    pub fn inverse_in_place(&self, buf: &mut [Complex]) -> Result<(), NumericsError> {
        let mut scratch = vec![RustFftComplex::new(0.0, 0.0); self.scratch_len];
        self.inverse_in_place_with_scratch(buf, &mut scratch)
    }

    pub fn forward_in_place_with_scratch(
        &self,
        buf: &mut [Complex],
        scratch: &mut [RustFftComplex<f64>],
    ) -> Result<(), NumericsError> {
        self.process_in_place(buf, scratch, false)
    }

    pub fn inverse_in_place_with_scratch(
        &self,
        buf: &mut [Complex],
        scratch: &mut [RustFftComplex<f64>],
    ) -> Result<(), NumericsError> {
        self.process_in_place(buf, scratch, true)
    }

    pub(crate) fn process_in_place(
        &self,
        buf: &mut [Complex],
        scratch: &mut [RustFftComplex<f64>],
        inverse: bool,
    ) -> Result<(), NumericsError> {
        check_len(self.len, buf.len())?;
        if scratch.len() < self.scratch_len {
            return Err(NumericsError::InvalidInput("FFT scratch buffer too small"));
        }
        let fft = if inverse { &self.inv } else { &self.fwd };
        fft.process_with_scratch(as_rustfft_slice_mut(buf), &mut scratch[..self.scratch_len]);
        if inverse {
            let scale = 1.0 / self.len as f64;
            for dst in buf.iter_mut() {
                dst.re *= scale;
                dst.im *= scale;
            }
        }
        Ok(())
    }
}

/// Zero-allocation reusable `f32` FFT plan powered by `rustfft` for real-time DSP.
pub struct FftPlanF32 {
    len: usize,
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
    scratch_len: usize,
}

impl FftPlanF32 {
    pub fn new(len: usize) -> Result<Self, NumericsError> {
        if len == 0 {
            return Err(NumericsError::InvalidInput("FFT length must be > 0"));
        }
        let mut planner = FftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(len);
        let inv = planner.plan_fft_inverse(len);
        let scratch_len = fwd
            .get_inplace_scratch_len()
            .max(inv.get_inplace_scratch_len());
        Ok(Self {
            len,
            fwd,
            inv,
            scratch_len,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the plan length is zero (always `false` for any constructed plan).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn scratch_len(&self) -> usize {
        self.scratch_len
    }

    #[inline]
    pub fn alloc_scratch(&self) -> Vec<RustFftComplex<f32>> {
        vec![RustFftComplex::new(0.0, 0.0); self.scratch_len]
    }

    /// Forward FFT in-place on `rustfft::num_complex::Complex<f32>` with caller-owned scratch.
    pub fn forward_in_place_with_scratch(
        &self,
        buf: &mut [RustFftComplex<f32>],
        scratch: &mut [RustFftComplex<f32>],
    ) -> Result<(), NumericsError> {
        if buf.len() != self.len {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.len),
                got: format!("{}", buf.len()),
            });
        }
        if scratch.len() < self.scratch_len {
            return Err(NumericsError::InvalidInput("FFT scratch buffer too small"));
        }
        self.fwd
            .process_with_scratch(buf, &mut scratch[..self.scratch_len]);
        Ok(())
    }

    /// Normalized inverse FFT in-place (`1/len` scaling) with caller-owned scratch.
    pub fn inverse_in_place_with_scratch(
        &self,
        buf: &mut [RustFftComplex<f32>],
        scratch: &mut [RustFftComplex<f32>],
    ) -> Result<(), NumericsError> {
        if buf.len() != self.len {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}", self.len),
                got: format!("{}", buf.len()),
            });
        }
        if scratch.len() < self.scratch_len {
            return Err(NumericsError::InvalidInput("FFT scratch buffer too small"));
        }
        self.inv
            .process_with_scratch(buf, &mut scratch[..self.scratch_len]);
        let scale = 1.0_f32 / (self.len as f32);
        for c in buf.iter_mut() {
            c.re *= scale;
            c.im *= scale;
        }
        Ok(())
    }
}

pub use rustfft::num_complex::Complex as FftComplex;

/// Forward FFT powered by `rustfft` (supports any non-zero length).
pub fn fft(input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
    FftPlan::new(input.len())?.forward(input)
}

/// Normalized inverse FFT powered by `rustfft` (supports any non-zero length).
pub fn ifft(input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
    FftPlan::new(input.len())?.inverse(input)
}

/// Reference `std`-only radix-2 Cooley-Tukey forward FFT (requires power-of-two length).
pub fn fft_std(input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
    fft_impl(input, false)
}

/// Reference `std`-only radix-2 Cooley-Tukey inverse FFT (requires power-of-two length).
pub fn ifft_std(input: &[Complex]) -> Result<Vec<Complex>, NumericsError> {
    fft_impl(input, true)
}

fn fft_impl(input: &[Complex], inverse: bool) -> Result<Vec<Complex>, NumericsError> {
    check_radix2_len(input.len())?;
    let mut out = input.to_vec();
    radix2_in_place(&mut out, inverse);
    Ok(out)
}

fn check_radix2_len(n: usize) -> Result<(), NumericsError> {
    if !n.is_power_of_two() {
        return Err(NumericsError::InvalidInput(
            "FFT length must be a non-zero power of two",
        ));
    }
    Ok(())
}

fn radix2_in_place(a: &mut [Complex], inverse: bool) {
    let n = a.len();
    if n == 1 {
        return;
    }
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
    if inverse {
        let scale = 1.0 / n as f64;
        for c in a {
            c.re *= scale;
            c.im *= scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_plan_len_and_is_empty_consistency() {
        assert!(matches!(
            FftPlan::new(0),
            Err(NumericsError::InvalidInput(_))
        ));

        for &n in &[1usize, 2, 7, 64, 100] {
            let plan = FftPlan::new(n).unwrap();
            assert_eq!(plan.len(), n);
            assert!(!plan.is_empty());
        }
    }

    #[test]
    fn fft_plan_f32_len_is_empty_and_round_trip() {
        assert!(matches!(
            FftPlanF32::new(0),
            Err(NumericsError::InvalidInput(_))
        ));

        for &n in &[1usize, 2, 7, 64, 100] {
            let plan = FftPlanF32::new(n).unwrap();
            assert_eq!(plan.len(), n);
            assert!(!plan.is_empty());

            // Delta impulse -> flat unit spectrum -> delta impulse round-trip.
            let mut buf = vec![FftComplex::new(0.0_f32, 0.0_f32); n];
            buf[0] = FftComplex::new(1.0_f32, 0.0_f32);
            let mut scratch = plan.alloc_scratch();
            plan.forward_in_place_with_scratch(&mut buf, &mut scratch)
                .unwrap();
            for (k, bin) in buf.iter().enumerate() {
                assert!((bin.re - 1.0_f32).abs() < 1e-5, "n={n} k={k} re={}", bin.re);
                assert!(bin.im.abs() < 1e-5, "n={n} k={k} im={}", bin.im);
            }
            plan.inverse_in_place_with_scratch(&mut buf, &mut scratch)
                .unwrap();
            for (k, sample) in buf.iter().enumerate() {
                let expected = if k == 0 { 1.0_f32 } else { 0.0_f32 };
                assert!(
                    (sample.re - expected).abs() < 1e-5,
                    "n={n} k={k} re={}",
                    sample.re
                );
                assert!(sample.im.abs() < 1e-5, "n={n} k={k} im={}", sample.im);
            }
        }
    }
}
