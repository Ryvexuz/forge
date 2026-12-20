//! Spherical great-circle navigation primitives.
//!
//! Provides deterministic, platform-independent spherical navigation calculations on a
//! sphere of configurable radius (defaulting to the IUGG mean Earth radius of
//! `6_371_008.8` m):
//!
//! - [`haversine_distance`] and [`central_angle_rad`]
//! - [`initial_bearing`] and [`final_bearing`] in `[0, 360)` degrees
//! - [`destination`] from start point, initial bearing, and signed arc distance
//! - [`intermediate`] (unit-vector spherical linear interpolation) and [`midpoint`]
//! - [`cross_track_distance`] (signed: positive right of path, negative left) and
//!   [`along_track_distance`] (signed: positive forward along path, negative behind start)
//! - [`densify`] for sampling a great-circle arc with a maximum segment length bound
//!
//! All formulations use `atan2`, clamped `asin`/`acos` arguments where applicable, and
//! 3D unit-vector representations for interpolation and track geometry, with explicit
//! pole and antimeridian handling and fail-closed validation on invalid or degenerate inputs.

use std::fmt;

/// IUGG mean Earth radius in metres (`(2a + b) / 3` for WGS84).
pub const MEAN_EARTH_RADIUS_M: f64 = 6_371_008.8;

/// Maximum number of segments produced by [`densify`] to guard against unbounded allocation.
pub const MAX_DENSIFY_SEGMENTS: usize = 1_000_000;

/// Angular threshold (radians, ~6.4 nm on Earth) below which two points are treated as coincident.
const COINCIDENT_EPS_RAD: f64 = 1e-12;

/// Chord threshold `‖v_a + v_b‖` (radians, ~6.4 nm on Earth) below which two points are antipodal.
const ANTIPODAL_EPS_RAD: f64 = 1e-12;

/// Threshold below which slerp falls back to normalized linear interpolation (nlerp).
/// For `ω < 1e-6`, nlerp differs from exact slerp by `O(ω³ / 24) < 1e-19` rad (< f64 ulp).
const NLERP_THRESHOLD_RAD: f64 = 1e-6;

/// Horizontal radius threshold `hypot(x, y)` below which a unit vector is snapped to a pole.
const POLE_SNAP_EPS: f64 = 1e-15;

/// Geographic coordinate in decimal degrees on a sphere.
///
/// Valid coordinates have finite `lat_deg` in `[-90.0, 90.0]` and finite `lon_deg`
/// normalized into `(-180.0, 180.0]`. Because the fields are public, all functions in
/// this module validate and normalize their `LatLon` inputs on entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLon {
    /// Latitude in degrees, in `[-90.0, 90.0]`.
    pub lat_deg: f64,
    /// Longitude in degrees, normalized to `(-180.0, 180.0]`.
    pub lon_deg: f64,
}

impl LatLon {
    /// Constructs a validated `LatLon`, normalizing `lon_deg` into `(-180.0, 180.0]`.
    pub fn new(lat_deg: f64, lon_deg: f64) -> Result<Self, GreatCircleError> {
        if !lat_deg.is_finite() || !lon_deg.is_finite() {
            return Err(GreatCircleError::NonFinite);
        }
        if !(-90.0..=90.0).contains(&lat_deg) {
            return Err(GreatCircleError::LatitudeOutOfRange);
        }
        let lat_deg = canonical_zero(lat_deg);
        let lon_deg = normalize_lon_deg(lon_deg)?;
        Ok(Self { lat_deg, lon_deg })
    }

    /// Validates this coordinate and returns a copy with `lon_deg` normalized into `(-180.0, 180.0]`.
    pub fn validate(self) -> Result<Self, GreatCircleError> {
        Self::new(self.lat_deg, self.lon_deg)
    }
}

/// Spherical Earth (or planetary) model parameterized by radius in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    /// Sphere radius in metres (must be finite and strictly positive).
    pub radius_m: f64,
}

