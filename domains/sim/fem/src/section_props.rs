//! 2D beam cross-section geometric properties.
//!
//! Provides Green's-theorem integration for arbitrary simple polygons with optional
//! holes, plus exact closed-form constructors for common structural shapes
//! (rectangle, circle, hollow circle, I-beam, channel, and angle).
//!
//! # Conventions
//!
//! - Second moments `ixx`, `iyy`, and product of inertia `ixy` are computed about
//!   the cross-section centroid `(cx, cy)`:
//!   - `ixx = ∫ (y - cy)² dA`
//!   - `iyy = ∫ (x - cx)² dA`
//!   - `ixy = ∫ (x - cx)(y - cy) dA`
//! - Principal moments satisfy `i1 >= i2` and `i1 + i2 = ixx + iyy`.
//! - `theta_rad = 0.5 * atan2(-2 * ixy, ixx - iyy)` is the counterclockwise angle
//!   from the `+x` axis to the major principal axis corresponding to `i1`.
//! - Section moduli divide the centroidal second moment by the distance to the
//!   corresponding extreme fiber (`sx_top = ixx / (y_max - cy)`, etc.).
//! - `j_approx` is an **approximate** Saint-Venant torsion constant in general:
//!   - Exact polar moment `π r⁴ / 2` for [`circle`] and `π (ro⁴ - ri⁴) / 2` for [`hollow_circle`].
//!   - Thin-walled open-section approximation `Σ b·t³/3` for [`i_beam`], [`channel`], and [`angle`].
//!   - Roark's closed-form aspect-ratio approximation for [`rect`] (converges to `L·t³/3`
//!     for thin rectangles and is within ~0.2% of exact Saint-Venant across all aspect ratios).
//!   - Polar moment `ixx + iyy` for [`from_polygon`] (exact for solid circular and concentric
//!     annular sections; an upper bound for non-circular sections).

use std::f64::consts::PI;
use std::fmt;

/// Geometric properties of a 2D beam cross-section.
///
/// All second moments and radii of gyration are referenced to the section centroid `(cx, cy)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Section {
    /// Cross-sectional area (`A > 0`).
    pub area: f64,
    /// Centroid x-coordinate.
    pub cx: f64,
    /// Centroid y-coordinate.
    pub cy: f64,
    /// Centroidal second moment of area about the horizontal x-axis (`∫ (y - cy)² dA`).
    pub ixx: f64,
    /// Centroidal second moment of area about the vertical y-axis (`∫ (x - cx)² dA`).
    pub iyy: f64,
    /// Centroidal product of inertia (`∫ (x - cx)(y - cy) dA`).
    pub ixy: f64,
    /// Approximate Saint-Venant torsion constant.
    ///
    /// Exact for [`circle`] and [`hollow_circle`], `Σ b·t³/3` for thin-walled open
    /// shapes ([`i_beam`], [`channel`], [`angle`]), Roark's closed-form approximation
    /// for [`rect`], and the polar moment `ixx + iyy` for [`from_polygon`].
    pub j_approx: f64,
    /// Major principal second moment of area (`i1 >= i2`).
    pub i1: f64,
    /// Minor principal second moment of area (`i1 >= i2`).
    pub i2: f64,
    /// Angle in radians of the major principal axis (`i1`), given by
    /// `0.5 * atan2(-2.0 * ixy, ixx - iyy)`.
    pub theta_rad: f64,
    /// Radius of gyration about the centroidal x-axis (`sqrt(ixx / area)`).
    pub rx: f64,
    /// Radius of gyration about the centroidal y-axis (`sqrt(iyy / area)`).
    pub ry: f64,
    /// Elastic section modulus to the top fiber (`ixx / (y_max - cy)`).
    pub sx_top: f64,
    /// Elastic section modulus to the bottom fiber (`ixx / (cy - y_min)`).
    pub sx_bot: f64,
    /// Elastic section modulus to the left fiber (`iyy / (cx - x_min)`).
    pub sy_left: f64,
    /// Elastic section modulus to the right fiber (`iyy / (x_max - cx)`).
    pub sy_right: f64,
}

