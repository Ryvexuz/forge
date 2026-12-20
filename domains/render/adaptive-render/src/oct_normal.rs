//! Octahedral unit-normal encoding in `f32` (`[-1, 1]²`) and `snorm16x2` (`[-32767, 32767]²`).
//!
//! Maps unit 3D normals onto the unit L1 octahedron and unfolds the lower hemisphere (`z < 0`)
//! across the diamond edges into the unit square `[-1, 1]²` (Cigolle et al., 2014). Intermediate
//! arithmetic runs in `f64` so normalization does not overflow or underflow near the `f32`
//! exponent limits and the 6 axis vectors round-trip exactly.

use std::fmt;

/// Minimum Euclidean length accepted by [`encode`] and [`encode_snorm16`].
const MIN_LENGTH: f64 = 1e-20;

/// Maximum magnitude representable in symmetric `snorm16` (`[-32767, 32767]`).
const SNORM16_MAX: i16 = 32_767;
const SNORM16_MAX_F64: f64 = 32_767.0;

/// Errors returned when encoding a 3D normal vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OctError {
    /// At least one input component is `NaN` or infinite.
    NonFinite,
    /// The input vector's Euclidean length is strictly less than `1e-20`.
    ZeroLength,
}

impl fmt::Display for OctError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "normal contains a non-finite component"),
            Self::ZeroLength => write!(f, "normal length is below 1e-20"),
        }
    }
}

impl std::error::Error for OctError {}

/// Symmetric `snorm16x2` octahedral normal encoding (`x, y ∈ [-32767, 32767]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OctSnorm16 {
    /// Quantized octahedral X coordinate.
    pub x: i16,
    /// Quantized octahedral Y coordinate.
    pub y: i16,
}

/// Encodes a 3D normal vector into octahedral `[-1, 1]²` coordinates.
///
/// The input is normalized first. Lower-hemisphere vectors (`z < 0`) are folded across the
/// octahedron diagonals using `(1 - |y|) * sign(x)` and `(1 - |x|) * sign(y)`, where
/// `sign(0) = +1`.
///
/// # Errors
///
/// Returns [`OctError::NonFinite`] if any component is `NaN` or infinite, and
/// [`OctError::ZeroLength`] if the Euclidean length is `< 1e-20`.
pub fn encode(n: [f32; 3]) -> Result<[f32; 2], OctError> {
    let [ex, ey] = encode_f64(n)?;
    Ok([
        canonical_zero((ex as f32).clamp(-1.0, 1.0)),
        canonical_zero((ey as f32).clamp(-1.0, 1.0)),
    ])
}

/// Decodes octahedral `[-1, 1]²` coordinates back to a unit 3D normal.
///
/// Out-of-range finite or infinite coordinates are clamped to `[-1, 1]`. Never panics; if
/// either component is `NaN`, returns `+Z` (`[0.0, 0.0, 1.0]`).
#[must_use]
pub fn decode(e: [f32; 2]) -> [f32; 3] {
    if e[0].is_nan() || e[1].is_nan() {
        return [0.0, 0.0, 1.0];
    }
    let x = f64::from(e[0].clamp(-1.0, 1.0));
    let y = f64::from(e[1].clamp(-1.0, 1.0));
    decode_f64(x, y)
}

/// Encodes a 3D normal vector into a symmetric `snorm16x2` octahedral representation.
///
/// Rounds each octahedral coordinate scaled by `32767` to the nearest integer and clamps to
/// `[-32767, 32767]`.
///
/// # Errors
///
/// Returns [`OctError::NonFinite`] if any component is `NaN` or infinite, and
/// [`OctError::ZeroLength`] if the Euclidean length is `< 1e-20`.
pub fn encode_snorm16(n: [f32; 3]) -> Result<OctSnorm16, OctError> {
    let [ex, ey] = encode_f64(n)?;
    let x = (ex * SNORM16_MAX_F64)
        .round()
        .clamp(-SNORM16_MAX_F64, SNORM16_MAX_F64) as i16;
    let y = (ey * SNORM16_MAX_F64)
        .round()
        .clamp(-SNORM16_MAX_F64, SNORM16_MAX_F64) as i16;
    Ok(OctSnorm16 { x, y })
}

