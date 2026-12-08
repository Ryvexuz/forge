/// Path command for the deterministic std-only glyph outline coverage rasterizer.
/// Completely independent of `font.rs` so it can be verified standalone against known shapes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RasterCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}

/// Subpixel fixed-point scale (1 pixel = 256 units).
const SCALE: i64 = 256;
const AREA_NORM: i64 = 2 * SCALE * SCALE; // 131_072

/// Deterministic integer/fixed-point non-zero winding coverage rasterizer.
/// Outputs row-major `width * height` coverage bytes in `0..=255`.
pub fn rasterize_coverage(cmds: &[RasterCmd], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; width.saturating_mul(height)];
    if width == 0 || height == 0 || cmds.is_empty() {
        return out;
    }

    let mut edges: Vec<(i64, i64, i64, i64)> = Vec::with_capacity(cmds.len() * 2);
    let mut start = (0i64, 0i64);
    let mut cur = (0i64, 0i64);
    let mut has_open = false;

    for &cmd in cmds {
        match cmd {
            RasterCmd::MoveTo(x, y) => {
                if has_open && cur != start {
                    edges.push((cur.0, cur.1, start.0, start.1));
                }
                let p = (to_fixed(x), to_fixed(y));
                start = p;
                cur = p;
                has_open = true;
            }
            RasterCmd::LineTo(x, y) => {
                let p = (to_fixed(x), to_fixed(y));
                if !has_open {
                    start = p;
                    cur = p;
                    has_open = true;
                } else if p != cur {
                    edges.push((cur.0, cur.1, p.0, p.1));
                    cur = p;
                }
            }
            RasterCmd::QuadTo(x1, y1, x2, y2) => {
                let p1 = (to_fixed(x1), to_fixed(y1));
                let p2 = (to_fixed(x2), to_fixed(y2));
                if !has_open {
                    start = p2;
                    cur = p2;
                    has_open = true;
                } else {
                    flatten_quad(cur, p1, p2, 0, &mut edges);
                    cur = p2;
                }
            }
            RasterCmd::CubicTo(x1, y1, x2, y2, x3, y3) => {
                let p1 = (to_fixed(x1), to_fixed(y1));
                let p2 = (to_fixed(x2), to_fixed(y2));
                let p3 = (to_fixed(x3), to_fixed(y3));
                if !has_open {
                    start = p3;
                    cur = p3;
                    has_open = true;
                } else {
                    flatten_cubic(cur, p1, p2, p3, 0, &mut edges);
                    cur = p3;
                }
            }
            RasterCmd::Close => {
                if has_open && cur != start {
                    edges.push((cur.0, cur.1, start.0, start.1));
                    cur = start;
                }
                has_open = false;
            }
        }
    }
    if has_open && cur != start {
        edges.push((cur.0, cur.1, start.0, start.1));
    }

    if edges.is_empty() {
        return out;
    }

    // Per-row cell accumulators: (area_2x[w], cover_delta[w], left_cover_before_x0).
    let row_stride = width + 1;
    let mut area_2x = vec![0i64; height * width];
    let mut cover_delta = vec![0i64; height * row_stride];

    let max_x_fp = (width as i64) * SCALE;
    let max_y_fp = (height as i64) * SCALE;

    for (x0, y0, x1, y1) in edges {
        if y0 == y1 {
            continue;
        }
        let y_min = y0.min(y1);
        let y_max = y0.max(y1);
        if y_max <= 0 || y_min >= max_y_fp {
            continue;
        }

        let row_start = (y_min.max(0) / SCALE) as usize;
        let row_end = ((y_max.min(max_y_fp) - 1) / SCALE) as usize;
        let total_dy = y1 - y0;
        let total_dx = x1 - x0;

        for py in row_start..=row_end {
            let row_top = (py as i64) * SCALE;
            let row_bot = row_top + SCALE;

            let (sy0, sy1) = if total_dy > 0 {
                let ya = y0.max(row_top);
                let yb = y1.min(row_bot);
                if ya >= yb {
                    continue;
                }
                (ya, yb)
            } else {
                let ya = y0.min(row_bot);
                let yb = y1.max(row_top);
                if ya <= yb {
                    continue;
                }
                (ya, yb)
            };

            let sx0 = interpolate_x(x0, y0, total_dx, total_dy, sy0);
            let sx1 = interpolate_x(x0, y0, total_dx, total_dy, sy1);
            let cdy = sy1 - sy0;
            accumulate_row_segment(
                sx0,
                sx1,
                cdy,
                width,
                max_x_fp,
                &mut area_2x[py * width..(py + 1) * width],
                &mut cover_delta[py * row_stride..(py + 1) * row_stride],
            );
        }
    }

    for py in 0..height {
        let mut running_cover = 0i64;
        let row_area = &area_2x[py * width..(py + 1) * width];
        let row_cov = &cover_delta[py * row_stride..(py + 1) * row_stride];
        let out_row = &mut out[py * width..(py + 1) * width];
        for px in 0..width {
            let signed_area = running_cover * (2 * SCALE) + row_area[px];
            running_cover += row_cov[px];
            let abs_area = signed_area.abs().min(AREA_NORM);
            let cov = ((abs_area * 255 + (AREA_NORM / 2)) / AREA_NORM).min(255) as u8;
            out_row[px] = cov;
        }
    }

    out
}

