//! Google Encoded Polyline Algorithm Format encoder and decoder with strict validation.
//!
//! Supports configurable decimal precision `1..=7` (including standard [`Precision::E5`]
//! and high-precision [`Precision::E6`]), deterministic half-away-from-zero rounding,
//! delta encoding, zigzag sign encoding, and 5-bit ASCII chunk serialization (`'?'..='~'`).
//!
//! All public APIs fail closed: non-finite values, out-of-range WGS84 coordinates,
//! invalid characters, truncated continuation sequences, values exceeding 7 chunks,
//! and odd coordinate counts are rejected with typed [`PolylineError`] values.

use std::fmt;

/// Minimum ASCII byte of the encoded polyline alphabet (`'?'`, 63).
const MIN_CHAR: u8 = b'?';
/// Maximum ASCII byte of the encoded polyline alphabet (`'~'`, 126).
const MAX_CHAR: u8 = b'~';
/// Continuation bit indicating that more 5-bit chunks follow for the current value.
const CONTINUATION_BIT: u8 = 0x20;
/// Mask for the 5 payload bits of each encoded chunk.
const CHUNK_MASK: u64 = 0x1f;
/// Maximum number of 5-bit chunks allowed per decoded value (up to 35 bits).
///
/// This accommodates all `i32` values (32-bit zigzag) as well as full antimeridian
/// deltas (`±360°`) at [`Precision::MAX`] (`10^7`, 33-bit zigzag).
const MAX_CHUNKS_PER_VALUE: usize = 7;

/// Validated decimal precision (`1..=7`) for encoded polyline coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Precision(u8);

impl Precision {
    /// Minimum supported decimal precision (`1`, scale `10`).
    pub const MIN: u8 = 1;
    /// Maximum supported decimal precision (`7`, scale `10^7`).
    pub const MAX: u8 = 7;
    /// Standard Google encoded polyline precision (`5` decimal places, scale `10^5`).
    pub const E5: Self = Self(5);
    /// High-precision encoded polyline (`6` decimal places, scale `10^6`).
    pub const E6: Self = Self(6);

    /// Creates a validated precision in `1..=7`.
    pub const fn new(digits: u8) -> Result<Self, PolylineError> {
        if digits >= Self::MIN && digits <= Self::MAX {
            Ok(Self(digits))
        } else {
            Err(PolylineError::BadPrecision)
        }
    }

    /// Returns the number of decimal digits (`1..=7`).
    #[inline]
    pub const fn digits(self) -> u8 {
        self.0
    }

    /// Returns the exact integer scale factor `10^p`.
    #[inline]
    pub const fn scale_i64(self) -> i64 {
        10_i64.pow(self.0 as u32)
    }

    /// Returns the floating-point scale factor `10^p`.
    #[inline]
    pub const fn scale(self) -> f64 {
        self.scale_i64() as f64
    }
}

impl TryFrom<u8> for Precision {
    type Error = PolylineError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// WGS84 geographic coordinate in `(lat, lon)` order, matching the polyline wire format.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLon {
    /// Latitude in degrees, valid range `[-90.0, 90.0]`.
    pub lat: f64,
    /// Longitude in degrees, valid range `[-180.0, 180.0]`.
    pub lon: f64,
}

impl LatLon {
    /// Creates a new [`LatLon`] coordinate pair.
    #[inline]
    pub const fn new(lat: f64, lon: f64) -> Self {
        Self { lat, lon }
    }
}

/// Errors returned by polyline encoding, decoding, and precision validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolylineError {
    /// Point at the given index contained a `NaN` or infinite coordinate.
    NonFinite(usize),
    /// Point at the given index had a latitude outside `[-90.0, 90.0]`.
    LatOutOfRange(usize),
    /// Point at the given index had a longitude outside `[-180.0, 180.0]`.
    LonOutOfRange(usize),
    /// Requested precision was outside `1..=7`.
    BadPrecision,
    /// Input contained a byte outside `'?'..='~'` at the given byte offset.
    InvalidChar(usize),
    /// Input ended while expecting another continuation chunk.
    Truncated,
    /// A value required more than 7 chunks or accumulated coordinate arithmetic overflowed.
    Overflow,
    /// Decoded stream contained an odd number of coordinate values.
    OddCoordinateCount,
}

impl fmt::Display for PolylineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(idx) => write!(f, "non-finite coordinate at point index {idx}"),
            Self::LatOutOfRange(idx) => {
                write!(f, "latitude out of [-90, 90] range at point index {idx}")
            }
            Self::LonOutOfRange(idx) => {
                write!(f, "longitude out of [-180, 180] range at point index {idx}")
            }
            Self::BadPrecision => write!(
                f,
                "invalid polyline precision (expected {}..={})",
                Precision::MIN,
                Precision::MAX
            ),
            Self::InvalidChar(idx) => {
                write!(
                    f,
                    "invalid polyline character outside '?'..='~' at byte index {idx}"
                )
            }
            Self::Truncated => write!(
                f,
                "truncated polyline sequence: trailing continuation chunk"
            ),
            Self::Overflow => write!(
                f,
                "polyline value overflow: exceeded {MAX_CHUNKS_PER_VALUE} chunks or integer bounds"
            ),
            Self::OddCoordinateCount => {
                write!(f, "polyline decoded an odd number of coordinate values")
            }
        }
    }
}

