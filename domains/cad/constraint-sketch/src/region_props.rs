//! Closed-form planar polygon region properties.
//!
//! Computes area, centroid, perimeter, second moments of area (about both the
//! origin and the centroid), and principal moments / principal axis angle for
//! simple planar polygons and polygons with disjoint strictly-interior holes.
//!
//! This module is self-contained and uses only `std`.
//!
//! Conventions:
//!
//! - Input vertices may be wound counter-clockwise (CCW) or clockwise (CW).
//!   `signed_area` preserves the outer polygon's winding sign (positive for
//!   CCW, negative for CW); `area` is always positive and all moments are
//!   normalized to positive area.
//! - Consecutive duplicate vertices and repeated closing vertices are removed
//!   before analysis.
//! - Second moments follow the area-integral convention:
//!   `ixx = ∫∫ y² dA`, `iyy = ∫∫ x² dA`, `ixy = ∫∫ x·y dA`.
//!   Centroidal moments (`ixx_c`, `iyy_c`, `ixy_c`) are computed in
//!   coordinates shifted to the bounding-box center so translation by large
//!   offsets does not lose precision, then shifted to the origin via the
//!   parallel-axis theorem for `ixx`, `iyy`, `ixy`.
//! - `principal_i1 >= principal_i2` are the eigenvalues of the centroidal
//!   inertia/covariance tensor, and `principal_angle` lies in `(-π/2, π/2]`:
//!   `0.5 * atan2(2 * ixy_c, iyy_c - ixx_c)`. For an axis-aligned rectangle
//!   with width greater than height, `principal_angle` is `0.0`.
//! - All functions validate inputs and return [`RegionError`] rather than
//!   panicking on invalid, degenerate, or overflowing inputs.

use std::f64::consts::FRAC_PI_2;
use std::fmt;

/// Relative tolerance on area compared to `bbox_dim²` below which a polygon
/// is rejected as [`RegionError::ZeroArea`].
const ZERO_AREA_REL: f64 = 1e-12;

/// Relative tolerance for geometric predicates (orientation, on-segment,
/// edge intersection).
const GEOM_REL_EPS: f64 = 1e-12;

/// Relative tolerance used when stripping consecutive duplicate vertices and
/// repeated closing vertices. Kept well below [`ZERO_AREA_REL`] so thin
/// zero-area slivers report `ZeroArea` rather than collapsing to
/// `TooFewVertices`.
const DUP_REL_EPS: f64 = f64::EPSILON * 4.0;

/// Relative tolerance below which principal moments are treated as isotropic
/// and `principal_angle` is reported as `0.0`.
const ISOTROPIC_REL_EPS: f64 = 1e-12;

/// A point or displacement vector in the plane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct P2 {
    pub x: f64,
    pub y: f64,
}

impl P2 {
    /// Creates a new planar point.
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }

    #[inline]
    fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    #[inline]
    fn cross(self, other: Self) -> f64 {
        self.x * other.y - self.y * other.x
    }

    #[inline]
    fn len(self) -> f64 {
        self.x.hypot(self.y)
    }

    #[inline]
    fn dist(self, other: Self) -> f64 {
        self.sub(other).len()
    }

    #[inline]
    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// Closed-form mass / area properties of a planar region.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RegionProps {
    /// Signed area from Green's theorem (positive for CCW, negative for CW).
    pub signed_area: f64,
    /// Positive area (`signed_area.abs()`).
    pub area: f64,
    /// Area centroid.
    pub centroid: P2,
    /// Second moment about the x-axis (`∫∫ y² dA`).
    pub ixx: f64,
    /// Second moment about the y-axis (`∫∫ x² dA`).
    pub iyy: f64,
    /// Product of inertia about the origin (`∫∫ x·y dA`).
    pub ixy: f64,
    /// Centroidal second moment about the horizontal axis through `centroid`.
    pub ixx_c: f64,
    /// Centroidal second moment about the vertical axis through `centroid`.
    pub iyy_c: f64,
    /// Centroidal product of inertia (`∫∫ (x - cx)(y - cy) dA`).
    pub ixy_c: f64,
    /// Larger principal second moment (`principal_i1 >= principal_i2`).
    pub principal_i1: f64,
    /// Smaller principal second moment.
    pub principal_i2: f64,
    /// Angle of the principal axis in radians, normalized to `(-π/2, π/2]`.
    pub principal_angle: f64,
    /// Total boundary perimeter (outer plus holes when present).
    pub perimeter: f64,
}

