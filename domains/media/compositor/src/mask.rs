//! Pure-Rust rotoscoping & matte masks: closed polygon and cubic-Bezier spline contours,
//! signed-distance anti-aliasing and feathering, invert, opacity, projective [`Homography`]
//! warping, and alpha matte application.

use crate::image::{ImageError, ImageRgba};
use crate::tracker::Homography;

/// Maximum contour vertex count accepted by [`RotoContour::validate`].
pub const MAX_CONTOUR_VERTICES: usize = 65_536;
/// Maximum feather width in destination pixels.
pub const MAX_FEATHER_PX: f32 = 512.0;
/// Maximum mask raster dimension per axis.
pub const MAX_MASK_DIM: usize = 16_384;
/// Default cubic-Bezier flattening tolerance in pixels.
pub const DEFAULT_BEZIER_FLATNESS: f64 = 0.025;

const MAX_BEZIER_SUBDIV_DEPTH: u32 = 12;

/// Control point on a closed cubic-Bezier spline contour.
///
/// Segment `i` runs from `vertices[i].point` through `vertices[i].handle_out` and
/// `vertices[(i + 1) % n].handle_in` to `vertices[(i + 1) % n].point`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BezierVertex {
    pub point: [f64; 2],
    pub handle_in: [f64; 2],
    pub handle_out: [f64; 2],
}

impl BezierVertex {
    /// Creates a sharp corner vertex whose handles coincide with the anchor point.
    #[must_use]
    pub const fn corner(x: f64, y: f64) -> Self {
        let p = [x, y];
        Self {
            point: p,
            handle_in: p,
            handle_out: p,
        }
    }

    /// Creates a vertex with explicit absolute incoming and outgoing handle positions.
    #[must_use]
    pub const fn smooth(point: [f64; 2], handle_in: [f64; 2], handle_out: [f64; 2]) -> Self {
        Self {
            point,
            handle_in,
            handle_out,
        }
    }

    /// Creates a C1-smooth vertex with symmetric handles `point - tangent` and `point + tangent`.
    #[must_use]
    pub fn symmetric(point: [f64; 2], tangent: [f64; 2]) -> Self {
        Self {
            point,
            handle_in: [point[0] - tangent[0], point[1] - tangent[1]],
            handle_out: [point[0] + tangent[0], point[1] + tangent[1]],
        }
    }

    #[must_use]
    pub fn is_finite(&self) -> bool {
        self.point[0].is_finite()
            && self.point[1].is_finite()
            && self.handle_in[0].is_finite()
            && self.handle_in[1].is_finite()
            && self.handle_out[0].is_finite()
            && self.handle_out[1].is_finite()
    }
}

/// Closed 2D vector contour in pixel coordinates (matching compositor `(x, y)` pixel centers).
#[derive(Debug, Clone, PartialEq)]
pub enum RotoContour {
    /// Closed polygon with at least 3 vertices.
    Polygon(Vec<[f64; 2]>),
    /// Closed cubic-Bezier spline with at least 2 anchor vertices.
    CubicBezier(Vec<BezierVertex>),
}

impl RotoContour {
    #[must_use]
    pub fn polygon(points: Vec<[f64; 2]>) -> Self {
        Self::Polygon(points)
    }

    #[must_use]
    pub fn cubic_bezier(vertices: Vec<BezierVertex>) -> Self {
        Self::CubicBezier(vertices)
    }

    /// Constructs a closed axis-aligned rectangular polygon `[x0, x0 + width] x [y0, y0 + height]`.
    #[must_use]
    pub fn rectangle(x0: f64, y0: f64, width: f64, height: f64) -> Self {
        Self::Polygon(vec![
            [x0, y0],
            [x0 + width, y0],
            [x0 + width, y0 + height],
            [x0, y0 + height],
        ])
    }

    /// Constructs a standard 4-anchor cubic-Bezier ellipse approximation (`kappa = 4*(sqrt(2)-1)/3`).
    #[must_use]
    pub fn ellipse_bezier(cx: f64, cy: f64, rx: f64, ry: f64) -> Self {
        // Exact optimal 4-segment cubic Bezier circle constant (~0.027% area accuracy).
        let kappa = 4.0 * (2.0_f64.sqrt() - 1.0) / 3.0;
        let kx = rx * kappa;
        let ky = ry * kappa;
        Self::CubicBezier(vec![
            BezierVertex::smooth([cx + rx, cy], [cx + rx, cy - ky], [cx + rx, cy + ky]),
            BezierVertex::smooth([cx, cy + ry], [cx + kx, cy + ry], [cx - kx, cy + ry]),
            BezierVertex::smooth([cx - rx, cy], [cx - rx, cy + ky], [cx - rx, cy - ky]),
            BezierVertex::smooth([cx, cy - ry], [cx - kx, cy - ry], [cx + kx, cy - ry]),
        ])
    }

