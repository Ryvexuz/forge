//! Deterministic 2D and 3D Hilbert space-filling curve encode/decode utilities.
//!
//! Provides integer-only, overflow-safe mappings between 2D/3D grid coordinates and
//! 1D Hilbert curve indices:
//! - 2D orders `1..=31` (`2 * order <= 62` bits) using the classic rotate/flip algorithm.
//! - 3D orders `1..=21` (`3 * order <= 63` bits) using Skilling's transpose method
//!   (`AxesToTranspose` / `TransposeToAxes`) with bit interleaving.
//!
//! All mappings are exact bijections where `d = 0` maps to the origin and consecutive
//! indices `d` and `d + 1` map to cells at Manhattan distance 1.

use std::fmt;

/// Maximum supported order for 2D Hilbert curves (`4^31 = 2^62` cells).
pub const MAX_ORDER_2D: u32 = 31;

/// Maximum supported order for 3D Hilbert curves (`8^21 = 2^63` cells).
pub const MAX_ORDER_3D: u32 = 21;

/// Validation errors returned by Hilbert curve encode, decode, and sorting functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HilbertError {
    /// Curve order is zero or exceeds the maximum supported order for the dimension.
    InvalidOrder {
        /// The invalid order supplied by the caller.
        order: u32,
        /// The maximum allowed order (`31` for 2D, `21` for 3D).
        max: u32,
    },
    /// A coordinate is outside the grid range `[0, 2^order)`.
    CoordOutOfRange {
        /// The offending coordinate value.
        coord: u32,
        /// The grid side length (`2^order`).
        side: u64,
    },
    /// A Hilbert index is outside the valid range `[0, cells)`.
    IndexOutOfRange {
        /// The offending Hilbert curve index.
        index: u64,
        /// Total number of cells (`4^order` in 2D, `8^order` in 3D).
        cells: u64,
    },
}

impl fmt::Display for HilbertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidOrder { order, max } => {
                write!(f, "invalid Hilbert order {order}: expected 1..={max}")
            }
            Self::CoordOutOfRange { coord, side } => {
                write!(f, "coordinate {coord} out of range for side length {side}")
            }
            Self::IndexOutOfRange { index, cells } => {
                write!(f, "Hilbert index {index} out of range for {cells} cells")
            }
        }
    }
}

impl std::error::Error for HilbertError {}

/// Encodes 2D grid coordinates `(x, y)` into a 1D Hilbert curve index at `order` (`1..=31`).
///
/// # Errors
///
/// - [`HilbertError::InvalidOrder`] if `order == 0` or `order > 31`.
/// - [`HilbertError::CoordOutOfRange`] if `x >= 2^order` or `y >= 2^order`.
pub fn hilbert2_encode(order: u32, x: u32, y: u32) -> Result<u64, HilbertError> {
    let side = validate_order_2d(order)?;
    validate_coord(x, side)?;
    validate_coord(y, side)?;

    let mut cx = x;
    let mut cy = y;
    let mut d = 0u64;

    for bit in (0..order).rev() {
        let s = 1u32 << bit;
        let rx = u32::from((cx & s) != 0);
        let ry = u32::from((cy & s) != 0);
        d = (d << 2) | u64::from((3 * rx) ^ ry);
        cx &= s - 1;
        cy &= s - 1;
        rot2(s, &mut cx, &mut cy, rx, ry);
    }

    Ok(d)
}

/// Decodes a 1D Hilbert curve index `d` into 2D grid coordinates `(x, y)` at `order` (`1..=31`).
///
/// # Errors
///
/// - [`HilbertError::InvalidOrder`] if `order == 0` or `order > 31`.
/// - [`HilbertError::IndexOutOfRange`] if `d >= 4^order`.
pub fn hilbert2_decode(order: u32, d: u64) -> Result<(u32, u32), HilbertError> {
    let _side = validate_order_2d(order)?;
    let cells = 1u64 << (2 * order);
    if d >= cells {
        return Err(HilbertError::IndexOutOfRange { index: d, cells });
    }

    let mut x = 0u32;
    let mut y = 0u32;
    let mut t = d;

    for bit in 0..order {
        let s = 1u32 << bit;
        let rx = ((t >> 1) & 1) as u32;
        let ry = ((t ^ u64::from(rx)) & 1) as u32;
        rot2(s, &mut x, &mut y, rx, ry);
        x |= rx << bit;
        y |= ry << bit;
        t >>= 2;
    }

    Ok((x, y))
}

/// Encodes 3D grid coordinates `(x, y, z)` into a 1D Hilbert curve index at `order` (`1..=21`)
/// using Skilling's transpose algorithm.
///
/// # Errors
///
/// - [`HilbertError::InvalidOrder`] if `order == 0` or `order > 21`.
/// - [`HilbertError::CoordOutOfRange`] if `x`, `y`, or `z` is `>= 2^order`.
pub fn hilbert3_encode(order: u32, x: u32, y: u32, z: u32) -> Result<u64, HilbertError> {
    let side = validate_order_3d(order)?;
    validate_coord(x, side)?;
    validate_coord(y, side)?;
    validate_coord(z, side)?;

    let mut axes = [x, y, z];
    axes_to_transpose_3d(&mut axes, order);
    Ok(interleave3(order, axes))
}

