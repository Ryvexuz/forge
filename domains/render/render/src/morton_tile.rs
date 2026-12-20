//! Morton (Z-order) codes and a deterministic screen tile binner.
//!
//! The 2D codes interleave two `u32` coordinates into a `u64` (`x` in the even bits, `y` in the
//! odd bits). The 3D codes interleave three 21-bit coordinates into the low 63 bits of a `u64`
//! (`x` at bit 0, `y` at bit 1, `z` at bit 2 of every triple). Both use bit-spreading magic masks,
//! so encode and decode run in a fixed number of shifts and masks with no loop over the bits.
//!
//! [`TileGrid`] splits a `width_px` x `height_px` screen into square tiles of `tile_px` pixels.
//! The last column and row may be partial. Boxes use half-open pixel coverage: a box
//! `[min, max)` covers the points `min <= p < max`, so a box whose right edge lies exactly on a
//! tile boundary does not reach the next tile. Binning is conservative: a triangle is binned into
//! every tile that its clamped bounding box overlaps. Every function validates its input and
//! returns a [`MortonError`] instead of panicking.

use std::error::Error;
use std::fmt;

/// Exclusive upper bound for each coordinate of a 3D Morton code (`2^21`).
pub const MORTON3_COORD_LIMIT: u32 = 1 << 21;

/// Error returned by the Morton and tile binning functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MortonError {
    /// A coordinate or count does not fit the encoding (a 3D coordinate `>= 2^21`, or more
    /// tiles or triangles than a `u32` index can address).
    CoordOutOfRange,
    /// The screen width or height is zero.
    ZeroDimension,
    /// The tile size is zero.
    ZeroTile,
    /// A box corner or triangle vertex is NaN or infinite.
    NonFinite,
    /// A box has `min > max` on some axis.
    InvertedBox,
}

impl fmt::Display for MortonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::CoordOutOfRange => "coordinate or count out of range for the encoding",
            Self::ZeroDimension => "screen width and height must be non-zero",
            Self::ZeroTile => "tile size must be non-zero",
            Self::NonFinite => "box corner or vertex is not finite",
            Self::InvertedBox => "box min is greater than max",
        };
        f.write_str(msg)
    }
}

impl Error for MortonError {}

