//! Spherical rhumb-line (loxodrome) navigation calculations.
//!
//! Provides deterministic, platform-independent constant-bearing (rhumb-line)
//! calculations on a sphere of configurable radius (defaulting to the IUGG mean
//! Earth radius [`EARTH_RADIUS_M`] = `6_371_008.8` m):
//!
//! - [`rhumb_distance`] — surface distance along a loxodrome
//! - [`rhumb_bearing`] — constant forward bearing in `[0, 360)` degrees
//! - [`rhumb_destination`] — destination reached from a start point, bearing, and distance
//! - [`rhumb_midpoint`] — loxodromic midpoint between two points
//!
//! Formulations follow the standard Mercator isometric-latitude equations:
//! `Δψ = ln(tan(π/4 + φ₂/2) / tan(π/4 + φ₁/2))`, taking `Δλ` the short way
//! across the antimeridian, and `q = Δφ / Δψ` with fallback to `cos φ` when
//! `|Δψ| < 1e-12` (east-west line). All public functions fail closed on invalid
//! inputs and never panic.

use std::f64::consts::FRAC_PI_4;
use std::fmt;

/// IUGG mean Earth radius in metres.
pub const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// Threshold for `|Δψ|` below which a rhumb line is treated as east-west
/// and `q` falls back to `cos φ`.
const PSI_EPS: f64 = 1e-12;

/// Geographic coordinate in decimal degrees on a sphere.
///
/// Valid coordinates have finite `lat_deg` in `[-90.0, 90.0]` and finite
/// `lon_deg` in `[-180.0, 180.0]`. Because the fields are public, all functions
/// in this module validate their `LatLon` inputs on entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLon {
    /// Latitude in degrees, in `[-90.0, 90.0]`.
    pub lat_deg: f64,
    /// Longitude in degrees, in `[-180.0, 180.0]`.
    pub lon_deg: f64,
}

impl LatLon {
    /// Constructs a validated `LatLon` with `lat` in `[-90, 90]` and `lon` in `[-180, 180]`.
    pub fn new(lat: f64, lon: f64) -> Result<LatLon, RhumbError> {
        if !lat.is_finite() || !lon.is_finite() {
            return Err(RhumbError::NonFinite);
        }
        if !(-90.0..=90.0).contains(&lat) {
            return Err(RhumbError::LatOutOfRange);
        }
        if !(-180.0..=180.0).contains(&lon) {
            return Err(RhumbError::LonOutOfRange);
        }
        Ok(Self {
            lat_deg: canonical_zero(lat),
            lon_deg: canonical_zero(lon),
        })
    }
}

/// Errors returned by spherical rhumb-line operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RhumbError {
    /// An input coordinate, angle, distance, or radius was `NaN` or infinite.
    NonFinite,
    /// Latitude was outside `[-90.0, 90.0]` degrees.
    LatOutOfRange,
    /// Longitude was outside `[-180.0, 180.0]` degrees.
    LonOutOfRange,
    /// Sphere radius was zero or negative.
    NonPositiveRadius,
    /// Travel distance was negative.
    NegativeDistance,
    /// Operation involves a polar singularity (pole bearing/midpoint, or destination crossing past `±90°`).
    PolarSingularity,
}

impl fmt::Display for RhumbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "input value must be finite"),
            Self::LatOutOfRange => write!(f, "latitude must be in [-90, 90] degrees"),
            Self::LonOutOfRange => write!(f, "longitude must be in [-180, 180] degrees"),
            Self::NonPositiveRadius => write!(f, "sphere radius must be positive"),
            Self::NegativeDistance => write!(f, "distance must be non-negative"),
            Self::PolarSingularity => write!(f, "polar singularity"),
        }
    }
}

impl std::error::Error for RhumbError {}