/// Errors returned by cross-section constructors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionError {
    /// A polygon contour contains fewer than 3 vertices.
    TooFewVertices,
    /// A polygon contour is degenerate or net area after subtracting holes is non-positive.
    ZeroArea,
    /// A polygon contour self-intersects or intersects another contour.
    SelfIntersecting,
    /// An input coordinate, dimension, or computed property is non-finite (`NaN` or `±Inf`).
    NonFinite,
    /// A geometric dimension is non-positive or violates shape thickness/radius constraints.
    InvalidDimension,
}

impl fmt::Display for SectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewVertices => write!(f, "polygon contour must have at least 3 vertices"),
            Self::ZeroArea => write!(f, "cross-section area must be strictly positive"),
            Self::SelfIntersecting => write!(f, "polygon contour is self-intersecting"),
            Self::NonFinite => write!(f, "non-finite coordinate, dimension, or computed value"),
            Self::InvalidDimension => {
                write!(
                    f,
                    "shape dimensions must be positive and geometrically valid"
                )
            }
        }
    }
}

impl std::error::Error for SectionError {}

#[inline]
fn validate_positive(value: f64) -> Result<(), SectionError> {
    if !value.is_finite() {
        return Err(SectionError::NonFinite);
    }
    if value <= 0.0 {
        return Err(SectionError::InvalidDimension);
    }
    Ok(())
}

#[inline]
fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Computes principal moments, principal angle, radii of gyration, and section moduli
/// from validated centroidal moments and bounding-box limits.
#[allow(clippy::too_many_arguments)]
fn finalize_section(
    area: f64,
    cx: f64,
    cy: f64,
    ixx: f64,
    iyy: f64,
    ixy: f64,
    j_approx: f64,
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
) -> Result<Section, SectionError> {
    let inputs = [
        area, cx, cy, ixx, iyy, ixy, j_approx, x_min, x_max, y_min, y_max,
    ];
    if !inputs.iter().all(|v| v.is_finite()) {
        return Err(SectionError::NonFinite);
    }
    if area <= 0.0 || ixx <= 0.0 || iyy <= 0.0 {
        return Err(SectionError::ZeroArea);
    }

    let c_top = y_max - cy;
    let c_bot = cy - y_min;
    let c_left = cx - x_min;
    let c_right = x_max - cx;
    if c_top <= 0.0 || c_bot <= 0.0 || c_left <= 0.0 || c_right <= 0.0 {
        return Err(SectionError::ZeroArea);
    }

    let avg = 0.5 * (ixx + iyy);
    let diff = 0.5 * (ixx - iyy);
    let radius = diff.hypot(ixy);
    let i1 = avg + radius;
    let i2 = (avg - radius).max(0.0);

    let ixy = normalize_zero(ixy);
    // When i1 and i2 are degenerate (isotropic section such as a circle, square,
    // or regular polygon), atan2 on floating-point roundoff noise is undefined;
    // canonicalize to 0.0 for deterministic winding and start-index invariance.
    let theta_rad = if radius <= 1e-12 * avg {
        0.0
    } else {
        normalize_zero(0.5 * (-2.0 * ixy).atan2(ixx - iyy))
    };

    let rx = (ixx / area).sqrt();
    let ry = (iyy / area).sqrt();
    let sx_top = ixx / c_top;
    let sx_bot = ixx / c_bot;
    let sy_left = iyy / c_left;
    let sy_right = iyy / c_right;

    let section = Section {
        area,
        cx: normalize_zero(cx),
        cy: normalize_zero(cy),
        ixx,
        iyy,
        ixy,
        j_approx,
        i1,
        i2,
        theta_rad,
        rx,
        ry,
        sx_top,
        sx_bot,
        sy_left,
        sy_right,
    };

    let outputs = [
        section.area,
        section.cx,
        section.cy,
        section.ixx,
        section.iyy,
        section.ixy,
        section.j_approx,
        section.i1,
        section.i2,
        section.theta_rad,
        section.rx,
        section.ry,
        section.sx_top,
        section.sx_bot,
        section.sy_left,
        section.sy_right,
    ];
    if !outputs.iter().all(|v| v.is_finite()) {
        return Err(SectionError::NonFinite);
    }

    Ok(section)
}

