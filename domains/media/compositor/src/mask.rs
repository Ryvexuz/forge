//! Pure-Rust rotoscoping & matte masks: closed polygon and cubic-Bezier spline contours,
//! signed-distance anti-aliasing and feathering, invert, opacity, projective [`Homography`]
//! warping, and alpha matte application.

use crate::image::{ImageError, ImageRgba};
use crate::tracker::Homography;

/// Maximum contour vertex count accepted by [`RotoContour::validate`].
pub const MAX_CONTOUR_VERTICES: usize = 65_536;
/// Maximum total polyline points produced by [`RotoContour::flatten`].
pub const MAX_FLATTENED_POINTS: usize = 65_536;
/// Maximum rasterization distance work budget at a full `MAX_MASK_DIM x MAX_MASK_DIM` (8K)
/// canvas (`48 * MAX_MASK_PIXELS = 3_221_225_472`), scaling linearly with clamped-bbox pixels
/// so any valid contour at `MAX_FEATHER_PX` renders across a full 8K frame.
pub const MAX_RASTER_WORK_OPS: u64 = (MAX_MASK_PIXELS as u64) * (DIST_OPS_PER_PIXEL_BUDGET as u64);
/// Maximum feather width in destination pixels.
pub const MAX_FEATHER_PX: f32 = 512.0;
/// Maximum mask raster dimension per axis (aligned with `CompositorConfig`'s `max_dim <= 8192`).
pub const MAX_MASK_DIM: usize = 8_192;
/// Maximum pixels in a single mask raster (`8192 * 8192`).
pub const MAX_MASK_PIXELS: usize = MAX_MASK_DIM * MAX_MASK_DIM;
/// Default cubic-Bezier flattening tolerance in pixels.
pub const DEFAULT_BEZIER_FLATNESS: f64 = 0.025;