    /// Constructs a standard 4-anchor cubic-Bezier circle approximation centered at `(cx, cy)`.
    #[must_use]
    pub fn circle_bezier(cx: f64, cy: f64, radius: f64) -> Self {
        Self::ellipse_bezier(cx, cy, radius, radius)
    }

    /// Validates vertex counts and finiteness of all coordinates.
    pub fn validate(&self) -> Result<(), ImageError> {
        match self {
            Self::Polygon(pts) => {
                if pts.len() < 3 || pts.len() > MAX_CONTOUR_VERTICES {
                    return Err(ImageError::InvalidValue);
                }
                if pts.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
                    return Err(ImageError::InvalidValue);
                }
                Ok(())
            }
            Self::CubicBezier(verts) => {
                if verts.len() < 2 || verts.len() > MAX_CONTOUR_VERTICES {
                    return Err(ImageError::InvalidValue);
                }
                if verts.iter().any(|v| !v.is_finite()) {
                    return Err(ImageError::InvalidValue);
                }
                Ok(())
            }
        }
    }

    /// Flattens this contour into a closed polyline within `flatness` pixels of the exact curve.
    pub fn flatten(&self, flatness: f64) -> Result<Vec<[f64; 2]>, ImageError> {
        self.validate()?;
        if !flatness.is_finite() || flatness <= 0.0 {
            return Err(ImageError::InvalidValue);
        }
        match self {
            Self::Polygon(pts) => Ok(pts.clone()),
            Self::CubicBezier(verts) => {
                let n = verts.len();
                let tol_sq_16 = 16.0 * flatness * flatness;
                let mut out = Vec::with_capacity(n * 8);
                for i in 0..n {
                    let a = verts[i];
                    let b = verts[(i + 1) % n];
                    out.push(a.point);
                    flatten_cubic_segment(
                        a.point,
                        a.handle_out,
                        b.handle_in,
                        b.point,
                        tol_sq_16,
                        0,
                        &mut out,
                    );
                }
                Ok(out)
            }
        }
    }
}

fn flatten_cubic_segment(
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    p3: [f64; 2],
    tol_sq_16: f64,
    depth: u32,
    out: &mut Vec<[f64; 2]>,
) {
    // Hain/Wang exact upper bound: 16 * max_t ||B(t) - L(t)||^2 <= max(ux^2, vx^2) + max(uy^2, vy^2).
    let ux = 3.0 * p1[0] - 2.0 * p0[0] - p3[0];
    let uy = 3.0 * p1[1] - 2.0 * p0[1] - p3[1];
    let vx = 3.0 * p2[0] - 2.0 * p3[0] - p0[0];
    let vy = 3.0 * p2[1] - 2.0 * p3[1] - p0[1];
    let err_sq_16 = (ux * ux).max(vx * vx) + (uy * uy).max(vy * vy);
    if err_sq_16 <= tol_sq_16 || depth >= MAX_BEZIER_SUBDIV_DEPTH {
        return;
    }

    // de Casteljau midpoint split.
    let m01 = midpoint(p0, p1);
    let m12 = midpoint(p1, p2);
    let m23 = midpoint(p2, p3);
    let m012 = midpoint(m01, m12);
    let m123 = midpoint(m12, m23);
    let mid = midpoint(m012, m123);

    flatten_cubic_segment(p0, m01, m012, mid, tol_sq_16, depth + 1, out);
    out.push(mid);
    flatten_cubic_segment(mid, m123, m23, p3, tol_sq_16, depth + 1, out);
}

#[inline]
fn midpoint(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])]
}

/// Rotoscoping matte mask backed by a closed polygon or cubic-Bezier contour with
/// signed-distance anti-aliasing/feathering, invert, opacity, and planar [`Homography`] warp.
#[derive(Debug, Clone, PartialEq)]
pub struct RotoMask {
    pub contour: RotoContour,
    /// Soft-edge feather width in destination pixels (`0.0..=512.0`).
    /// `0.0` produces a symmetric 1 px anti-aliased edge; larger values ramp smoothly
    /// across `[-feather/2, +feather/2]` around the contour boundary.
    pub feather: f32,
    /// When `true`, complements the matte (`1.0 - cov`) before applying `opacity`.
    pub invert: bool,
    /// Global matte opacity multiplier in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Forward projective warp applied to the contour (e.g. from planar tracking).
    pub homography: Homography,
}

impl RotoMask {
    #[must_use]
    pub fn new(contour: RotoContour) -> Self {
        Self {
            contour,
            feather: 0.0,
            invert: false,
            opacity: 1.0,
            homography: Homography::identity(),
        }
    }

