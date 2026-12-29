//! Normalized Cross-Correlation (NCC) 2D planar patch tracker and 4-point homography planar tracker.

use crate::image::{ImageError, ImageRgba};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackBox {
    pub x0: usize,
    pub y0: usize,
    pub width: usize,
    pub height: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackMatch {
    pub dx: f64,
    pub dy: f64,
    pub score: f64,
}

// Center relative to one sample so summation drift cannot invent texture
// in a nonzero constant patch. Use the same variance floor in every window.
fn center(samples: &mut [f64]) -> Option<f64> {
    let origin = samples[0];
    let mean = samples.iter().map(|v| v - origin).sum::<f64>() / samples.len() as f64;
    let mut variance = 0.0;
    for sample in samples {
        *sample = (*sample - origin) - mean;
        variance += *sample * *sample;
    }
    (variance > 1e-12).then_some(variance)
}

/// Translation only. Search at most 128 pixels in either direction and
/// compare at most 64 million template pixels per call.
pub fn track_patch_ncc(
    template_frame: &ImageRgba,
    search_frame: &ImageRgba,
    roi: TrackBox,
    search_radius: isize,
) -> Option<TrackMatch> {
    if roi.width < 3
        || roi.height < 3
        || roi.x0.checked_add(roi.width)? > template_frame.width
        || roi.y0.checked_add(roi.height)? > template_frame.height
        || search_frame.width != template_frame.width
        || search_frame.height != template_frame.height
    {
        return None;
    }

    if !(0..=128).contains(&search_radius) {
        return None;
    }
    let sw = (search_radius * 2 + 1) as usize;
    let area = roi.width.checked_mul(roi.height)?;
    if area.checked_mul(sw * sw)? > 64_000_000 {
        return None;
    }
    template_frame.validate().ok()?;
    search_frame.validate().ok()?;
    let mut tmpl = Vec::with_capacity(area);
    for dy in 0..roi.height {
        for dx in 0..roi.width {
            tmpl.push(template_frame.luma(roi.x0 + dx, roi.y0 + dy));
        }
    }
    let t_var = center(&mut tmpl)?;
    let correlate = |window: &mut [f64]| -> Option<f64> {
        let variance = center(window)?;
        let dot: f64 = tmpl.iter().zip(window.iter()).map(|(t, s)| t * s).sum();
        Some(dot / (t_var * variance).sqrt())
    };

    let mut scores = vec![f64::NEG_INFINITY; sw * sw];
    let mut best_ix = 0_isize;
    let mut best_iy = 0_isize;
    let mut best_score = f64::NEG_INFINITY;

    let mut window = Vec::with_capacity(area);
    for sy in -search_radius..=search_radius {
        for sx in -search_radius..=search_radius {
            let rx0 = roi.x0 as isize + sx;
            let ry0 = roi.y0 as isize + sy;
            if rx0 < 0
                || ry0 < 0
                || (rx0 as usize + roi.width) > search_frame.width
                || (ry0 as usize + roi.height) > search_frame.height
            {
                continue;
            }
            window.clear();
            for py in 0..roi.height {
                for px in 0..roi.width {
                    window.push(search_frame.luma(rx0 as usize + px, ry0 as usize + py));
                }
            }
            let Some(ncc) = correlate(&mut window) else {
                continue;
            };
            let grid_idx = ((sy + search_radius) as usize) * sw + (sx + search_radius) as usize;
            scores[grid_idx] = ncc;
            if ncc > best_score {
                best_score = ncc;
                best_ix = sx;
                best_iy = sy;
            }
        }
    }

    if !best_score.is_finite() {
        return None;
    }

    // 1D parabolic sub-pixel refinement around the integer peak
    let gx = (best_ix + search_radius) as usize;
    let gy = (best_iy + search_radius) as usize;
    let sub_x = if gx > 0 && gx + 1 < sw {
        let a = scores[gy * sw + gx - 1];
        let b = scores[gy * sw + gx];
        let c = scores[gy * sw + gx + 1];
        if a.is_finite() && c.is_finite() {
            let denom = 2.0 * (a - 2.0 * b + c);
            if denom.abs() > 1e-12 {
                ((a - c) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        }
    } else {
        0.0
    };
    let sub_y = if gy > 0 && gy + 1 < sw {
        let a = scores[(gy - 1) * sw + gx];
        let b = scores[gy * sw + gx];
        let c = scores[(gy + 1) * sw + gx];
        if a.is_finite() && c.is_finite() {
            let denom = 2.0 * (a - 2.0 * b + c);
            if denom.abs() > 1e-12 {
                ((a - c) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        }
    } else {
        0.0
    };

    // Compute true sub-pixel NCC score at refined (dx, dy)
    let rx = roi.x0 as f64 + best_ix as f64 + sub_x;
    let ry = roi.y0 as f64 + best_iy as f64 + sub_y;
    window.clear();
    for py in 0..roi.height {
        for px in 0..roi.width {
            let p = search_frame.sample_bilinear(rx + px as f64, ry + py as f64);
            let l = 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
            window.push(l);
        }
    }
    let refined_score = correlate(&mut window).unwrap_or(best_score);

    // Report the score and position of the same candidate, including at exact matches.
    if refined_score <= best_score {
        return Some(TrackMatch {
            dx: best_ix as f64,
            dy: best_iy as f64,
            score: best_score.clamp(-1.0, 1.0),
        });
    }
    Some(TrackMatch {
        dx: best_ix as f64 + sub_x,
        dy: best_iy as f64 + sub_y,
        score: refined_score.clamp(-1.0, 1.0),
    })
}

/// 3x3 projective homography mapping 2D homogeneous coordinates `[x, y, 1]^T -> [x', y', w']^T`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography {
    pub m: [[f64; 3]; 3],
}

impl Default for Homography {
    fn default() -> Self {
        Self::identity()
    }
}

impl Homography {
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    #[must_use]
    pub const fn from_translation(dx: f64, dy: f64) -> Self {
        Self {
            m: [[1.0, 0.0, dx], [0.0, 1.0, dy], [0.0, 0.0, 1.0]],
        }
    }

    #[must_use]
    pub fn is_finite(&self) -> bool {
        self.m.iter().flatten().all(|v| v.is_finite())
    }

    #[must_use]
    pub fn transform_point(&self, x: f64, y: f64) -> Option<[f64; 2]> {
        let w = self.m[2][0] * x + self.m[2][1] * y + self.m[2][2];
        if !w.is_finite() || w.abs() < 1e-12 {
            return None;
        }
        let ox = (self.m[0][0] * x + self.m[0][1] * y + self.m[0][2]) / w;
        let oy = (self.m[1][0] * x + self.m[1][1] * y + self.m[1][2]) / w;
        (ox.is_finite() && oy.is_finite()).then_some([ox, oy])
    }

    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }
        let [[a, b, c], [d, e, f], [g, h, i]] = self.m;
        let c00 = e * i - f * h;
        let c01 = -(d * i - f * g);
        let c02 = d * h - e * g;
        let c10 = -(b * i - c * h);
        let c11 = a * i - c * g;
        let c12 = -(a * h - b * g);
        let c20 = b * f - c * e;
        let c21 = -(a * f - c * d);
        let c22 = a * e - b * d;
        let det = a * c00 + b * c01 + c * c02;
        if !det.is_finite() || det.abs() < 1e-15 {
            return None;
        }
        let inv_det = 1.0 / det;
        let mut out = [
            [c00 * inv_det, c10 * inv_det, c20 * inv_det],
            [c01 * inv_det, c11 * inv_det, c21 * inv_det],
            [c02 * inv_det, c12 * inv_det, c22 * inv_det],
        ];
        if out[2][2].abs() > 1e-12 {
            let s = 1.0 / out[2][2];
            for row in &mut out {
                for v in row {
                    *v *= s;
                }
            }
        }
        let h_inv = Self { m: out };
        h_inv.is_finite().then_some(h_inv)
    }

    #[must_use]
    pub fn compose(&self, rhs: &Self) -> Option<Self> {
        let mut out = [[0.0_f64; 3]; 3];
        for r in 0..3 {
            for c in 0..3 {
                out[r][c] = self.m[r][0] * rhs.m[0][c]
                    + self.m[r][1] * rhs.m[1][c]
                    + self.m[r][2] * rhs.m[2][c];
            }
        }
        if out[2][2].abs() > 1e-12 {
            let s = 1.0 / out[2][2];
            for row in &mut out {
                for v in row {
                    *v *= s;
                }
            }
        }
        let h = Self { m: out };
        h.is_finite().then_some(h)
    }

    /// Estimates the exact 8-DOF homography mapping 4 source corners to 4 destination corners
    /// via Hartley-normalized Direct Linear Transform (DLT).
    ///
    /// Returns `None` if any points are non-finite or any 3 corners are collinear/degenerate.
    #[must_use]
    pub fn from_quad_correspondences(src: [[f64; 2]; 4], dst: [[f64; 2]; 4]) -> Option<Self> {
        if !quad_is_nondegenerate(&src) || !quad_is_nondegenerate(&dst) {
            return None;
        }
        let (t_src, s_norm) = hartley_normalize(&src)?;
        let (t_dst, d_norm) = hartley_normalize(&dst)?;
        let t_dst_inv = t_dst.inverse()?;

        let mut a = [[0.0_f64; 8]; 8];
        let mut b = [0.0_f64; 8];
        for i in 0..4 {
            let [x, y] = s_norm[i];
            let [u, v] = d_norm[i];
            a[2 * i] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y];
            b[2 * i] = u;
            a[2 * i + 1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y];
            b[2 * i + 1] = v;
        }
        let h_vec = solve_linear_8x8(a, b)?;
        let h_norm = Self {
            m: [
                [h_vec[0], h_vec[1], h_vec[2]],
                [h_vec[3], h_vec[4], h_vec[5]],
                [h_vec[6], h_vec[7], 1.0],
            ],
        };
        let h = t_dst_inv.compose(&h_norm)?.compose(&t_src)?;
        let _ = h.inverse()?;
        for i in 0..4 {
            let mapped = h.transform_point(src[i][0], src[i][1])?;
            let err = ((mapped[0] - dst[i][0]).powi(2) + (mapped[1] - dst[i][1]).powi(2)).sqrt();
            if err > 1e-5 {
                return None;
            }
        }
        Some(h)
    }
}

/// Four-corner planar quad in image pixel coordinates (typically TL, TR, BR, BL).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanarQuad {
    pub corners: [[f64; 2]; 4],
}

