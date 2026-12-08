//! Analytic signed-area coverage scanline rasterizer for filled polylines.
//!
//! Uses exact trapezoidal integration per pixel row and column:
//! each segment is clipped vertically to `[y, y + 1]` and horizontally to `[0, width]`,
//! accumulating signed area (`dy * (1 - x_mid_local)`) inside crossed pixels and total
//! winding (`dy`) propagated across pixels to the right. Off-canvas segments left of
//! `x = 0` accumulate in `O(1)` into the row's initial winding; segments right of
//! `x = width` or outside `[0, height]` are skipped in `O(1)`.

use crate::geom::{Point, Polyline};
use crate::image::Mask;
use crate::path::FillRule;

#[derive(Debug, Clone, Copy)]
struct Edge {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    y_min: f32,
    y_max: f32,
}

fn push_edge(edges: &mut Vec<Edge>, a: Point, b: Point, h_limit: f32) {
    if !a.is_finite() || !b.is_finite() {
        return;
    }
    if (b.y - a.y).abs() <= 1e-12 {
        return;
    }
    let y_min = a.y.min(b.y);
    let y_max = a.y.max(b.y);
    if y_max <= 0.0 || y_min >= h_limit {
        return;
    }
    edges.push(Edge {
        x0: a.x,
        y0: a.y,
        x1: b.x,
        y1: b.y,
        y_min,
        y_max,
    });
}

#[inline]
fn coverage_from_winding(w: f32, fill_rule: FillRule) -> f32 {
    match fill_rule {
        FillRule::NonZero => w.abs().clamp(0.0, 1.0),
        FillRule::EvenOdd => {
            let m = w.abs() % 2.0;
            let v = if m > 1.0 { 2.0 - m } else { m };
            v.clamp(0.0, 1.0)
        }
    }
}

/// Rasterizes `polylines` into an analytic `[0.0, 1.0]` pixel coverage [`Mask`].
#[must_use]
pub fn fill(polylines: &[Polyline], fill_rule: FillRule, width: u32, height: u32) -> Mask {
    let mut mask = Mask::new(width, height);
    if width == 0 || height == 0 || polylines.is_empty() {
        return mask;
    }

    let w_f = width as f32;
    let h_f = height as f32;

    let mut edges = Vec::new();
    for poly in polylines {
        if poly.points.len() < 2 {
            continue;
        }
        for pair in poly.points.windows(2) {
            push_edge(&mut edges, pair[0], pair[1], h_f);
        }
        // Always implicitly close contours when filling, matching SVG fill semantics.
        let first = poly.points[0];
        let last = *poly.points.last().expect("len >= 2");
        if (first.x - last.x).abs() > 1e-12 || (first.y - last.y).abs() > 1e-12 {
            push_edge(&mut edges, last, first, h_f);
        }
    }

    if edges.is_empty() {
        return mask;
    }

    let w_usize = width as usize;
    let mut area = vec![0.0_f32; w_usize];
    let mut after = vec![0.0_f32; w_usize];

    for py in 0..height {
        let y_top = py as f32;
        let y_bot = (py + 1) as f32;
        area.fill(0.0);
        after.fill(0.0);
        let mut acc_start = 0.0_f32;

        for &e in &edges {
            if e.y_max <= y_top || e.y_min >= y_bot {
                continue;
            }
            let dy_full = e.y1 - e.y0;
            let dx_full = e.x1 - e.x0;

            // Clip vertically to [y_top, y_bot] preserving orientation (sx0, sy0) -> (sx1, sy1).
            let t0 = if e.y0 < y_top {
                (y_top - e.y0) / dy_full
            } else if e.y0 > y_bot {
                (y_bot - e.y0) / dy_full
            } else {
                0.0
            };
            let t1 = if e.y1 < y_top {
                (y_top - e.y0) / dy_full
            } else if e.y1 > y_bot {
                (y_bot - e.y0) / dy_full
            } else {
                1.0
            };

            let sx0 = e.x0 + t0 * dx_full;
            let sy0 = (e.y0 + t0 * dy_full).clamp(y_top, y_bot);
            let sx1 = e.x0 + t1 * dx_full;
            let sy1 = (e.y0 + t1 * dy_full).clamp(y_top, y_bot);
            let sdy = sy1 - sy0;
            if sdy.abs() <= 1e-12 {
                continue;
            }

            let x_min = sx0.min(sx1);
            let x_max = sx0.max(sx1);

            // Fast O(1) off-canvas checks.
            if x_max <= 0.0 {
                acc_start += sdy;
                continue;
            }
            if x_min >= w_f {
                continue;
            }

            let sdx = sx1 - sx0;
            if sdx.abs() <= 1e-9 {
                // Nearly vertical segment within [0, w_f).
                let px_f = (0.5 * (sx0 + sx1)).clamp(0.0, w_f - 1e-6);
                let col = (px_f.floor() as usize).min(w_usize - 1);
                let x_local = px_f - (col as f32);
                area[col] += sdy * (1.0 - x_local);
                after[col] += sdy;
                continue;
            }

            // Order endpoints left-to-right by x, carrying signed dy per unit x.
            // Note: moving from sx0 -> sx1 has total delta y = sdy.
            let (lx, ly, rx, ry) = if sx0 < sx1 {
                (sx0, sy0, sx1, sy1)
            } else {
                (sx1, sy1, sx0, sy0)
            };
            let ldx = rx - lx;
            let slope_y_per_x = (ry - ly) / ldx;
            // Sign flips if we swapped endpoints so dy always reflects original direction.
            let dir_sign = if sx0 < sx1 { 1.0_f32 } else { -1.0_f32 };

            if lx < 0.0 {
                let cx_end = rx.min(0.0);
                let sub_dy = (cx_end - lx) * slope_y_per_x * dir_sign;
                acc_start += sub_dy;
            }

            let x_start = lx.max(0.0);
            let x_end = rx.min(w_f);
            if x_end <= x_start {
                continue;
            }

            let col_start = (x_start.floor() as usize).min(w_usize - 1);
            let col_end = ((x_end - 1e-6).max(x_start).floor() as usize).min(w_usize - 1);

            for col in col_start..=col_end {
                let c_left = col as f32;
                let c_right = (col + 1) as f32;
                let px0 = x_start.max(c_left);
                let px1 = x_end.min(c_right);
                if px1 <= px0 {
                    continue;
                }
                let sub_dy = (px1 - px0) * slope_y_per_x * dir_sign;
                let mid_local = 0.5 * (px0 + px1) - c_left;
                area[col] += sub_dy * (1.0 - mid_local);
                after[col] += sub_dy;
            }
        }

        let row_off = (py as usize) * w_usize;
        let mut acc = acc_start;
        for col in 0..w_usize {
            let w = acc + area[col];
            mask.coverage[row_off + col] = coverage_from_winding(w, fill_rule);
            acc += after[col];
        }
    }

    mask
}
