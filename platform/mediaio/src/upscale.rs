//! Faithful deterministic image & texture upscaling kernels (Section 14).
//!
//! Implements zero-hallucination resampling filters over `RGBA32F` buffers and
//! tile windows for streaming out-of-core execution:
//! - [`UpscaleAlgorithm::Lanczos3`] (separable 6-tap windowed sinc)
//! - [`UpscaleAlgorithm::MitchellNetravali`] (separable 4-tap $B=1/3, C=1/3$ cubic)
//! - [`UpscaleAlgorithm::EdgeDirected`] (gradient structure-tensor anisotropic reconstruction)

use std::fmt;

use foundation::jobs::ThreadPool;

/// Supported faithful reconstruction upscaling algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpscaleAlgorithm {
    /// Windowed sinc ($a = 3$), crisp high-frequency preservation.
    Lanczos3,
    /// Mitchell-Netravali ($B = 1/3, C = 1/3$), balanced smoothness and low ringing.
    MitchellNetravali,
    /// Structure-tensor gradient-guided anisotropic super-resolution (sharp diagonal edges, zero hallucination).
    EdgeDirected,
}

/// Errors produced during upscaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpscaleError {
    InvalidDimensions(String),
    BufferLengthMismatch { expected: usize, actual: usize },
    WorkerFailure(String),
}

impl fmt::Display for UpscaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions(msg) => write!(f, "upscale invalid dimensions: {msg}"),
            Self::BufferLengthMismatch { expected, actual } => write!(
                f,
                "upscale buffer length mismatch: expected {expected}, got {actual}"
            ),
            Self::WorkerFailure(msg) => write!(f, "upscale worker failure: {msg}"),
        }
    }
}

impl std::error::Error for UpscaleError {}

impl UpscaleAlgorithm {
    /// Required source support radius in source pixels around the mapped sample coordinate.
    #[must_use]
    pub const fn support_radius(self) -> u32 {
        match self {
            Self::Lanczos3 => 3,
            Self::MitchellNetravali => 2,
            Self::EdgeDirected => 3,
        }
    }
}

#[inline]
fn lanczos3_weight(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-8 {
        1.0
    } else if ax >= 3.0 {
        0.0
    } else {
        let px = std::f64::consts::PI * ax;
        (px.sin() / px) * ((px / 3.0).sin() / (px / 3.0))
    }
}

#[inline]
fn mitchell_netravali_weight(x: f64) -> f64 {
    const B: f64 = 1.0 / 3.0;
    const C: f64 = 1.0 / 3.0;
    let ax = x.abs();
    if ax < 1.0 {
        let a2 = ax * ax;
        let a3 = a2 * ax;
        ((12.0 - 9.0 * B - 6.0 * C) * a3 + (-18.0 + 12.0 * B + 6.0 * C) * a2 + (6.0 - 2.0 * B))
            / 6.0
    } else if ax < 2.0 {
        let a2 = ax * ax;
        let a3 = a2 * ax;
        ((-B - 6.0 * C) * a3 + (6.0 * B + 30.0 * C) * a2 + (-12.0 * B - 48.0 * C) * ax
            + (8.0 * B + 24.0 * C))
            / 6.0
    } else {
        0.0
    }
}

/// Precomputed 1D resampling tap list (`MAX_TAPS = 6` covers both radius 2 and 3).
#[derive(Debug, Clone, Copy)]
struct Tap1D {
    start: isize,
    count: usize,
    weights: [f32; 6],
}

fn build_taps(
    src_total: u32,
    dst_total: u32,
    dst_start: u32,
    dst_len: u32,
    radius: u32,
    kernel: fn(f64) -> f64,
) -> Vec<Tap1D> {
    let scale = (src_total as f64) / (dst_total as f64);
    let r = radius as isize;
    let mut taps = Vec::with_capacity(dst_len as usize);
    for d in dst_start..(dst_start + dst_len) {
        let center = (f64::from(d) + 0.5) * scale - 0.5;
        let base = center.floor() as isize;
        let start = base - r + 1;
        let count = (radius * 2) as usize;
        let mut weights = [0.0_f32; 6];
        let mut w_sum = 0.0_f64;
        for (i, slot) in weights.iter_mut().enumerate().take(count) {
            let s = start + (i as isize);
            let w = kernel(center - (s as f64));
            *slot = w as f32;
            w_sum += w;
        }
        if w_sum.abs() > 1e-12 {
            let inv = (1.0 / w_sum) as f32;
            for w in &mut weights[..count] {
                *w *= inv;
            }
        }
        taps.push(Tap1D {
            start,
            count,
            weights,
        });
    }
    taps
}