impl PlanarQuad {
    #[must_use]
    pub fn from_track_box(roi: TrackBox) -> Self {
        let x0 = roi.x0 as f64;
        let y0 = roi.y0 as f64;
        let x1 = (roi.x0 + roi.width.saturating_sub(1)) as f64;
        let y1 = (roi.y0 + roi.height.saturating_sub(1)) as f64;
        Self {
            corners: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
        }
    }

    #[must_use]
    pub fn transform(&self, h: &Homography) -> Option<Self> {
        Some(Self {
            corners: [
                h.transform_point(self.corners[0][0], self.corners[0][1])?,
                h.transform_point(self.corners[1][0], self.corners[1][1])?,
                h.transform_point(self.corners[2][0], self.corners[2][1])?,
                h.transform_point(self.corners[3][0], self.corners[3][1])?,
            ],
        })
    }
}

/// Configuration for [`track_planar_homography`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanarTrackParams {
    pub max_iters: usize,
    pub pyramid_levels: usize,
    pub convergence_eps: f64,
    pub search_radius: isize,
    pub initial_homography: Option<Homography>,
}

impl Default for PlanarTrackParams {
    fn default() -> Self {
        Self {
            max_iters: 60,
            pyramid_levels: 3,
            convergence_eps: 1e-4,
            search_radius: 16,
            initial_homography: None,
        }
    }
}

