//! Halton / radical-inverse low-discrepancy sequences and TAA sub-pixel jitter.
//!
//! [`radical_inverse`] computes the Van der Corput radical inverse in `[0, 1)` using exact integer
//! digit extraction and a single final division so there is no accumulating floating-point drift.
//! For base 2 it uses `u64::reverse_bits` divided by `2^64` directly. Outputs are clamped to the
//! largest `f64` strictly below `1.0` when rounding near `u64::MAX` would otherwise produce `1.0`.
//!
//! [`halton`] evaluates an n-dimensional Halton point over prime bases, [`halton_2d`] is the
//! `(2, 3)` fast path, [`jitter_sequence`] generates centered TAA sub-pixel jitter offsets over
//! indices `1..=len`, and [`star_discrepancy_1d`] computes the exact 1D star discrepancy of a
//! sample set in `[0, 1]`.

use std::error::Error;
use std::fmt;

/// Largest IEEE 754 `f64` strictly less than `1.0` (`1.0 - 2^-53`).
const ONE_MINUS_EPS: f64 = f64::from_bits(0x3FEF_FFFF_FFFF_FFFF);

/// Exact reciprocal `2^-64` as `f64`.
const INV_TWO_POW_64: f64 = 1.0 / (1u128 << 64) as f64;

/// Error returned by the Halton sequence, jitter, and discrepancy functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HaltonError {
    /// A radical-inverse base is less than 2.
    BaseTooSmall,
    /// A composite base was passed to [`halton`].
    BaseNotPrime,
    /// A requested sequence length or sample slice is empty.
    ZeroLength,
    /// A viewport width or height is zero.
    BadViewport,
    /// A discrepancy sample is non-finite or outside `[0, 1]`.
    InvalidSample,
}

impl fmt::Display for HaltonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::BaseTooSmall => "radical-inverse base must be at least 2",
            Self::BaseNotPrime => "halton bases must be prime",
            Self::ZeroLength => "sequence length or sample slice must be non-zero",
            Self::BadViewport => "viewport width and height must be non-zero",
            Self::InvalidSample => "sample must be finite and in [0, 1]",
        };
        f.write_str(msg)
    }
}

impl Error for HaltonError {}

/// A single TAA sub-pixel jitter sample in pixel and normalized device coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Jitter {
    /// Horizontal sub-pixel offset in `[-0.5, 0.5)`.
    pub x_px: f64,
    /// Vertical sub-pixel offset in `[-0.5, 0.5)`.
    pub y_px: f64,
    /// Horizontal offset in NDC (`2.0 * x_px / width`).
    pub x_ndc: f64,
    /// Vertical offset in NDC (`2.0 * y_px / height`).
    pub y_ndc: f64,
}

/// Checks whether `n` is prime using deterministic trial division in `u64` (overflow-free for all
/// `u32` inputs).
fn is_prime(n: u32) -> bool {
    if n < 2 {
        return false;
    }
    if n == 2 || n == 3 {
        return true;
    }
    if n % 2 == 0 || n % 3 == 0 {
        return false;
    }
    let n64 = u64::from(n);
    let mut d = 5u64;
    while d * d <= n64 {
        if n64 % d == 0 || n64 % (d + 2) == 0 {
            return false;
        }
        d += 6;
    }
    true
}

/// Exact base-2 radical inverse via bit reversal and a single scaling by `2^-64`.
#[inline]
fn radical_inverse_base2(index: u64) -> f64 {
    let val = (index.reverse_bits() as f64) * INV_TWO_POW_64;
    val.min(ONE_MINUS_EPS)
}

/// Radical inverse for any validated `base >= 2` using exact `u128` digit extraction and one final
/// division.
///
/// For any `index: u64` and `base: u32` (`>= 2`), if `b^(k-1) <= index < b^k`, then
/// `b^k <= (2^32 - 1) * (2^64 - 1) < 2^96 < u128::MAX`. The checked operations therefore cannot
/// overflow in practice and still guard against it unconditionally.
fn radical_inverse_unchecked(index: u64, base: u32) -> f64 {
    if base == 2 {
        return radical_inverse_base2(index);
    }
    let base_u64 = u64::from(base);
    let base_u128 = u128::from(base);
    let mut n = index;
    let mut reversed = 0u128;
    let mut denom = 1u128;
    while n > 0 {
        let Some(next_denom) = denom.checked_mul(base_u128) else {
            break;
        };
        let next = n / base_u64;
        let digit = n - next * base_u64;
        let Some(scaled) = reversed.checked_mul(base_u128) else {
            break;
        };
        let Some(next_reversed) = scaled.checked_add(u128::from(digit)) else {
            break;
        };
        reversed = next_reversed;
        denom = next_denom;
        n = next;
    }
    if reversed == 0 {
        0.0
    } else {
        ((reversed as f64) / (denom as f64)).min(ONE_MINUS_EPS)
    }
}