impl Sphere {
    /// Mean Earth sphere with radius [`MEAN_EARTH_RADIUS_M`] (`6_371_008.8` m).
    pub const EARTH: Self = Self {
        radius_m: MEAN_EARTH_RADIUS_M,
    };

    /// Constructs a validated `Sphere` with strictly positive, finite `radius_m`.
    pub fn new(radius_m: f64) -> Result<Self, GreatCircleError> {
        if !radius_m.is_finite() {
            return Err(GreatCircleError::NonFinite);
        }
        if radius_m <= 0.0 {
            return Err(GreatCircleError::InvalidRadius);
        }
        Ok(Self { radius_m })
    }

    /// Validates that `radius_m` is finite and strictly positive.
    pub fn validate(self) -> Result<Self, GreatCircleError> {
        Self::new(self.radius_m)
    }

    /// Great-circle haversine distance in metres between `a` and `b` on this sphere.
    pub fn distance(self, a: LatLon, b: LatLon) -> Result<f64, GreatCircleError> {
        haversine_distance(a, b, self)
    }

    /// Destination point reached from `start` travelling `distance_m` along `bearing_deg`.
    pub fn destination(
        self,
        start: LatLon,
        bearing_deg: f64,
        distance_m: f64,
    ) -> Result<LatLon, GreatCircleError> {
        destination(start, bearing_deg, distance_m, self)
    }

    /// Signed cross-track distance in metres from `point` to the great circle `start -> end`.
    pub fn cross_track_distance(
        self,
        point: LatLon,
        start: LatLon,
        end: LatLon,
    ) -> Result<f64, GreatCircleError> {
        cross_track_distance(point, start, end, self)
    }

    /// Signed along-track distance in metres from `start` toward `end` to the closest point to `point`.
    pub fn along_track_distance(
        self,
        point: LatLon,
        start: LatLon,
        end: LatLon,
    ) -> Result<f64, GreatCircleError> {
        along_track_distance(point, start, end, self)
    }

    /// Samples the great-circle arc from `a` to `b` so consecutive points are at most `max_segment_m` apart.
    pub fn densify(
        self,
        a: LatLon,
        b: LatLon,
        max_segment_m: f64,
    ) -> Result<Vec<LatLon>, GreatCircleError> {
        densify(a, b, max_segment_m, self)
    }
}

impl Default for Sphere {
    fn default() -> Self {
        Self::EARTH
    }
}

/// Errors returned by great-circle navigation operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GreatCircleError {
    /// An input coordinate, angle, distance, radius, fraction, or segment length was `NaN` or infinite.
    NonFinite,
    /// Latitude was outside `[-90.0, 90.0]` degrees.
    LatitudeOutOfRange,
    /// Sphere radius was zero or negative.
    InvalidRadius,
    /// Densification maximum segment length was zero or negative.
    InvalidSegmentLength,
    /// Interpolation fraction was outside `[0.0, 1.0]`.
    FractionOutOfRange,
    /// Two points coincide, making direction or path normal undefined.
    CoincidentPoints,
    /// Two points are antipodal, making the connecting great-circle arc undefined.
    AntipodalPoints,
    /// Query point is orthogonal to the great-circle plane, making along-track projection undefined.
    UndefinedAlongTrack,
    /// Requested densification exceeds [`MAX_DENSIFY_SEGMENTS`].
    TooManySegments,
}

impl fmt::Display for GreatCircleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite => write!(f, "input value must be finite"),
            Self::LatitudeOutOfRange => write!(f, "latitude must be within [-90, 90] degrees"),
            Self::InvalidRadius => write!(f, "sphere radius must be strictly positive"),
            Self::InvalidSegmentLength => {
                write!(f, "maximum segment length must be strictly positive")
            }
            Self::FractionOutOfRange => {
                write!(f, "interpolation fraction must be within [0, 1]")
            }
            Self::CoincidentPoints => {
                write!(f, "points are coincident; direction is undefined")
            }
            Self::AntipodalPoints => {
                write!(f, "points are antipodal; great-circle path is undefined")
            }
            Self::UndefinedAlongTrack => {
                write!(
                    f,
                    "point is at a pole of the great circle; along-track distance is undefined"
                )
            }
            Self::TooManySegments => {
                write!(
                    f,
                    "densified path exceeds maximum of {MAX_DENSIFY_SEGMENTS} segments"
                )
            }
        }
    }
}