#[derive(Debug, Clone, Copy)]
struct RectPart {
    b: f64,
    h: f64,
    cx: f64,
    cy: f64,
}

#[allow(clippy::too_many_arguments)]
fn section_from_rects(
    parts: &[RectPart],
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
    j_approx: f64,
    force_zero_cx: bool,
    force_zero_cy: bool,
    force_zero_ixy: bool,
) -> Result<Section, SectionError> {
    let mut area = 0.0;
    let mut qy = 0.0;
    let mut qx = 0.0;
    for p in parts {
        let a = p.b * p.h;
        area += a;
        qy += a * p.cx;
        qx += a * p.cy;
    }
    if !area.is_finite() || !qy.is_finite() || !qx.is_finite() {
        return Err(SectionError::NonFinite);
    }
    if area <= 0.0 {
        return Err(SectionError::ZeroArea);
    }

    let cx = if force_zero_cx { 0.0 } else { qy / area };
    let cy = if force_zero_cy { 0.0 } else { qx / area };

    let mut ixx = 0.0;
    let mut iyy = 0.0;
    let mut ixy = 0.0;
    for p in parts {
        let a = p.b * p.h;
        let dx = p.cx - cx;
        let dy = p.cy - cy;
        ixx += p.b * p.h * p.h * p.h / 12.0 + a * dy * dy;
        iyy += p.h * p.b * p.b * p.b / 12.0 + a * dx * dx;
        if !force_zero_ixy {
            ixy += a * dx * dy;
        }
    }

    finalize_section(
        area, cx, cy, ixx, iyy, ixy, j_approx, x_min, x_max, y_min, y_max,
    )
}

/// Computes exact cross-section properties for a rectangle of width `b` and height `h`
/// centered at the origin.
///
/// `j_approx` uses Roark's closed-form Saint-Venant approximation for rectangles,
/// which approaches `L·t³/3` for thin sections and stays within ~0.2% across all
/// aspect ratios.
pub fn rect(b: f64, h: f64) -> Result<Section, SectionError> {
    validate_positive(b)?;
    validate_positive(h)?;

    let area = b * h;
    let ixx = b * h * h * h / 12.0;
    let iyy = h * b * b * b / 12.0;

    let (long, short) = if b >= h { (b, h) } else { (h, b) };
    let half_a = 0.5 * long;
    let half_c = 0.5 * short;
    let ratio = half_c / half_a;
    let j_approx = half_a
        * half_c
        * half_c
        * half_c
        * (16.0 / 3.0 - 3.36 * ratio * (1.0 - ratio.powi(4) / 12.0));

    finalize_section(
        area,
        0.0,
        0.0,
        ixx,
        iyy,
        0.0,
        j_approx,
        -0.5 * b,
        0.5 * b,
        -0.5 * h,
        0.5 * h,
    )
}

/// Computes exact cross-section properties for a solid circle of radius `r`
/// centered at the origin.
///
/// `j_approx` is the exact polar moment of inertia `π r⁴ / 2`.
pub fn circle(r: f64) -> Result<Section, SectionError> {
    validate_positive(r)?;

    let r2 = r * r;
    let r4 = r2 * r2;
    let area = PI * r2;
    let i = 0.25 * PI * r4;
    let j_exact = 0.5 * PI * r4;

    finalize_section(area, 0.0, 0.0, i, i, 0.0, j_exact, -r, r, -r, r)
}

/// Computes exact cross-section properties for a hollow circle (annulus) with outer
/// radius `ro` and inner radius `ri` (`0 < ri < ro`) centered at the origin.
///
/// `j_approx` is the exact polar moment of inertia `π (ro⁴ - ri⁴) / 2`.
pub fn hollow_circle(ro: f64, ri: f64) -> Result<Section, SectionError> {
    validate_positive(ro)?;
    validate_positive(ri)?;
    if ri >= ro {
        return Err(SectionError::InvalidDimension);
    }

    let ro2 = ro * ro;
    let ri2 = ri * ri;
    let ro4 = ro2 * ro2;
    let ri4 = ri2 * ri2;
    let area = PI * (ro2 - ri2);
    let i = 0.25 * PI * (ro4 - ri4);
    let j_exact = 0.5 * PI * (ro4 - ri4);

    finalize_section(area, 0.0, 0.0, i, i, 0.0, j_exact, -ro, ro, -ro, ro)
}

