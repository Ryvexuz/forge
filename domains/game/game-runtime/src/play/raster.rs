//! Clip once and give each worker disjoint rows. Edge equations stay in
//! global pixel coordinates and equal-depth ties retain submission order.
use super::{Projected, RunnerMaterial};

pub(super) fn draw_scene(
    triangles: &[Projected],
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
) {
    draw_rows(triangles, buf, depth, w, h, workers(w, h));
}

pub(super) fn workers(w: usize, h: usize) -> usize {
    if w * h < 320 * 360 {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min((w * h).div_ceil(256 * 1024))
    }
}

fn draw_rows(
    triangles: &[Projected],
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    workers: usize,
) {
    let rows = h.div_ceil(workers);
    let render = |first: usize, pixels: &mut [u8], z: &mut [f32]| {
        let count = z.len() / w;
        for &tri in triangles {
            if tri.points.iter().all(|p| p.1 < first as f32)
                || tri.points.iter().all(|p| p.1 > (first + count) as f32)
            {
                continue;
            }
            band(pixels, z, w, count, first, tri, None);
        }
    };
    if rows == h {
        render(0, buf, depth);
        return;
    }
    std::thread::scope(|scope| {
        let mut bands = buf[..w * h * 4]
            .chunks_mut(rows * w * 4)
            .zip(depth.chunks_mut(rows * w))
            .enumerate();
        let (_, (pixels, z)) = bands.next().unwrap();
        for (i, (p, d)) in bands {
            scope.spawn(move || render(i * rows, p, d));
        }
        render(0, pixels, z);
    });
}

const SUBPIX_BITS: u32 = 8;
const SUBPIX_ONE_I64: i64 = 1 << SUBPIX_BITS;
const SUBPIX_HALF_I64: i64 = SUBPIX_ONE_I64 / 2;
const SUBPIX_ONE_I128: i128 = 1 << SUBPIX_BITS;
const SUBPIX_HALF_I128: i128 = SUBPIX_ONE_I128 / 2;
const SUBPIX_SCALE_F64: f64 = SUBPIX_ONE_I64 as f64;
const MAX_FAST_COORD_PX: f32 = 2_000_000.0;
const MAX_WIDE_COORD_PX: f32 = 1e14;
const MAX_FAST_DIM: usize = 65_536;

#[inline]
fn snap_subpix_i64(v: f32) -> i64 {
    (f64::from(v) * SUBPIX_SCALE_F64).round_ties_even() as i64
}

#[inline]
fn snap_subpix_i128(v: f32) -> i128 {
    (f64::from(v) * SUBPIX_SCALE_F64).round_ties_even() as i128
}

#[inline]
fn edge_i64(a: (i64, i64), b: (i64, i64), c: (i64, i64)) -> i64 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

#[inline]
fn edge_i128(a: (i128, i128), b: (i128, i128), c: (i128, i128)) -> i128 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

#[inline]
fn is_top_left_i64(a: (i64, i64), b: (i64, i64)) -> bool {
    let dy = b.1 - a.1;
    dy > 0 || (dy == 0 && b.0 < a.0)
}

