//! Pure-Rust rotoscoping & matte masks: closed polygon and cubic-Bezier spline contours,
//! signed-distance anti-aliasing and feathering, invert, opacity, projective [`Homography`]
//! warping, and alpha matte application.

use crate::image::{ImageError, ImageRgba};
use crate::tracker::Homography;

/// Maximum contour vertex count accepted by [`RotoContour::validate`].
pub const MAX_CONTOUR_VERTICES: usize = 16_384;
/// Maximum total polyline points produced by [`RotoContour::flatten`].
pub const MAX_FLATTENED_POINTS: usize = 32_768;
/// Maximum rasterization work budget (active edge-row visits + pixel-edge distance checks).
pub const MAX_RASTER_WORK_OPS: usize = 64_000_000;
/// Maximum feather width in destination pixels.
pub const MAX_FEATHER_PX: f32 = 512.0;
/// Maximum mask raster dimension per axis (aligned with compositor `max_dim = 4096`).
pub const MAX_MASK_DIM: usize = 4_096;
/// Maximum pixels in a single mask raster (`4096 * 4096`).
pub const MAX_MASK_PIXELS: usize = MAX_MASK_DIM * MAX_MASK_DIM;
/// Default cubic-Bezier flattening tolerance in pixels.
pub const DEFAULT_BEZIER_FLATNESS: f64 = 0.025;