/// Computes exact cross-section properties for a doubly symmetric I-beam centered at
/// the origin with flange width `b`, total depth `h`, flange thickness `tf`, and web
/// thickness `tw` (`2 * tf < h`, `tw < b`).
///
/// `j_approx` uses the thin-walled open-section approximation
/// `(2·b·tf³ + (h - 2·tf)·tw³) / 3`.
pub fn i_beam(b: f64, h: f64, tf: f64, tw: f64) -> Result<Section, SectionError> {
    validate_positive(b)?;
    validate_positive(h)?;
    validate_positive(tf)?;
    validate_positive(tw)?;
    if 2.0 * tf >= h || tw >= b {
        return Err(SectionError::InvalidDimension);
    }

    let hw = h - 2.0 * tf;
    let flange_y = 0.5 * (h - tf);
    let parts = [
        RectPart {
            b,
            h: tf,
            cx: 0.0,
            cy: -flange_y,
        },
        RectPart {
            b,
            h: tf,
            cx: 0.0,
            cy: flange_y,
        },
        RectPart {
            b: tw,
            h: hw,
            cx: 0.0,
            cy: 0.0,
        },
    ];
    let j_approx = (2.0 * b * tf * tf * tf + hw * tw * tw * tw) / 3.0;

    section_from_rects(
        &parts,
        -0.5 * b,
        0.5 * b,
        -0.5 * h,
        0.5 * h,
        j_approx,
        true,
        true,
        true,
    )
}

/// Computes exact cross-section properties for a C-channel opening in the `+x` direction,
/// symmetric about the x-axis, spanning `x ∈ [0, b]` and `y ∈ [-h/2, h/2]`, with flange
/// width `b`, total depth `h`, flange thickness `tf`, and web thickness `tw`
/// (`2 * tf < h`, `tw < b`).
///
/// `j_approx` uses the thin-walled open-section approximation
/// `(2·b·tf³ + (h - 2·tf)·tw³) / 3`.
pub fn channel(b: f64, h: f64, tf: f64, tw: f64) -> Result<Section, SectionError> {
    validate_positive(b)?;
    validate_positive(h)?;
    validate_positive(tf)?;
    validate_positive(tw)?;
    if 2.0 * tf >= h || tw >= b {
        return Err(SectionError::InvalidDimension);
    }

    let hw = h - 2.0 * tf;
    let flange_y = 0.5 * (h - tf);
    let parts = [
        RectPart {
            b,
            h: tf,
            cx: 0.5 * b,
            cy: -flange_y,
        },
        RectPart {
            b,
            h: tf,
            cx: 0.5 * b,
            cy: flange_y,
        },
        RectPart {
            b: tw,
            h: hw,
            cx: 0.5 * tw,
            cy: 0.0,
        },
    ];
    let j_approx = (2.0 * b * tf * tf * tf + hw * tw * tw * tw) / 3.0;

    section_from_rects(
        &parts,
        0.0,
        b,
        -0.5 * h,
        0.5 * h,
        j_approx,
        false,
        true,
        true,
    )
}

/// Computes exact cross-section properties for an L-angle section with its outer corner
/// at the origin, horizontal leg length `b`, vertical leg length `h`, and uniform
/// thickness `t` (`t < b`, `t < h`).
///
/// `j_approx` uses the thin-walled open-section approximation `(b + h - t)·t³ / 3`.
pub fn angle(b: f64, h: f64, t: f64) -> Result<Section, SectionError> {
    validate_positive(b)?;
    validate_positive(h)?;
    validate_positive(t)?;
    if t >= b || t >= h {
        return Err(SectionError::InvalidDimension);
    }

    let hv = h - t;
    let parts = [
        RectPart {
            b,
            h: t,
            cx: 0.5 * b,
            cy: 0.5 * t,
        },
        RectPart {
            b: t,
            h: hv,
            cx: 0.5 * t,
            cy: t + 0.5 * hv,
        },
    ];
    let j_approx = (b + hv) * t * t * t / 3.0;

    section_from_rects(&parts, 0.0, b, 0.0, h, j_approx, false, false, false)
}

