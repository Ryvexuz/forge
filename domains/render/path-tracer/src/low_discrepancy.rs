//! Deterministic low-discrepancy sequences, Owen scrambling, and 2D discrepancy estimation.
//!
//! Pure CPU (`std`-only) quasi-Monte Carlo utilities for path tracing:
//! - Prime-base radical inverse and 32-dimension Halton sequence.
//! - 2D Sobol `(0, 2)`-sequence (van der Corput dimension 0, standard Pascal-triangle
//!   direction numbers in dimension 1).
//! - Laine-Karras hash-based Owen scrambling and scrambled 2D Sobol.
//! - 2D plastic-constant `R2` additive recurrence sequence.
//! - Cranley-Patterson toroidal shift modulo 1.
//! - Deterministic grid-based `L_inf` 2D star discrepancy estimator.

use std::fmt;

/// Minimum supported prime base for [`radical_inverse`].
pub const MIN_BASE: u32 = 2;

/// Maximum supported prime base for [`radical_inverse`].
pub const MAX_BASE: u32 = 1009;

/// Number of supported Halton dimensions (first 32 primes).
pub const MAX_HALTON_DIM: usize = 32;

/// First 32 prime numbers used by [`halton`].
pub const FIRST_32_PRIMES: [u32; MAX_HALTON_DIM] = [
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97,
    101, 103, 107, 109, 113, 127, 131,
];

/// Largest `f64` strictly less than `1.0` (`1.0 - f64::EPSILON / 2.0`).
const ONE_MINUS_EPSILON: f64 = 1.0 - f64::EPSILON / 2.0;

/// Exact power-of-two factor `2^-32` for converting `u32` fixed-point values to `[0, 1)`.
const INV_2_POW_32: f64 = 1.0 / 4_294_967_296.0;

/// Exact power-of-two factor `2^-64` for converting 64-bit reversed integers to `[0, 1)`.
const INV_2_POW_64: f64 = 1.0 / 18_446_744_073_709_551_616.0;

/// `1 / phi_2`, where `phi_2` is the plastic constant (real root of `x^3 = x + 1`).
const R2_ALPHA1: f64 = 0.754_877_666_246_692_7;

/// `1 / phi_2^2`, second additive recurrence step of the 2D `R2` sequence.
const R2_ALPHA2: f64 = 0.569_840_290_998_053_2;

/// Errors returned by fail-closed low-discrepancy operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowDiscrepancyError {
    /// Base is outside `2..=1009` or is not prime.
    InvalidBase,
    /// Halton dimension index is greater than or equal to 32.
    DimensionOutOfRange,
    /// Floating-point input is non-finite or outside `[0, 1)`.
    OutOfRange,
    /// Point slice is empty or grid resolution is zero.
    Empty,
}

impl fmt::Display for LowDiscrepancyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBase => {
                write!(f, "base must be a prime integer in {MIN_BASE}..={MAX_BASE}")
            }
            Self::DimensionOutOfRange => {
                write!(f, "Halton dimension must be less than {MAX_HALTON_DIM}")
            }
            Self::OutOfRange => f.write_str("input value must be finite and in [0, 1)"),
            Self::Empty => {
                f.write_str("point set must be non-empty and grid resolution must be positive")
            }
        }
    }
}

impl std::error::Error for LowDiscrepancyError {}

#[inline]
fn clamp_unit(x: f64) -> f64 {
    let clamped = x.clamp(0.0, ONE_MINUS_EPSILON);
    if clamped == 0.0 { 0.0 } else { clamped }
}

#[inline]
fn u32_to_unit_f64(x: u32) -> f64 {
    clamp_unit(f64::from(x) * INV_2_POW_32)
}

#[inline]
fn validate_unit(v: f64) -> Result<f64, LowDiscrepancyError> {
    if !v.is_finite() || !(0.0..1.0).contains(&v) {
        return Err(LowDiscrepancyError::OutOfRange);
    }
    Ok(v)
}

const fn is_prime(n: u32) -> bool {
    if n < 2 {
        return false;
    }
    if n == 2 || n == 3 {
        return true;
    }
    if n.is_multiple_of(2) || n.is_multiple_of(3) {
        return false;
    }
    let mut d = 5u32;
    while d * d <= n {
        if n.is_multiple_of(d) || n.is_multiple_of(d + 2) {
            return false;
        }
        d += 6;
    }
    true
}