/// Output of [`track_planar_homography`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanarTrackResult {
    /// Forward homography mapping template coordinates to search-frame coordinates.
    pub homography: Homography,
    /// Tracked 4 corners in the search frame.
    pub corners: [[f64; 2]; 4],
    /// Final normalized cross-correlation score across the tracked quad.
    pub ncc_score: f64,
    /// Final photometric luma RMSE across the tracked quad.
    pub rmse: f64,
    /// Total Inverse Compositional Lucas-Kanade iterations executed across pyramid levels.
    pub iterations: usize,
}

/// Warps `img` by forward [`Homography`] `homography` (mapping source -> destination coordinates)
/// using associated-alpha bilinear sampling.
pub fn apply_planar_warp(
    img: &ImageRgba,
    homography: &Homography,
) -> Result<ImageRgba, ImageError> {
    apply_planar_warp_slice(img.width, img.height, &img.pixels, homography)
}

pub(crate) fn apply_planar_warp_slice(
    width: usize,
    height: usize,
    src_pixels: &[[f32; 4]],
    homography: &Homography,
) -> Result<ImageRgba, ImageError> {
    crate::image::validate_pixels(width, height, src_pixels)?;
    let inv = homography.inverse().ok_or(ImageError::InvalidValue)?;
    let mut pixels = vec![[0.0_f32; 4]; src_pixels.len()];
    if src_pixels.len() >= 16_384 {
        use threads::Pool;
        use threads::prelude::*;
        Pool::shared().run(|| {
            pixels
                .par_chunks_mut(width)
                .enumerate()
                .for_each(|(y, dst_row)| {
                    let yf = y as f64;
                    for (x, dst) in dst_row.iter_mut().enumerate() {
                        *dst = if let Some([sx, sy]) = inv.transform_point(x as f64, yf) {
                            crate::image::sample_bilinear_slice(width, height, src_pixels, sx, sy)
                        } else {
                            [0.0, 0.0, 0.0, 0.0]
                        };
                    }
                });
        });
    } else {
        for y in 0..height {
            let row = y * width;
            let yf = y as f64;
            for x in 0..width {
                pixels[row + x] = if let Some([sx, sy]) = inv.transform_point(x as f64, yf) {
                    crate::image::sample_bilinear_slice(width, height, src_pixels, sx, sy)
                } else {
                    [0.0, 0.0, 0.0, 0.0]
                };
            }
        }
    }
    Ok(ImageRgba {
        width,
        height,
        pixels,
    })
}

