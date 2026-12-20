//! Geohash base32 encoding, decoding, bounds, neighbors, and bounding-box covering.
//!
//! Uses plain WGS84 `(lat, lon)` `f64` coordinates (independent of [`crate::proj::LonLat`])
//! with the standard base32 alphabet `0123456789bcdefghjkmnpqrstuvwxyz`.
//!
//! Precision is supported in `1..=12` (`5..=60` interleaved bits, at most 30 bits per axis).
//! Because every cell boundary and midpoint is an exact dyadic rational scaled by `180` or
//! `360` with numerator well under 40 bits, all computed bounds and centers are exact in
//! IEEE 754 `f64` across platforms.

use std::fmt;

/// Minimum supported geohash character length.
pub const MIN_PRECISION: usize = 1;
/// Maximum supported geohash character length.
pub const MAX_PRECISION: usize = 12;
/// Maximum number of cells returned by [`covering`].
pub const MAX_COVERING_CELLS: usize = 10_000;

/// Standard geohash base32 alphabet (excludes `a`, `i`, `l`, `o`).
const BASE32: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";

/// Case-insensitive ASCII decode lookup table mapping byte -> 5-bit value (or `u8::MAX`).
const fn build_decode_table() -> [u8; 128] {
    let mut table = [u8::MAX; 128];
    let mut i = 0;
    while i < 32 {
        let b = BASE32[i];
        table[b as usize] = i as u8;
        if b.is_ascii_lowercase() {
            table[b.to_ascii_uppercase() as usize] = i as u8;
        }
        i += 1;
    }
    table
}

const DECODE_TABLE: [u8; 128] = build_decode_table();

/// Decoded geohash cell center and half-extents in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoCell {
    /// Cell center latitude in degrees `[-90, 90]`.
    pub lat: f64,
    /// Cell center longitude in degrees `[-180, 180]`.
    pub lon: f64,
    /// Half-height of the cell in degrees latitude.
    pub lat_err: f64,
    /// Half-width of the cell in degrees longitude.
    pub lon_err: f64,
}

/// Cardinal and intercardinal neighbor directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dir {
    /// North.
    N,
    /// Northeast.
    NE,
    /// East.
    E,
    /// Southeast.
    SE,
    /// South.
    S,
    /// Southwest.
    SW,
    /// West.
    W,
    /// Northwest.
    NW,
}

impl Dir {
    /// Fixed direction order returned by [`neighbors`].
    pub const ALL: [Dir; 8] = [
        Dir::N,
        Dir::NE,
        Dir::E,
        Dir::SE,
        Dir::S,
        Dir::SW,
        Dir::W,
        Dir::NW,
    ];

    /// Grid step `(dx_lon, dy_lat)` for this direction.
    const fn offset(self) -> (i64, i64) {
        match self {
            Dir::N => (0, 1),
            Dir::NE => (1, 1),
            Dir::E => (1, 0),
            Dir::SE => (1, -1),
            Dir::S => (0, -1),
            Dir::SW => (-1, -1),
            Dir::W => (-1, 0),
            Dir::NW => (-1, 1),
        }
    }
}

/// Errors returned by geohash operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeohashError {
    /// Precision or hash length was outside `1..=12`.
    InvalidPrecision(usize),
    /// Latitude (`|lat| > 90`), longitude (`|lon| > 180`), or bounding box order was invalid.
    OutOfRange,
    /// A coordinate was `NaN` or infinite.
    NonFinite,
    /// Geohash string was empty.
    Empty,
    /// Geohash string contained a character outside the base32 alphabet.
    InvalidChar(char),
    /// Neighbor step crossed the north or south pole.
    PolarEdge,
    /// Covering box intersected more than [`MAX_COVERING_CELLS`] (10,000) cells.
    TooManyCells,
}

impl fmt::Display for GeohashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPrecision(p) => {
                write!(
                    f,
                    "invalid geohash precision {p} (expected {MIN_PRECISION}..={MAX_PRECISION})"
                )
            }
            Self::OutOfRange => write!(f, "coordinate or bounding box out of valid WGS84 range"),
            Self::NonFinite => write!(f, "coordinate must be finite"),
            Self::Empty => write!(f, "geohash string must not be empty"),
            Self::InvalidChar(c) => write!(f, "invalid geohash base32 character: {c:?}"),
            Self::PolarEdge => write!(f, "neighbor step crosses north or south pole"),
            Self::TooManyCells => {
                write!(
                    f,
                    "covering exceeds maximum of {MAX_COVERING_CELLS} geohash cells"
                )
            }
        }
    }
}

impl std::error::Error for GeohashError {}

/// Number of longitude bits for a valid precision `1..=12`.
#[inline]
const fn lon_bits(precision: usize) -> u32 {
    (precision * 5).div_ceil(2) as u32
}

/// Number of latitude bits for a valid precision `1..=12`.
#[inline]
const fn lat_bits(precision: usize) -> u32 {
    ((precision * 5) / 2) as u32
}