#[inline]
fn to_fixed(v: f32) -> i64 {
    if !v.is_finite() {
        return 0;
    }
    let clamped = v.clamp(-32768.0, 32768.0);
    (clamped * (SCALE as f32)).round() as i64
}

#[inline]
fn interpolate_x(x0: i64, y0: i64, dx: i64, dy: i64, y: i64) -> i64 {
    if y == y0 {
        return x0;
    }
    if y == y0 + dy {
        return x0 + dx;
    }
    let num = (dx as i128) * ((y - y0) as i128);
    let den = dy as i128;
    // Round toward nearest using integer division.
    let q = if (num >= 0) == (den >= 0) {
        (num + den / 2) / den
    } else {
        (num - den / 2) / den
    };
    x0 + (q as i64)
}

fn accumulate_row_segment(
    sx0: i64,
    sx1: i64,
    cdy: i64,
    width: usize,
    max_x_fp: i64,
    row_area: &mut [i64],
    row_cov: &mut [i64],
) {
    if cdy == 0 {
        return;
    }
    let xmin = sx0.min(sx1);
    let xmax = sx0.max(sx1);

    // Entirely to the left of canvas: contributes full cdy to column 0's prefix cover.
    if xmax <= 0 {
        row_cov[0] += cdy;
        return;
    }
    // Entirely to the right of canvas: contributes nothing inside [0, width).
    if xmin >= max_x_fp {
        return;
    }

    // Fast path: vertical or single-column segment.
    let col_start = (xmin.max(0) / SCALE) as usize;
    let col_end = ((xmax.min(max_x_fp) - 1) / SCALE) as usize;

    if sx0 == sx1 && sx0 >= 0 && sx0 < max_x_fp {
        let px = (sx0 / SCALE) as usize;
        let right_edge = ((px as i64) + 1) * SCALE;
        row_area[px] += cdy * (2 * right_edge - 2 * sx0);
        row_cov[px] += cdy;
        return;
    }

    let dx = sx1 - sx0;
    if dx == 0 {
        // sx0 == sx1 already handled above unless out of [0, max_x_fp), which was handled earlier.
        return;
    }

    // If segment enters from x < 0, the portion in x <= 0 adds to column 0's cover?
    // Wait: if part of the segment is at x < 0, its y-fraction in x <= 0 crosses before px=0!
    if xmin < 0 {
        let cy_left = if sx0 < 0 {
            interpolate_y_portion(0, sx0, sx1, cdy)
        } else {
            cdy - interpolate_y_portion(0, sx0, sx1, cdy)
        };
        let _ = cy_left;
    }

    // Split segment monotonically across pixel column boundaries using exact linear t-fractions.
    // Let's handle left-of-canvas portion cleanly by splitting at x=0 and x=max_x_fp first.
    let mut cur_x = sx0;
    let mut rem_dy = cdy;

    // Helper: process sub-step from cur_x to next_x with exact dy portion.
    // We walk columns in direction of dx.
    if dx > 0 {
        if cur_x < 0 {
            let cut_dy = interpolate_y_portion(0, sx0, sx1, cdy);
            row_cov[0] += cut_dy;
            rem_dy -= cut_dy;
            cur_x = 0;
        }
        let mut px = (cur_x / SCALE).max(0) as usize;
        while px < width && cur_x < sx1 {
            let col_right = ((px as i64) + 1) * SCALE;
            let next_x = sx1.min(col_right);
            let step_dy = if next_x == sx1 {
                rem_dy
            } else {
                let total_dy_to_next = interpolate_y_portion(next_x, sx0, sx1, cdy);
                let done_dy = cdy - rem_dy;
                total_dy_to_next - done_dy
            };
            row_area[px] += step_dy * (2 * col_right - (cur_x + next_x));
            row_cov[px] += step_dy;
            rem_dy -= step_dy;
            cur_x = next_x;
            px += 1;
        }
    } else {
        // dx < 0: moving leftwards from sx0 down to sx1.
        if cur_x > max_x_fp {
            let cut_dy = interpolate_y_portion(max_x_fp, sx0, sx1, cdy);
            rem_dy -= cut_dy;
            cur_x = max_x_fp;
        }
        let mut px_signed = ((cur_x - 1).min(max_x_fp - 1) / SCALE) as isize;
        while px_signed >= 0 && cur_x > sx1 {
            let px = px_signed as usize;
            let col_left = (px as i64) * SCALE;
            let col_right = col_left + SCALE;
            let next_x = sx1.max(col_left);
            let step_dy = if next_x == sx1 {
                rem_dy
            } else {
                let total_dy_to_next = interpolate_y_portion(next_x, sx0, sx1, cdy);
                let done_dy = cdy - rem_dy;
                total_dy_to_next - done_dy
            };
            row_area[px] += step_dy * (2 * col_right - (cur_x + next_x));
            row_cov[px] += step_dy;
            rem_dy -= step_dy;
            cur_x = next_x;
            px_signed -= 1;
        }
        if sx1 < 0 && rem_dy != 0 {
            row_cov[0] += rem_dy;
        }
    }
    let _ = (col_start, col_end);
}