/// Maps a destination `[dst_y0, dst_y0 + dst_h)` region to the inclusive source row range
/// `[src_y0, src_y1_excl)` required to evaluate `algo` cleanly at the boundary.
#[must_use]
pub fn source_row_range_for_region(
    src_height: u32,
    dst_height: u32,
    dst_y0: u32,
    dst_h: u32,
    algo: UpscaleAlgorithm,
) -> (u32, u32) {
    if src_height == 0 || dst_height == 0 || dst_h == 0 {
        return (0, 0);
    }
    let scale = (src_height as f64) / (dst_height as f64);
    let r = (algo.support_radius() + 1) as isize;
    let first_c = (f64::from(dst_y0) + 0.5) * scale - 0.5;
    let last_c = (f64::from(dst_y0 + dst_h - 1) + 0.5) * scale - 0.5;
    let y0 = (first_c.floor() as isize - r).clamp(0, (src_height - 1) as isize) as u32;
    let y1 = (last_c.ceil() as isize + r + 1).clamp(1, src_height as isize) as u32;
    (y0, y1)
}

/// Maps a destination `[dst_x0, dst_x0 + dst_w)` region to the inclusive source column range.
#[must_use]
pub fn source_col_range_for_region(
    src_width: u32,
    dst_width: u32,
    dst_x0: u32,
    dst_w: u32,
    algo: UpscaleAlgorithm,
) -> (u32, u32) {
    source_row_range_for_region(src_width, dst_width, dst_x0, dst_w, algo)
}

/// Upscales a full `RGBA32F` buffer (`src_w * src_h * 4` floats) to `(dst_w, dst_h)`.
pub fn upscale_rgba32f(
    src: &[f32],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    algo: UpscaleAlgorithm,
    threads: usize,
) -> Result<Vec<f32>, UpscaleError> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err(UpscaleError::InvalidDimensions(
            "source and destination dimensions must be > 0".into(),
        ));
    }
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| UpscaleError::InvalidDimensions("source size overflow".into()))?;
    if src.len() != expected {
        return Err(UpscaleError::BufferLengthMismatch {
            expected,
            actual: src.len(),
        });
    }
    let dst_len = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| UpscaleError::InvalidDimensions("destination size overflow".into()))?;
    let mut dst = vec![0.0_f32; dst_len];
    upscale_region_rgba32f(
        src,
        src_w,
        src_h,
        0,
        dst_w,
        dst_h,
        0,
        0,
        dst_w,
        dst_h,
        algo,
        threads,
        &mut dst,
    )?;
    Ok(dst)
}