impl std::error::Error for PolylineError {}

/// Encodes a single signed integer using zigzag encoding and 5-bit ASCII chunks (`'?'..='~'`).
pub fn encode_value(value: i64, out: &mut String) {
    let mut zigzag = ((value as u64) << 1) ^ ((value >> 63) as u64);
    while zigzag >= u64::from(CONTINUATION_BIT) {
        let byte = (CONTINUATION_BIT | ((zigzag & CHUNK_MASK) as u8)) + MIN_CHAR;
        out.push(char::from(byte));
        zigzag >>= 5;
    }
    let byte = (zigzag as u8) + MIN_CHAR;
    out.push(char::from(byte));
}

/// Decodes a sequence of zigzag-encoded 5-bit chunk integers from a polyline string.
///
/// Fails closed on any byte outside `'?'..='~'`, trailing continuation chunks,
/// or values requiring more than 7 chunks.
pub fn decode_values(s: &str) -> Result<Vec<i64>, PolylineError> {
    let bytes = s.as_bytes();
    let mut values = Vec::new();
    let mut idx = 0;

    while idx < bytes.len() {
        let mut acc: u64 = 0;
        let mut shift: u32 = 0;
        let mut chunks: usize = 0;

        loop {
            if idx >= bytes.len() {
                return Err(PolylineError::Truncated);
            }
            let b = bytes[idx];
            if !(MIN_CHAR..=MAX_CHAR).contains(&b) {
                return Err(PolylineError::InvalidChar(idx));
            }
            idx += 1;
            chunks += 1;
            if chunks > MAX_CHUNKS_PER_VALUE {
                return Err(PolylineError::Overflow);
            }

            let chunk = b - MIN_CHAR;
            acc |= (u64::from(chunk) & CHUNK_MASK) << shift;
            shift += 5;

            if (chunk & CONTINUATION_BIT) == 0 {
                break;
            }
        }

        let decoded = ((acc >> 1) as i64) ^ -((acc & 1) as i64);
        values.push(decoded);
    }

    Ok(values)
}

/// Encodes a slice of [`LatLon`] points into an encoded polyline string at precision `p`.
///
/// Each coordinate is validated to be finite and within WGS84 bounds (`[-90, 90]` for
/// latitude, `[-180, 180]` for longitude), scaled by `10^p`, rounded half away from zero,
/// delta-encoded against the previous point, and serialized with [`encode_value`].
pub fn encode(points: &[LatLon], p: Precision) -> Result<String, PolylineError> {
    let scale = p.scale();
    let mut out = String::with_capacity(points.len().saturating_mul(6));
    let mut prev_lat: i64 = 0;
    let mut prev_lon: i64 = 0;

    for (idx, pt) in points.iter().enumerate() {
        if !pt.lat.is_finite() || !pt.lon.is_finite() {
            return Err(PolylineError::NonFinite(idx));
        }
        if !(-90.0..=90.0).contains(&pt.lat) {
            return Err(PolylineError::LatOutOfRange(idx));
        }
        if !(-180.0..=180.0).contains(&pt.lon) {
            return Err(PolylineError::LonOutOfRange(idx));
        }

        let lat_i = (pt.lat * scale).round() as i64;
        let lon_i = (pt.lon * scale).round() as i64;

        encode_value(lat_i - prev_lat, &mut out);
        encode_value(lon_i - prev_lon, &mut out);

        prev_lat = lat_i;
        prev_lon = lon_i;
    }

    Ok(out)
}

/// Decodes an encoded polyline string into a vector of [`LatLon`] points at precision `p`.
///
/// Fails closed on invalid characters, truncation, chunk or integer overflow, odd value
/// counts, and accumulated coordinates outside valid WGS84 latitude/longitude bounds.
pub fn decode(s: &str, p: Precision) -> Result<Vec<LatLon>, PolylineError> {
    let values = decode_values(s)?;
    let (pairs, remainder) = values.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(PolylineError::OddCoordinateCount);
    }

    let scale_i64 = p.scale_i64();
    let scale = scale_i64 as f64;
    let max_lat = 90_i64 * scale_i64;
    let max_lon = 180_i64 * scale_i64;

    let mut points = Vec::with_capacity(pairs.len());
    let mut acc_lat: i64 = 0;
    let mut acc_lon: i64 = 0;

    for (point_idx, &[d_lat, d_lon]) in pairs.iter().enumerate() {
        acc_lat = acc_lat.checked_add(d_lat).ok_or(PolylineError::Overflow)?;
        acc_lon = acc_lon.checked_add(d_lon).ok_or(PolylineError::Overflow)?;

        if !(-max_lat..=max_lat).contains(&acc_lat) {
            return Err(PolylineError::LatOutOfRange(point_idx));
        }
        if !(-max_lon..=max_lon).contains(&acc_lon) {
            return Err(PolylineError::LonOutOfRange(point_idx));
        }

        points.push(LatLon {
            lat: acc_lat as f64 / scale,
            lon: acc_lon as f64 / scale,
        });
    }

    Ok(points)
}