/// Tracks a 4-point planar surface across two frames via coarse-to-fine Gaussian pyramid
/// Inverse Compositional Lucas-Kanade (8-DOF homography with Levenberg-Marquardt damping).
///
/// Returns `None` on invalid inputs, degenerate quads, textureless regions, or failed alignment.
pub fn track_planar_homography(
    template_frame: &ImageRgba,
    search_frame: &ImageRgba,
    quad: PlanarQuad,
    params: &PlanarTrackParams,
) -> Option<PlanarTrackResult> {
    template_frame.validate().ok()?;
    search_frame.validate().ok()?;
    if template_frame.width < 8
        || template_frame.height < 8
        || search_frame.width < 8
        || search_frame.height < 8
        || params.max_iters == 0
        || params.pyramid_levels == 0
        || !params.convergence_eps.is_finite()
        || params.convergence_eps <= 0.0
        || !(0..=128).contains(&params.search_radius)
    {
        return None;
    }
    if !quad_is_nondegenerate(&quad.corners) {
        return None;
    }
    let tw_f = (template_frame.width - 1) as f64;
    let th_f = (template_frame.height - 1) as f64;
    for [x, y] in quad.corners {
        if !(0.0..=tw_f).contains(&x) || !(0.0..=th_f).contains(&y) {
            return None;
        }
    }
    if let Some(h0) = params.initial_homography {
        let _ = h0.inverse()?;
    }

    let tmpl_pyr = build_luma_pyramid(template_frame, params.pyramid_levels.clamp(1, 5));
    let srch_pyr = build_luma_pyramid(search_frame, tmpl_pyr.len());
    let levels = tmpl_pyr.len().min(srch_pyr.len());
    if levels == 0 {
        return None;
    }

    // Verify full-res template quad has texture before optimizing.
    let full_samples = collect_quad_samples(&tmpl_pyr[0], &quad.corners);
    if full_samples.len() < 16 {
        return None;
    }
    let mut full_vals: Vec<f64> = full_samples.iter().map(|s| s.val).collect();
    let _ = center(&mut full_vals)?;

    // Determine effective top level where the scaled quad still has enough pixels.
    let mut top_level = levels - 1;
    while top_level > 0 {
        let scale = 1.0 / (1_usize << top_level) as f64;
        let q_scaled = scale_quad(&quad.corners, scale);
        let samples = collect_quad_samples(&tmpl_pyr[top_level], &q_scaled);
        if samples.len() >= 16 {
            break;
        }
        top_level -= 1;
    }

    let top_scale = 1.0 / (1_usize << top_level) as f64;
    let mut h = if let Some(h0) = params.initial_homography {
        scale_homography(&h0, top_scale)?
    } else if params.search_radius > 0 {
        let q_top = scale_quad(&quad.corners, top_scale);
        let rad = ((params.search_radius as f64) * top_scale).ceil() as isize;
        let (dx, dy) =
            coarse_ncc_translation(&tmpl_pyr[top_level], &srch_pyr[top_level], &q_top, rad)
                .unwrap_or((0.0, 0.0));
        Homography::from_translation(dx, dy)
    } else {
        Homography::identity()
    };

    let mut total_iters = 0usize;
    for lvl in (0..=top_level).rev() {
        let scale = 1.0 / (1_usize << lvl) as f64;
        let q_lvl = scale_quad(&quad.corners, scale);
        let (h_refined, iters) = iclk_refine_homography(
            &tmpl_pyr[lvl],
            &srch_pyr[lvl],
            &q_lvl,
            h,
            params.max_iters,
            params.convergence_eps * scale.max(0.25),
        )?;
        h = h_refined;
        total_iters += iters;
        if lvl > 0 {
            h = scale_homography(&h, 2.0)?;
        }
    }

    // Final full-resolution score & RMSE verification.
    let mut tmpl_v = Vec::with_capacity(full_samples.len());
    let mut srch_v = Vec::with_capacity(full_samples.len());
    let mut sq_err = 0.0_f64;
    let sw_max = (srch_pyr[0].width - 1) as f64;
    let sh_max = (srch_pyr[0].height - 1) as f64;
    for s in &full_samples {
        let [wx, wy] = h.transform_point(s.x, s.y)?;
        if !(0.0..=sw_max).contains(&wx) || !(0.0..=sh_max).contains(&wy) {
            continue;
        }
        let val = srch_pyr[0].sample_bilinear(wx, wy);
        let diff = val - s.val;
        sq_err += diff * diff;
        tmpl_v.push(s.val);
        srch_v.push(val);
    }
    if tmpl_v.len() * 2 < full_samples.len() || tmpl_v.len() < 16 {
        return None;
    }
    let rmse = (sq_err / tmpl_v.len() as f64).sqrt();
    let t_var = center(&mut tmpl_v)?;
    let s_var = center(&mut srch_v)?;
    let dot: f64 = tmpl_v.iter().zip(srch_v.iter()).map(|(a, b)| a * b).sum();
    let ncc_score = (dot / (t_var * s_var).sqrt()).clamp(-1.0, 1.0);
    let corners = quad.transform(&h)?.corners;

    Some(PlanarTrackResult {
        homography: h,
        corners,
        ncc_score,
        rmse,
        iterations: total_iters,
    })
}