/// Validates a precision value in `MIN_PRECISION..=MAX_PRECISION`.
#[inline]
fn validate_precision(precision: usize) -> Result<(), GeohashError> {
    if !(MIN_PRECISION..=MAX_PRECISION).contains(&precision) {
        return Err(GeohashError::InvalidPrecision(precision));
    }
    Ok(())
}

/// Validates that a latitude/longitude pair is finite and within `[-90, 90] x [-180, 180]`.
#[inline]
fn validate_lat_lon(lat: f64, lon: f64) -> Result<(), GeohashError> {
    if !lat.is_finite() || !lon.is_finite() {
        return Err(GeohashError::NonFinite);
    }
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return Err(GeohashError::OutOfRange);
    }
    Ok(())
}

/// Decodes a single ASCII base32 character case-insensitively.
#[inline]
fn decode_char(c: char) -> Result<u8, GeohashError> {
    if !c.is_ascii() {
        return Err(GeohashError::InvalidChar(c));
    }
    let val = DECODE_TABLE[c as usize];
    if val == u8::MAX {
        return Err(GeohashError::InvalidChar(c));
    }
    Ok(val)
}

/// Decodes a geohash string into integer grid indices `(ix, iy, precision)`.
fn decode_indices(hash: &str) -> Result<(u64, u64, usize), GeohashError> {
    if hash.is_empty() {
        return Err(GeohashError::Empty);
    }
    let mut ix = 0u64;
    let mut iy = 0u64;
    let mut is_even = true;
    let mut precision = 0usize;

    for c in hash.chars() {
        if precision == MAX_PRECISION {
            return Err(GeohashError::InvalidPrecision(hash.chars().count()));
        }
        let val = decode_char(c)?;
        for shift in (0..5).rev() {
            let bit = u64::from((val >> shift) & 1);
            if is_even {
                ix = (ix << 1) | bit;
            } else {
                iy = (iy << 1) | bit;
            }
            is_even = !is_even;
        }
        precision += 1;
    }

    Ok((ix, iy, precision))
}

/// Computes `(ix, iy)` integer grid indices for a validated `(lat, lon)` via bisection.
fn coord_to_indices(lat: f64, lon: f64, precision: usize) -> (u64, u64) {
    let mut lon_min = -180.0_f64;
    let mut lon_max = 180.0_f64;
    let mut lat_min = -90.0_f64;
    let mut lat_max = 90.0_f64;
    let mut ix = 0u64;
    let mut iy = 0u64;
    let mut is_even = true;

    for _ in 0..(precision * 5) {
        if is_even {
            let mid = 0.5 * (lon_min + lon_max);
            ix <<= 1;
            if lon >= mid {
                ix |= 1;
                lon_min = mid;
            } else {
                lon_max = mid;
            }
        } else {
            let mid = 0.5 * (lat_min + lat_max);
            iy <<= 1;
            if lat >= mid {
                iy |= 1;
                lat_min = mid;
            } else {
                lat_max = mid;
            }
        }
        is_even = !is_even;
    }

    (ix, iy)
}

/// Encodes integer grid indices `(ix, iy)` at `precision` into a lowercase base32 geohash.
fn encode_indices(ix: u64, iy: u64, precision: usize) -> String {
    let lnb = lon_bits(precision);
    let ltb = lat_bits(precision);
    let mut out = String::with_capacity(precision);
    let mut ch = 0u8;
    let mut bits_in_ch = 0u8;

    for k in 0..(precision * 5) {
        let bit = if k % 2 == 0 {
            let shift = lnb - 1 - (k / 2) as u32;
            (ix >> shift) & 1
        } else {
            let shift = ltb - 1 - (k / 2) as u32;
            (iy >> shift) & 1
        };
        ch = (ch << 1) | (bit as u8);
        bits_in_ch += 1;
        if bits_in_ch == 5 {
            out.push(BASE32[ch as usize] as char);
            ch = 0;
            bits_in_ch = 0;
        }
    }

    out
}

/// Exact `(min_lat, min_lon, max_lat, max_lon)` bounds for integer cell `(ix, iy)`.
fn bounds_from_indices(ix: u64, iy: u64, precision: usize) -> (f64, f64, f64, f64) {
    let lon_n = (1u64 << lon_bits(precision)) as f64;
    let lat_n = (1u64 << lat_bits(precision)) as f64;

    let min_lat = (iy as f64 * 180.0 - 90.0 * lat_n) / lat_n;
    let max_lat = ((iy + 1) as f64 * 180.0 - 90.0 * lat_n) / lat_n;
    let min_lon = (ix as f64 * 360.0 - 180.0 * lon_n) / lon_n;
    let max_lon = ((ix + 1) as f64 * 360.0 - 180.0 * lon_n) / lon_n;

    (min_lat, min_lon, max_lat, max_lon)
}