#[inline]
fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
fn on_segment(a: [f64; 2], b: [f64; 2], p: [f64; 2], tol: f64) -> bool {
    let min_x = a[0].min(b[0]) - tol;
    let max_x = a[0].max(b[0]) + tol;
    let min_y = a[1].min(b[1]) - tol;
    let max_y = a[1].max(b[1]) + tol;
    p[0] >= min_x && p[0] <= max_x && p[1] >= min_y && p[1] <= max_y
}

#[inline]
fn bbox_overlap(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2], tol: f64) -> bool {
    a[0].max(b[0]) + tol >= c[0].min(d[0])
        && c[0].max(d[0]) + tol >= a[0].min(b[0])
        && a[1].max(b[1]) + tol >= c[1].min(d[1])
        && c[1].max(d[1]) + tol >= a[1].min(b[1])
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2], scale: f64) -> bool {
    let coord_tol = 1e-12 * scale;
    if !bbox_overlap(a, b, c, d, coord_tol) {
        return false;
    }

    let len_ab = (b[0] - a[0]).hypot(b[1] - a[1]);
    let len_cd = (d[0] - c[0]).hypot(d[1] - c[1]);
    let area_tol = 1e-12 * (len_ab * len_cd).max(scale * scale * 1e-24);

    let o1 = orient2d(a, b, c);
    let o2 = orient2d(a, b, d);
    let o3 = orient2d(c, d, a);
    let o4 = orient2d(c, d, b);

    if ((o1 > area_tol && o2 < -area_tol) || (o1 < -area_tol && o2 > area_tol))
        && ((o3 > area_tol && o4 < -area_tol) || (o3 < -area_tol && o4 > area_tol))
    {
        return true;
    }

    (o1.abs() <= area_tol && on_segment(a, b, c, coord_tol))
        || (o2.abs() <= area_tol && on_segment(a, b, d, coord_tol))
        || (o3.abs() <= area_tol && on_segment(c, d, a, coord_tol))
        || (o4.abs() <= area_tol && on_segment(c, d, b, coord_tol))
}

fn adjacent_edges_fold_back(a: [f64; 2], b: [f64; 2], c: [f64; 2], scale: f64) -> bool {
    let v1x = a[0] - b[0];
    let v1y = a[1] - b[1];
    let v2x = c[0] - b[0];
    let v2y = c[1] - b[1];
    let len1 = v1x.hypot(v1y);
    let len2 = v2x.hypot(v2y);
    let tol = 1e-12 * scale;
    if len1 <= tol || len2 <= tol {
        return false;
    }
    let cross = v1x * v2y - v1y * v2x;
    let dot = v1x * v2x + v1y * v2y;
    cross.abs() <= 1e-12 * len1 * len2 && dot > 0.0
}

fn is_collinear_ring(pts: &[[f64; 2]], scale: f64) -> bool {
    let p0 = pts[0];
    let mut far_idx = 0;
    let mut max_d2 = -1.0;
    for (i, p) in pts.iter().enumerate().skip(1) {
        let dx = p[0] - p0[0];
        let dy = p[1] - p0[1];
        let d2 = dx * dx + dy * dy;
        if d2 > max_d2 {
            max_d2 = d2;
            far_idx = i;
        }
    }
    if max_d2 <= 1e-26 * scale * scale {
        return true;
    }
    let p1 = pts[far_idx];
    let line_len = max_d2.sqrt();
    let tol = 1e-12 * line_len * scale;
    pts.iter().all(|&p| orient2d(p0, p1, p).abs() <= tol)
}

fn ring_scale(pts: &[[f64; 2]]) -> f64 {
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for p in pts {
        x_min = x_min.min(p[0]);
        x_max = x_max.max(p[0]);
        y_min = y_min.min(p[1]);
        y_max = y_max.max(p[1]);
    }
    (x_max - x_min).hypot(y_max - y_min)
}