impl RegionProps {
    fn all_finite(&self) -> bool {
        self.signed_area.is_finite()
            && self.area.is_finite()
            && self.centroid.is_finite()
            && self.ixx.is_finite()
            && self.iyy.is_finite()
            && self.ixy.is_finite()
            && self.ixx_c.is_finite()
            && self.iyy_c.is_finite()
            && self.ixy_c.is_finite()
            && self.principal_i1.is_finite()
            && self.principal_i2.is_finite()
            && self.principal_angle.is_finite()
            && self.perimeter.is_finite()
    }
}

/// Errors produced by polygon region-property computation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionError {
    /// Fewer than 3 distinct vertices remain after removing consecutive
    /// duplicates and any repeated closing vertex.
    TooFewVertices,
    /// The vertex at the given index contains a NaN or infinite coordinate,
    /// or an intermediate/output calculation overflowed to a non-finite value.
    NonFinite(usize),
    /// The polygon or resulting region has area `<= 1e-12 * bbox_dim²`.
    ZeroArea,
    /// The polygon boundary crosses, touches, or overlaps itself.
    SelfIntersecting,
    /// A hole is not strictly inside the outer polygon (lies outside, touches
    /// the outer boundary, straddles it, or encloses it).
    HoleOutside,
    /// Two holes intersect, touch, overlap, or one encloses the other.
    HoleOverlap,
}

impl fmt::Display for RegionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewVertices => write!(f, "polygon has fewer than 3 distinct vertices"),
            Self::NonFinite(idx) => write!(f, "non-finite value at vertex index {idx}"),
            Self::ZeroArea => write!(f, "polygon area is zero within tolerance"),
            Self::SelfIntersecting => write!(f, "polygon boundary is self-intersecting"),
            Self::HoleOutside => write!(f, "hole is not strictly inside the outer polygon"),
            Self::HoleOverlap => write!(f, "holes intersect or overlap"),
        }
    }
}

impl std::error::Error for RegionError {}

/// Scalar parallel-axis theorem: `I = I_c + A * d²`.
#[inline]
pub fn parallel_axis(i_c: f64, area: f64, d: f64) -> f64 {
    i_c + area * d * d
}

/// Shifts centroidal second moments `(ixx_c, iyy_c, ixy_c)` to a reference
/// point relative to which the centroid sits at displacement `d = (dx, dy)`.
#[inline]
pub fn parallel_axis_shift(
    ixx_c: f64,
    iyy_c: f64,
    ixy_c: f64,
    area: f64,
    d: P2,
) -> (f64, f64, f64) {
    (
        ixx_c + area * d.y * d.y,
        iyy_c + area * d.x * d.x,
        ixy_c + area * d.x * d.y,
    )
}

/// Converts second moments about the origin `(ixx, iyy, ixy)` to centroidal
/// second moments given `area` and `centroid`.
#[inline]
pub fn parallel_axis_to_centroid(
    ixx: f64,
    iyy: f64,
    ixy: f64,
    area: f64,
    centroid: P2,
) -> (f64, f64, f64) {
    (
        ixx - area * centroid.y * centroid.y,
        iyy - area * centroid.x * centroid.x,
        ixy - area * centroid.x * centroid.y,
    )
}

/// Returns `true` if `poly` represents a simple closed polygon (finite
/// coordinates, at least 3 distinct vertices after removing consecutive and
/// closing duplicates, no non-adjacent edge intersections or touches, and no
/// adjacent edge fold-backs).
pub fn is_simple(poly: &[P2]) -> bool {
    let Ok((pts, center, scale)) = validate_and_clean(poly) else {
        return false;
    };
    let shifted: Vec<P2> = pts.iter().map(|p| p.sub(center)).collect();
    is_simple_shifted(&shifted, scale)
}

/// Computes closed-form region properties of a simple planar polygon.
///
/// Both CCW and CW windings are accepted; `signed_area` keeps the input
/// winding sign while `area`, centroidal moments, and principal moments are
/// positive.
pub fn polygon_props(outer: &[P2]) -> Result<RegionProps, RegionError> {
    let (pts, center, scale) = validate_and_clean(outer)?;
    let shifted: Vec<P2> = pts.iter().map(|p| p.sub(center)).collect();
    compute_simple_props(&shifted, center, scale)
}