#[inline]
fn is_top_left_i128(a: (i128, i128), b: (i128, i128)) -> bool {
    let dy = b.1 - a.1;
    dy > 0 || (dy == 0 && b.0 < a.0)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn shade_tri_pixel(
    buf: &mut [u8],
    depth: &mut [f32],
    idx: usize,
    u0: f32,
    u1: f32,
    u2: f32,
    z0: f32,
    z1: f32,
    z2: f32,
    inv_area: f32,
    c0: [f32; 3],
    c1: [f32; 3],
    c2: [f32; 3],
    texture: Option<&RunnerMaterial>,
) {
    let pw0 = u0 * z0;
    let pw1 = u1 * z1;
    let pw2 = u2 * z2;
    let wz = pw0 + pw1 + pw2;
    let inv_z = wz * inv_area;
    if inv_z > depth[idx] {
        depth[idx] = inv_z;
        let inv_wz = 1.0 / wz;
        let a0 = pw0 * inv_wz;
        let a1 = pw1 * inv_wz;
        let a2 = pw2 * inv_wz;
        let rgb = if let Some(material) = texture {
            // Clip attributes in camera space above, then recover
            // perspective-correct UVs using reciprocal depth.
            let u = a0 * c0[0] + a1 * c1[0] + a2 * c2[0];
            let v = a0 * c0[1] + a1 * c1[1] + a2 * c2[1];
            material.shade(u, v, c0[2])
        } else {
            // Perspective-correct vertex color interpolation.
            [
                a0 * c0[0] + a1 * c1[0] + a2 * c2[0],
                a0 * c0[1] + a1 * c1[1] + a2 * c2[1],
                a0 * c0[2] + a1 * c1[2] + a2 * c2[2],
            ]
        };
        let [r, g, b] = rgb.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
        let off = idx * 4;
        buf[off] = b;
        buf[off + 1] = g;
        buf[off + 2] = r;
        buf[off + 3] = 255;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn raster_tri_z(
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    p0: (f32, f32, f32),
    p1: (f32, f32, f32),
    p2: (f32, f32, f32),
    c0: [f32; 3],
    c1: [f32; 3],
    c2: [f32; 3],
    texture: Option<&RunnerMaterial>,
) {
    band(
        buf,
        depth,
        w,
        h,
        0,
        Projected {
            points: [p0, p1, p2],
            colors: [c0, c1, c2],
        },
        texture,
    );
}

fn band(
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    first: usize,
    tri: Projected,
    texture: Option<&RunnerMaterial>,
) {
    let [p0, p1, p2] = tri.points;
    let [c0, c1, c2] = tri.colors;
    if w == 0 || h == 0 {
        return;
    }
    if !(p0.0.is_finite()
        && p0.1.is_finite()
        && p1.0.is_finite()
        && p1.1.is_finite()
        && p2.0.is_finite()
        && p2.1.is_finite())
    {
        return;
    }
    let max_coord =
        p0.0.abs()
            .max(p0.1.abs())
            .max(p1.0.abs())
            .max(p1.1.abs())
            .max(p2.0.abs())
            .max(p2.1.abs());
    if max_coord <= MAX_FAST_COORD_PX && w <= MAX_FAST_DIM && h <= MAX_FAST_DIM {
        raster_tri_z_i64(buf, depth, w, h, first, p0, p1, p2, c0, c1, c2, texture);
    } else if max_coord <= MAX_WIDE_COORD_PX {
        raster_tri_z_i128(buf, depth, w, h, first, p0, p1, p2, c0, c1, c2, texture);
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_tri_z_i64(
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    first: usize,
    p0: (f32, f32, f32),
    p1: (f32, f32, f32),
    p2: (f32, f32, f32),
    c0: [f32; 3],
    c1: [f32; 3],
    c2: [f32; 3],
    texture: Option<&RunnerMaterial>,
) {
    let s0 = (snap_subpix_i64(p0.0), snap_subpix_i64(p0.1));
    let mut s1 = (snap_subpix_i64(p1.0), snap_subpix_i64(p1.1));
    let mut s2 = (snap_subpix_i64(p2.0), snap_subpix_i64(p2.1));

    let min_sx = s0.0.min(s1.0).min(s2.0);
    let max_sx = s0.0.max(s1.0).max(s2.0);
    let min_sy = s0.1.min(s1.1).min(s2.1);
    let max_sy = s0.1.max(s1.1).max(s2.1);

    let min_x = (min_sx + SUBPIX_HALF_I64 - 1)
        .div_euclid(SUBPIX_ONE_I64)
        .max(0);
    let max_x = (max_sx - SUBPIX_HALF_I64)
        .div_euclid(SUBPIX_ONE_I64)
        .min(w as i64 - 1);
    let min_y = (min_sy + SUBPIX_HALF_I64 - 1)
        .div_euclid(SUBPIX_ONE_I64)
        .max(first as i64);
    let max_y = (max_sy - SUBPIX_HALF_I64)
        .div_euclid(SUBPIX_ONE_I64)
        .min((first + h) as i64 - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }

    let mut area = edge_i64(s0, s1, s2);
    let z0 = p0.2;
    let mut z1 = p1.2;
    let mut z2 = p2.2;
    let mut c1 = c1;
    let mut c2 = c2;
    if area < 0 {
        std::mem::swap(&mut s1, &mut s2);
        std::mem::swap(&mut z1, &mut z2);
        std::mem::swap(&mut c1, &mut c2);
        area = -area;
    }
    let area_f = area as f32;
    if area == 0 {
        return;
    }
    let inv_area = 1.0 / area_f;

    let bias0: i64 = if is_top_left_i64(s1, s2) { 0 } else { -1 };
    let bias1: i64 = if is_top_left_i64(s2, s0) { 0 } else { -1 };
    let bias2: i64 = if is_top_left_i64(s0, s1) { 0 } else { -1 };

    let fx0 = min_x * SUBPIX_ONE_I64 + SUBPIX_HALF_I64;
    let fy0 = min_y * SUBPIX_ONE_I64 + SUBPIX_HALF_I64;

    let step_x0 = (s2.1 - s1.1) * SUBPIX_ONE_I64;
    let step_y0 = -(s2.0 - s1.0) * SUBPIX_ONE_I64;
    let step_x1 = (s0.1 - s2.1) * SUBPIX_ONE_I64;
    let step_y1 = -(s0.0 - s2.0) * SUBPIX_ONE_I64;
    let step_x2 = (s1.1 - s0.1) * SUBPIX_ONE_I64;
    let step_y2 = -(s1.0 - s0.0) * SUBPIX_ONE_I64;

    let mut w0_row = edge_i64(s1, s2, (fx0, fy0)) + bias0;
    let mut w1_row = edge_i64(s2, s0, (fx0, fy0)) + bias1;
    let mut w2_row = edge_i64(s0, s1, (fx0, fy0)) + bias2;

    for py in min_y..=max_y {
        let mut w0 = w0_row;
        let mut w1 = w1_row;
        let mut w2 = w2_row;
        let row_idx = (py as usize - first) * w;
        for px in min_x..=max_x {
            if (w0 | w1 | w2) >= 0 {
                shade_tri_pixel(
                    buf,
                    depth,
                    row_idx + px as usize,
                    (w0 - bias0) as f32,
                    (w1 - bias1) as f32,
                    (w2 - bias2) as f32,
                    z0,
                    z1,
                    z2,
                    inv_area,
                    c0,
                    c1,
                    c2,
                    texture,
                );
            }
            w0 += step_x0;
            w1 += step_x1;
            w2 += step_x2;
        }
        w0_row += step_y0;
        w1_row += step_y1;
        w2_row += step_y2;
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_tri_z_i128(
    buf: &mut [u8],
    depth: &mut [f32],
    w: usize,
    h: usize,
    first: usize,
    p0: (f32, f32, f32),
    p1: (f32, f32, f32),
    p2: (f32, f32, f32),
    c0: [f32; 3],
    c1: [f32; 3],
    c2: [f32; 3],
    texture: Option<&RunnerMaterial>,
) {
    let s0 = (snap_subpix_i128(p0.0), snap_subpix_i128(p0.1));
    let mut s1 = (snap_subpix_i128(p1.0), snap_subpix_i128(p1.1));
    let mut s2 = (snap_subpix_i128(p2.0), snap_subpix_i128(p2.1));

    let min_sx = s0.0.min(s1.0).min(s2.0);
    let max_sx = s0.0.max(s1.0).max(s2.0);
    let min_sy = s0.1.min(s1.1).min(s2.1);
    let max_sy = s0.1.max(s1.1).max(s2.1);

    let min_x = (min_sx + SUBPIX_HALF_I128 - 1)
        .div_euclid(SUBPIX_ONE_I128)
        .max(0);
    let max_x = (max_sx - SUBPIX_HALF_I128)
        .div_euclid(SUBPIX_ONE_I128)
        .min(w as i128 - 1);
    let min_y = (min_sy + SUBPIX_HALF_I128 - 1)
        .div_euclid(SUBPIX_ONE_I128)
        .max(first as i128);
    let max_y = (max_sy - SUBPIX_HALF_I128)
        .div_euclid(SUBPIX_ONE_I128)
        .min((first + h) as i128 - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }

    let mut area = edge_i128(s0, s1, s2);
    let z0 = p0.2;
    let mut z1 = p1.2;
    let mut z2 = p2.2;
    let mut c1 = c1;
    let mut c2 = c2;
    if area < 0 {
        std::mem::swap(&mut s1, &mut s2);
        std::mem::swap(&mut z1, &mut z2);
        std::mem::swap(&mut c1, &mut c2);
        area = -area;
    }
    let area_f = area as f32;
    if area == 0 {
        return;
    }
    let inv_area = 1.0 / area_f;

    let bias0: i128 = if is_top_left_i128(s1, s2) { 0 } else { -1 };
    let bias1: i128 = if is_top_left_i128(s2, s0) { 0 } else { -1 };
    let bias2: i128 = if is_top_left_i128(s0, s1) { 0 } else { -1 };

    let fx0 = min_x * SUBPIX_ONE_I128 + SUBPIX_HALF_I128;
    let fy0 = min_y * SUBPIX_ONE_I128 + SUBPIX_HALF_I128;

    let step_x0 = (s2.1 - s1.1) * SUBPIX_ONE_I128;
    let step_y0 = -(s2.0 - s1.0) * SUBPIX_ONE_I128;
    let step_x1 = (s0.1 - s2.1) * SUBPIX_ONE_I128;
    let step_y1 = -(s0.0 - s2.0) * SUBPIX_ONE_I128;
    let step_x2 = (s1.1 - s0.1) * SUBPIX_ONE_I128;
    let step_y2 = -(s1.0 - s0.0) * SUBPIX_ONE_I128;

    let mut w0_row = edge_i128(s1, s2, (fx0, fy0)) + bias0;
    let mut w1_row = edge_i128(s2, s0, (fx0, fy0)) + bias1;
    let mut w2_row = edge_i128(s0, s1, (fx0, fy0)) + bias2;

    for py in min_y..=max_y {
        let mut w0 = w0_row;
        let mut w1 = w1_row;
        let mut w2 = w2_row;
        let row_idx = (py as usize - first) * w;
        for px in min_x..=max_x {
            if (w0 | w1 | w2) >= 0 {
                shade_tri_pixel(
                    buf,
                    depth,
                    row_idx + px as usize,
                    (w0 - bias0) as f32,
                    (w1 - bias1) as f32,
                    (w2 - bias2) as f32,
                    z0,
                    z1,
                    z2,
                    inv_area,
                    c0,
                    c1,
                    c2,
                    texture,
                );
            }
            w0 += step_x0;
            w1 += step_x1;
            w2 += step_x2;
        }
        w0_row += step_y0;
        w1_row += step_y1;
        w2_row += step_y2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subpixel_triangle_can_still_cover_a_sample() {
        let tri = Projected {
            points: [(0.4, 0.4, 1.), (0.6, 0.4, 1.), (0.5, 0.6, 1.)],
            colors: [[1., 0., 0.]; 3],
        };
        let mut pixels = [0; 4];
        let mut depth = [0.];
        draw_rows(&[tri], &mut pixels, &mut depth, 1, 1, 1);
        assert_eq!(pixels, [0, 0, 255, 255]);
        assert!((depth[0] - 1.).abs() < f32::EPSILON);
    }

    #[test]
    fn bands_match_serial_depth_and_color_across_uneven_boundaries() {
        let (w, h) = (91, 67);
        let colors = [[0.2, 0.7, 0.4], [0.9, 0.1, 0.2], [0.3, 0.4, 1.0]];
        let tris = [
            Projected {
                points: [(-20., -9., 0.6), (48.1, 86.4, 0.1), (100., 12., 0.5)],
                colors,
            },
            Projected {
                points: [(0., 21.5, 0.9), (56., 0.5, 0.7), (85., 60.5, 0.2)],
                colors,
            },
            Projected {
                points: [(-3e6, 32., 0.2), (50., 22., 0.7), (14., 84., 0.8)],
                colors,
            },
        ];
        let render = |workers| {
            let mut pixels = vec![0; w * h * 4];
            let mut z = vec![0.; w * h];
            draw_rows(&tris, &mut pixels, &mut z, w, h, workers);
            (pixels, z)
        };
        let reference = render(1);
        assert!(reference.1.iter().filter(|&&d| d > 0.).count() > w * h / 2);
        for count in [2, 3, 4] {
            let result = render(count);
            assert!(result.0 == reference.0);
            assert!(result.1 == reference.1);
        }
    }
}