/// Computes the base-`base` radical inverse of `index` in `[0, 1)`.
///
/// Valid only for prime `base` in `2..=1009`.
///
/// # Errors
/// Returns [`LowDiscrepancyError::InvalidBase`] if `base` is outside `2..=1009` or is composite.
pub fn radical_inverse(base: u32, index: u64) -> Result<f64, LowDiscrepancyError> {
    if !(MIN_BASE..=MAX_BASE).contains(&base) || !is_prime(base) {
        return Err(LowDiscrepancyError::InvalidBase);
    }
    if index == 0 {
        return Ok(0.0);
    }
    if base == 2 {
        return Ok(clamp_unit((index.reverse_bits() as f64) * INV_2_POW_64));
    }

    // For any base <= 1009 and index <= u64::MAX, base^k <= base * index < 2^74,
    // so both `reversed` and `denom` fit exactly in `u128` without overflow.
    let base_u64 = u64::from(base);
    let base_u128 = u128::from(base);
    let mut n = index;
    let mut reversed: u128 = 0;
    let mut denom: u128 = 1;
    while n > 0 {
        let next = n / base_u64;
        let digit = n - next * base_u64;
        reversed = reversed * base_u128 + u128::from(digit);
        denom *= base_u128;
        n = next;
    }

    Ok(clamp_unit((reversed as f64) / (denom as f64)))
}

/// Evaluates dimension `dim` of the Halton sequence at `index` in `[0, 1)`.
///
/// Uses the first 32 prime bases (`dim < 32`).
///
/// # Errors
/// Returns [`LowDiscrepancyError::DimensionOutOfRange`] if `dim >= 32`.
pub fn halton(index: u64, dim: usize) -> Result<f64, LowDiscrepancyError> {
    let base = *FIRST_32_PRIMES
        .get(dim)
        .ok_or(LowDiscrepancyError::DimensionOutOfRange)?;
    radical_inverse(base, index)
}

#[inline]
const fn sobol_dim1_bits(mut index: u32) -> u32 {
    let mut r = 0u32;
    let mut v = 1u32 << 31;
    while index != 0 {
        if (index & 1) != 0 {
            r ^= v;
        }
        v ^= v >> 1;
        index >>= 1;
    }
    r
}

/// Evaluates the 2D Sobol `(0, 2)`-sequence at `index`, returning values in `[0, 1)`.
///
/// Dimension 0 is the van der Corput bit reversal, and dimension 1 uses the standard
/// direction numbers generated by `v_0 = 2^31`, `v_{k+1} = v_k ^ (v_k >> 1)`.
#[must_use]
pub fn sobol_2d(index: u32) -> (f64, f64) {
    let x_bits = index.reverse_bits();
    let y_bits = sobol_dim1_bits(index);
    (u32_to_unit_f64(x_bits), u32_to_unit_f64(y_bits))
}

#[inline]
const fn laine_karras_permutation(mut x: u32, seed: u32) -> u32 {
    x = x.wrapping_add(seed);
    x ^= x.wrapping_mul(0x6c50_b47c);
    x ^= x.wrapping_mul(0xb82f_1e52);
    x ^= x.wrapping_mul(0xc7af_e638);
    x ^= x.wrapping_mul(0x8d22_f6e6);
    x
}

/// Applies Laine-Karras hash-based Owen scrambling to a 32-bit fixed-point coordinate.
///
/// Reverses the bits of `x`, applies the bijective Laine-Karras permutation seeded with
/// `seed`, and reverses the bits back so every `k`-bit MSB prefix undergoes a dyadic
/// tree permutation.
#[must_use]
pub const fn owen_scramble(x: u32, seed: u32) -> u32 {
    laine_karras_permutation(x.reverse_bits(), seed).reverse_bits()
}

#[inline]
const fn mix_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x85eb_ca6b);
    x ^= x >> 13;
    x = x.wrapping_mul(0xc2b2_ae35);
    x ^= x >> 16;
    x
}