/// Computes closed-form region properties of a planar region defined by an
/// `outer` simple polygon minus one or more disjoint simple `holes`.
///
/// Every hole must be a valid simple polygon strictly inside `outer` (no
/// boundary touching or crossing), and no pair of holes may intersect, touch,
/// or enclose one another.
pub fn region_with_holes(outer: &[P2], holes: &[Vec<P2>]) -> Result<RegionProps, RegionError> {
    let (outer_pts, outer_center, outer_scale) = validate_and_clean(outer)?;
    let outer_shifted: Vec<P2> = outer_pts.iter().map(|p| p.sub(outer_center)).collect();
    let outer_props = compute_simple_props(&outer_shifted, outer_center, outer_scale)?;

    if holes.is_empty() {
        return Ok(outer_props);
    }

    let mut hole_cleaned: Vec<Vec<P2>> = Vec::with_capacity(holes.len());
    let mut hole_props_list: Vec<RegionProps> = Vec::with_capacity(holes.len());

    // Shift everything into outer's local frame for consistent precision.
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &p in &outer_shifted {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }

    for hole in holes {
        let (h_pts, h_center, h_scale) = validate_and_clean(hole)?;
        let h_local: Vec<P2> = h_pts.iter().map(|p| p.sub(h_center)).collect();
        let h_props = compute_simple_props(&h_local, h_center, h_scale)?;

        let h_in_outer: Vec<P2> = h_pts.iter().map(|p| p.sub(outer_center)).collect();
        for &p in &h_in_outer {
            if !p.is_finite() {
                return Err(RegionError::NonFinite(0));
            }
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        hole_cleaned.push(h_in_outer);
        hole_props_list.push(h_props);
    }

    let dx = max_x - min_x;
    let dy = max_y - min_y;
    let combined_scale = dx.max(dy);
    if !combined_scale.is_finite() {
        return Err(RegionError::NonFinite(0));
    }
    let eps_pt = GEOM_REL_EPS * combined_scale;

    // Validate each hole is strictly inside outer.
    for h_poly in &hole_cleaned {
        if polygons_edges_intersect(&outer_shifted, h_poly, combined_scale) {
            return Err(RegionError::HoleOutside);
        }
        for &v in h_poly {
            if !point_strictly_inside(v, &outer_shifted, eps_pt) {
                return Err(RegionError::HoleOutside);
            }
        }
    }

    // Validate holes do not intersect, touch, or nest inside one another.
    for i in 0..hole_cleaned.len() {
        for j in (i + 1)..hole_cleaned.len() {
            let hi = &hole_cleaned[i];
            let hj = &hole_cleaned[j];
            if polygons_edges_intersect(hi, hj, combined_scale) {
                return Err(RegionError::HoleOverlap);
            }
            if point_strictly_inside(hi[0], hj, eps_pt) || point_strictly_inside(hj[0], hi, eps_pt)
            {
                return Err(RegionError::HoleOverlap);
            }
        }
    }

    let mut net_area = outer_props.area;
    let mut perimeter = outer_props.perimeter;
    for hp in &hole_props_list {
        net_area -= hp.area;
        perimeter += hp.perimeter;
    }

    if !net_area.is_finite() || !perimeter.is_finite() {
        return Err(RegionError::NonFinite(0));
    }
    if net_area <= ZERO_AREA_REL * outer_scale * outer_scale {
        return Err(RegionError::ZeroArea);
    }

    // Compute composite centroid relative to outer's centroid for precision.
    let oc = outer_props.centroid;
    let mut mx = 0.0;
    let mut my = 0.0;
    for hp in &hole_props_list {
        let dh = hp.centroid.sub(oc);
        mx -= hp.area * dh.x;
        my -= hp.area * dh.y;
    }
    let centroid = P2::new(oc.x + mx / net_area, oc.y + my / net_area);
    if !centroid.is_finite() {
        return Err(RegionError::NonFinite(0));
    }

    // Combine centroidal second moments via parallel-axis shift to `centroid`.
    let (mut ixx_c, mut iyy_c, mut ixy_c) = parallel_axis_shift(
        outer_props.ixx_c,
        outer_props.iyy_c,
        outer_props.ixy_c,
        outer_props.area,
        oc.sub(centroid),
    );
    for hp in &hole_props_list {
        let (h_ixx, h_iyy, h_ixy) = parallel_axis_shift(
            hp.ixx_c,
            hp.iyy_c,
            hp.ixy_c,
            hp.area,
            hp.centroid.sub(centroid),
        );
        ixx_c -= h_ixx;
        iyy_c -= h_iyy;
        ixy_c -= h_ixy;
    }

    let (ixx, iyy, ixy) = parallel_axis_shift(ixx_c, iyy_c, ixy_c, net_area, centroid);
    let (principal_i1, principal_i2, principal_angle) = compute_principals(ixx_c, iyy_c, ixy_c);
    let signed_area = if outer_props.signed_area < 0.0 {
        -net_area
    } else {
        net_area
    };

    let props = RegionProps {
        signed_area,
        area: net_area,
        centroid,
        ixx,
        iyy,
        ixy,
        ixx_c,
        iyy_c,
        ixy_c,
        principal_i1,
        principal_i2,
        principal_angle,
        perimeter,
    };

    if !props.all_finite() {
        return Err(RegionError::NonFinite(0));
    }
    Ok(props)
}

fn validate_and_clean(raw: &[P2]) -> Result<(Vec<P2>, P2, f64), RegionError> {
    for (i, p) in raw.iter().enumerate() {
        if !p.is_finite() {
            return Err(RegionError::NonFinite(i));
        }
    }
    if raw.len() < 3 {
        return Err(RegionError::TooFewVertices);
    }

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in raw {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }

    let dx = max_x - min_x;
    let dy = max_y - min_y;
    let scale = dx.max(dy);
    if !scale.is_finite() {
        return Err(RegionError::NonFinite(0));
    }
    if scale == 0.0 {
        return Err(RegionError::TooFewVertices);
    }

    let center = P2::new(min_x + 0.5 * dx, min_y + 0.5 * dy);
    if !center.is_finite() {
        return Err(RegionError::NonFinite(0));
    }

    let dup_tol = DUP_REL_EPS * scale;
    let mut pts: Vec<P2> = Vec::with_capacity(raw.len());
    for &p in raw {
        if let Some(&last) = pts.last()
            && points_close(last, p, dup_tol)
        {
            continue;
        }
        pts.push(p);
    }
    while pts.len() >= 2 {
        if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
            if points_close(first, last, dup_tol) {
                pts.pop();
            } else {
                break;
            }
        } else {
            break;
        }
    }

    if pts.len() < 3 {
        return Err(RegionError::TooFewVertices);
    }
    Ok((pts, center, scale))
}