/// Computes the Van der Corput radical inverse of `index` in `base`, returning a value in `[0, 1)`.
///
/// Accepts any `base >= 2` (prime or composite); returns [`HaltonError::BaseTooSmall`] when
/// `base < 2`. For `base == 2`, the value matches `index.reverse_bits() / 2^64` (clamped below
/// `1.0` only when rounding `u64::MAX`-adjacent values would otherwise yield `1.0`).
pub fn radical_inverse(index: u64, base: u32) -> Result<f64, HaltonError> {
    if base < 2 {
        return Err(HaltonError::BaseTooSmall);
    }
    Ok(radical_inverse_unchecked(index, base))
}

/// Evaluates the Halton point at `index` across the given prime `bases`.
///
/// Returns [`HaltonError::BaseTooSmall`] if any base is `< 2`, or [`HaltonError::BaseNotPrime`] if
/// any base is composite. An empty `bases` slice returns an empty vector.
pub fn halton(index: u64, bases: &[u32]) -> Result<Vec<f64>, HaltonError> {
    let mut out = Vec::with_capacity(bases.len());
    for &base in bases {
        if base < 2 {
            return Err(HaltonError::BaseTooSmall);
        }
        if !is_prime(base) {
            return Err(HaltonError::BaseNotPrime);
        }
        out.push(radical_inverse_unchecked(index, base));
    }
    Ok(out)
}

/// Evaluates the 2D Halton point at `index` using bases `(2, 3)`.
#[inline]
pub fn halton_2d(index: u64) -> [f64; 2] {
    [
        radical_inverse_base2(index),
        radical_inverse_unchecked(index, 3),
    ]
}

/// Generates a deterministic TAA sub-pixel jitter sequence of length `len` for a `width` × `height`
/// viewport using Halton `(2, 3)` indices `1..=len`.
///
/// Pixel offsets lie in `[-0.5, 0.5)` and NDC offsets satisfy `ndc = 2.0 * px / dim`. Returns
/// [`HaltonError::ZeroLength`] if `len == 0` and [`HaltonError::BadViewport`] if `width == 0` or
/// `height == 0`.
pub fn jitter_sequence(len: usize, width: u32, height: u32) -> Result<Vec<Jitter>, HaltonError> {
    if len == 0 {
        return Err(HaltonError::ZeroLength);
    }
    if width == 0 || height == 0 {
        return Err(HaltonError::BadViewport);
    }
    let w = f64::from(width);
    let h = f64::from(height);
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let index = (i as u64).saturating_add(1);
        let [hx, hy] = halton_2d(index);
        let x_px = hx - 0.5;
        let y_px = hy - 0.5;
        out.push(Jitter {
            x_px,
            y_px,
            x_ndc: 2.0 * x_px / w,
            y_ndc: 2.0 * y_px / h,
        });
    }
    Ok(out)
}

/// Computes the exact 1D star discrepancy of `samples` in `[0, 1]`.
///
/// Sorts a copy of `samples` deterministically with [`f64::total_cmp`] and evaluates
/// `max_{i=0..n} max((i + 1) / n - x[i], x[i] - i / n)`. Returns [`HaltonError::ZeroLength`] on an
/// empty slice and [`HaltonError::InvalidSample`] if any sample is non-finite or outside `[0, 1]`.
pub fn star_discrepancy_1d(samples: &[f64]) -> Result<f64, HaltonError> {
    if samples.is_empty() {
        return Err(HaltonError::ZeroLength);
    }
    if samples
        .iter()
        .any(|x| !x.is_finite() || !(0.0..=1.0).contains(x))
    {
        return Err(HaltonError::InvalidSample);
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len() as f64;
    let mut max_d = 0.0f64;
    for (idx, &x) in sorted.iter().enumerate() {
        let upper = (idx + 1) as f64 / n - x;
        let lower = x - idx as f64 / n;
        max_d = max_d.max(upper).max(lower);
    }
    Ok(max_d)
}