/// Decodes a `snorm16x2` octahedral normal back to a unit 3D normal.
///
/// `i16::MIN` (`-32768`) is clamped to `-32767` so the mapping is symmetric around zero.
#[must_use]
pub fn decode_snorm16(e: OctSnorm16) -> [f32; 3] {
    let x = f64::from(e.x.max(-SNORM16_MAX)) / SNORM16_MAX_F64;
    let y = f64::from(e.y.max(-SNORM16_MAX)) / SNORM16_MAX_F64;
    decode_f64(x, y)
}

/// Returns the angle in degrees (`[0.0, 180.0]`) between vectors `a` and `b`.
///
/// Uses Kahan's numerically stable `2 * atan2(||u - v||, ||u + v||)` formula in `f64` after
/// normalizing both inputs. Fails closed by returning `180.0` if either input is non-finite or
/// has length `< 1e-20`.
#[must_use]
pub fn angular_error_deg(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (Ok(ua), Ok(ub)) = (normalize_f64(a), normalize_f64(b)) else {
        return 180.0;
    };
    let diff = [ua[0] - ub[0], ua[1] - ub[1], ua[2] - ub[2]];
    let sum = [ua[0] + ub[0], ua[1] + ub[1], ua[2] + ub[2]];
    let diff_len = (diff[0] * diff[0] + diff[1] * diff[1] + diff[2] * diff[2]).sqrt();
    let sum_len = (sum[0] * sum[0] + sum[1] * sum[1] + sum[2] * sum[2]).sqrt();
    let deg = (2.0 * diff_len.atan2(sum_len)).to_degrees();
    (deg as f32).clamp(0.0, 180.0)
}

#[inline]
fn sign_not_zero(v: f64) -> f64 {
    if v >= 0.0 { 1.0 } else { -1.0 }
}

#[inline]
fn canonical_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

fn normalize_f64(n: [f32; 3]) -> Result<[f64; 3], OctError> {
    if !n.iter().all(|c| c.is_finite()) {
        return Err(OctError::NonFinite);
    }
    let x = f64::from(n[0]);
    let y = f64::from(n[1]);
    let z = f64::from(n[2]);
    let len = (x * x + y * y + z * z).sqrt();
    if !len.is_finite() || len < MIN_LENGTH {
        return Err(OctError::ZeroLength);
    }
    Ok([x / len, y / len, z / len])
}

fn encode_f64(n: [f32; 3]) -> Result<[f64; 2], OctError> {
    let [ux, uy, uz] = normalize_f64(n)?;
    let l1 = ux.abs() + uy.abs() + uz.abs();
    let ox = ux / l1;
    let oy = uy / l1;
    let (ex, ey) = if uz < 0.0 {
        (
            (1.0 - oy.abs()) * sign_not_zero(ox),
            (1.0 - ox.abs()) * sign_not_zero(oy),
        )
    } else {
        (ox, oy)
    };
    Ok([ex.clamp(-1.0, 1.0), ey.clamp(-1.0, 1.0)])
}

fn decode_f64(x: f64, y: f64) -> [f32; 3] {
    let z = 1.0 - x.abs() - y.abs();
    let (nx, ny) = if z < 0.0 {
        (
            (1.0 - y.abs()) * sign_not_zero(x),
            (1.0 - x.abs()) * sign_not_zero(y),
        )
    } else {
        (x, y)
    };
    let len = (nx * nx + ny * ny + z * z).sqrt();
    if !len.is_finite() || len == 0.0 {
        return [0.0, 0.0, 1.0];
    }
    [
        canonical_zero((nx / len) as f32),
        canonical_zero((ny / len) as f32),
        canonical_zero((z / len) as f32),
    ]
}