impl std::error::Error for GreatCircleError {}

/// Normalizes a finite longitude in degrees into `(-180.0, 180.0]`.
pub fn normalize_lon_deg(lon_deg: f64) -> Result<f64, GreatCircleError> {
    if !lon_deg.is_finite() {
        return Err(GreatCircleError::NonFinite);
    }
    if lon_deg > -180.0 && lon_deg <= 180.0 {
        return Ok(canonical_zero(lon_deg));
    }
    let rem = lon_deg.rem_euclid(360.0);
    let wrapped = if rem > 180.0 { rem - 360.0 } else { rem };
    Ok(canonical_zero(wrapped))
}

/// Normalizes a finite bearing in degrees into `[0.0, 360.0)`.
pub fn normalize_bearing_deg(bearing_deg: f64) -> Result<f64, GreatCircleError> {
    if !bearing_deg.is_finite() {
        return Err(GreatCircleError::NonFinite);
    }
    let mut b = bearing_deg.rem_euclid(360.0);
    if b >= 360.0 || b == 0.0 {
        b = 0.0;
    }
    Ok(b)
}

/// Canonicalizes `-0.0` to `+0.0`.
#[inline]
fn canonical_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Returns `(sin(deg), cos(deg))` with exact values at cardinal angles `0, ±90, ±180, 270, 360`.
fn sin_cos_deg(deg: f64) -> (f64, f64) {
    let reduced = if (-180.0..=360.0).contains(&deg) {
        deg
    } else {
        deg.rem_euclid(360.0)
    };
    if reduced == 0.0 || reduced == 360.0 {
        (0.0, 1.0)
    } else if reduced == 90.0 {
        (1.0, 0.0)
    } else if reduced == 180.0 || reduced == -180.0 {
        (0.0, -1.0)
    } else if reduced == 270.0 || reduced == -90.0 {
        (-1.0, 0.0)
    } else {
        reduced.to_radians().sin_cos()
    }
}

/// Minimal 3D vector helper on the unit sphere.
#[derive(Debug, Clone, Copy)]
struct Vec3 {
    x: f64,
    y: f64,
    z: f64,
}

impl Vec3 {
    #[inline]
    fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y + self.z * rhs.z
    }

    #[inline]
    fn cross(self, rhs: Self) -> Self {
        Self {
            x: self.y * rhs.z - self.z * rhs.y,
            y: self.z * rhs.x - self.x * rhs.z,
            z: self.x * rhs.y - self.y * rhs.x,
        }
    }

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
            z: self.z + rhs.z,
        }
    }

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
            z: self.z - rhs.z,
        }
    }

    #[inline]
    fn scale(self, s: f64) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
            z: self.z * s,
        }
    }

    #[inline]
    fn norm(self) -> f64 {
        self.x.hypot(self.y).hypot(self.z)
    }

    /// Converts a validated `LatLon` into a 3D unit vector with exact pole representation.
    fn from_lat_lon(p: LatLon) -> Self {
        let (sin_lat, cos_lat) = sin_cos_deg(p.lat_deg);
        if cos_lat == 0.0 {
            return Self {
                x: 0.0,
                y: 0.0,
                z: sin_lat,
            };
        }
        let (sin_lon, cos_lon) = sin_cos_deg(p.lon_deg);
        Self {
            x: cos_lat * cos_lon,
            y: cos_lat * sin_lon,
            z: sin_lat,
        }
    }

    /// Converts a non-zero 3D vector into a normalized `LatLon` using `atan2`.
    fn to_lat_lon(self) -> Result<LatLon, GreatCircleError> {
        let horiz = self.x.hypot(self.y);
        if horiz <= POLE_SNAP_EPS {
            let lat_deg = if self.z >= 0.0 { 90.0 } else { -90.0 };
            return Ok(LatLon {
                lat_deg,
                lon_deg: 0.0,
            });
        }
        let lat_deg = self.z.atan2(horiz).to_degrees().clamp(-90.0, 90.0);
        let lon_deg = normalize_lon_deg(self.y.atan2(self.x).to_degrees())?;
        Ok(LatLon {
            lat_deg: canonical_zero(lat_deg),
            lon_deg,
        })
    }
}