/// Spreads the 32 bits of `v` into the even bits of a `u64`.
#[inline]
fn spread2(v: u32) -> u64 {
    let mut x = u64::from(v);
    x = (x | (x << 16)) & 0x0000_FFFF_0000_FFFF;
    x = (x | (x << 8)) & 0x00FF_00FF_00FF_00FF;
    x = (x | (x << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    x = (x | (x << 2)) & 0x3333_3333_3333_3333;
    x = (x | (x << 1)) & 0x5555_5555_5555_5555;
    x
}

/// Gathers the even bits of `v` into a `u32` (inverse of [`spread2`]).
#[inline]
fn compact2(v: u64) -> u32 {
    let mut x = v & 0x5555_5555_5555_5555;
    x = (x | (x >> 1)) & 0x3333_3333_3333_3333;
    x = (x | (x >> 2)) & 0x0F0F_0F0F_0F0F_0F0F;
    x = (x | (x >> 4)) & 0x00FF_00FF_00FF_00FF;
    x = (x | (x >> 8)) & 0x0000_FFFF_0000_FFFF;
    x = (x | (x >> 16)) & 0x0000_0000_FFFF_FFFF;
    x as u32
}

/// Spreads the low 21 bits of `v` so that two zero bits follow each one.
#[inline]
fn spread3(v: u32) -> u64 {
    let mut x = u64::from(v) & 0x1F_FFFF;
    x = (x | (x << 32)) & 0x001F_0000_0000_FFFF;
    x = (x | (x << 16)) & 0x001F_0000_FF00_00FF;
    x = (x | (x << 8)) & 0x100F_00F0_0F00_F00F;
    x = (x | (x << 4)) & 0x10C3_0C30_C30C_30C3;
    x = (x | (x << 2)) & 0x1249_2492_4924_9249;
    x
}

/// Gathers every third bit of `v` into a 21-bit value (inverse of [`spread3`]).
#[inline]
fn compact3(v: u64) -> u32 {
    let mut x = v & 0x1249_2492_4924_9249;
    x = (x | (x >> 2)) & 0x10C3_0C30_C30C_30C3;
    x = (x | (x >> 4)) & 0x100F_00F0_0F00_F00F;
    x = (x | (x >> 8)) & 0x001F_0000_FF00_00FF;
    x = (x | (x >> 16)) & 0x001F_0000_0000_FFFF;
    x = (x | (x >> 32)) & 0x1F_FFFF;
    x as u32
}

/// Interleaves `x` (even bits) and `y` (odd bits) into a 2D Morton code.
#[inline]
pub fn morton2_encode(x: u32, y: u32) -> u64 {
    spread2(x) | (spread2(y) << 1)
}

/// Splits a 2D Morton code back into `(x, y)`.
#[inline]
pub fn morton2_decode(code: u64) -> (u32, u32) {
    (compact2(code), compact2(code >> 1))
}

/// Interleaves three coordinates into a 3D Morton code.
///
/// Each coordinate must be below [`MORTON3_COORD_LIMIT`] (`2^21`), otherwise this returns
/// [`MortonError::CoordOutOfRange`].
#[inline]
pub fn morton3_encode(x: u32, y: u32, z: u32) -> Result<u64, MortonError> {
    if x >= MORTON3_COORD_LIMIT || y >= MORTON3_COORD_LIMIT || z >= MORTON3_COORD_LIMIT {
        return Err(MortonError::CoordOutOfRange);
    }
    Ok(spread3(x) | (spread3(y) << 1) | (spread3(z) << 2))
}

/// Splits a 3D Morton code back into `(x, y, z)`. Bit 63 is ignored.
#[inline]
pub fn morton3_decode(code: u64) -> (u32, u32, u32) {
    (compact3(code), compact3(code >> 1), compact3(code >> 2))
}

/// A half-open rectangle of tiles: columns `x0..x1` and rows `y0..y1`.
///
/// An empty range has `x0 == x1` or `y0 == y1`; [`TileGrid::bin_aabb`] returns all zeros then.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TileRange {
    /// First tile column (inclusive).
    pub x0: u32,
    /// First tile row (inclusive).
    pub y0: u32,
    /// Last tile column (exclusive).
    pub x1: u32,
    /// Last tile row (exclusive).
    pub y1: u32,
}

impl TileRange {
    /// True when the range contains no tile.
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    /// Number of tiles in the range.
    pub fn len(&self) -> u64 {
        if self.is_empty() {
            0
        } else {
            u64::from(self.x1 - self.x0) * u64::from(self.y1 - self.y0)
        }
    }

    /// True when tile `(tx, ty)` lies in the range.
    pub fn contains(&self, tx: u32, ty: u32) -> bool {
        tx >= self.x0 && tx < self.x1 && ty >= self.y0 && ty < self.y1
    }
}

/// A screen split into square tiles, with the last column and row possibly partial.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileGrid {
    width_px: u32,
    height_px: u32,
    tile_px: u32,
    tiles_x: u32,
    tiles_y: u32,
}

impl TileGrid {
    /// Builds a grid for a `width_px` x `height_px` screen and `tile_px` square tiles.
    ///
    /// Fails with [`MortonError::ZeroDimension`] or [`MortonError::ZeroTile`] on zero sizes, and
    /// with [`MortonError::CoordOutOfRange`] if the tile count does not fit a `u32` index.
    pub fn new(width_px: u32, height_px: u32, tile_px: u32) -> Result<Self, MortonError> {
        if width_px == 0 || height_px == 0 {
            return Err(MortonError::ZeroDimension);
        }
        if tile_px == 0 {
            return Err(MortonError::ZeroTile);
        }
        let tiles_x = width_px.div_ceil(tile_px);
        let tiles_y = height_px.div_ceil(tile_px);
        if u64::from(tiles_x) * u64::from(tiles_y) > u64::from(u32::MAX) {
            return Err(MortonError::CoordOutOfRange);
        }
        Ok(Self {
            width_px,
            height_px,
            tile_px,
            tiles_x,
            tiles_y,
        })
    }

    /// Screen width in pixels.
    pub fn width_px(&self) -> u32 {
        self.width_px
    }

    /// Screen height in pixels.
    pub fn height_px(&self) -> u32 {
        self.height_px
    }

    /// Tile edge in pixels.
    pub fn tile_px(&self) -> u32 {
        self.tile_px
    }

    /// Number of tile columns (`ceil(width_px / tile_px)`).
    pub fn tiles_x(&self) -> u32 {
        self.tiles_x
    }

    /// Number of tile rows (`ceil(height_px / tile_px)`).
    pub fn tiles_y(&self) -> u32 {
        self.tiles_y
    }

    /// Total number of tiles.
    pub fn tile_count(&self) -> usize {
        self.tiles_x as usize * self.tiles_y as usize
    }