    #[must_use]
    pub fn with_feather(mut self, feather: f32) -> Self {
        self.feather = feather;
        self
    }

    #[must_use]
    pub fn with_invert(mut self, invert: bool) -> Self {
        self.invert = invert;
        self
    }

    #[must_use]
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    #[must_use]
    pub fn with_homography(mut self, homography: Homography) -> Self {
        self.homography = homography;
        self
    }

    /// Returns a copy whose homography is `homography * self.homography`.
    #[must_use]
    pub fn compose_homography(&self, homography: &Homography) -> Option<Self> {
        let composed = homography.compose(&self.homography)?;
        let _ = composed.inverse()?;
        Some(Self {
            contour: self.contour.clone(),
            feather: self.feather,
            invert: self.invert,
            opacity: self.opacity,
            homography: composed,
        })
    }

    /// Validates contour geometry, feather range, opacity range, and homography invertibility.
    pub fn validate(&self) -> Result<(), ImageError> {
        self.contour.validate()?;
        if !self.feather.is_finite() || !(0.0..=MAX_FEATHER_PX).contains(&self.feather) {
            return Err(ImageError::InvalidValue);
        }
        if !self.opacity.is_finite() || !(0.0..=1.0).contains(&self.opacity) {
            return Err(ImageError::InvalidValue);
        }
        if !self.homography.is_finite() || self.homography.inverse().is_none() {
            return Err(ImageError::InvalidValue);
        }
        Ok(())
    }

    /// Rasterizes the mask into a single-channel matte (`width * height` values in `[0.0, 1.0]`).
    pub fn rasterize_matte(&self, width: usize, height: usize) -> Result<Vec<f32>, ImageError> {
        validate_mask_dims(width, height)?;
        self.validate()?;

        let mut poly = self.contour.flatten(DEFAULT_BEZIER_FLATNESS)?;
        if self.homography != Homography::identity() {
            for pt in &mut poly {
                *pt = self
                    .homography
                    .transform_point(pt[0], pt[1])
                    .ok_or(ImageError::InvalidValue)?;
            }
        }

        let edges = build_edges(&poly);
        let count = width
            .checked_mul(height)
            .ok_or(ImageError::InvalidDimensions)?;
        let outside_val = if self.invert { self.opacity } else { 0.0 };
        if edges.is_empty() {
            return Ok(vec![outside_val; count]);
        }

        let hw = (0.5 * f64::from(self.feather)).max(0.5);
        let inv_2hw = 1.0 / (2.0 * hw);

        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &[x, y] in &poly {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        let bx0 = ((min_x - hw).floor() as isize).clamp(0, width as isize) as usize;
        let bx1 = ((max_x + hw).ceil() as isize + 1).clamp(0, width as isize) as usize;
        let by0 = ((min_y - hw).floor() as isize).clamp(0, height as isize) as usize;
        let by1 = ((max_y + hw).ceil() as isize + 1).clamp(0, height as isize) as usize;

        let mut out = vec![outside_val; count];
        for y in by0..by1 {
            let py = y as f64;
            let row = y * width;
            for x in bx0..bx1 {
                let px = x as f64;
                let sd = signed_distance_to_edges(px, py, &edges);
                let u = ((hw - sd) * inv_2hw).clamp(0.0, 1.0);
                let cov = (u * u * (3.0 - 2.0 * u)) as f32;
                let matte = if self.invert { 1.0 - cov } else { cov };
                out[row + x] = (matte * self.opacity).clamp(0.0, 1.0);
            }
        }
        Ok(out)
    }

    /// Rasterizes the mask into an [`ImageRgba`] where every pixel is `[m, m, m, m]`.
    pub fn rasterize_rgba(&self, width: usize, height: usize) -> Result<ImageRgba, ImageError> {
        let matte = self.rasterize_matte(width, height)?;
        let pixels = matte.into_iter().map(|m| [m, m, m, m]).collect();
        Ok(ImageRgba {
            width,
            height,
            pixels,
        })
    }

    /// Computes total rasterized matte area (`sum_x,y matte(x, y)`).
    pub fn matte_area(&self, width: usize, height: usize) -> Result<f64, ImageError> {
        let matte = self.rasterize_matte(width, height)?;
        Ok(matte.into_iter().map(f64::from).sum())
    }

    /// Computes matte-weighted centroid `[cx, cy]` in pixel coordinates, or `None` if area is zero.
    pub fn matte_centroid(
        &self,
        width: usize,
        height: usize,
    ) -> Result<Option<[f64; 2]>, ImageError> {
        let matte = self.rasterize_matte(width, height)?;
        let mut sum_w = 0.0_f64;
        let mut sum_x = 0.0_f64;
        let mut sum_y = 0.0_f64;
        for y in 0..height {
            let row = y * width;
            let yf = y as f64;
            for x in 0..width {
                let w = f64::from(matte[row + x]);
                sum_w += w;
                sum_x += w * x as f64;
                sum_y += w * yf;
            }
        }
        if sum_w <= 1e-12 {
            return Ok(None);
        }
        Ok(Some([sum_x / sum_w, sum_y / sum_w]))
    }
}

/// How [`apply_mask`] / [`crate::CompOp::ApplyMask`] modulates the input image's alpha channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaskMode {
    /// Multiply input alpha by the mask matte (`alpha_out = input.a * mask`).
    #[default]
    Multiply,
    /// Replace input alpha with the mask matte (`alpha_out = mask`).
    Replace,
    /// Holdout / stencil out the masked region (`alpha_out = input.a * (1.0 - mask)`).
    Holdout,
}