/// Upscales a rectangular destination region `(dst_x0, dst_y0, region_w, region_h)` from a
/// source slab whose first row corresponds to global source row `src_slab_y0`.
///
/// The destination buffer `dst_region` must have length `region_w * region_h * 4`.
#[allow(clippy::too_many_arguments)]
pub fn upscale_region_rgba32f(
    src_slab: &[f32],
    src_total_w: u32,
    src_total_h: u32,
    src_slab_y0: u32,
    dst_total_w: u32,
    dst_total_h: u32,
    dst_x0: u32,
    dst_y0: u32,
    region_w: u32,
    region_h: u32,
    algo: UpscaleAlgorithm,
    threads: usize,
    dst_region: &mut [f32],
) -> Result<(), UpscaleError> {
    if src_total_w == 0
        || src_total_h == 0
        || dst_total_w == 0
        || dst_total_h == 0
        || region_w == 0
        || region_h == 0
    {
        return Err(UpscaleError::InvalidDimensions(
            "upscale region dimensions must be > 0".into(),
        ));
    }
    if dst_x0.checked_add(region_w).is_none_or(|e| e > dst_total_w)
        || dst_y0.checked_add(region_h).is_none_or(|e| e > dst_total_h)
    {
        return Err(UpscaleError::InvalidDimensions(
            "destination region out of bounds".into(),
        ));
    }
    let row_floats = (src_total_w as usize) * 4;
    if row_floats == 0 || !src_slab.len().is_multiple_of(row_floats) {
        return Err(UpscaleError::InvalidDimensions(
            "source slab length must be a multiple of src_total_w * 4".into(),
        ));
    }
    let src_slab_rows = (src_slab.len() / row_floats) as u32;
    if src_slab_rows == 0 || src_slab_y0.checked_add(src_slab_rows).is_none_or(|e| e > src_total_h) {
        return Err(UpscaleError::InvalidDimensions(
            "source slab row range exceeds src_total_h".into(),
        ));
    }
    let expected_dst = (region_w as usize)
        .checked_mul(region_h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| UpscaleError::InvalidDimensions("destination region overflow".into()))?;
    if dst_region.len() != expected_dst {
        return Err(UpscaleError::BufferLengthMismatch {
            expected: expected_dst,
            actual: dst_region.len(),
        });
    }

    match algo {
        UpscaleAlgorithm::Lanczos3 | UpscaleAlgorithm::MitchellNetravali => upscale_separable_region(
            src_slab,
            src_total_w,
            src_total_h,
            src_slab_y0,
            src_slab_rows,
            dst_total_w,
            dst_total_h,
            dst_x0,
            dst_y0,
            region_w,
            region_h,
            algo,
            threads,
            dst_region,
        ),
        UpscaleAlgorithm::EdgeDirected => upscale_edge_directed_region(
            src_slab,
            src_total_w,
            src_total_h,
            src_slab_y0,
            src_slab_rows,
            dst_total_w,
            dst_total_h,
            dst_x0,
            dst_y0,
            region_w,
            region_h,
            threads,
            dst_region,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn upscale_separable_region(
    src_slab: &[f32],
    src_total_w: u32,
    src_total_h: u32,
    src_slab_y0: u32,
    src_slab_rows: u32,
    dst_total_w: u32,
    dst_total_h: u32,
    dst_x0: u32,
    dst_y0: u32,
    region_w: u32,
    region_h: u32,
    algo: UpscaleAlgorithm,
    threads: usize,
    dst_region: &mut [f32],
) -> Result<(), UpscaleError> {
    let kernel: fn(f64) -> f64 = match algo {
        UpscaleAlgorithm::Lanczos3 => lanczos3_weight,
        UpscaleAlgorithm::MitchellNetravali | UpscaleAlgorithm::EdgeDirected => {
            mitchell_netravali_weight
        }
    };
    let radius = algo.support_radius();
    let x_taps = build_taps(src_total_w, dst_total_w, dst_x0, region_w, radius, kernel);
    let y_taps = build_taps(src_total_h, dst_total_h, dst_y0, region_h, radius, kernel);

    // Determine exact source rows touched by y_taps, mapped relative to src_slab_y0.
    let mut min_sy = isize::MAX;
    let mut max_sy = isize::MIN;
    let max_global_y = (src_total_h - 1) as isize;
    for t in &y_taps {
        for i in 0..t.count {
            let gy = (t.start + i as isize).clamp(0, max_global_y);
            min_sy = min_sy.min(gy);
            max_sy = max_sy.max(gy);
        }
    }
    let first_sy = min_sy.max(0) as u32;
    let last_sy = max_sy.max(0) as u32;
    if first_sy < src_slab_y0 || last_sy >= src_slab_y0 + src_slab_rows {
        return Err(UpscaleError::InvalidDimensions(format!(
            "source slab rows [{src_slab_y0}..{}) do not cover required [{first_sy}..{}]",
            src_slab_y0 + src_slab_rows,
            last_sy + 1
        )));
    }

    let inter_rows = (last_sy - first_sy + 1) as usize;
    let rw = region_w as usize;
    let rh = region_h as usize;
    let sw = src_total_w as usize;
    let sw_max = (src_total_w - 1) as isize;

    let mut horiz = vec![0.0_f32; inter_rows * rw * 4];
    let workers = threads.max(1).min(inter_rows.max(rh).max(1));
    let pool = if workers > 1 {
        Some(ThreadPool::new(workers))
    } else {
        None
    };

    // Pass 1: Horizontal resampling for required source rows only.
    let horiz_row_fn = |rel_row: usize, out_row: &mut [f32]| {
        let global_sy = first_sy as usize + rel_row;
        let slab_row = global_sy - src_slab_y0 as usize;
        let src_row = &src_slab[slab_row * sw * 4..(slab_row + 1) * sw * 4];
        for (dx, tap) in x_taps.iter().enumerate() {
            let mut acc = [0.0_f32; 4];
            for i in 0..tap.count {
                let sx = (tap.start + i as isize).clamp(0, sw_max) as usize;
                let w = tap.weights[i];
                let sp = &src_row[sx * 4..sx * 4 + 4];
                acc[0] += w * sp[0];
                acc[1] += w * sp[1];
                acc[2] += w * sp[2];
                acc[3] += w * sp[3];
            }
            let dp = &mut out_row[dx * 4..dx * 4 + 4];
            dp.copy_from_slice(&acc);
        }
    };

    if let Some(ref p) = pool {
        let horiz_ptr = horiz.as_mut_ptr() as usize;
        let row_floats_out = rw * 4;
        p.parallel_for(inter_rows, |rel_row| {
            // SAFETY: Disjoint row slices of length `rw * 4`.
            let out_row = unsafe {
                std::slice::from_raw_parts_mut(
                    (horiz_ptr as *mut f32).add(rel_row * row_floats_out),
                    row_floats_out,
                )
            };
            horiz_row_fn(rel_row, out_row);
        })
        .map_err(|idx| UpscaleError::WorkerFailure(format!("horizontal pass panic at {idx}")))?;
    } else {
        for (rel_row, out_row) in horiz.chunks_exact_mut(rw * 4).enumerate() {
            horiz_row_fn(rel_row, out_row);
        }
    }

    // Pass 2: Vertical resampling into `dst_region`.
    let vert_row_fn = |dy: usize, dst_row: &mut [f32]| {
        let tap = &y_taps[dy];
        dst_row.fill(0.0);
        for i in 0..tap.count {
            let gy = (tap.start + i as isize).clamp(0, max_global_y) as u32;
            let rel = (gy - first_sy) as usize;
            let src_row = &horiz[rel * rw * 4..(rel + 1) * rw * 4];
            let w = tap.weights[i];
            for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                *d += w * s;
            }
        }
        // Clamp negative ringing only on alpha; preserve HDR RGB or finite clamp.
        for px in dst_row.as_chunks_mut::<4>().0 {
            px[0] = px[0].max(0.0);
            px[1] = px[1].max(0.0);
            px[2] = px[2].max(0.0);
            px[3] = px[3].clamp(0.0, 1.0);
        }
    };

    if let Some(ref p) = pool {
        let dst_ptr = dst_region.as_mut_ptr() as usize;
        let row_floats_out = rw * 4;
        p.parallel_for(rh, |dy| {
            // SAFETY: Disjoint row slices of length `rw * 4`.
            let dst_row = unsafe {
                std::slice::from_raw_parts_mut(
                    (dst_ptr as *mut f32).add(dy * row_floats_out),
                    row_floats_out,
                )
            };
            vert_row_fn(dy, dst_row);
        })
        .map_err(|idx| UpscaleError::WorkerFailure(format!("vertical pass panic at {idx}")))?;
    } else {
        for (dy, dst_row) in dst_region.chunks_exact_mut(rw * 4).enumerate() {
            vert_row_fn(dy, dst_row);
        }
    }

    Ok(())
}

#[inline]
fn slab_luma(src_slab: &[f32], sw: usize, slab_rows: usize, sx: isize, local_sy: isize) -> f32 {
    let cx = sx.clamp(0, (sw - 1) as isize) as usize;
    let cy = local_sy.clamp(0, (slab_rows - 1) as isize) as usize;
    let off = (cy * sw + cx) * 4;
    0.2126 * src_slab[off] + 0.7152 * src_slab[off + 1] + 0.0722 * src_slab[off + 2]
}

#[inline]
fn slab_pixel(src_slab: &[f32], sw: usize, slab_rows: usize, sx: isize, local_sy: isize) -> [f32; 4] {
    let cx = sx.clamp(0, (sw - 1) as isize) as usize;
    let cy = local_sy.clamp(0, (slab_rows - 1) as isize) as usize;
    let off = (cy * sw + cx) * 4;
    [
        src_slab[off],
        src_slab[off + 1],
        src_slab[off + 2],
        src_slab[off + 3],
    ]
}

/// Structure-tensor gradient-guided anisotropic super-resolution.
///
/// Computes local edge tangent orientation $(t_x, t_y)$ and coherence $c \in [0, 1]$
/// from the source luminance structure tensor, blending an edge-aligned anisotropic
/// elliptical kernel with isotropic Mitchell-Netravali reconstruction and local
/// 2x2 neighborhood overshoot clamping so diagonal edges stay sharp without ringing
/// or hallucinating detail.
#[allow(clippy::too_many_arguments)]
fn upscale_edge_directed_region(
    src_slab: &[f32],
    src_total_w: u32,
    src_total_h: u32,
    src_slab_y0: u32,
    src_slab_rows: u32,
    dst_total_w: u32,
    dst_total_h: u32,
    dst_x0: u32,
    dst_y0: u32,
    region_w: u32,
    region_h: u32,
    threads: usize,
    dst_region: &mut [f32],
) -> Result<(), UpscaleError> {
    // Compute baseline Mitchell-Netravali into `dst_region` first.
    upscale_separable_region(
        src_slab,
        src_total_w,
        src_total_h,
        src_slab_y0,
        src_slab_rows,
        dst_total_w,
        dst_total_h,
        dst_x0,
        dst_y0,
        region_w,
        region_h,
        UpscaleAlgorithm::MitchellNetravali,
        threads,
        dst_region,
    )?;

    let sw = src_total_w as usize;
    let srows = src_slab_rows as usize;
    let rw = region_w as usize;
    let rh = region_h as usize;

    // Precompute source gradients (jxx, jyy, jxy) on the slab.
    let mut grad_x = vec![0.0_f32; sw * srows];
    let mut grad_y = vec![0.0_f32; sw * srows];
    for sy in 0..srows {
        let sy_i = sy as isize;
        for sx in 0..sw {
            let sx_i = sx as isize;
            let gx = -slab_luma(src_slab, sw, srows, sx_i - 1, sy_i - 1)
                + slab_luma(src_slab, sw, srows, sx_i + 1, sy_i - 1)
                - 2.0 * slab_luma(src_slab, sw, srows, sx_i - 1, sy_i)
                + 2.0 * slab_luma(src_slab, sw, srows, sx_i + 1, sy_i)
                - slab_luma(src_slab, sw, srows, sx_i - 1, sy_i + 1)
                + slab_luma(src_slab, sw, srows, sx_i + 1, sy_i + 1);
            let gy = -slab_luma(src_slab, sw, srows, sx_i - 1, sy_i - 1)
                - 2.0 * slab_luma(src_slab, sw, srows, sx_i, sy_i - 1)
                - slab_luma(src_slab, sw, srows, sx_i + 1, sy_i - 1)
                + slab_luma(src_slab, sw, srows, sx_i - 1, sy_i + 1)
                + 2.0 * slab_luma(src_slab, sw, srows, sx_i, sy_i + 1)
                + slab_luma(src_slab, sw, srows, sx_i + 1, sy_i + 1);
            grad_x[sy * sw + sx] = gx * 0.25;
            grad_y[sy * sw + sx] = gy * 0.25;
        }
    }

    let scale_x = (src_total_w as f64) / (dst_total_w as f64);
    let scale_y = (src_total_h as f64) / (dst_total_h as f64);
    let slab_y0_i = src_slab_y0 as isize;
    let src_h_max = (src_total_h - 1) as isize;
    let src_w_max = (src_total_w - 1) as isize;

    let row_fn = |dy: usize, dst_row: &mut [f32]| {
        let gy_coord = ((f64::from(dst_y0 + dy as u32) + 0.5) * scale_y - 0.5) as f32;
        let base_sy_global = (gy_coord.floor() as isize).clamp(0, src_h_max);
        let base_sy_local = (base_sy_global - slab_y0_i).clamp(0, (srows - 1) as isize);

        for dx in 0..rw {
            let gx_coord = ((f64::from(dst_x0 + dx as u32) + 0.5) * scale_x - 0.5) as f32;
            let base_sx = (gx_coord.floor() as isize).clamp(0, src_w_max);

            // Structure tensor over 3x3 around nearest source pixel.
            let mut jxx = 0.0_f32;
            let mut jyy = 0.0_f32;
            let mut jxy = 0.0_f32;
            for oy in -1_isize..=1 {
                let ly = (base_sy_local + oy).clamp(0, (srows - 1) as isize) as usize;
                for ox in -1_isize..=1 {
                    let lx = (base_sx + ox).clamp(0, src_w_max) as usize;
                    let g_x = grad_x[ly * sw + lx];
                    let g_y = grad_y[ly * sw + lx];
                    jxx += g_x * g_x;
                    jyy += g_y * g_y;
                    jxy += g_x * g_y;
                }
            }

            let trace = jxx + jyy;
            let diff = jxx - jyy;
            let disc = (diff * diff + 4.0 * jxy * jxy).sqrt();
            let lambda1 = 0.5 * (trace + disc);
            let lambda2 = 0.5 * (trace - disc);
            let coherence = if trace > 1e-5 {
                let raw_c = (lambda1 - lambda2) / (lambda1 + lambda2 + 1e-4);
                let strength = lambda1.sqrt() / (lambda1.sqrt() + 0.04);
                (raw_c * strength).clamp(0.0, 1.0)
            } else {
                0.0
            };

            if coherence < 0.12 {
                continue;
            }

            // Edge tangent is perpendicular to dominant gradient eigenvector (gx, gy).
            let theta = 0.5 * (2.0 * jxy).atan2(diff);
            let nx = theta.cos();
            let ny = theta.sin();
            let tx = -ny;
            let ty = nx;

            // Anisotropic Gaussian-Mitchell weights: narrow across edge normal, wider along tangent.
            let inv_s_perp2 = 1.0 / (0.48 * 0.48);
            let inv_s_para2 = 1.0 / (1.15 * 1.15);

            let mut acc = [0.0_f32; 4];
            let mut w_sum = 0.0_f32;
            let mut min_nb = [f32::INFINITY; 4];
            let mut max_nb = [f32::NEG_INFINITY; 4];

            for oy in -1_isize..=2 {
                let sy_g = (base_sy_global + oy).clamp(0, src_h_max);
                let sy_l = (sy_g - slab_y0_i).clamp(0, (srows - 1) as isize);
                let dy_s = (sy_g as f32) - gy_coord;
                for ox in -1_isize..=2 {
                    let sx_g = (base_sx + ox).clamp(0, src_w_max);
                    let dx_s = (sx_g as f32) - gx_coord;

                    let p = slab_pixel(src_slab, sw, srows, sx_g, sy_l);
                    if (0..=1).contains(&ox) && (0..=1).contains(&oy) {
                        for c in 0..4 {
                            min_nb[c] = min_nb[c].min(p[c]);
                            max_nb[c] = max_nb[c].max(p[c]);
                        }
                    }

                    let d_perp = dx_s * nx + dy_s * ny;
                    let d_para = dx_s * tx + dy_s * ty;
                    let w = (-0.5 * (d_perp * d_perp * inv_s_perp2 + d_para * d_para * inv_s_para2))
                        .exp();
                    acc[0] += w * p[0];
                    acc[1] += w * p[1];
                    acc[2] += w * p[2];
                    acc[3] += w * p[3];
                    w_sum += w;
                }
            }

            if w_sum > 1e-8 {
                let dp = &mut dst_row[dx * 4..dx * 4 + 4];
                let inv = 1.0 / w_sum;
                let blend = (coherence * 0.85).clamp(0.0, 0.85);
                for c in 0..4 {
                    let dir = (acc[c] * inv).clamp(min_nb[c], max_nb[c]);
                    let val = dp[c] * (1.0 - blend) + dir * blend;
                    dp[c] = if c == 3 { val.clamp(0.0, 1.0) } else { val.max(0.0) };
                }
            }
        }
    };

    let workers = threads.max(1).min(rh.max(1));
    if workers > 1 {
        let pool = ThreadPool::new(workers);
        let dst_ptr = dst_region.as_mut_ptr() as usize;
        let row_floats_out = rw * 4;
        pool.parallel_for(rh, |dy| {
            // SAFETY: Each worker owns a distinct output row `dy` (`dy < rh`) of `dst_region` and `parallel_for` joins before returning.
            let dst_row = unsafe {
                std::slice::from_raw_parts_mut(
                    (dst_ptr as *mut f32).add(dy * row_floats_out),
                    row_floats_out,
                )
            };
            row_fn(dy, dst_row);
        })
        .map_err(|idx| UpscaleError::WorkerFailure(format!("edge-directed panic at {idx}")))?;
    } else {
        for (dy, dst_row) in dst_region.chunks_exact_mut(rw * 4).enumerate() {
            row_fn(dy, dst_row);
        }
    }

    Ok(())
}