struct LumaImage {
    width: usize,
    height: usize,
    data: Vec<f64>,
}

impl LumaImage {
    fn from_rgba(img: &ImageRgba) -> Self {
        let mut data = Vec::with_capacity(img.pixels.len());
        for y in 0..img.height {
            for x in 0..img.width {
                data.push(img.luma(x, y));
            }
        }
        Self {
            width: img.width,
            height: img.height,
            data,
        }
    }

    #[inline]
    fn get(&self, x: usize, y: usize) -> f64 {
        self.data[y * self.width + x]
    }

    #[inline]
    fn sample_bilinear(&self, x: f64, y: f64) -> f64 {
        let fx = x.clamp(0.0, (self.width - 1) as f64);
        let fy = y.clamp(0.0, (self.height - 1) as f64);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = fx - x0 as f64;
        let ty = fy - y0 as f64;
        let p00 = self.get(x0, y0);
        let p10 = self.get(x1, y0);
        let p01 = self.get(x0, y1);
        let p11 = self.get(x1, y1);
        let top = p00 + (p10 - p00) * tx;
        let bot = p01 + (p11 - p01) * tx;
        top + (bot - top) * ty
    }

    /// 2x Gaussian downsample with 5-tap `[1, 4, 6, 4, 1]/16` kernel centered at `(2*x, 2*y)`.
    fn downsample2(&self) -> Self {
        const K: [f64; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
        let nw = self.width.div_ceil(2);
        let nh = self.height.div_ceil(2);
        let max_x = (self.width - 1) as isize;
        let max_y = (self.height - 1) as isize;

        let mut tmp = vec![0.0_f64; nw * self.height];
        for y in 0..self.height {
            for nx in 0..nw {
                let cx = (nx * 2) as isize;
                let mut sum = 0.0;
                for (i, &w) in K.iter().enumerate() {
                    let sx = (cx + i as isize - 2).clamp(0, max_x) as usize;
                    sum += self.get(sx, y) * w;
                }
                tmp[y * nw + nx] = sum;
            }
        }
        let mut out = vec![0.0_f64; nw * nh];
        for ny in 0..nh {
            let cy = (ny * 2) as isize;
            for nx in 0..nw {
                let mut sum = 0.0;
                for (i, &w) in K.iter().enumerate() {
                    let sy = (cy + i as isize - 2).clamp(0, max_y) as usize;
                    sum += tmp[sy * nw + nx] * w;
                }
                out[ny * nw + nx] = sum;
            }
        }
        Self {
            width: nw,
            height: nh,
            data: out,
        }
    }
}

fn build_luma_pyramid(img: &ImageRgba, max_levels: usize) -> Vec<LumaImage> {
    let mut pyr = Vec::with_capacity(max_levels);
    pyr.push(LumaImage::from_rgba(img));
    for _ in 1..max_levels {
        let prev = pyr.last().unwrap();
        if prev.width < 16 || prev.height < 16 {
            break;
        }
        pyr.push(prev.downsample2());
    }
    pyr
}

struct QuadSample {
    x: f64,
    y: f64,
    val: f64,
    gx: f64,
    gy: f64,
}

fn collect_quad_samples(img: &LumaImage, quad: &[[f64; 2]; 4]) -> Vec<QuadSample> {
    if img.width < 3 || img.height < 3 {
        return Vec::new();
    }
    let min_x = quad.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let max_x = quad.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let min_y = quad.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_y = quad.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);