const MAX_BEZIER_SUBDIV_DEPTH: u32 = 12;
/// Coordinate magnitude ceiling so quadratic edge distance math cannot overflow `f64`.
const MAX_ABS_COORD: f64 = 1.0e12;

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
    ///
    /// Fails closed with [`ImageError::InvalidValue`] if flattening would exceed
    /// [`MAX_FLATTENED_POINTS`] or cannot satisfy `flatness` within the subdivision depth limit.
    pub fn flatten(&self, flatness: f64) -> Result<Vec<[f64; 2]>, ImageError> {
        self.validate()?;
        if !flatness.is_finite() || flatness <= 0.0 {
            return Err(ImageError::InvalidValue);
        }
        match self {
            Self::Polygon(pts) => {
                if pts.len() > MAX_FLATTENED_POINTS {
                    return Err(ImageError::InvalidValue);
                }
                Ok(pts.clone())
            }
            Self::CubicBezier(verts) => {
                let n = verts.len();
                if n > MAX_FLATTENED_POINTS {
                    return Err(ImageError::InvalidValue);
                }
                let tol_sq_16 = 16.0 * flatness * flatness;
                if !tol_sq_16.is_finite() {
                    return Err(ImageError::InvalidValue);
                }
                let mut out = Vec::with_capacity(n.saturating_mul(8).min(MAX_FLATTENED_POINTS));
                for i in 0..n {
                    let a = verts[i];
                    let b = verts[(i + 1) % n];
                    if out.len() >= MAX_FLATTENED_POINTS {
                        return Err(ImageError::InvalidValue);
                    }
                    out.push(a.point);
                    flatten_cubic_segment(
                        a.point,
                        a.handle_out,
                        b.handle_in,
                        b.point,
                        tol_sq_16,
                        0,
                        &mut out,
                    )?;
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
) -> Result<(), ImageError> {
    // Hain/Wang exact upper bound: 16 * max_t ||B(t) - L(t)||^2 <= max(ux^2, vx^2) + max(uy^2, vy^2).
    let ux = 3.0 * p1[0] - 2.0 * p0[0] - p3[0];
    let uy = 3.0 * p1[1] - 2.0 * p0[1] - p3[1];
    let vx = 3.0 * p2[0] - 2.0 * p3[0] - p0[0];
    let vy = 3.0 * p2[1] - 2.0 * p3[1] - p0[1];
    let err_sq_16 = (ux * ux).max(vx * vx) + (uy * uy).max(vy * vy);
    if !err_sq_16.is_finite() {
        return Err(ImageError::InvalidValue);
    }
    if err_sq_16 <= tol_sq_16 {
        return Ok(());
    }
    if depth >= MAX_BEZIER_SUBDIV_DEPTH {
        // Fail closed rather than silently stopping subdivision with unmet flatness tolerance.
        return Err(ImageError::InvalidValue);
    }

    // de Casteljau midpoint split.
    let m01 = midpoint(p0, p1);
    let m12 = midpoint(p1, p2);
    let m23 = midpoint(p2, p3);
    let m012 = midpoint(m01, m12);
    let m123 = midpoint(m12, m23);
    let mid = midpoint(m012, m123);
    if !mid[0].is_finite() || !mid[1].is_finite() {
        return Err(ImageError::InvalidValue);
    }

    flatten_cubic_segment(p0, m01, m012, mid, tol_sq_16, depth + 1, out)?;
    if out.len() >= MAX_FLATTENED_POINTS {
        return Err(ImageError::InvalidValue);
    }
    out.push(mid);
    flatten_cubic_segment(mid, m123, m23, p3, tol_sq_16, depth + 1, out)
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
                let transformed = self
                    .homography
                    .transform_point(pt[0], pt[1])
                    .ok_or(ImageError::InvalidValue)?;
                if !transformed[0].is_finite()
                    || !transformed[1].is_finite()
                    || transformed[0].abs() > MAX_ABS_COORD
                    || transformed[1].abs() > MAX_ABS_COORD
                {
                    return Err(ImageError::InvalidValue);
                }
                *pt = transformed;
            }
        } else {
            for &[x, y] in &poly {
                if !x.is_finite()
                    || !y.is_finite()
                    || x.abs() > MAX_ABS_COORD
                    || y.abs() > MAX_ABS_COORD
                {
                    return Err(ImageError::InvalidValue);
                }
            }
        }

        let hw = (0.5 * f64::from(self.feather)).max(0.5);
        let hw_sq = hw * hw;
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

        let count = width
            .checked_mul(height)
            .ok_or(ImageError::InvalidDimensions)?;
        let outside_val = if self.invert { self.opacity } else { 0.0 };
        if bx0 >= bx1 || by0 >= by1 {
            return Ok(vec![outside_val; count]);
        }

        let edges = build_edges(&poly, hw, by0, by1)?;
        if edges.is_empty() {
            return Ok(vec![outside_val; count]);
        }

        // Pre-check work budget in O(edges) before allocating the raster buffer.
        let bw = bx1 - bx0;
        let mut est_work: usize = 0;
        let mut edge_order = Vec::with_capacity(edges.len());
        for (idx, e) in edges.iter().enumerate() {
            let rows = e.ey1.saturating_sub(e.ey0);
            if rows == 0 {
                continue;
            }
            let dist_per_row = if e.max_x + hw < bx0 as f64 || e.min_x - hw > bx1 as f64 {
                0
            } else {
                let span_x = e.ex.abs();
                let span_y = e.ey.abs();
                let approx_band_w = if span_y <= 1e-12 {
                    span_x + 2.0 * hw + 2.0
                } else {
                    ((span_x / span_y) * (2.0 * hw)).min(span_x) + 2.0 * hw + 2.0
                };
                (approx_band_w.ceil() as usize).min(bw)
            };
            let edge_work = rows.saturating_mul(1usize.saturating_add(dist_per_row));
            est_work = est_work.saturating_add(edge_work);
            if est_work > MAX_RASTER_WORK_OPS {
                return Err(ImageError::InvalidValue);
            }
            edge_order.push(idx);
        }
        if edge_order.is_empty() {
            return Ok(vec![outside_val; count]);
        }
        edge_order.sort_unstable_by_key(|&idx| edges[idx].ey0);

        let mut out = vec![outside_val; count];
        let mut row_winding_diff = vec![0_i32; bw + 1];
        let mut row_min_dist_sq = vec![hw_sq; bw];
        let mut active: Vec<usize> = Vec::new();
        let mut next_edge = 0_usize;
        let mut work_ops: usize = 0;

        for y in by0..by1 {
            while next_edge < edge_order.len() && edges[edge_order[next_edge]].ey0 <= y {
                active.push(edge_order[next_edge]);
                next_edge += 1;
            }
            active.retain(|&idx| edges[idx].ey1 > y);

            row_winding_diff.fill(0);
            row_min_dist_sq.fill(hw_sq);

            let py = y as f64;
            for &idx in &active {
                let e = &edges[idx];
                work_ops = work_ops.saturating_add(1);
                if work_ops > MAX_RASTER_WORK_OPS {
                    return Err(ImageError::InvalidValue);
                }

                // 1. Exact Sunday non-zero winding contribution on scanline y.
                let ry = py - e.ay;
                if e.ay <= py {
                    if e.by > py {
                        let x_end = sunday_crossing_end_x(e, ry, true, bx0, bx1);
                        if x_end > bx0 {
                            row_winding_diff[0] += 1;
                            row_winding_diff[x_end - bx0] -= 1;
                        }
                    }
                } else if e.by <= py {
                    let x_end = sunday_crossing_end_x(e, ry, false, bx0, bx1);
                    if x_end > bx0 {
                        row_winding_diff[0] -= 1;
                        row_winding_diff[x_end - bx0] += 1;
                    }
                }

                // 2. Tight per-row horizontal distance-band interval within `hw` of edge `e`.
                if e.max_x + hw < bx0 as f64 || e.min_x - hw > bx1 as f64 {
                    continue;
                }
                let (x_lo, x_hi) = if e.ey.abs() <= 1e-12 {
                    if ry.abs() > hw {
                        continue;
                    }
                    (e.min_x - hw, e.max_x + hw)
                } else {
                    let t0 = (ry - hw) / e.ey;
                    let t1 = (ry + hw) / e.ey;
                    let t_min = t0.min(t1);
                    let t_max = t0.max(t1);
                    if t_max < 0.0 || t_min > 1.0 {
                        continue;
                    }
                    let t_lo = t_min.max(0.0);
                    let t_hi = t_max.min(1.0);
                    let xa = e.ax + t_lo * e.ex;
                    let xb = e.ax + t_hi * e.ex;
                    (xa.min(xb) - hw, xa.max(xb) + hw)
                };
                if x_hi < bx0 as f64 || x_lo > bx1 as f64 {
                    continue;
                }
                let rx0 = (x_lo.floor() as isize).clamp(bx0 as isize, bx1 as isize) as usize;
                let rx1 = (x_hi.ceil() as isize + 1).clamp(bx0 as isize, bx1 as isize) as usize;
                if rx0 >= rx1 {
                    continue;
                }
                work_ops = work_ops.saturating_add(rx1 - rx0);
                if work_ops > MAX_RASTER_WORK_OPS {
                    return Err(ImageError::InvalidValue);
                }
                for x in rx0..rx1 {
                    let rx = x as f64 - e.ax;
                    let t = ((rx * e.ex + ry * e.ey) * e.inv_len_sq).clamp(0.0, 1.0);
                    let dx = rx - t * e.ex;
                    let dy = ry - t * e.ey;
                    let d2 = dx * dx + dy * dy;
                    let slot = &mut row_min_dist_sq[x - bx0];
                    if d2 < *slot {
                        *slot = d2;
                    }
                }
            }

            let row = y * width;
            let mut winding = 0_i32;
            for i in 0..bw {
                winding += row_winding_diff[i];
                let dist = row_min_dist_sq[i].sqrt();
                let sd = if winding != 0 { -dist } else { dist };
                let u = ((hw - sd) * inv_2hw).clamp(0.0, 1.0);
                let cov = (u * u * (3.0 - 2.0 * u)) as f32;
                let matte = if self.invert { 1.0 - cov } else { cov };
                out[row + bx0 + i] = (matte * self.opacity).clamp(0.0, 1.0);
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
    if count > MAX_MASK_PIXELS || count > isize::MAX as usize / size_of::<[f32; 4]>() {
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
    min_x: f64,
    max_x: f64,
    ey0: usize,
    ey1: usize,
}

fn build_edges(
    poly: &[[f64; 2]],
    hw: f64,
    by0: usize,
    by1: usize,
) -> Result<Vec<PolyEdge>, ImageError> {
    let n = poly.len();
    let mut edges = Vec::with_capacity(n);
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let ex = b[0] - a[0];
        let ey = b[1] - a[1];
        let len_sq = ex * ex + ey * ey;
        if !len_sq.is_finite() {
            return Err(ImageError::InvalidValue);
        }
        if len_sq <= 1e-24 {
            continue;
        }
        let inv_len_sq = 1.0 / len_sq;
        if !inv_len_sq.is_finite() {
            return Err(ImageError::InvalidValue);
        }
        let edge_min_y = a[1].min(b[1]);
        let edge_max_y = a[1].max(b[1]);
        let ey0 = ((edge_min_y - hw).floor() as isize).clamp(by0 as isize, by1 as isize) as usize;
        let ey1 =
            ((edge_max_y + hw).ceil() as isize + 1).clamp(by0 as isize, by1 as isize) as usize;
        edges.push(PolyEdge {
            ax: a[0],
            ay: a[1],
            by: b[1],
            ex,
            ey,
            inv_len_sq,
            min_x: a[0].min(b[0]),
            max_x: a[0].max(b[0]),
            ey0,
            ey1,
        });
    }
    Ok(edges)
}

/// Returns `x_end` in `bx0..=bx1` such that Sunday's half-plane crossing predicate holds for
/// every integer `x` in `bx0..x_end` and fails for every `x` in `x_end..bx1`.
#[inline]
fn sunday_crossing_end_x(e: &PolyEdge, ry: f64, upward: bool, bx0: usize, bx1: usize) -> usize {
    let pred = |x: usize| -> bool {
        let cross = e.ex * ry - (x as f64 - e.ax) * e.ey;
        if upward { cross > 0.0 } else { cross < 0.0 }
    };
    let x_cross = e.ax + e.ex * (ry / e.ey);
    let mut x_end = if !x_cross.is_finite() || x_cross <= bx0 as f64 - 1.0 {
        bx0
    } else if x_cross >= bx1 as f64 + 1.0 {
        bx1
    } else {
        (x_cross.ceil() as isize).clamp(bx0 as isize, bx1 as isize) as usize
    };
    while x_end > bx0 && !pred(x_end - 1) {
        x_end -= 1;
    }
    while x_end < bx1 && pred(x_end) {
        x_end += 1;
    }
    x_end
}
