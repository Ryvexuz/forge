//! UTM zone, latitude band, and central meridian lookup.
//!
//! Pure `std`, deterministic implementation covering the standard UTM latitude
//! range `[-80.0, 84.0]` degrees and longitude range `[-180.0, 180.0]` degrees
//! (Universal Polar Stereographic regions outside `[-80, 84]` are rejected).
//!
//! Includes the standard special-case zone overrides:
//! - Norway: latitude `[56, 64)` and longitude `[3, 12)` maps to zone `32V`.
//! - Svalbard: latitude `[72, 84]` maps longitude `[0, 9)` to `31X`,
//!   `[9, 21)` to `33X`, `[21, 33)` to `35X`, and `[33, 42)` to `37X`.

use std::fmt;

/// Minimum supported UTM latitude in degrees (south edge of band `C`).
const MIN_LAT_DEG: f64 = -80.0;
/// Maximum supported UTM latitude in degrees (north edge of band `X`).
const MAX_LAT_DEG: f64 = 84.0;
/// South edge of the northernmost 12-degree band `X`.
const BAND_X_MIN_LAT_DEG: f64 = 72.0;
/// Minimum supported longitude in degrees.
const MIN_LON_DEG: f64 = -180.0;
/// Maximum supported longitude in degrees.
const MAX_LON_DEG: f64 = 180.0;

/// Ordered UTM latitude band letters from `[-80, -72)` (`C`) through `[72, 84]` (`X`).
/// Excludes `I` and `O`.
const LATITUDE_BANDS: [char; 20] = [
    'C', 'D', 'E', 'F', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W',
    'X',
];

/// A UTM grid zone designator consisting of a longitudinal zone number (`1..=60`),
/// a latitude band letter (`C..=X`, excluding `I` and `O`), and a hemisphere flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UtmZone {
    /// Longitudinal UTM zone number in `1..=60`.
    pub number: u8,
    /// Latitude band letter in `C..=X` (excluding `I` and `O`).
    pub band: char,
    /// `true` for the northern hemisphere (`band >= 'N'`), `false` for the southern hemisphere.
    pub north: bool,
}

impl fmt::Display for UtmZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.number, self.band)
    }
}

/// Errors returned by UTM zone lookup, bounds, and parsing functions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UtmZoneError {
    /// An input coordinate was `NaN` or infinite.
    NonFinite,
    /// Latitude was outside the supported UTM range `[-80.0, 84.0]`.
    LatitudeOutOfRange(f64),
    /// Longitude was outside `[-180.0, 180.0]`.
    LongitudeOutOfRange(f64),
    /// Zone number was outside `1..=60` (or missing/malformed during parsing).
    InvalidZoneNumber(u8),
    /// Latitude band letter was not a valid UTM band (`C..=X`, excluding `I` and `O`).
    InvalidBand(char),
}

impl fmt::Display for UtmZoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "coordinate must be finite"),
            Self::LatitudeOutOfRange(lat) => {
                write!(f, "latitude {lat} is outside UTM range [-80, 84]")
            }
            Self::LongitudeOutOfRange(lon) => {
                write!(f, "longitude {lon} is outside [-180, 180]")
            }
            Self::InvalidZoneNumber(zone) => {
                write!(f, "invalid UTM zone number {zone} (expected 1..=60)")
            }
            Self::InvalidBand(band) => {
                write!(f, "invalid UTM latitude band '{band}'")
            }
        }
    }
}

impl std::error::Error for UtmZoneError {}

/// Returns whether `band` is a valid uppercase UTM latitude band letter.
#[inline]
const fn is_valid_band(band: char) -> bool {
    matches!(band, 'C'..='H' | 'J'..='N' | 'P'..='X')
}

/// Returns the UTM latitude band letter (`'C'..='X'`, excluding `'I'` and `'O'`)
/// for `lat_deg` in `[-80.0, 84.0]`.
///
/// Bands `C` through `W` span 8 degrees each as half-open intervals `[lo, hi)`.
/// Band `X` spans the 12-degree closed interval `[72.0, 84.0]`.
pub fn band_for_latitude(lat_deg: f64) -> Result<char, UtmZoneError> {
    if !lat_deg.is_finite() {
        return Err(UtmZoneError::NonFinite);
    }
    if !(MIN_LAT_DEG..=MAX_LAT_DEG).contains(&lat_deg) {
        return Err(UtmZoneError::LatitudeOutOfRange(lat_deg));
    }
    if lat_deg >= BAND_X_MIN_LAT_DEG {
        return Ok('X');
    }
    let mut idx = ((lat_deg - MIN_LAT_DEG) / 8.0).floor() as usize;
    // Guard against f64 rounding up across an 8-degree boundary near `lat_deg + 80.0`.
    if idx >= LATITUDE_BANDS.len() - 1 {
        idx = LATITUDE_BANDS.len() - 2;
    }
    if idx > 0 && lat_deg < MIN_LAT_DEG + (idx as f64) * 8.0 {
        idx -= 1;
    }
    Ok(LATITUDE_BANDS[idx])
}