/// Decodes a 1D Hilbert curve index `d` into 3D grid coordinates `(x, y, z)` at `order` (`1..=21`)
/// using Skilling's transpose algorithm.
///
/// # Errors
///
/// - [`HilbertError::InvalidOrder`] if `order == 0` or `order > 21`.
/// - [`HilbertError::IndexOutOfRange`] if `d >= 8^order`.
pub fn hilbert3_decode(order: u32, d: u64) -> Result<(u32, u32, u32), HilbertError> {
    let _side = validate_order_3d(order)?;
    let cells = 1u64 << (3 * order);
    if d >= cells {
        return Err(HilbertError::IndexOutOfRange { index: d, cells });
    }

    let mut axes = deinterleave3(order, d);
    transpose_to_axes_3d(&mut axes, order);
    Ok((axes[0], axes[1], axes[2]))
}

/// Returns a stable permutation of indices sorting `points` by their 2D Hilbert curve index
/// at `order` (`1..=31`), breaking ties by original index.
///
/// # Errors
///
/// - [`HilbertError::InvalidOrder`] if `order == 0` or `order > 31`.
/// - [`HilbertError::CoordOutOfRange`] if any point has a coordinate `>= 2^order`.
pub fn sort_by_hilbert2(order: u32, points: &[(u32, u32)]) -> Result<Vec<usize>, HilbertError> {
    let _side = validate_order_2d(order)?;
    if points.is_empty() {
        return Ok(Vec::new());
    }

    let mut keyed = Vec::with_capacity(points.len());
    for (idx, &(x, y)) in points.iter().enumerate() {
        let key = hilbert2_encode(order, x, y)?;
        keyed.push((key, idx));
    }

    keyed.sort_unstable();
    Ok(keyed.into_iter().map(|(_, idx)| idx).collect())
}

#[inline]
fn validate_order_2d(order: u32) -> Result<u64, HilbertError> {
    if order == 0 || order > MAX_ORDER_2D {
        return Err(HilbertError::InvalidOrder {
            order,
            max: MAX_ORDER_2D,
        });
    }
    Ok(1u64 << order)
}

#[inline]
fn validate_order_3d(order: u32) -> Result<u64, HilbertError> {
    if order == 0 || order > MAX_ORDER_3D {
        return Err(HilbertError::InvalidOrder {
            order,
            max: MAX_ORDER_3D,
        });
    }
    Ok(1u64 << order)
}

#[inline]
fn validate_coord(coord: u32, side: u64) -> Result<(), HilbertError> {
    if u64::from(coord) >= side {
        return Err(HilbertError::CoordOutOfRange { coord, side });
    }
    Ok(())
}

/// Rotates and flips a 2D quadrant of side length `s` in place.
#[inline]
fn rot2(s: u32, x: &mut u32, y: &mut u32, rx: u32, ry: u32) {
    if ry == 0 {
        if rx == 1 {
            *x = (s - 1) - *x;
            *y = (s - 1) - *y;
        }
        std::mem::swap(x, y);
    }
}

/// Skilling's `AxesToTranspose` in 3 dimensions for `order`-bit coordinates (`1..=21`).
fn axes_to_transpose_3d(x: &mut [u32; 3], order: u32) {
    let m = 1u32 << (order - 1);

    // Inverse undo
    let mut q = m;
    while q > 1 {
        let p = q - 1;
        for i in 0..3 {
            if (x[i] & q) != 0 {
                x[0] ^= p;
            } else {
                let t = (x[0] ^ x[i]) & p;
                x[0] ^= t;
                x[i] ^= t;
            }
        }
        q >>= 1;
    }

    // Gray encode (inverse of H ^ (H >> 1) in transposed representation)
    x[1] ^= x[0];
    x[2] ^= x[1];

    let mut t = 0u32;
    let mut q = m;
    while q > 1 {
        if (x[2] & q) != 0 {
            t ^= q - 1;
        }
        q >>= 1;
    }
    for xi in x.iter_mut() {
        *xi ^= t;
    }
}

/// Skilling's `TransposeToAxes` in 3 dimensions for `order`-bit coordinates (`1..=21`).
fn transpose_to_axes_3d(x: &mut [u32; 3], order: u32) {
    let n = 1u32 << order;

    // Gray decode by H ^ (H >> 1) in transposed representation
    let t = x[2] >> 1;
    x[2] ^= x[1];
    x[1] ^= x[0];
    x[0] ^= t;

    // Undo excess work
    let mut q = 2u32;
    while q != n {
        let p = q - 1;
        for i in (0..3).rev() {
            if (x[i] & q) != 0 {
                x[0] ^= p;
            } else {
                let swap = (x[0] ^ x[i]) & p;
                x[0] ^= swap;
                x[i] ^= swap;
            }
        }
        q <<= 1;
    }
}

/// Packs a 3-axis transposed Hilbert index into a single `3 * order`-bit `u64`.
#[inline]
fn interleave3(order: u32, t: [u32; 3]) -> u64 {
    let mut d = 0u64;
    for bit in (0..order).rev() {
        let b0 = u64::from((t[0] >> bit) & 1);
        let b1 = u64::from((t[1] >> bit) & 1);
        let b2 = u64::from((t[2] >> bit) & 1);
        d = (d << 3) | (b0 << 2) | (b1 << 1) | b2;
    }
    d
}

/// Unpacks a `3 * order`-bit `u64` Hilbert index into its 3-axis transposed form.
#[inline]
fn deinterleave3(order: u32, d: u64) -> [u32; 3] {
    let mut t = [0u32; 3];
    for bit in 0..order {
        let shift = 3 * bit;
        t[0] |= (((d >> (shift + 2)) & 1) as u32) << bit;
        t[1] |= (((d >> (shift + 1)) & 1) as u32) << bit;
        t[2] |= (((d >> shift) & 1) as u32) << bit;
    }
    t
}