fn check_ring_simple(pts: &[[f64; 2]], scale: f64) -> Result<(), SectionError> {
    let n = pts.len();
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let c = pts[(i + 2) % n];
        if adjacent_edges_fold_back(a, b, c, scale) {
            return Err(SectionError::SelfIntersecting);
        }
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            if segments_intersect(a, b, pts[j], pts[(j + 1) % n], scale) {
                return Err(SectionError::SelfIntersecting);
            }
        }
    }
    Ok(())
}

fn check_rings_disjoint(a: &[[f64; 2]], b: &[[f64; 2]], scale: f64) -> Result<(), SectionError> {
    let na = a.len();
    let nb = b.len();
    for i in 0..na {
        let p0 = a[i];
        let p1 = a[(i + 1) % na];
        for j in 0..nb {
            let q0 = b[j];
            let q1 = b[(j + 1) % nb];
            if segments_intersect(p0, p1, q0, q1, scale) {
                return Err(SectionError::SelfIntersecting);
            }
        }
    }
    Ok(())
}

/// Ray-casting point-in-polygon test for a point known not to lie on the ring boundary.
fn point_in_ring(point: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let [px, py] = point;
    let mut inside = false;
    let n = ring.len();
    for i in 0..n {
        let [x0, y0] = ring[i];
        let [x1, y1] = ring[(i + 1) % n];
        if (y0 > py) != (y1 > py) {
            let x_intersect = x0 + (py - y0) * (x1 - x0) / (y1 - y0);
            if px < x_intersect {
                inside = !inside;
            }
        }
    }
    inside
}

struct PolygonIntegrals {
    area: f64,
    qy: f64,
    qx: f64,
    ixx0: f64,
    iyy0: f64,
    ixy0: f64,
}

fn signed_area(pts: &[[f64; 2]]) -> f64 {
    let n = pts.len();
    let mut sum = 0.0;
    for i in 0..n {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % n];
        sum += p0[0] * p1[1] - p1[0] * p0[1];
    }
    0.5 * sum
}

fn integrate_ring(pts: &[[f64; 2]]) -> PolygonIntegrals {
    let n = pts.len();
    let mut area2 = 0.0;
    let mut qy6 = 0.0;
    let mut qx6 = 0.0;
    let mut ixx12 = 0.0;
    let mut iyy12 = 0.0;
    let mut ixy24 = 0.0;

    for i in 0..n {
        let [x0, y0] = pts[i];
        let [x1, y1] = pts[(i + 1) % n];
        let cross = x0 * y1 - x1 * y0;
        area2 += cross;
        qy6 += (x0 + x1) * cross;
        qx6 += (y0 + y1) * cross;
        ixx12 += (y0 * y0 + y0 * y1 + y1 * y1) * cross;
        iyy12 += (x0 * x0 + x0 * x1 + x1 * x1) * cross;
        ixy24 += (x0 * y1 + 2.0 * x0 * y0 + 2.0 * x1 * y1 + x1 * y0) * cross;
    }

    PolygonIntegrals {
        area: area2 / 2.0,
        qy: qy6 / 6.0,
        qx: qx6 / 6.0,
        ixx0: ixx12 / 12.0,
        iyy0: iyy12 / 12.0,
        ixy0: ixy24 / 24.0,
    }
}

fn validate_and_shift_ring(
    raw: &[[f64; 2]],
    ref_x: f64,
    ref_y: f64,
    want_ccw: bool,
) -> Result<Vec<[f64; 2]>, SectionError> {
    if raw.len() < 3 {
        return Err(SectionError::TooFewVertices);
    }
    if !raw.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
        return Err(SectionError::NonFinite);
    }

    let mut ring: Vec<[f64; 2]> = raw.iter().map(|p| [p[0] - ref_x, p[1] - ref_y]).collect();
    if ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
    if ring.len() < 3 {
        return Err(SectionError::TooFewVertices);
    }
    if !ring.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
        return Err(SectionError::NonFinite);
    }

    let scale = ring_scale(&ring);
    if !scale.is_finite() {
        return Err(SectionError::NonFinite);
    }
    if scale == 0.0 || is_collinear_ring(&ring, scale) {
        return Err(SectionError::ZeroArea);
    }

    check_ring_simple(&ring, scale)?;

    let a = signed_area(&ring);
    if !a.is_finite() {
        return Err(SectionError::NonFinite);
    }
    if a.abs() <= 1e-13 * scale * scale {
        return Err(SectionError::ZeroArea);
    }

    if (want_ccw && a < 0.0) || (!want_ccw && a > 0.0) {
        ring.reverse();
    }

    Ok(ring)
}