    /// Row-major index of tile `(tx, ty)`, as used by [`TileGrid::bin_triangles`], or `None` if
    /// the tile lies outside the grid.
    pub fn tile_index(&self, tx: u32, ty: u32) -> Option<usize> {
        if tx < self.tiles_x && ty < self.tiles_y {
            Some(ty as usize * self.tiles_x as usize + tx as usize)
        } else {
            None
        }
    }

    /// All tiles `(tx, ty)` sorted by their 2D Morton code (Z-curve visit order).
    pub fn morton_order(&self) -> Vec<(u32, u32)> {
        let mut tiles: Vec<(u64, u32, u32)> = (0..self.tiles_y)
            .flat_map(|ty| (0..self.tiles_x).map(move |tx| (morton2_encode(tx, ty), tx, ty)))
            .collect();
        tiles.sort_unstable();
        tiles.into_iter().map(|(_, tx, ty)| (tx, ty)).collect()
    }

    /// Tiles overlapped by the half-open pixel box `[min, max)`, clamped to the screen.
    ///
    /// A box that is fully off-screen, or has zero extent on an axis, gives an empty range.
    /// NaN or infinite corners fail with [`MortonError::NonFinite`] and `min > max` on either axis
    /// fails with [`MortonError::InvertedBox`].
    pub fn bin_aabb(&self, min: [f32; 2], max: [f32; 2]) -> Result<TileRange, MortonError> {
        if !(min[0].is_finite() && min[1].is_finite() && max[0].is_finite() && max[1].is_finite()) {
            return Err(MortonError::NonFinite);
        }
        if min[0] > max[0] || min[1] > max[1] {
            return Err(MortonError::InvertedBox);
        }
        let Some((x0, x1)) = self.axis_span(min[0], max[0], self.width_px, self.tiles_x) else {
            return Ok(TileRange::default());
        };
        let Some((y0, y1)) = self.axis_span(min[1], max[1], self.height_px, self.tiles_y) else {
            return Ok(TileRange::default());
        };
        Ok(TileRange { x0, y0, x1, y1 })
    }

    /// Half-open tile span on one axis for the pixel interval `[lo, hi)`, or `None` if the
    /// clamped interval is empty. `lo <= hi` and both are finite.
    fn axis_span(&self, lo: f32, hi: f32, extent_px: u32, tiles: u32) -> Option<(u32, u32)> {
        let lo = f64::from(lo).max(0.0);
        let hi = f64::from(hi).min(f64::from(extent_px));
        if hi <= lo {
            return None;
        }
        let t = f64::from(self.tile_px);
        // Both bounds lie in [0, extent_px], so the casts below are in range for u32.
        let first = ((lo / t).floor() as u32).min(tiles);
        let last = ((hi / t).ceil() as u32).min(tiles);
        if last <= first {
            None
        } else {
            Some((first, last))
        }
    }

    /// Bins triangles into tiles by their bounding boxes.
    ///
    /// Returns one list per tile in row-major order (see [`TileGrid::tile_index`]). Each list holds
    /// the indices of the triangles whose half-open bounding box overlaps that tile, in ascending
    /// order. Any NaN or infinite vertex fails the whole call with [`MortonError::NonFinite`],
    /// and more than `u32::MAX` triangles fail with [`MortonError::CoordOutOfRange`].
    pub fn bin_triangles(&self, tris: &[[[f32; 2]; 3]]) -> Result<Vec<Vec<u32>>, MortonError> {
        if u32::try_from(tris.len()).is_err() {
            return Err(MortonError::CoordOutOfRange);
        }
        if tris
            .iter()
            .flatten()
            .any(|v| !(v[0].is_finite() && v[1].is_finite()))
        {
            return Err(MortonError::NonFinite);
        }
        let mut bins: Vec<Vec<u32>> = vec![Vec::new(); self.tile_count()];
        for (index, tri) in tris.iter().enumerate() {
            let mut min = tri[0];
            let mut max = tri[0];
            for v in &tri[1..] {
                min[0] = min[0].min(v[0]);
                min[1] = min[1].min(v[1]);
                max[0] = max[0].max(v[0]);
                max[1] = max[1].max(v[1]);
            }
            let range = self.bin_aabb(min, max)?;
            if range.is_empty() {
                continue;
            }
            // Checked above: the triangle count fits a u32.
            let index = index as u32;
            for ty in range.y0..range.y1 {
                let row = ty as usize * self.tiles_x as usize;
                for tx in range.x0..range.x1 {
                    bins[row + tx as usize].push(index);
                }
            }
        }
        Ok(bins)
    }
}