/// Computes the local orthonormal East-North-Up tangent frame `(u, east, north)` at `p`.
///
/// At the poles (`|lat_deg| == 90`), the frame uses `p.lon_deg` as the reference meridian
/// so that `initial_bearing` and `destination` remain exact inverses everywhere on the sphere.
fn local_enu(p: LatLon) -> (Vec3, Vec3, Vec3) {
    let (sin_lat, cos_lat) = sin_cos_deg(p.lat_deg);
    let (sin_lon, cos_lon) = sin_cos_deg(p.lon_deg);
    let up = if cos_lat == 0.0 {
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: sin_lat,
        }
    } else {
        Vec3 {
            x: cos_lat * cos_lon,
            y: cos_lat * sin_lon,
            z: sin_lat,
        }
    };
    let east = Vec3 {
        x: -sin_lon,
        y: cos_lon,
        z: 0.0,
    };
    let north = Vec3 {
        x: -sin_lat * cos_lon,
        y: -sin_lat * sin_lon,
        z: cos_lat,
    };
    (up, east, north)
}

/// Computes the shortest signed longitude difference `b.lon - a.lon` in `[-180, 180]`.
fn shortest_dlon_deg(a: LatLon, b: LatLon) -> f64 {
    let mut d = b.lon_deg - a.lon_deg;
    if d > 180.0 {
        d -= 360.0;
    } else if d < -180.0 {
        d += 360.0;
    }
    d
}

/// Computes central angle in `[0, PI]` using `atan2`-based haversine for small/medium arcs
/// and unit-vector chord `atan2` near antipodes to preserve full `f64` precision across `[0, PI]`.
fn central_angle_internal(a: LatLon, b: LatLon, va: Vec3, vb: Vec3) -> f64 {
    let (_, cos_lat_a) = sin_cos_deg(a.lat_deg);
    let (_, cos_lat_b) = sin_cos_deg(b.lat_deg);
    let dlat_rad = (b.lat_deg - a.lat_deg).to_radians();
    let dlon_rad = shortest_dlon_deg(a, b).to_radians();

    let sin_half_dlat = (0.5 * dlat_rad).sin();
    let sin_half_dlon = (0.5 * dlon_rad).sin();
    let h = (sin_half_dlat * sin_half_dlat + cos_lat_a * cos_lat_b * sin_half_dlon * sin_half_dlon)
        .clamp(0.0, 1.0);

    if h <= 0.5 {
        2.0 * h.sqrt().atan2((1.0 - h).sqrt())
    } else {
        // Near antipodes, 1 - h loses precision; ‖va - vb‖ = 2 sin(σ/2), ‖va + vb‖ = 2 cos(σ/2).
        2.0 * va.sub(vb).norm().atan2(va.add(vb).norm())
    }
}

/// Returns `true` if `va` and `vb` represent coincident points on the unit sphere.
#[inline]
fn is_coincident(va: Vec3, vb: Vec3) -> bool {
    va.sub(vb).norm() <= COINCIDENT_EPS_RAD
}

/// Returns `true` if `va` and `vb` represent antipodal points on the unit sphere.
#[inline]
fn is_antipodal(va: Vec3, vb: Vec3) -> bool {
    va.add(vb).norm() <= ANTIPODAL_EPS_RAD
}