    let x0 = (min_x.ceil() as isize).clamp(1, (img.width - 2) as isize) as usize;
    let x1 = (max_x.floor() as isize).clamp(1, (img.width - 2) as isize) as usize;
    let y0 = (min_y.ceil() as isize).clamp(1, (img.height - 2) as isize) as usize;
    let y1 = (max_y.floor() as isize).clamp(1, (img.height - 2) as isize) as usize;
    if x0 > x1 || y0 > y1 {
        return Vec::new();
    }

    let mut samples = Vec::with_capacity((x1 - x0 + 1) * (y1 - y0 + 1));
    for y in y0..=y1 {
        for x in x0..=x1 {
            let xf = x as f64;
            let yf = y as f64;
            if point_in_quad(xf, yf, quad) {
                let gx = 0.5 * (img.get(x + 1, y) - img.get(x - 1, y));
                let gy = 0.5 * (img.get(x, y + 1) - img.get(x, y - 1));
                samples.push(QuadSample {
                    x: xf,
                    y: yf,
                    val: img.get(x, y),
                    gx,
                    gy,
                });
            }
        }
    }
    samples
}

fn coarse_ncc_translation(
    tmpl: &LumaImage,
    srch: &LumaImage,
    quad: &[[f64; 2]; 4],
    search_radius: isize,
) -> Option<(f64, f64)> {
    let min_x = quad
        .iter()
        .map(|p| p[0])
        .fold(f64::INFINITY, f64::min)
        .floor() as isize;
    let max_x = quad
        .iter()
        .map(|p| p[0])
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil() as isize;
    let min_y = quad
        .iter()
        .map(|p| p[1])
        .fold(f64::INFINITY, f64::min)
        .floor() as isize;
    let max_y = quad
        .iter()
        .map(|p| p[1])
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil() as isize;

    let x0 = min_x.clamp(0, (tmpl.width - 1) as isize) as usize;
    let x1 = max_x.clamp(0, (tmpl.width - 1) as isize) as usize;
    let y0 = min_y.clamp(0, (tmpl.height - 1) as isize) as usize;
    let y1 = max_y.clamp(0, (tmpl.height - 1) as isize) as usize;
    let rw = x1.saturating_sub(x0) + 1;
    let rh = y1.saturating_sub(y0) + 1;
    if rw < 3 || rh < 3 {
        return None;
    }

    let mut t_vals = Vec::with_capacity(rw * rh);
    for y in y0..=y1 {
        for x in x0..=x1 {
            t_vals.push(tmpl.get(x, y));
        }
    }
    let t_var = center(&mut t_vals)?;

    let mut best_score = f64::NEG_INFINITY;
    let mut best_dx = 0.0_f64;
    let mut best_dy = 0.0_f64;
    let mut w_vals = Vec::with_capacity(rw * rh);

    for dy in -search_radius..=search_radius {
        let sy0 = y0 as isize + dy;
        if sy0 < 0 || (sy0 as usize + rh) > srch.height {
            continue;
        }
        for dx in -search_radius..=search_radius {
            let sx0 = x0 as isize + dx;
            if sx0 < 0 || (sx0 as usize + rw) > srch.width {
                continue;
            }
            w_vals.clear();
            for py in 0..rh {
                for px in 0..rw {
                    w_vals.push(srch.get(sx0 as usize + px, sy0 as usize + py));
                }
            }
            let Some(w_var) = center(&mut w_vals) else {
                continue;
            };
            let dot: f64 = t_vals.iter().zip(w_vals.iter()).map(|(a, b)| a * b).sum();
            let ncc = dot / (t_var * w_var).sqrt();
            if ncc > best_score {
                best_score = ncc;
                best_dx = dx as f64;
                best_dy = dy as f64;
            }
        }
    }
    best_score.is_finite().then_some((best_dx, best_dy))
}