/// Applies a grid step `(dx, dy)` to `(ix, iy)`, wrapping longitude across the antimeridian
/// and returning [`GeohashError::PolarEdge`] when stepping past either pole.
fn step_indices(ix: u64, iy: u64, precision: usize, dir: Dir) -> Result<(u64, u64), GeohashError> {
    let (dx, dy) = dir.offset();
    let lat_count = (1u64 << lat_bits(precision)) as i64;
    let lon_count = (1u64 << lon_bits(precision)) as i64;

    let new_iy = iy as i64 + dy;
    if new_iy < 0 || new_iy >= lat_count {
        return Err(GeohashError::PolarEdge);
    }
    let new_ix = (ix as i64 + dx).rem_euclid(lon_count) as u64;
    Ok((new_ix, new_iy as u64))
}

/// Encodes a WGS84 `(lat, lon)` coordinate into a lowercase geohash string of length `precision`.
///
/// Valid precision is `1..=12`, latitude is in `[-90, 90]`, and longitude is in `[-180, 180]`.
pub fn encode(lat: f64, lon: f64, precision: usize) -> Result<String, GeohashError> {
    validate_precision(precision)?;
    validate_lat_lon(lat, lon)?;
    let (ix, iy) = coord_to_indices(lat, lon, precision);
    Ok(encode_indices(ix, iy, precision))
}

/// Decodes a geohash string (case-insensitive) into its center coordinate and half-extents.
pub fn decode(hash: &str) -> Result<GeoCell, GeohashError> {
    let (ix, iy, precision) = decode_indices(hash)?;
    let (min_lat, min_lon, max_lat, max_lon) = bounds_from_indices(ix, iy, precision);
    let lat_err = 90.0 / (1u64 << lat_bits(precision)) as f64;
    let lon_err = 180.0 / (1u64 << lon_bits(precision)) as f64;

    Ok(GeoCell {
        lat: 0.5 * (min_lat + max_lat),
        lon: 0.5 * (min_lon + max_lon),
        lat_err,
        lon_err,
    })
}

/// Returns `(min_lat, min_lon, max_lat, max_lon)` bounds of the decoded geohash cell.
pub fn bounds(hash: &str) -> Result<(f64, f64, f64, f64), GeohashError> {
    let (ix, iy, precision) = decode_indices(hash)?;
    Ok(bounds_from_indices(ix, iy, precision))
}

/// Returns the adjacent geohash cell in direction `dir` at the same precision.
///
/// Longitude wraps across the antimeridian (`±180°`). Stepping beyond the north or south
/// pole returns [`GeohashError::PolarEdge`].
pub fn neighbor(hash: &str, dir: Dir) -> Result<String, GeohashError> {
    let (ix, iy, precision) = decode_indices(hash)?;
    let (new_ix, new_iy) = step_indices(ix, iy, precision, dir)?;
    Ok(encode_indices(new_ix, new_iy, precision))
}

/// Returns all 8 adjacent geohash cells in fixed order `[N, NE, E, SE, S, SW, W, NW]`.
///
/// Longitude wraps across the antimeridian (`±180°`). Cells on the north or south polar
/// row return [`GeohashError::PolarEdge`].
pub fn neighbors(hash: &str) -> Result<[String; 8], GeohashError> {
    let (ix, iy, precision) = decode_indices(hash)?;
    let mut out = [const { String::new() }; 8];
    for (slot, dir) in out.iter_mut().zip(Dir::ALL) {
        let (new_ix, new_iy) = step_indices(ix, iy, precision, dir)?;
        *slot = encode_indices(new_ix, new_iy, precision);
    }
    Ok(out)
}

/// Returns the sorted, deduplicated geohash cells covering the bounding box
/// `[min_lat, max_lat] x [min_lon, max_lon]` at `precision`.
///
/// Uses the half-open cell partition consistent with [`encode`] (with the `+90°` and `+180°`
/// outer edges closed into the final row/column), so every point inside the closed box
/// encodes to a cell contained in the returned list.
///
/// Fails with [`GeohashError::TooManyCells`] if more than [`MAX_COVERING_CELLS`] (10,000)
/// cells are required.
pub fn covering(
    min_lat: f64,
    min_lon: f64,
    max_lat: f64,
    max_lon: f64,
    precision: usize,
) -> Result<Vec<String>, GeohashError> {
    validate_precision(precision)?;
    validate_lat_lon(min_lat, min_lon)?;
    validate_lat_lon(max_lat, max_lon)?;
    if min_lat > max_lat || min_lon > max_lon {
        return Err(GeohashError::OutOfRange);
    }

    let (ix_min, iy_min) = coord_to_indices(min_lat, min_lon, precision);
    let (ix_max, iy_max) = coord_to_indices(max_lat, max_lon, precision);

    let nx = (ix_max - ix_min) + 1;
    let ny = (iy_max - iy_min) + 1;
    let total = nx
        .checked_mul(ny)
        .filter(|&n| n <= MAX_COVERING_CELLS as u64)
        .ok_or(GeohashError::TooManyCells)?;

    let mut cells = Vec::with_capacity(total as usize);
    for iy in iy_min..=iy_max {
        for ix in ix_min..=ix_max {
            cells.push(encode_indices(ix, iy, precision));
        }
    }

    cells.sort_unstable();
    cells.dedup();
    Ok(cells)
}