const MAX_BEZIER_SUBDIV_DEPTH: u32 = 12;
/// Coordinate magnitude ceiling so quadratic edge distance math cannot overflow `f64`.
const MAX_ABS_COORD: f64 = 1.0e12;
/// Tile side length (in pixels) for scanline winding strips and BVH distance culling.
const TILE_SIZE: usize = 16;
/// Maximum edges stored per BVH leaf node.
const BVH_LEAF_SIZE: usize = 4;
/// Maximum candidate edges for the direct per-tile fast loop before falling back to per-pixel BVH.
const TILE_FAST_LIMIT: usize = 12;
/// Average active winding edges per scanline row allowed before failing closed.
const MAX_WINDING_EDGES_PER_ROW: usize = 512;
/// Minimum scanline winding edge-row budget so small canvases with complex contours are never rejected.
const MIN_WINDING_WORK_BUDGET: usize = 262_144;
/// Per-pixel BVH distance-op allowance inside the clamped mask bounding box.
const DIST_OPS_PER_PIXEL_BUDGET: usize = 48;
/// Minimum distance-op budget so small canvases with dense contours are never rejected.
const MIN_DIST_WORK_BUDGET: usize = 16_000_000;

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
    /// Fails closed with [`ImageError::WorkBudgetExceeded`] if flattening would exceed
    /// [`MAX_FLATTENED_POINTS`] or cannot satisfy `flatness` within the subdivision depth limit,
    /// and with [`ImageError::InvalidValue`] if the contour or `flatness` is malformed/non-finite.
    pub fn flatten(&self, flatness: f64) -> Result<Vec<[f64; 2]>, ImageError> {
        self.validate()?;
        if !flatness.is_finite() || flatness <= 0.0 {
            return Err(ImageError::InvalidValue);
        }
        match self {
            Self::Polygon(pts) => {
                if pts.len() > MAX_FLATTENED_POINTS {
                    return Err(ImageError::WorkBudgetExceeded);
                }
                Ok(pts.clone())
            }
            Self::CubicBezier(verts) => {
                let n = verts.len();
                if n > MAX_FLATTENED_POINTS {
                    return Err(ImageError::WorkBudgetExceeded);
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
                        return Err(ImageError::WorkBudgetExceeded);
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
        return Err(ImageError::WorkBudgetExceeded);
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
        return Err(ImageError::WorkBudgetExceeded);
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
        let bx0 = (min_x - hw).floor().clamp(0.0, width as f64) as usize;
        let bx1 = ((max_x + hw).ceil() + 1.0).clamp(0.0, width as f64) as usize;
        let by0 = (min_y - hw).floor().clamp(0.0, height as f64) as usize;
        let by1 = ((max_y + hw).ceil() + 1.0).clamp(0.0, height as f64) as usize;

        let count = width
            .checked_mul(height)
            .ok_or(ImageError::InvalidDimensions)?;
        let outside_val = if self.invert { self.opacity } else { 0.0 };
        let inside_val = if self.invert { 0.0 } else { self.opacity };
        if bx0 >= bx1 || by0 >= by1 {
            return Ok(vec![outside_val; count]);
        }

        let edges = build_edges(&poly, by0, by1)?;
        if edges.is_empty() {
            return Ok(vec![outside_val; count]);
        }

        // 1. Pre-check scanline winding work in O(edges) before allocating the raster buffer.
        //    Unlike edge-splatting, winding spans only [edge_min_y..edge_max_y] (independent of hw).
        let bw = bx1 - bx0;
        let bh = by1 - by0;
        let max_winding_ops = bh
            .saturating_mul(MAX_WINDING_EDGES_PER_ROW)
            .max(MIN_WINDING_WORK_BUDGET);
        let mut est_winding_ops: usize = 0;
        let mut winding_order = Vec::with_capacity(edges.len());
        for (idx, e) in edges.iter().enumerate() {
            let rows = e.wy1.saturating_sub(e.wy0);
            if rows == 0 {
                continue;
            }
            est_winding_ops = est_winding_ops.saturating_add(rows);
            if est_winding_ops > max_winding_ops {
                return Err(ImageError::WorkBudgetExceeded);
            }
            winding_order.push(idx);
        }
        winding_order.sort_unstable_by_key(|&idx| edges[idx].wy0);

        // 2. Build exact 2D AABB BVH over edges within `hw` of the clamped viewport bounding box.
        let vx0 = bx0 as f64 - hw;
        let vx1 = (bx1 - 1) as f64 + hw;
        let vy0 = by0 as f64 - hw;
        let vy1 = (by1 - 1) as f64 + hw;
        let dist_edges: Vec<PolyEdge> = edges
            .iter()
            .filter(|e| e.max_x >= vx0 && e.min_x <= vx1 && e.max_y >= vy0 && e.min_y <= vy1)
            .copied()
            .collect();
        let bvh = EdgeBvh::build(dist_edges);

        // Distance work budget scales linearly with actual pixels in the clamped bounding box
        // up to `DIST_OPS_PER_PIXEL_BUDGET * MAX_MASK_PIXELS` at full 8K, so large-feather masks
        // (including high-perimeter splines at MAX_FEATHER_PX = 512) render on 1080p/4K/8K while
        // degenerate overlapping edge piles still fail closed with WorkBudgetExceeded.
        let max_work_ops = (bw as u64)
            .saturating_mul(bh as u64)
            .saturating_mul(DIST_OPS_PER_PIXEL_BUDGET as u64)
            .clamp(MIN_DIST_WORK_BUDGET as u64, MAX_RASTER_WORK_OPS);
        let mut work_ops = est_winding_ops as u64;

        // Winding work has already been checked above before allocating `out`. Note that `out`
        // (at most `MAX_MASK_PIXELS * 4` = 256 MiB at 8K) is allocated before distance-work checks
        // run, so memory remains strictly bounded even if the distance budget later trips.
        let mut out = vec![outside_val; count];
        let mut row_winding_diff = vec![0_i32; bw + 1];
        let mut strip_inside = vec![0_u8; TILE_SIZE * bw];
        let mut active_winding: Vec<usize> = Vec::new();
        let mut next_winding = 0_usize;
        let mut tile_candidates: Vec<usize> = Vec::with_capacity(TILE_FAST_LIMIT);

        let eval_matte = |inside: bool, min_d2: f64| -> f32 {
            if min_d2 >= hw_sq {
                return if inside { inside_val } else { outside_val };
            }
            let dist = min_d2.sqrt();
            let sd = if inside { -dist } else { dist };
            let u = ((hw - sd) * inv_2hw).clamp(0.0, 1.0);
            let cov = (u * u * (3.0 - 2.0 * u)) as f32;
            let matte = if self.invert { 1.0 - cov } else { cov };
            (matte * self.opacity).clamp(0.0, 1.0)
        };

        let mut ty0 = by0;
        while ty0 < by1 {
            let ty1 = (ty0 + TILE_SIZE).min(by1);
            let strip_h = ty1 - ty0;

            // Sweep exact Sunday non-zero winding across rows ty0..ty1.
            for local_y in 0..strip_h {
                let y = ty0 + local_y;
                while next_winding < winding_order.len()
                    && edges[winding_order[next_winding]].wy0 <= y
                {
                    active_winding.push(winding_order[next_winding]);
                    next_winding += 1;
                }
                active_winding.retain(|&idx| edges[idx].wy1 > y);

                row_winding_diff.fill(0);
                let py = y as f64;
                for &idx in &active_winding {
                    let e = &edges[idx];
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
                }

                let strip_row = &mut strip_inside[local_y * bw..(local_y + 1) * bw];
                let mut winding = 0_i32;
                for i in 0..bw {
                    winding += row_winding_diff[i];
                    strip_row[i] = u8::from(winding != 0);
                }
            }

            if bvh.is_empty() {
                // No contour edges lie within `hw` of the viewport bbox (e.g. fully enclosing mask).
                for local_y in 0..strip_h {
                    let row_off = (ty0 + local_y) * width + bx0;
                    let strip_row = &strip_inside[local_y * bw..(local_y + 1) * bw];
                    for i in 0..bw {
                        out[row_off + i] = if strip_row[i] != 0 {
                            inside_val
                        } else {
                            outside_val
                        };
                    }
                }
                ty0 = ty1;
                continue;
            }

            // Process 16x16 tiles along this strip with exact tile culling + BVH distance queries.
            let mut tx0 = bx0;
            while tx0 < bx1 {
                let tx1 = (tx0 + TILE_SIZE).min(bx1);
                let cx = 0.5 * ((tx0 + tx1 - 1) as f64);
                let cy = 0.5 * ((ty0 + ty1 - 1) as f64);
                let half_dx = 0.5 * ((tx1 - 1 - tx0) as f64);
                let half_dy = 0.5 * ((ty1 - 1 - ty0) as f64);
                // Strictly greater than max Euclidean distance from tile center to any pixel in tile.
                let r_tile = (half_dx * half_dx + half_dy * half_dy).sqrt() * (1.0 + 1e-12) + 1e-9;
                let search_r = hw + r_tile;
                let (d_center_sq, seed_edge) = bvh.nearest_dist_sq(
                    cx,
                    cy,
                    search_r * search_r,
                    usize::MAX,
                    &mut work_ops,
                    max_work_ops,
                )?;

                if seed_edge == usize::MAX {
                    // Every pixel in this tile has exact distance > hw from the entire contour.
                    for local_y in 0..strip_h {
                        let row_off = (ty0 + local_y) * width;
                        let strip_row = &strip_inside[local_y * bw..(local_y + 1) * bw];
                        for x in tx0..tx1 {
                            out[row_off + x] = if strip_row[x - bx0] != 0 {
                                inside_val
                            } else {
                                outside_val
                            };
                        }
                    }
                    tx0 = tx1;
                    continue;
                }

                let d_center = d_center_sq.sqrt();
                let d_tile_max = (d_center + r_tile).min(hw) + 1e-6;
                tile_candidates.clear();
                let fast_tile = bvh.collect_tile_edges(
                    tx0 as f64,
                    (tx1 - 1) as f64,
                    ty0 as f64,
                    (ty1 - 1) as f64,
                    d_tile_max * d_tile_max,
                    &mut tile_candidates,
                    &mut work_ops,
                    max_work_ops,
                )?;

                if fast_tile {
                    let tile_pixels = strip_h * (tx1 - tx0);
                    work_ops =
                        work_ops.saturating_add((tile_pixels * tile_candidates.len()) as u64);
                    if work_ops > max_work_ops {
                        return Err(ImageError::WorkBudgetExceeded);
                    }
                    for local_y in 0..strip_h {
                        let y = ty0 + local_y;
                        let py = y as f64;
                        let row_off = y * width;
                        let strip_row = &strip_inside[local_y * bw..(local_y + 1) * bw];
                        for x in tx0..tx1 {
                            let px = x as f64;
                            let mut min_d2 = hw_sq;
                            for &edge_idx in &tile_candidates {
                                let d2 = point_edge_dist_sq(px, py, &bvh.edges[edge_idx]);
                                if d2 < min_d2 {
                                    min_d2 = d2;
                                }
                            }
                            out[row_off + x] = eval_matte(strip_row[x - bx0] != 0, min_d2);
                        }
                    }
                } else {
                    let mut prev_edge = seed_edge;
                    for local_y in 0..strip_h {
                        let y = ty0 + local_y;
                        let py = y as f64;
                        let row_off = y * width;
                        let strip_row = &strip_inside[local_y * bw..(local_y + 1) * bw];
                        for x in tx0..tx1 {
                            let px = x as f64;
                            let seed_d2 = point_edge_dist_sq(px, py, &bvh.edges[prev_edge]);
                            work_ops = work_ops.saturating_add(1);
                            if work_ops > max_work_ops {
                                return Err(ImageError::WorkBudgetExceeded);
                            }
                            let init_d2 = seed_d2.min(hw_sq);
                            let (min_d2, win_edge) = bvh.nearest_dist_sq(
                                px,
                                py,
                                init_d2,
                                prev_edge,
                                &mut work_ops,
                                max_work_ops,
                            )?;
                            prev_edge = win_edge;
                            out[row_off + x] = eval_matte(strip_row[x - bx0] != 0, min_d2);
                        }
                    }
                }

                tx0 = tx1;
            }

            ty0 = ty1;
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
    apply_mask_slices(
        input.width,
        input.height,
        &input.pixels,
        mask.width,
        mask.height,
        &mask.pixels,
        mode,
        invert,
        mix,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_mask_slices(
    width: usize,
    height: usize,
    input: &[[f32; 4]],
    mask_w: usize,
    mask_h: usize,
    mask: &[[f32; 4]],
    mode: MaskMode,
    invert: bool,
    mix: f32,
) -> Result<ImageRgba, ImageError> {
    crate::image::validate_pixels(width, height, input)?;
    crate::image::validate_pixels(mask_w, mask_h, mask)?;
    if width != mask_w || height != mask_h {
        return Err(ImageError::InvalidDimensions);
    }
    if !mix.is_finite() || !(0.0..=1.0).contains(&mix) {
        return Err(ImageError::InvalidValue);
    }
    let pixels = input
        .iter()
        .zip(mask.iter())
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
        width,
        height,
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

#[derive(Clone, Copy)]
struct PolyEdge {
    ax: f64,
    ay: f64,
    by: f64,
    ex: f64,
    ey: f64,
    len_sq: f64,
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    wy0: usize,
    wy1: usize,
}

#[inline]
fn point_edge_dist_sq(px: f64, py: f64, e: &PolyEdge) -> f64 {
    let rx = px - e.ax;
    let ry = py - e.ay;
    let t = ((rx * e.ex + ry * e.ey) / e.len_sq).clamp(0.0, 1.0);
    let dx = rx - t * e.ex;
    let dy = ry - t * e.ey;
    dx * dx + dy * dy
}

fn build_edges(poly: &[[f64; 2]], by0: usize, by1: usize) -> Result<Vec<PolyEdge>, ImageError> {
    let n = poly.len();
    let mut edges = Vec::with_capacity(n);
    let by0_f = by0 as f64;
    let by1_f = by1 as f64;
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
        if !(1.0 / len_sq).is_finite() {
            return Err(ImageError::InvalidValue);
        }
        let min_y = a[1].min(b[1]);
        let max_y = a[1].max(b[1]);
        let (wy0, wy1) = if ey == 0.0 {
            (by0, by0)
        } else {
            let y0 = min_y.ceil().clamp(by0_f, by1_f) as usize;
            let y1 = max_y.ceil().clamp(by0_f, by1_f) as usize;
            (y0, y1)
        };
        edges.push(PolyEdge {
            ax: a[0],
            ay: a[1],
            by: b[1],
            ex,
            ey,
            len_sq,
            min_x: a[0].min(b[0]),
            max_x: a[0].max(b[0]),
            min_y,
            max_y,
            wy0,
            wy1,
        });
    }
    Ok(edges)
}

#[derive(Clone, Copy)]
struct BvhNode {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    /// Leaf: starting edge index; internal: left child node index.
    first: u32,
    /// `0` => internal node; `> 0` => leaf covering `first..first+count`.
    count: u32,
    /// Internal: right child node index; unused for leaves.
    second: u32,
}

struct EdgeBvh {
    nodes: Vec<BvhNode>,
    edges: Vec<PolyEdge>,
}

impl EdgeBvh {
    fn build(mut edges: Vec<PolyEdge>) -> Self {
        let n = edges.len();
        if n == 0 {
            return Self {
                nodes: Vec::new(),
                edges,
            };
        }
        let placeholder = BvhNode {
            min_x: 0.0,
            max_x: 0.0,
            min_y: 0.0,
            max_y: 0.0,
            first: 0,
            count: 0,
            second: 0,
        };
        let mut nodes = Vec::with_capacity(n.saturating_mul(2).min(MAX_FLATTENED_POINTS * 2));
        nodes.push(placeholder);
        let mut stack = vec![(0_usize, 0_usize, n)];

        while let Some((node_idx, start, end)) = stack.pop() {
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for e in &edges[start..end] {
                min_x = min_x.min(e.min_x);
                max_x = max_x.max(e.max_x);
                min_y = min_y.min(e.min_y);
                max_y = max_y.max(e.max_y);
            }
            let len = end - start;
            if len <= BVH_LEAF_SIZE {
                nodes[node_idx] = BvhNode {
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                    first: start as u32,
                    count: len as u32,
                    second: 0,
                };
                continue;
            }

            let mut cmin_x = f64::INFINITY;
            let mut cmax_x = f64::NEG_INFINITY;
            let mut cmin_y = f64::INFINITY;
            let mut cmax_y = f64::NEG_INFINITY;
            for e in &edges[start..end] {
                let cx = 0.5 * (e.min_x + e.max_x);
                let cy = 0.5 * (e.min_y + e.max_y);
                cmin_x = cmin_x.min(cx);
                cmax_x = cmax_x.max(cx);
                cmin_y = cmin_y.min(cy);
                cmax_y = cmax_y.max(cy);
            }
            let split_x = (cmax_x - cmin_x) >= (cmax_y - cmin_y);
            let mid = start + len / 2;
            edges[start..end].select_nth_unstable_by(mid - start, |a, b| {
                let ka = if split_x {
                    a.min_x + a.max_x
                } else {
                    a.min_y + a.max_y
                };
                let kb = if split_x {
                    b.min_x + b.max_x
                } else {
                    b.min_y + b.max_y
                };
                ka.total_cmp(&kb)
            });

            let left_idx = nodes.len();
            nodes.push(placeholder);
            let right_idx = nodes.len();
            nodes.push(placeholder);
            nodes[node_idx] = BvhNode {
                min_x,
                max_x,
                min_y,
                max_y,
                first: left_idx as u32,
                count: 0,
                second: right_idx as u32,
            };
            stack.push((right_idx, mid, end));
            stack.push((left_idx, start, mid));
        }

        Self { nodes, edges }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn nearest_dist_sq(
        &self,
        px: f64,
        py: f64,
        mut best_d2: f64,
        mut best_edge: usize,
        work_ops: &mut u64,
        max_work_ops: u64,
    ) -> Result<(f64, usize), ImageError> {
        if self.nodes.is_empty() {
            return Ok((best_d2, best_edge));
        }
        let root_d2 = point_aabb_dist_sq(px, py, &self.nodes[0]);
        if root_d2 >= best_d2 {
            return Ok((best_d2, best_edge));
        }
        let mut stack = [(0_usize, 0.0_f64); 64];
        let mut sp = 1_usize;
        stack[0] = (0, root_d2);

        while sp > 0 {
            sp -= 1;
            let (node_idx, node_d2) = stack[sp];
            if node_d2 >= best_d2 {
                continue;
            }
            let node = &self.nodes[node_idx];
            if node.count > 0 {
                let start = node.first as usize;
                let end = start + node.count as usize;
                *work_ops = work_ops.saturating_add(u64::from(node.count));
                if *work_ops > max_work_ops {
                    return Err(ImageError::WorkBudgetExceeded);
                }
                for (offset, e) in self.edges[start..end].iter().enumerate() {
                    let d2 = point_edge_dist_sq(px, py, e);
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best_edge = start + offset;
                    }
                }
            } else {
                *work_ops = work_ops.saturating_add(1);
                if *work_ops > max_work_ops {
                    return Err(ImageError::WorkBudgetExceeded);
                }
                let left = node.first as usize;
                let right = node.second as usize;
                let dl = point_aabb_dist_sq(px, py, &self.nodes[left]);
                let dr = point_aabb_dist_sq(px, py, &self.nodes[right]);
                if dl < dr {
                    if dr < best_d2 {
                        stack[sp] = (right, dr);
                        sp += 1;
                    }
                    if dl < best_d2 {
                        stack[sp] = (left, dl);
                        sp += 1;
                    }
                } else {
                    if dl < best_d2 {
                        stack[sp] = (left, dl);
                        sp += 1;
                    }
                    if dr < best_d2 {
                        stack[sp] = (right, dr);
                        sp += 1;
                    }
                }
            }
        }
        Ok((best_d2, best_edge))
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_tile_edges(
        &self,
        tx0: f64,
        tx1: f64,
        ty0: f64,
        ty1: f64,
        max_dist_sq: f64,
        out: &mut Vec<usize>,
        work_ops: &mut u64,
        max_work_ops: u64,
    ) -> Result<bool, ImageError> {
        if self.nodes.is_empty() {
            return Ok(true);
        }
        if box_aabb_dist_sq(tx0, tx1, ty0, ty1, &self.nodes[0]) > max_dist_sq {
            return Ok(true);
        }
        let mut stack = [0_usize; 64];
        let mut sp = 1_usize;
        stack[0] = 0;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp]];
            *work_ops = work_ops.saturating_add(1);
            if *work_ops > max_work_ops {
                return Err(ImageError::WorkBudgetExceeded);
            }
            if node.count > 0 {
                let start = node.first as usize;
                let end = start + node.count as usize;
                for (offset, e) in self.edges[start..end].iter().enumerate() {
                    let edge_d2 =
                        box_bounds_dist_sq(tx0, tx1, ty0, ty1, e.min_x, e.max_x, e.min_y, e.max_y);
                    if edge_d2 <= max_dist_sq {
                        if out.len() >= TILE_FAST_LIMIT {
                            return Ok(false);
                        }
                        out.push(start + offset);
                    }
                }
            } else {
                let left = node.first as usize;
                let right = node.second as usize;
                if box_aabb_dist_sq(tx0, tx1, ty0, ty1, &self.nodes[right]) <= max_dist_sq {
                    stack[sp] = right;
                    sp += 1;
                }
                if box_aabb_dist_sq(tx0, tx1, ty0, ty1, &self.nodes[left]) <= max_dist_sq {
                    stack[sp] = left;
                    sp += 1;
                }
            }
        }
        Ok(true)
    }
}

#[inline]
fn point_aabb_dist_sq(px: f64, py: f64, n: &BvhNode) -> f64 {
    let dx = if px < n.min_x {
        n.min_x - px
    } else if px > n.max_x {
        px - n.max_x
    } else {
        0.0
    };
    let dy = if py < n.min_y {
        n.min_y - py
    } else if py > n.max_y {
        py - n.max_y
    } else {
        0.0
    };
    dx * dx + dy * dy
}

#[inline]
fn box_aabb_dist_sq(tx0: f64, tx1: f64, ty0: f64, ty1: f64, n: &BvhNode) -> f64 {
    box_bounds_dist_sq(tx0, tx1, ty0, ty1, n.min_x, n.max_x, n.min_y, n.max_y)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn box_bounds_dist_sq(
    ax0: f64,
    ax1: f64,
    ay0: f64,
    ay1: f64,
    bx0: f64,
    bx1: f64,
    by0: f64,
    by1: f64,
) -> f64 {
    let dx = if ax1 < bx0 {
        bx0 - ax1
    } else if ax0 > bx1 {
        ax0 - bx1
    } else {
        0.0
    };
    let dy = if ay1 < by0 {
        by0 - ay1
    } else if ay0 > by1 {
        ay0 - by1
    } else {
        0.0
    };
    dx * dx + dy * dy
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