/// Evaluates an Owen-scrambled 2D Sobol point at `index` with deterministic `seed`.
///
/// Preserves the `(0, 2)`-net stratification of the Sobol sequence for all power-of-two
/// prefixes while randomizing coordinates across seeds.
#[must_use]
pub fn scrambled_sobol_2d(index: u32, seed: u32) -> (f64, f64) {
    let seed_x = mix_u32(seed ^ 0x68bc_21eb);
    let seed_y = mix_u32(seed ^ 0x02e5_be93);
    let x_bits = owen_scramble(index.reverse_bits(), seed_x);
    let y_bits = owen_scramble(sobol_dim1_bits(index), seed_y);
    (u32_to_unit_f64(x_bits), u32_to_unit_f64(y_bits))
}

/// Evaluates the 2D plastic-constant `R2` additive recurrence sequence in `[0, 1)`.
#[must_use]
pub fn r2(index: u64) -> (f64, f64) {
    let n = index as f64;
    let raw_x = 0.5 + n * R2_ALPHA1;
    let raw_y = 0.5 + n * R2_ALPHA2;
    let x = clamp_unit(raw_x - raw_x.floor());
    let y = clamp_unit(raw_y - raw_y.floor());
    (x, y)
}

/// Applies a Cranley-Patterson toroidal shift `(u + shift) mod 1` in `[0, 1)`.
///
/// # Errors
/// Returns [`LowDiscrepancyError::OutOfRange`] if `u` or `shift` is non-finite or outside `[0, 1)`.
pub fn cranley_patterson(u: f64, shift: f64) -> Result<f64, LowDiscrepancyError> {
    let u = validate_unit(u)?;
    let shift = validate_unit(shift)?;
    let sum = u + shift;
    let wrapped = if sum >= 1.0 { sum - 1.0 } else { sum };
    Ok(clamp_unit(wrapped))
}

/// Computes a deterministic grid estimate of the 2D `L_inf` star discrepancy over `[0, 1)^2`.
///
/// Evaluates `max_{1 <= i, j <= grid} |count(x < i/grid && y < j/grid) / N - (i/grid)*(j/grid)|`
/// using an exact 2D prefix sum over `grid x grid` buckets.
///
/// # Errors
/// - Returns [`LowDiscrepancyError::Empty`] if `pts` is empty or `grid == 0`.
/// - Returns [`LowDiscrepancyError::OutOfRange`] if any coordinate is non-finite or outside `[0, 1)`,
///   or if `grid` overflows internal indexing.
pub fn star_discrepancy_2d_estimate(
    pts: &[(f64, f64)],
    grid: usize,
) -> Result<f64, LowDiscrepancyError> {
    if pts.is_empty() || grid == 0 {
        return Err(LowDiscrepancyError::Empty);
    }

    let stride = grid.checked_add(1).ok_or(LowDiscrepancyError::OutOfRange)?;
    let table_len = stride
        .checked_mul(stride)
        .ok_or(LowDiscrepancyError::OutOfRange)?;

    let g = grid as f64;
    let mut prefix = vec![0usize; table_len];

    for &(x, y) in pts {
        let x = validate_unit(x)?;
        let y = validate_unit(y)?;

        let mut bx = ((x * g).floor() as usize).min(grid - 1);
        if bx + 1 < grid && x >= ((bx + 1) as f64) / g {
            bx += 1;
        } else if bx > 0 && x < (bx as f64) / g {
            bx -= 1;
        }

        let mut by = ((y * g).floor() as usize).min(grid - 1);
        if by + 1 < grid && y >= ((by + 1) as f64) / g {
            by += 1;
        } else if by > 0 && y < (by as f64) / g {
            by -= 1;
        }

        prefix[(bx + 1) * stride + (by + 1)] += 1;
    }

    for i in 1..=grid {
        for j in 1..=grid {
            prefix[i * stride + j] += prefix[(i - 1) * stride + j] + prefix[i * stride + (j - 1)]
                - prefix[(i - 1) * stride + (j - 1)];
        }
    }

    let n = pts.len() as f64;
    let mut max_disc = 0.0_f64;
    for i in 1..=grid {
        let ax = (i as f64) / g;
        for j in 1..=grid {
            let ay = (j as f64) / g;
            let empirical = (prefix[i * stride + j] as f64) / n;
            let diff = (empirical - ax * ay).abs();
            if diff > max_disc {
                max_disc = diff;
            }
        }
    }

    Ok(clamp_unit(max_disc))
}