/// Returns the UTM zone designator for geographic coordinates `(lat_deg, lon_deg)`.
///
/// Latitude must be in `[-80.0, 84.0]` and longitude in `[-180.0, 180.0]`, with
/// `lon_deg == 180.0` mapped to zone `60`. Applies the Norway (`32V`) and
/// Svalbard (`31X`, `33X`, `35X`, `37X`) exceptions.
pub fn zone_for(lat_deg: f64, lon_deg: f64) -> Result<UtmZone, UtmZoneError> {
    if !lat_deg.is_finite() || !lon_deg.is_finite() {
        return Err(UtmZoneError::NonFinite);
    }
    let band = band_for_latitude(lat_deg)?;
    if !(MIN_LON_DEG..=MAX_LON_DEG).contains(&lon_deg) {
        return Err(UtmZoneError::LongitudeOutOfRange(lon_deg));
    }

    let mut number = if lon_deg == MAX_LON_DEG {
        60
    } else {
        (((lon_deg - MIN_LON_DEG) / 6.0).floor() as i32 + 1).clamp(1, 60) as u8
    };

    // Norway exception: lat [56, 64) and lon [3, 12) -> 32V.
    if band == 'V' && (3.0..12.0).contains(&lon_deg) {
        number = 32;
    } else if band == 'X' {
        // Svalbard exceptions: lat [72, 84] overrides zones within lon [0, 42).
        if (0.0..9.0).contains(&lon_deg) {
            number = 31;
        } else if (9.0..21.0).contains(&lon_deg) {
            number = 33;
        } else if (21.0..33.0).contains(&lon_deg) {
            number = 35;
        } else if (33.0..42.0).contains(&lon_deg) {
            number = 37;
        }
    }

    Ok(UtmZone {
        number,
        band,
        north: band >= 'N',
    })
}

/// Returns the central meridian longitude in degrees for UTM `zone_number` (`1..=60`).
///
/// Computed as `-183.0 + 6.0 * zone_number`.
pub fn central_meridian(zone_number: u8) -> Result<f64, UtmZoneError> {
    if !(1..=60).contains(&zone_number) {
        return Err(UtmZoneError::InvalidZoneNumber(zone_number));
    }
    Ok(-183.0 + 6.0 * f64::from(zone_number))
}

/// Returns the nominal `(west_deg, east_deg)` longitude bounds for UTM `zone_number` (`1..=60`).
pub fn zone_bounds(zone_number: u8) -> Result<(f64, f64), UtmZoneError> {
    let center = central_meridian(zone_number)?;
    Ok((center - 3.0, center + 3.0))
}

/// Parses a UTM zone designator string such as `"33U"` or `"33u"`.
///
/// Accepts zone numbers `'1'..'60'` (1 or 2 ASCII digits) followed immediately by
/// a valid latitude band letter (`C..=X`, excluding `I` and `O`), case-insensitively.
pub fn parse_zone(s: &str) -> Result<UtmZone, UtmZoneError> {
    let mut chars = s.chars();
    let Some(raw_band) = chars.next_back() else {
        return Err(UtmZoneError::InvalidZoneNumber(0));
    };
    let zone_str = chars.as_str();
    let band = raw_band.to_ascii_uppercase();
    if !is_valid_band(band) {
        return Err(UtmZoneError::InvalidBand(raw_band));
    }
    if zone_str.is_empty() || zone_str.len() > 2 || !zone_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UtmZoneError::InvalidZoneNumber(0));
    }
    let number = zone_str
        .parse::<u8>()
        .map_err(|_| UtmZoneError::InvalidZoneNumber(u8::MAX))?;
    if !(1..=60).contains(&number) {
        return Err(UtmZoneError::InvalidZoneNumber(number));
    }
    Ok(UtmZone {
        number,
        band,
        north: band >= 'N',
    })
}