fn iclk_refine_homography(
    tmpl: &LumaImage,
    srch: &LumaImage,
    quad: &[[f64; 2]; 4],
    mut h: Homography,
    max_iters: usize,
    convergence_eps: f64,
) -> Option<(Homography, usize)> {
    let samples = collect_quad_samples(tmpl, quad);
    if samples.len() < 16 {
        return None;
    }

    let cx = 0.25 * (quad[0][0] + quad[1][0] + quad[2][0] + quad[3][0]);
    let cy = 0.25 * (quad[0][1] + quad[1][1] + quad[2][1] + quad[3][1]);
    let min_x = quad.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let max_x = quad.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let min_y = quad.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_y = quad.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    let s = (0.5 * (max_x - min_x).max(max_y - min_y)).max(1.0);
    let inv_s = 1.0 / s;

    let norm = Homography {
        m: [
            [inv_s, 0.0, -cx * inv_s],
            [0.0, inv_s, -cy * inv_s],
            [0.0, 0.0, 1.0],
        ],
    };
    let norm_inv = Homography {
        m: [[s, 0.0, cx], [0.0, s, cy], [0.0, 0.0, 1.0]],
    };

    // Precompute steepest-descent Jacobian rows J_i in normalized coordinates.
    let mut jac: Vec<[f64; 8]> = Vec::with_capacity(samples.len());
    for smp in &samples {
        let u = (smp.x - cx) * inv_s;
        let v = (smp.y - cy) * inv_s;
        let tu = s * smp.gx;
        let tv = s * smp.gy;
        let radial = -(tu * u + tv * v);
        jac.push([
            tu * u,
            tu * v,
            tu,
            tv * u,
            tv * v,
            tv,
            radial * u,
            radial * v,
        ]);
    }

    let sw_max = (srch.width - 1) as f64;
    let sh_max = (srch.height - 1) as f64;
    let min_valid = (samples.len() / 2).max(16);

    let eval_cost = |cand: &Homography| -> Option<f64> {
        let mut cost = 0.0_f64;
        let mut valid = 0usize;
        for smp in &samples {
            let [wx, wy] = cand.transform_point(smp.x, smp.y)?;
            if !(0.0..=sw_max).contains(&wx) || !(0.0..=sh_max).contains(&wy) {
                continue;
            }
            let diff = srch.sample_bilinear(wx, wy) - smp.val;
            cost += diff * diff;
            valid += 1;
        }
        if valid < min_valid {
            return None;
        }
        Some(cost / valid as f64)
    };

    let mut cur_cost = eval_cost(&h)?;
    let mut lambda = 1e-3_f64;
    let mut iters = 0usize;

    for _ in 0..max_iters {
        iters += 1;
        let mut a = [[0.0_f64; 8]; 8];
        let mut b = [0.0_f64; 8];
        let mut valid = 0usize;

        for (smp, j) in samples.iter().zip(jac.iter()) {
            let Some([wx, wy]) = h.transform_point(smp.x, smp.y) else {
                continue;
            };
            if !(0.0..=sw_max).contains(&wx) || !(0.0..=sh_max).contains(&wy) {
                continue;
            }
            let err = srch.sample_bilinear(wx, wy) - smp.val;
            for r in 0..8 {
                let jr = j[r];
                b[r] += jr * err;
                for c in r..8 {
                    a[r][c] += jr * j[c];
                }
            }
            valid += 1;
        }
        if valid < min_valid {
            break;
        }
        for r in 0..8 {
            for c in 0..r {
                a[r][c] = a[c][r];
            }
        }

        // Levenberg-Marquardt trial step loop
        let mut accepted = false;
        let mut max_corner_shift = 0.0_f64;
        for _ in 0..8 {
            let mut a_damped = a;
            for (r, row) in a_damped.iter_mut().enumerate() {
                row[r] += lambda * row[r].abs().max(1e-6);
            }
            let Some(p) = solve_linear_8x8(a_damped, b) else {
                lambda = (lambda * 10.0).min(1e8);
                continue;
            };
            let delta = Homography {
                m: [
                    [1.0 + p[0], p[1], p[2]],
                    [p[3], 1.0 + p[4], p[5]],
                    [p[6], p[7], 1.0],
                ],
            };
            let Some(delta_inv) = delta.inverse() else {
                lambda = (lambda * 10.0).min(1e8);
                continue;
            };
            let Some(step_px) = norm_inv.compose(&delta_inv).and_then(|t| t.compose(&norm)) else {
                lambda = (lambda * 10.0).min(1e8);
                continue;
            };
            let Some(h_cand) = h.compose(&step_px) else {
                lambda = (lambda * 10.0).min(1e8);
                continue;
            };
            if let Some(cand_cost) = eval_cost(&h_cand)
                && cand_cost <= cur_cost
            {
                max_corner_shift = 0.0;
                for &[qx, qy] in quad {
                    if let (Some(old_c), Some(new_c)) =
                        (h.transform_point(qx, qy), h_cand.transform_point(qx, qy))
                    {
                        let d =
                            ((new_c[0] - old_c[0]).powi(2) + (new_c[1] - old_c[1]).powi(2)).sqrt();
                        max_corner_shift = max_corner_shift.max(d);
                    }
                }
                h = h_cand;
                cur_cost = cand_cost;
                lambda = (lambda * 0.3).max(1e-8);
                accepted = true;
                break;
            }
            lambda = (lambda * 5.0).min(1e8);
        }

        if !accepted || max_corner_shift < convergence_eps {
            break;
        }
    }

    Some((h, iters))
}