/// Computes the spherical rhumb-line (loxodrome) distance in metres between `a` and `b`.
///
/// Uses the shortest longitudinal span across the antimeridian. For paths with
/// either endpoint at a pole, returns the meridian arc `radius_m * |φ₂ - φ₁|`.
pub fn rhumb_distance(a: LatLon, b: LatLon, radius_m: f64) -> Result<f64, RhumbError> {
    let a = validate_lat_lon(a)?;
    let b = validate_lat_lon(b)?;
    let radius_m = validate_radius(radius_m)?;

    let phi1 = a.lat_deg.to_radians();
    let phi2 = b.lat_deg.to_radians();
    let dphi = (phi2 - phi1).abs();

    if is_pole(a.lat_deg) || is_pole(b.lat_deg) {
        return Ok(canonical_zero(dphi * radius_m));
    }

    let dlon = short_delta_lon_rad(a.lon_deg, b.lon_deg).abs();
    let t1 = (FRAC_PI_4 + phi1 / 2.0).tan();
    let t2 = (FRAC_PI_4 + phi2 / 2.0).tan();
    // Sort tangent terms so `rhumb_distance(a, b) == rhumb_distance(b, a)` bit-for-bit.
    let (t_lo, t_hi) = if t1 <= t2 { (t1, t2) } else { (t2, t1) };
    let dpsi = (t_hi / t_lo).ln();

    let q = if dpsi.abs() < PSI_EPS {
        ((phi1 + phi2) / 2.0).cos()
    } else {
        dphi / dpsi
    };

    Ok(canonical_zero(dphi.hypot(q * dlon) * radius_m))
}

/// Computes the constant forward rhumb-line bearing in degrees `[0, 360)` from `a` to `b`.
///
/// Returns [`RhumbError::PolarSingularity`] if either point is at a pole (`±90°`).
/// Coincident points return `0.0`.
pub fn rhumb_bearing(a: LatLon, b: LatLon) -> Result<f64, RhumbError> {
    let a = validate_lat_lon(a)?;
    let b = validate_lat_lon(b)?;

    if is_pole(a.lat_deg) || is_pole(b.lat_deg) {
        return Err(RhumbError::PolarSingularity);
    }

    let phi1 = a.lat_deg.to_radians();
    let phi2 = b.lat_deg.to_radians();
    let dpsi = ((FRAC_PI_4 + phi2 / 2.0).tan() / (FRAC_PI_4 + phi1 / 2.0).tan()).ln();
    let dlon = short_delta_lon_rad(a.lon_deg, b.lon_deg);

    if dlon == 0.0 && dpsi == 0.0 {
        return Ok(0.0);
    }

    let bearing_deg = dlon.atan2(dpsi).to_degrees();
    Ok(normalize_bearing_deg(bearing_deg))
}

/// Computes the destination point reached from `start` travelling `distance_m`
/// along constant bearing `bearing_deg` on a sphere of radius `radius_m`.
///
/// Output longitude is normalized to `[-180.0, 180.0)`.
/// Returns [`RhumbError::PolarSingularity`] if travelling from a pole with positive
/// distance or if the path crosses past `±90°`.
pub fn rhumb_destination(
    start: LatLon,
    bearing_deg: f64,
    distance_m: f64,
    radius_m: f64,
) -> Result<LatLon, RhumbError> {
    let start = validate_lat_lon(start)?;
    if !bearing_deg.is_finite() || !distance_m.is_finite() {
        return Err(RhumbError::NonFinite);
    }
    if distance_m < 0.0 {
        return Err(RhumbError::NegativeDistance);
    }
    let radius_m = validate_radius(radius_m)?;

    if distance_m == 0.0 {
        return Ok(LatLon {
            lat_deg: canonical_zero(start.lat_deg),
            lon_deg: normalize_lon_deg(start.lon_deg),
        });
    }

    if is_pole(start.lat_deg) {
        return Err(RhumbError::PolarSingularity);
    }

    let delta = distance_m / radius_m;
    if !delta.is_finite() {
        return Err(RhumbError::NonFinite);
    }

    let phi1 = start.lat_deg.to_radians();
    let theta = bearing_deg.to_radians();
    let dphi = delta * theta.cos();
    let phi2 = phi1 + dphi;

    if !phi2.is_finite() {
        return Err(RhumbError::PolarSingularity);
    }
    let lat2_deg = canonical_zero(phi2.to_degrees());
    if !lat2_deg.is_finite() || lat2_deg.abs() > 90.0 {
        return Err(RhumbError::PolarSingularity);
    }

    if is_pole(lat2_deg) {
        if theta.sin().abs() < 1e-15 {
            return Ok(LatLon {
                lat_deg: lat2_deg,
                lon_deg: normalize_lon_deg(start.lon_deg),
            });
        }
        return Err(RhumbError::PolarSingularity);
    }

    let dpsi = ((FRAC_PI_4 + phi2 / 2.0).tan() / (FRAC_PI_4 + phi1 / 2.0).tan()).ln();
    let q = if dpsi.abs() < PSI_EPS {
        phi1.cos()
    } else {
        dphi / dpsi
    };

    let dlon = delta * theta.sin() / q;
    if !dlon.is_finite() {
        return Err(RhumbError::PolarSingularity);
    }
    let lon2_deg = normalize_lon_deg(start.lon_deg + dlon.to_degrees());

    Ok(LatLon {
        lat_deg: lat2_deg,
        lon_deg: lon2_deg,
    })
}