/// Computes the unit normal `n = (va × vb) / ‖va × vb‖` of the directed great circle `a -> b`.
///
/// Fails closed if `a` and `b` are coincident or antipodal.
fn great_circle_normal(va: Vec3, vb: Vec3) -> Result<Vec3, GreatCircleError> {
    if is_coincident(va, vb) {
        return Err(GreatCircleError::CoincidentPoints);
    }
    if is_antipodal(va, vb) {
        return Err(GreatCircleError::AntipodalPoints);
    }
    let cross = va.cross(vb);
    let norm = cross.norm();
    if norm == 0.0 || !norm.is_finite() {
        return Err(GreatCircleError::CoincidentPoints);
    }
    Ok(cross.scale(1.0 / norm))
}

/// Computes the central angle in radians (`[0, PI]`) between `a` and `b`.
pub fn central_angle_rad(a: LatLon, b: LatLon) -> Result<f64, GreatCircleError> {
    let a = a.validate()?;
    let b = b.validate()?;
    let va = Vec3::from_lat_lon(a);
    let vb = Vec3::from_lat_lon(b);
    Ok(central_angle_internal(a, b, va, vb))
}

/// Computes the great-circle haversine distance in metres between `a` and `b` on `sphere`.
pub fn haversine_distance(a: LatLon, b: LatLon, sphere: Sphere) -> Result<f64, GreatCircleError> {
    let sphere = sphere.validate()?;
    let sigma = central_angle_rad(a, b)?;
    Ok(sigma * sphere.radius_m)
}

/// Computes the initial forward azimuth (bearing) in `[0.0, 360.0)` degrees from `a` to `b`.
///
/// Fails closed with [`GreatCircleError::CoincidentPoints`] if `a` and `b` coincide,
/// or [`GreatCircleError::AntipodalPoints`] if `a` and `b` are antipodal.
///
/// When `a` is a pole (`|lat_deg| == 90`), the bearing is measured in the local tangent
/// frame aligned with `a.lon_deg` so that `initial_bearing` and [`destination`] are
/// exact inverses everywhere on the sphere.
pub fn initial_bearing(a: LatLon, b: LatLon) -> Result<f64, GreatCircleError> {
    let a = a.validate()?;
    let b = b.validate()?;
    let (va, east_a, north_a) = local_enu(a);
    let vb = Vec3::from_lat_lon(b);

    if is_coincident(va, vb) {
        return Err(GreatCircleError::CoincidentPoints);
    }
    if is_antipodal(va, vb) {
        return Err(GreatCircleError::AntipodalPoints);
    }

    let e_comp = canonical_zero(vb.dot(east_a));
    let n_comp = canonical_zero(vb.dot(north_a));
    let bearing_deg = e_comp.atan2(n_comp).to_degrees();
    normalize_bearing_deg(bearing_deg)
}

/// Computes the final azimuth (bearing) in `[0.0, 360.0)` degrees upon arriving at `b` from `a`.
///
/// Defined as `(initial_bearing(b, a) + 180.0) mod 360.0`. Fails closed on coincident
/// or antipodal endpoints.
pub fn final_bearing(a: LatLon, b: LatLon) -> Result<f64, GreatCircleError> {
    let reverse = initial_bearing(b, a)?;
    normalize_bearing_deg(reverse + 180.0)
}

/// Computes the destination point reached from `start` after travelling `distance_m`
/// along `bearing_deg` on `sphere`.
///
/// Uses the local East-North-Up unit-vector formulation, avoiding polar singularities
/// and normalizing longitude into `(-180.0, 180.0]`. Negative `distance_m` travels
/// backward along `(bearing_deg + 180.0) mod 360.0`.
pub fn destination(
    start: LatLon,
    bearing_deg: f64,
    distance_m: f64,
    sphere: Sphere,
) -> Result<LatLon, GreatCircleError> {
    let start = start.validate()?;
    let sphere = sphere.validate()?;
    if !bearing_deg.is_finite() || !distance_m.is_finite() {
        return Err(GreatCircleError::NonFinite);
    }
    if distance_m == 0.0 {
        return Ok(start);
    }

    let (up, east, north) = local_enu(start);
    let (sin_brg, cos_brg) = sin_cos_deg(bearing_deg);
    let dir = north.scale(cos_brg).add(east.scale(sin_brg));

    let delta = distance_m / sphere.radius_m;
    let (sin_delta, cos_delta) = delta.sin_cos();
    let dest_vec = up.scale(cos_delta).add(dir.scale(sin_delta));
    dest_vec.to_lat_lon()
}