/// Computes cross-section properties for a simple polygon `outer` with zero or more
/// interior `holes` using Green's theorem.
///
/// - Input contour orientations may be clockwise or counterclockwise; `outer` is
///   normalized to CCW and each hole is normalized to CW before integration.
/// - Results are invariant to vertex start index and contour winding order.
/// - A closed contour repeating its first vertex at the end is accepted.
/// - `j_approx` is reported as the polar moment of inertia `ixx + iyy`, which is exact
///   for solid circular and concentric annular shapes and an upper bound otherwise.
pub fn from_polygon(outer: &[[f64; 2]], holes: &[Vec<[f64; 2]>]) -> Result<Section, SectionError> {
    if outer.len() < 3 {
        return Err(SectionError::TooFewVertices);
    }
    if !outer.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
        return Err(SectionError::NonFinite);
    }

    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for p in outer {
        x_min = x_min.min(p[0]);
        x_max = x_max.max(p[0]);
        y_min = y_min.min(p[1]);
        y_max = y_max.max(p[1]);
    }

    // Overflow-safe midpoint shift keeps large offsets numerically accurate and
    // preserves invariance under vertex start-index rotation and winding order.
    let ref_x = 0.5 * x_min + 0.5 * x_max;
    let ref_y = 0.5 * y_min + 0.5 * y_max;
    if !ref_x.is_finite() || !ref_y.is_finite() {
        return Err(SectionError::NonFinite);
    }

    let outer_ring = validate_and_shift_ring(outer, ref_x, ref_y, true)?;
    let outer_scale = ring_scale(&outer_ring);

    let mut hole_rings: Vec<Vec<[f64; 2]>> = Vec::with_capacity(holes.len());
    for hole in holes {
        let hole_ring = validate_and_shift_ring(hole, ref_x, ref_y, false)?;
        let pair_scale = outer_scale.max(ring_scale(&hole_ring));
        check_rings_disjoint(&outer_ring, &hole_ring, pair_scale)?;
        if !point_in_ring(hole_ring[0], &outer_ring) {
            return Err(SectionError::InvalidDimension);
        }
        for existing in &hole_rings {
            let s = ring_scale(existing).max(ring_scale(&hole_ring));
            check_rings_disjoint(existing, &hole_ring, s)?;
            if point_in_ring(hole_ring[0], existing) || point_in_ring(existing[0], &hole_ring) {
                return Err(SectionError::InvalidDimension);
            }
        }
        hole_rings.push(hole_ring);
    }

    let mut total = integrate_ring(&outer_ring);
    for hole_ring in &hole_rings {
        let hi = integrate_ring(hole_ring);
        total.area += hi.area;
        total.qy += hi.qy;
        total.qx += hi.qx;
        total.ixx0 += hi.ixx0;
        total.iyy0 += hi.iyy0;
        total.ixy0 += hi.ixy0;
    }

    let vals = [
        total.area, total.qy, total.qx, total.ixx0, total.iyy0, total.ixy0,
    ];
    if !vals.iter().all(|v| v.is_finite()) {
        return Err(SectionError::NonFinite);
    }
    if total.area <= 1e-13 * outer_scale * outer_scale {
        return Err(SectionError::ZeroArea);
    }

    let lcx = total.qy / total.area;
    let lcy = total.qx / total.area;
    let cx = ref_x + lcx;
    let cy = ref_y + lcy;

    let ixx = total.ixx0 - total.area * lcy * lcy;
    let iyy = total.iyy0 - total.area * lcx * lcx;
    let ixy = total.ixy0 - total.area * lcx * lcy;
    let j_approx = ixx + iyy;

    finalize_section(
        total.area, cx, cy, ixx, iyy, ixy, j_approx, x_min, x_max, y_min, y_max,
    )
}