fn scale_quad(quad: &[[f64; 2]; 4], scale: f64) -> [[f64; 2]; 4] {
    [
        [quad[0][0] * scale, quad[0][1] * scale],
        [quad[1][0] * scale, quad[1][1] * scale],
        [quad[2][0] * scale, quad[2][1] * scale],
        [quad[3][0] * scale, quad[3][1] * scale],
    ]
}

fn scale_homography(h: &Homography, scale: f64) -> Option<Homography> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let inv_s = 1.0 / scale;
    let out = Homography {
        m: [
            [h.m[0][0], h.m[0][1], h.m[0][2] * scale],
            [h.m[1][0], h.m[1][1], h.m[1][2] * scale],
            [h.m[2][0] * inv_s, h.m[2][1] * inv_s, h.m[2][2]],
        ],
    };
    out.is_finite().then_some(out)
}

fn point_in_quad(px: f64, py: f64, quad: &[[f64; 2]; 4]) -> bool {
    let mut pos = 0u8;
    let mut neg = 0u8;
    for i in 0..4 {
        let a = quad[i];
        let b = quad[(i + 1) % 4];
        let cross = (b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0]);
        if cross > 1e-12 {
            pos += 1;
        } else if cross < -1e-12 {
            neg += 1;
        }
    }
    pos == 0 || neg == 0
}

fn quad_is_nondegenerate(quad: &[[f64; 2]; 4]) -> bool {
    if !quad.iter().flatten().all(|v| v.is_finite()) {
        return false;
    }
    for skip in 0..4 {
        let mut pts = [[0.0_f64; 2]; 3];
        let mut idx = 0;
        for (i, &p) in quad.iter().enumerate() {
            if i != skip {
                pts[idx] = p;
                idx += 1;
            }
        }
        let cross = (pts[1][0] - pts[0][0]) * (pts[2][1] - pts[0][1])
            - (pts[1][1] - pts[0][1]) * (pts[2][0] - pts[0][0]);
        if cross.abs() < 1e-6 {
            return false;
        }
    }
    true
}

fn hartley_normalize(pts: &[[f64; 2]; 4]) -> Option<(Homography, [[f64; 2]; 4])> {
    let cx = 0.25 * (pts[0][0] + pts[1][0] + pts[2][0] + pts[3][0]);
    let cy = 0.25 * (pts[0][1] + pts[1][1] + pts[2][1] + pts[3][1]);
    let mean_dist = pts
        .iter()
        .map(|p| ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt())
        .sum::<f64>()
        * 0.25;
    if !mean_dist.is_finite() || mean_dist < 1e-9 {
        return None;
    }
    let s = std::f64::consts::SQRT_2 / mean_dist;
    let t = Homography {
        m: [[s, 0.0, -s * cx], [0.0, s, -s * cy], [0.0, 0.0, 1.0]],
    };
    let mut norm = [[0.0_f64; 2]; 4];
    for i in 0..4 {
        norm[i] = [(pts[i][0] - cx) * s, (pts[i][1] - cy) * s];
    }
    Some((t, norm))
}

fn solve_linear_8x8(mut a: [[f64; 8]; 8], mut b: [f64; 8]) -> Option<[f64; 8]> {
    for col in 0..8 {
        let mut pivot_row = col;
        let mut max_abs = a[col][col].abs();
        for (r, row) in a.iter().enumerate().skip(col + 1) {
            let v = row[col].abs();
            if v > max_abs {
                max_abs = v;
                pivot_row = r;
            }
        }
        if !max_abs.is_finite() || max_abs < 1e-14 {
            return None;
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
            b.swap(col, pivot_row);
        }
        let pivot = a[col][col];
        for r in (col + 1)..8 {
            let factor = a[r][col] / pivot;
            a[r][col] = 0.0;
            for c in (col + 1)..8 {
                a[r][c] -= factor * a[col][c];
            }
            b[r] -= factor * b[col];
        }
    }

    let mut x = [0.0_f64; 8];
    for r in (0..8).rev() {
        let mut sum = b[r];
        for c in (r + 1)..8 {
            sum -= a[r][c] * x[c];
        }
        let val = sum / a[r][r];
        if !val.is_finite() {
            return None;
        }
        x[r] = val;
    }
    Some(x)
}