/// Computes the intermediate point at fraction `fraction` in `[0.0, 1.0]` along the
/// great-circle arc from `a` to `b` using unit-vector spherical linear interpolation (slerp).
///
/// Returns `a` exactly at `fraction == 0.0` and `b` exactly at `fraction == 1.0` (after
/// validating both endpoints and rejecting antipodal inputs). Coincident inputs return `a`.
pub fn intermediate(a: LatLon, b: LatLon, fraction: f64) -> Result<LatLon, GreatCircleError> {
    let a = a.validate()?;
    let b = b.validate()?;
    if !fraction.is_finite() {
        return Err(GreatCircleError::NonFinite);
    }
    if !(0.0..=1.0).contains(&fraction) {
        return Err(GreatCircleError::FractionOutOfRange);
    }

    let va = Vec3::from_lat_lon(a);
    let vb = Vec3::from_lat_lon(b);
    if is_antipodal(va, vb) {
        return Err(GreatCircleError::AntipodalPoints);
    }
    if fraction == 0.0 {
        return Ok(a);
    }
    if fraction == 1.0 {
        return Ok(b);
    }
    if is_coincident(va, vb) {
        return Ok(a);
    }

    let omega = central_angle_internal(a, b, va, vb);
    let interp = if omega < NLERP_THRESHOLD_RAD {
        va.scale(1.0 - fraction).add(vb.scale(fraction))
    } else {
        let sin_omega = omega.sin();
        let w_a = ((1.0 - fraction) * omega).sin() / sin_omega;
        let w_b = (fraction * omega).sin() / sin_omega;
        va.scale(w_a).add(vb.scale(w_b))
    };
    interp.to_lat_lon()
}

/// Computes the midpoint along the great-circle arc from `a` to `b`.
///
/// Uses the symmetric unit-vector bisector `va + vb`. Fails closed on antipodal inputs;
/// coincident inputs return `a`.
pub fn midpoint(a: LatLon, b: LatLon) -> Result<LatLon, GreatCircleError> {
    let a = a.validate()?;
    let b = b.validate()?;
    let va = Vec3::from_lat_lon(a);
    let vb = Vec3::from_lat_lon(b);

    if is_antipodal(va, vb) {
        return Err(GreatCircleError::AntipodalPoints);
    }
    if is_coincident(va, vb) {
        return Ok(a);
    }

    va.add(vb).to_lat_lon()
}

/// Computes the signed cross-track distance in metres from `point` to the directed
/// great circle passing through `start` and `end`.
///
/// Sign convention:
/// - Positive (`> 0`) when `point` lies to the **right** (starboard) of `start -> end`.
/// - Negative (`< 0`) when `point` lies to the **left** (port) of `start -> end`.
/// - Zero (`0.0`) when `point` lies on the great circle through `start` and `end`.
///
/// Fails closed if `start` and `end` are coincident or antipodal.
pub fn cross_track_distance(
    point: LatLon,
    start: LatLon,
    end: LatLon,
    sphere: Sphere,
) -> Result<f64, GreatCircleError> {
    let point = point.validate()?;
    let start = start.validate()?;
    let end = end.validate()?;
    let sphere = sphere.validate()?;

    let va = Vec3::from_lat_lon(start);
    let vb = Vec3::from_lat_lon(end);
    let vp = Vec3::from_lat_lon(point);

    // `normal` points to the left of `start -> end` by the right-hand rule.
    let normal = great_circle_normal(va, vb)?;
    let sin_xt = canonical_zero(-vp.dot(normal));
    let cos_xt = vp.cross(normal).norm();
    let delta_xt = sin_xt.atan2(cos_xt);
    Ok(canonical_zero(delta_xt * sphere.radius_m))
}