#[inline]
fn points_close(a: P2, b: P2, tol: f64) -> bool {
    (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
}

fn compute_simple_props(
    shifted: &[P2],
    center: P2,
    scale: f64,
) -> Result<RegionProps, RegionError> {
    // Reject proper crossings first so a symmetric bow-tie (whose signed area
    // cancels to zero) reports SelfIntersecting rather than ZeroArea.
    if has_proper_self_intersection(shifted, scale) {
        return Err(RegionError::SelfIntersecting);
    }

    let n = shifted.len();
    let mut sum_a = 0.0;
    let mut sum_cx = 0.0;
    let mut sum_cy = 0.0;
    let mut sum_ixx = 0.0;
    let mut sum_iyy = 0.0;
    let mut sum_ixy = 0.0;
    let mut perimeter = 0.0;

    for i in 0..n {
        let p0 = shifted[i];
        let p1 = shifted[(i + 1) % n];
        let cross = p0.x * p1.y - p1.x * p0.y;
        sum_a += cross;
        sum_cx += (p0.x + p1.x) * cross;
        sum_cy += (p0.y + p1.y) * cross;
        sum_ixx += (p0.y * p0.y + p0.y * p1.y + p1.y * p1.y) * cross;
        sum_iyy += (p0.x * p0.x + p0.x * p1.x + p1.x * p1.x) * cross;
        sum_ixy += (p0.x * p1.y + 2.0 * p0.x * p0.y + 2.0 * p1.x * p1.y + p1.x * p0.y) * cross;
        perimeter += p0.dist(p1);
    }

    if !sum_a.is_finite() || !perimeter.is_finite() {
        return Err(RegionError::NonFinite(0));
    }

    let signed_area = 0.5 * sum_a;
    let area = signed_area.abs();
    if area <= ZERO_AREA_REL * scale * scale {
        return Err(RegionError::ZeroArea);
    }

    // Now reject remaining non-simple cases (touching vertices, overlapping
    // collinear edges, adjacent fold-backs).
    if !is_simple_shifted(shifted, scale) {
        return Err(RegionError::SelfIntersecting);
    }

    let sign = if signed_area < 0.0 { -1.0 } else { 1.0 };
    let cx_l = sum_cx / (6.0 * signed_area);
    let cy_l = sum_cy / (6.0 * signed_area);
    let centroid = P2::new(center.x + cx_l, center.y + cy_l);

    let ixx_local = sign * sum_ixx / 12.0;
    let iyy_local = sign * sum_iyy / 12.0;
    let ixy_local = sign * sum_ixy / 24.0;

    let (ixx_c, iyy_c, ixy_c) =
        parallel_axis_to_centroid(ixx_local, iyy_local, ixy_local, area, P2::new(cx_l, cy_l));
    let (ixx, iyy, ixy) = parallel_axis_shift(ixx_c, iyy_c, ixy_c, area, centroid);
    let (principal_i1, principal_i2, principal_angle) = compute_principals(ixx_c, iyy_c, ixy_c);

    let props = RegionProps {
        signed_area,
        area,
        centroid,
        ixx,
        iyy,
        ixy,
        ixx_c,
        iyy_c,
        ixy_c,
        principal_i1,
        principal_i2,
        principal_angle,
        perimeter,
    };

    if !props.all_finite() {
        return Err(RegionError::NonFinite(0));
    }
    Ok(props)
}

fn compute_principals(ixx_c: f64, iyy_c: f64, ixy_c: f64) -> (f64, f64, f64) {
    let avg = 0.5 * (ixx_c + iyy_c);
    let half_diff = 0.5 * (iyy_c - ixx_c);
    let rad = half_diff.hypot(ixy_c);
    let i1 = avg + rad;
    let i2 = avg - rad;

    let angle = if rad <= ISOTROPIC_REL_EPS * avg.abs() {
        0.0
    } else {
        let y = if ixy_c == 0.0 { 0.0 } else { 2.0 * ixy_c };
        let x = if iyy_c - ixx_c == 0.0 {
            0.0
        } else {
            iyy_c - ixx_c
        };
        normalize_principal_angle(0.5 * y.atan2(x))
    };

    (i1, i2, angle)
}

/// Normalizes an angle to `(-π/2, π/2]`, mapping `-0.0` to `+0.0` and
/// `-π/2` to `+π/2`.
fn normalize_principal_angle(angle: f64) -> f64 {
    let mut a = angle;
    while a <= -FRAC_PI_2 {
        a += std::f64::consts::PI;
    }
    while a > FRAC_PI_2 {
        a -= std::f64::consts::PI;
    }
    if a == 0.0 {
        0.0
    } else if a <= -FRAC_PI_2 + 1e-15 {
        FRAC_PI_2
    } else {
        a
    }
}

#[inline]
fn orient(a: P2, b: P2, c: P2) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[inline]
fn orient_sign(a: P2, b: P2, c: P2, scale: f64) -> i8 {
    let o = orient(a, b, c);
    let ab_len = a.dist(b);
    let eps = GEOM_REL_EPS * ab_len * scale;
    if o > eps {
        1
    } else if o < -eps {
        -1
    } else {
        0
    }
}

#[inline]
fn on_segment_bbox(a: P2, b: P2, p: P2, eps: f64) -> bool {
    p.x >= a.x.min(b.x) - eps
        && p.x <= a.x.max(b.x) + eps
        && p.y >= a.y.min(b.y) - eps
        && p.y <= a.y.max(b.y) + eps
}

#[inline]
fn bboxes_overlap(a: P2, b: P2, c: P2, d: P2, eps: f64) -> bool {
    a.x.max(b.x) + eps >= c.x.min(d.x)
        && c.x.max(d.x) + eps >= a.x.min(b.x)
        && a.y.max(b.y) + eps >= c.y.min(d.y)
        && c.y.max(d.y) + eps >= a.y.min(b.y)
}

fn segments_properly_intersect(a: P2, b: P2, c: P2, d: P2, scale: f64) -> bool {
    let eps_pt = GEOM_REL_EPS * scale;
    if !bboxes_overlap(a, b, c, d, eps_pt) {
        return false;
    }
    let s1 = orient_sign(a, b, c, scale);
    let s2 = orient_sign(a, b, d, scale);
    let s3 = orient_sign(c, d, a, scale);
    let s4 = orient_sign(c, d, b, scale);
    s1 * s2 < 0 && s3 * s4 < 0
}

fn segments_intersect(a: P2, b: P2, c: P2, d: P2, scale: f64) -> bool {
    let eps_pt = GEOM_REL_EPS * scale;
    if !bboxes_overlap(a, b, c, d, eps_pt) {
        return false;
    }
    let s1 = orient_sign(a, b, c, scale);
    let s2 = orient_sign(a, b, d, scale);
    let s3 = orient_sign(c, d, a, scale);
    let s4 = orient_sign(c, d, b, scale);

    if s1 * s2 < 0 && s3 * s4 < 0 {
        return true;
    }
    if s1 == 0 && on_segment_bbox(a, b, c, eps_pt) {
        return true;
    }
    if s2 == 0 && on_segment_bbox(a, b, d, eps_pt) {
        return true;
    }
    if s3 == 0 && on_segment_bbox(c, d, a, eps_pt) {
        return true;
    }
    if s4 == 0 && on_segment_bbox(c, d, b, eps_pt) {
        return true;
    }
    false
}

fn has_proper_self_intersection(pts: &[P2], scale: f64) -> bool {
    let n = pts.len();
    for i in 0..n {
        let i_next = (i + 1) % n;
        for j in (i + 1)..n {
            let j_next = (j + 1) % n;
            // Skip adjacent edges (they share a vertex).
            if i == j || i_next == j || j_next == i {
                continue;
            }
            if segments_properly_intersect(pts[i], pts[i_next], pts[j], pts[j_next], scale) {
                return true;
            }
        }
    }
    false
}

fn is_simple_shifted(pts: &[P2], scale: f64) -> bool {
    let n = pts.len();
    // Reject adjacent edge fold-backs (180-degree reversal onto previous edge).
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let c = pts[(i + 2) % n];
        let ab = b.sub(a);
        let bc = c.sub(b);
        let ab_len = ab.len();
        let bc_len = bc.len();
        if ab_len == 0.0 || bc_len == 0.0 {
            return false;
        }
        if ab.cross(bc).abs() <= GEOM_REL_EPS * ab_len * bc_len && ab.dot(bc) < 0.0 {
            return false;
        }
    }
    // Reject any intersection, touch, or overlap between non-adjacent edges.
    for i in 0..n {
        let i_next = (i + 1) % n;
        for j in (i + 1)..n {
            let j_next = (j + 1) % n;
            if i_next == j || j_next == i {
                continue;
            }
            if segments_intersect(pts[i], pts[i_next], pts[j], pts[j_next], scale) {
                return false;
            }
        }
    }
    true
}

