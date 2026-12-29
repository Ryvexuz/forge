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

/// Streams analytic `[0.0, 1.0]` pixel coverage row-by-row for `polylines` into `on_row`.
///
/// Only rows intersecting the vertical extent of `polylines` are visited; each callback
/// receives `(py, x_start, row_cov)` where `row_cov[i]` is the coverage at column `x_start + i`
/// and all columns outside `[x_start, x_start + row_cov.len())` have exact coverage `0.0`.
pub(crate) fn fill_rows<F>(
    polylines: &[Polyline],
    fill_rule: FillRule,
    width: u32,
    height: u32,
    mut on_row: F,
) where
    F: FnMut(usize, usize, &[f32]),
{
    if width == 0 || height == 0 || polylines.is_empty() {
        return;
    }

    let w_usize = width as usize;
    let h_usize = height as usize;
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
        return;
    }

    // Build CSR y-buckets by first scanline each edge enters, preserving original edge order.
    let mut min_py = h_usize;
    let mut max_py = 0_usize;
    let mut counts = vec![0_u32; h_usize];
    for e in &edges {
        let y_start = (e.y_min.max(0.0).floor() as usize).min(h_usize - 1);
        let y_end = ((e.y_max.min(h_f).ceil() as usize).saturating_sub(1)).min(h_usize - 1);
        counts[y_start] += 1;
        min_py = min_py.min(y_start);
        max_py = max_py.max(y_end);
    }

    let span_rows = max_py - min_py + 1;
    let mut offsets = vec![0_u32; span_rows + 1];
    let mut acc_off = 0_u32;
    for r in 0..span_rows {
        offsets[r] = acc_off;
        acc_off += counts[min_py + r];
    }
    offsets[span_rows] = acc_off;

    let mut write_pos = offsets[..span_rows].to_vec();
    let mut bucket_edges = vec![0_u32; edges.len()];
    for (idx, e) in edges.iter().enumerate() {
        let y_start = (e.y_min.max(0.0).floor() as usize).min(h_usize - 1);
        let slot = y_start - min_py;
        bucket_edges[write_pos[slot] as usize] = idx as u32;
        write_pos[slot] += 1;
    }

    let mut active: Vec<u32> = Vec::new();
    let mut area = vec![0.0_f32; w_usize];
    let mut after = vec![0.0_f32; w_usize];
    let mut row_cov = vec![0.0_f32; w_usize];

    for py in min_py..=max_py {
        let y_top = py as f32;
        let y_bot = (py + 1) as f32;

        // Retire edges ending at or above y_top, then insert edges starting on this scanline.
        // Keep active sorted by original edge index so f32 accumulation is bit-identical.
        active.retain(|&idx| edges[idx as usize].y_max > y_top);
        let slot = py - min_py;
        let b_start = offsets[slot] as usize;
        let b_end = offsets[slot + 1] as usize;
        if b_start < b_end {
            let need_sort = !active.is_empty();
            active.extend_from_slice(&bucket_edges[b_start..b_end]);
            if need_sort {
                active.sort_unstable();
            }
        }
        if active.is_empty() {
            continue;
        }

        let mut acc_start = 0.0_f32;
        let mut col_min = w_usize;
        let mut col_max = 0_usize;

        for &idx in &active {
            let e = edges[idx as usize];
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
                col_min = col_min.min(col);
                col_max = col_max.max(col);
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
            col_min = col_min.min(col_start);
            col_max = col_max.max(col_end);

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

        if col_min > col_max {
            // No edges crossed [0, width) on this row; winding is constant acc_start.
            let cov = coverage_from_winding(acc_start, fill_rule);
            if cov > 0.0 {
                row_cov.fill(cov);
                on_row(py, 0, &row_cov);
            }
            continue;
        }

        let span_start = if acc_start == 0.0 { col_min } else { 0 };
        let mut acc = acc_start;
        for col in span_start..=col_max {
            let w = acc + area[col];
            row_cov[col] = coverage_from_winding(w, fill_rule);
            acc += after[col];
            area[col] = 0.0;
            after[col] = 0.0;
        }

        let tail_cov = coverage_from_winding(acc, fill_rule);
        let span_end = if tail_cov == 0.0 {
            col_max + 1
        } else {
            row_cov[col_max + 1..w_usize].fill(tail_cov);
            w_usize
        };
        on_row(py, span_start, &row_cov[span_start..span_end]);
    }
}

/// Rasterizes `polylines` into an analytic `[0.0, 1.0]` pixel coverage [`Mask`].
#[must_use]
pub fn fill(polylines: &[Polyline], fill_rule: FillRule, width: u32, height: u32) -> Mask {
    let mut mask = Mask::new(width, height);
    let w_usize = width as usize;
    fill_rows(polylines, fill_rule, width, height, |py, x_start, row| {
        let dst_off = py * w_usize + x_start;
        mask.coverage[dst_off..dst_off + row.len()].copy_from_slice(row);
    });
    mask
}