/// Computes the signed along-track distance in metres from `start` along the directed
/// great circle `start -> end` to the closest point on that great circle to `point`.
///
/// Range is `(-PI * R, +PI * R]`:
/// - `0.0` when the closest point is `start`.
/// - Positive when ahead of `start` in the direction of `end`.
/// - Negative when behind `start` relative to `start -> end`.
///
/// Fails closed if `start` and `end` are coincident or antipodal, or if `point` is at a
/// pole of the great circle (equidistant from every point on the great circle).
pub fn along_track_distance(
    point: LatLon,
    start: LatLon,
    end: LatLon,
    sphere: Sphere,
) -> Result<f64, GreatCircleError> {
    let point = point.validate()?;
    let start = start.validate()?;
    let end = end.validate()?;
    let sphere = sphere.validate()?;

    let va = Vec3::from_lat_lon(start);
    let vb = Vec3::from_lat_lon(end);
    let vp = Vec3::from_lat_lon(point);

    let normal = great_circle_normal(va, vb)?;
    let tangent = normal.cross(va);

    let p_dot_a = vp.dot(va);
    let p_dot_t = vp.dot(tangent);
    if p_dot_a.hypot(p_dot_t) <= COINCIDENT_EPS_RAD {
        return Err(GreatCircleError::UndefinedAlongTrack);
    }

    let delta_at = canonical_zero(p_dot_t).atan2(p_dot_a);
    Ok(canonical_zero(delta_at * sphere.radius_m))
}

/// Samples the great-circle arc from `a` to `b` on `sphere` into a sequence of points
/// such that every consecutive segment has spherical length `<= max_segment_m`.
///
/// - Exact endpoints: the returned vector always begins with validated `a` and ends with
///   validated `b` (or contains `[a]` when `a` and `b` are coincident).
/// - Fails closed on non-positive or non-finite `max_segment_m`, invalid sphere/coordinates,
///   antipodal endpoints, or if the required segment count exceeds [`MAX_DENSIFY_SEGMENTS`].
pub fn densify(
    a: LatLon,
    b: LatLon,
    max_segment_m: f64,
    sphere: Sphere,
) -> Result<Vec<LatLon>, GreatCircleError> {
    let a = a.validate()?;
    let b = b.validate()?;
    let sphere = sphere.validate()?;
    if !max_segment_m.is_finite() {
        return Err(GreatCircleError::NonFinite);
    }
    if max_segment_m <= 0.0 {
        return Err(GreatCircleError::InvalidSegmentLength);
    }

    let va = Vec3::from_lat_lon(a);
    let vb = Vec3::from_lat_lon(b);
    if is_antipodal(va, vb) {
        return Err(GreatCircleError::AntipodalPoints);
    }
    if is_coincident(va, vb) {
        return Ok(vec![a]);
    }

    let omega = central_angle_internal(a, b, va, vb);
    let total_m = omega * sphere.radius_m;
    let raw_segments = (total_m / max_segment_m).ceil();
    if !raw_segments.is_finite() || raw_segments > MAX_DENSIFY_SEGMENTS as f64 {
        return Err(GreatCircleError::TooManySegments);
    }
    let segments = (raw_segments as usize).max(1);

    let mut out = Vec::with_capacity(segments + 1);
    out.push(a);

    if segments > 1 {
        let sin_omega = omega.sin();
        let use_nlerp = omega < NLERP_THRESHOLD_RAD;
        let inv_segments = 1.0 / (segments as f64);

        for i in 1..segments {
            let f = (i as f64) * inv_segments;
            let v = if use_nlerp {
                va.scale(1.0 - f).add(vb.scale(f))
            } else {
                let w_a = ((1.0 - f) * omega).sin() / sin_omega;
                let w_b = (f * omega).sin() / sin_omega;
                va.scale(w_a).add(vb.scale(w_b))
            };
            out.push(v.to_lat_lon()?);
        }
    }

    out.push(b);
    Ok(out)
}