/// Rasterizes `mask` into an [`ImageRgba`] (`[m, m, m, m]` per pixel).
pub fn rasterize_roto_mask(
    width: usize,
    height: usize,
    mask: &RotoMask,
) -> Result<ImageRgba, ImageError> {
    mask.rasterize_rgba(width, height)
}

/// Modulates `input`'s alpha channel using `mask`'s alpha matte while preserving linear HDR RGB.
pub fn apply_mask(
    input: &ImageRgba,
    mask: &ImageRgba,
    mode: MaskMode,
    invert: bool,
    mix: f32,
) -> Result<ImageRgba, ImageError> {
    input.validate()?;
    mask.validate()?;
    if input.width != mask.width || input.height != mask.height {
        return Err(ImageError::InvalidDimensions);
    }
    if !mix.is_finite() || !(0.0..=1.0).contains(&mix) {
        return Err(ImageError::InvalidValue);
    }
    let pixels = input
        .pixels
        .iter()
        .zip(mask.pixels.iter())
        .map(|(&src, &msk)| {
            let raw_m = msk[3].clamp(0.0, 1.0);
            let m = if invert { 1.0 - raw_m } else { raw_m };
            let target_a = match mode {
                MaskMode::Multiply => src[3] * m,
                MaskMode::Replace => m,
                MaskMode::Holdout => src[3] * (1.0 - m),
            };
            let out_a = (src[3] * (1.0 - mix) + target_a * mix).clamp(0.0, 1.0);
            [src[0], src[1], src[2], out_a]
        })
        .collect();
    Ok(ImageRgba {
        width: input.width,
        height: input.height,
        pixels,
    })
}

pub(crate) fn validate_mask_dims(width: usize, height: usize) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width > MAX_MASK_DIM || height > MAX_MASK_DIM {
        return Err(ImageError::InvalidDimensions);
    }
    let count = width
        .checked_mul(height)
        .ok_or(ImageError::InvalidDimensions)?;
    if count > isize::MAX as usize / size_of::<[f32; 4]>() {
        return Err(ImageError::InvalidDimensions);
    }
    Ok(())
}

struct PolyEdge {
    ax: f64,
    ay: f64,
    by: f64,
    ex: f64,
    ey: f64,
    inv_len_sq: f64,
}

fn build_edges(poly: &[[f64; 2]]) -> Vec<PolyEdge> {
    let n = poly.len();
    let mut edges = Vec::with_capacity(n);
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let ex = b[0] - a[0];
        let ey = b[1] - a[1];
        let len_sq = ex * ex + ey * ey;
        if len_sq <= 1e-24 {
            continue;
        }
        edges.push(PolyEdge {
            ax: a[0],
            ay: a[1],
            by: b[1],
            ex,
            ey,
            inv_len_sq: 1.0 / len_sq,
        });
    }
    edges
}

/// Computes exact signed Euclidean distance to a closed polygon (`< 0` inside, `> 0` outside)
/// using Sunday's non-zero winding rule (invariant to CW vs CCW winding).
#[inline]
fn signed_distance_to_edges(px: f64, py: f64, edges: &[PolyEdge]) -> f64 {
    let mut min_dist_sq = f64::INFINITY;
    let mut winding = 0_i32;
    for e in edges {
        let rx = px - e.ax;
        let ry = py - e.ay;
        let t = ((rx * e.ex + ry * e.ey) * e.inv_len_sq).clamp(0.0, 1.0);
        let dx = rx - t * e.ex;
        let dy = ry - t * e.ey;
        let d2 = dx * dx + dy * dy;
        if d2 < min_dist_sq {
            min_dist_sq = d2;
        }

        if e.ay <= py {
            if e.by > py && (e.ex * ry - rx * e.ey) > 0.0 {
                winding += 1;
            }
        } else if e.by <= py && (e.ex * ry - rx * e.ey) < 0.0 {
            winding -= 1;
        }
    }
    let dist = min_dist_sq.sqrt();
    if winding != 0 { -dist } else { dist }
}