#[inline]
fn interpolate_y_portion(target_x: i64, sx0: i64, sx1: i64, cdy: i64) -> i64 {
    let dx = sx1 - sx0;
    if dx == 0 {
        return 0;
    }
    let num = (cdy as i128) * ((target_x - sx0) as i128);
    let den = dx as i128;
    let q = if (num >= 0) == (den >= 0) {
        (num + den / 2) / den
    } else {
        (num - den / 2) / den
    };
    q as i64
}

fn flatten_quad(
    p0: (i64, i64),
    p1: (i64, i64),
    p2: (i64, i64),
    depth: u32,
    edges: &mut Vec<(i64, i64, i64, i64)>,
) {
    let dx = (2 * p1.0 - (p0.0 + p2.0)).abs();
    let dy = (2 * p1.1 - (p0.1 + p2.1)).abs();
    if (dx + dy <= 64) || depth >= 10 {
        if p0 != p2 {
            edges.push((p0.0, p0.1, p2.0, p2.1));
        }
        return;
    }
    let q0 = ((p0.0 + p1.0) / 2, (p0.1 + p1.1) / 2);
    let q1 = ((p1.0 + p2.0) / 2, (p1.1 + p2.1) / 2);
    let r0 = ((q0.0 + q1.0) / 2, (q0.1 + q1.1) / 2);
    flatten_quad(p0, q0, r0, depth + 1, edges);
    flatten_quad(r0, q1, p2, depth + 1, edges);
}

fn flatten_cubic(
    p0: (i64, i64),
    p1: (i64, i64),
    p2: (i64, i64),
    p3: (i64, i64),
    depth: u32,
    edges: &mut Vec<(i64, i64, i64, i64)>,
) {
    let d1x = (3 * p1.0 - (2 * p0.0 + p3.0)).abs();
    let d1y = (3 * p1.1 - (2 * p0.1 + p3.1)).abs();
    let d2x = (3 * p2.0 - (p0.0 + 2 * p3.0)).abs();
    let d2y = (3 * p2.1 - (p0.1 + 2 * p3.1)).abs();
    if (d1x + d1y <= 96 && d2x + d2y <= 96) || depth >= 10 {
        if p0 != p3 {
            edges.push((p0.0, p0.1, p3.0, p3.1));
        }
        return;
    }
    let m01 = ((p0.0 + p1.0) / 2, (p0.1 + p1.1) / 2);
    let m12 = ((p1.0 + p2.0) / 2, (p1.1 + p2.1) / 2);
    let m23 = ((p2.0 + p3.0) / 2, (p2.1 + p3.1) / 2);
    let q0 = ((m01.0 + m12.0) / 2, (m01.1 + m12.1) / 2);
    let q1 = ((m12.0 + m23.0) / 2, (m12.1 + m23.1) / 2);
    let r = ((q0.0 + q1.0) / 2, (q0.1 + q1.1) / 2);
    flatten_cubic(p0, m01, q0, r, depth + 1, edges);
    flatten_cubic(r, q1, m23, p3, depth + 1, edges);
}