/// Computes the loxodromic midpoint between `a` and `b`.
///
/// Output longitude is normalized to `[-180.0, 180.0)`.
/// Returns [`RhumbError::PolarSingularity`] if either point is at a pole (`±90°`).
pub fn rhumb_midpoint(a: LatLon, b: LatLon) -> Result<LatLon, RhumbError> {
    let a = validate_lat_lon(a)?;
    let b = validate_lat_lon(b)?;

    if is_pole(a.lat_deg) || is_pole(b.lat_deg) {
        return Err(RhumbError::PolarSingularity);
    }

    let phi1 = a.lat_deg.to_radians();
    let phi2 = b.lat_deg.to_radians();
    let phi_m = (phi1 + phi2) / 2.0;

    let mut lon1_deg = a.lon_deg;
    let mut lon2_deg = b.lon_deg;
    if (lon2_deg - lon1_deg).abs() > 180.0 {
        if lon2_deg > lon1_deg {
            lon1_deg += 360.0;
        } else {
            lon2_deg += 360.0;
        }
    }

    let t1 = (FRAC_PI_4 + phi1 / 2.0).tan();
    let t2 = (FRAC_PI_4 + phi2 / 2.0).tan();
    let t_m = (FRAC_PI_4 + phi_m / 2.0).tan();
    let dpsi = (t2 / t1).ln();

    let lon_m_deg = if dpsi.abs() < PSI_EPS {
        (lon1_deg + lon2_deg) / 2.0
    } else {
        lon1_deg + (lon2_deg - lon1_deg) * ((t_m / t1).ln() / dpsi)
    };

    Ok(LatLon {
        lat_deg: canonical_zero(phi_m.to_degrees()),
        lon_deg: normalize_lon_deg(lon_m_deg),
    })
}

fn validate_lat_lon(p: LatLon) -> Result<LatLon, RhumbError> {
    LatLon::new(p.lat_deg, p.lon_deg)
}

fn validate_radius(radius_m: f64) -> Result<f64, RhumbError> {
    if !radius_m.is_finite() {
        return Err(RhumbError::NonFinite);
    }
    if radius_m <= 0.0 {
        return Err(RhumbError::NonPositiveRadius);
    }
    Ok(radius_m)
}

fn is_pole(lat_deg: f64) -> bool {
    lat_deg.abs() == 90.0
}

fn short_delta_lon_rad(lon1_deg: f64, lon2_deg: f64) -> f64 {
    let mut dlon_deg = lon2_deg - lon1_deg;
    if dlon_deg > 180.0 {
        dlon_deg -= 360.0;
    } else if dlon_deg < -180.0 {
        dlon_deg += 360.0;
    }
    dlon_deg.to_radians()
}

fn normalize_lon_deg(lon_deg: f64) -> f64 {
    let wrapped = (lon_deg + 180.0).rem_euclid(360.0) - 180.0;
    let clamped = if wrapped >= 180.0 { -180.0 } else { wrapped };
    canonical_zero(clamped)
}

fn normalize_bearing_deg(deg: f64) -> f64 {
    let wrapped = deg.rem_euclid(360.0);
    let clamped = if wrapped >= 360.0 { 0.0 } else { wrapped };
    canonical_zero(clamped)
}

fn canonical_zero(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x }
}