fn polygons_edges_intersect(a: &[P2], b: &[P2], scale: f64) -> bool {
    let na = a.len();
    let nb = b.len();
    for i in 0..na {
        let a0 = a[i];
        let a1 = a[(i + 1) % na];
        for j in 0..nb {
            let b0 = b[j];
            let b1 = b[(j + 1) % nb];
            if segments_intersect(a0, a1, b0, b1, scale) {
                return true;
            }
        }
    }
    false
}

fn point_on_segment(p: P2, a: P2, b: P2, eps: f64) -> bool {
    let ab = b.sub(a);
    let len = ab.len();
    if len <= eps {
        return p.dist(a) <= eps;
    }
    let ap = p.sub(a);
    if ab.cross(ap).abs() > eps * len {
        return false;
    }
    let dot = ap.dot(ab);
    dot >= -eps * len && dot <= len * len + eps * len
}

fn point_strictly_inside(p: P2, poly: &[P2], eps: f64) -> bool {
    let n = poly.len();
    let mut inside = false;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if point_on_segment(p, a, b, eps) {
            return false;
        }
        let crosses_y = (a.y > p.y) != (b.y > p.y);
        if crosses_y {
            let x_intersect = a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y);
            if p.x < x_intersect {
                inside = !inside;
            }
        }
    }
    inside
}
