//! Quantization, octahedral normal encoding, bounding volumes, and backface normal cones.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Fast deterministic non-cryptographic hasher for internal spatial/index hash maps.
#[derive(Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add_word(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            self.add_word(u64::from_ne_bytes(*c));
        }
        if !rest.is_empty() {
            let mut tail = 0_u64;
            for (i, &b) in rest.iter().enumerate() {
                tail |= u64::from(b) << (i * 8);
            }
            self.add_word(tail);
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_word(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_word(i);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add_word(i as u64);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_word(i as u64);
    }
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Basic 3D vector helpers (crate-public for clean internal reuse).
#[inline]
pub(crate) fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub(crate) fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub(crate) fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub(crate) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub(crate) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub(crate) fn len_sq3(a: [f32; 3]) -> f32 {
    dot3(a, a)
}

#[inline]
pub(crate) fn len3(a: [f32; 3]) -> f32 {
    len_sq3(a).sqrt()
}

#[inline]
pub(crate) fn normalize3_or(a: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l2 = len_sq3(a);
    if l2 > 1e-24 && l2.is_finite() {
        scale3(a, 1.0 / l2.sqrt())
    } else {
        fallback
    }
}

/// Computes inverse AABB extents (`1.0 / extent`) safely handling zero-extent axes.
#[inline]
pub fn compute_scale_inv(extent: [f32; 3]) -> [f32; 3] {
    [
        if extent[0] > 1e-12 { 1.0 / extent[0] } else { 0.0 },
        if extent[1] > 1e-12 { 1.0 / extent[1] } else { 0.0 },
        if extent[2] > 1e-12 { 1.0 / extent[2] } else { 0.0 },
    ]
}

/// Quantizes a world-space position `p` into 16-bit unsigned local coordinates using `min` and `scale_inv`.
#[inline]
pub fn quantize_pos(p: [f32; 3], min: [f32; 3], scale_inv: [f32; 3]) -> [u16; 3] {
    let mut out = [0u16; 3];
    for i in 0..3 {
        let t = (p[i] - min[i]) * scale_inv[i];
        let clamped = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
        out[i] = (clamped * 65535.0).round() as u16;
    }
    out
}

/// Dequantizes 16-bit unsigned local coordinates back into world space using `min` and `extent`.
#[inline]
pub fn dequantize_pos(q: [u16; 3], min: [f32; 3], extent: [f32; 3]) -> [f32; 3] {
    const INV_65535: f32 = 1.0 / 65535.0;
    [
        min[0] + (q[0] as f32 * INV_65535) * extent[0],
        min[1] + (q[1] as f32 * INV_65535) * extent[1],
        min[2] + (q[2] as f32 * INV_65535) * extent[2],
    ]
}

#[inline]
fn sign_not_zero(v: f32) -> f32 {
    if v >= 0.0 { 1.0 } else { -1.0 }
}

/// Encodes a unit normal vector into 2x16-bit octahedral coordinates.
#[inline]
pub fn encode_oct_normal(n: [f32; 3]) -> [u16; 2] {
    let n = normalize3_or(n, [0.0, 1.0, 0.0]);
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let mut ox = n[0] / l1;
    let mut oy = n[1] / l1;
    if n[2] < 0.0 {
        let old_x = ox;
        ox = (1.0 - oy.abs()) * sign_not_zero(old_x);
        oy = (1.0 - old_x.abs()) * sign_not_zero(oy);
    }
    let ux = ((ox * 0.5 + 0.5).clamp(0.0, 1.0) * 65535.0).round() as u16;
    let uy = ((oy * 0.5 + 0.5).clamp(0.0, 1.0) * 65535.0).round() as u16;
    [ux, uy]
}

/// Decodes 2x16-bit octahedral coordinates back into a normalized unit vector.
#[inline]
pub fn decode_oct_normal(q: [u16; 2]) -> [f32; 3] {
    const INV_65535: f32 = 1.0 / 65535.0;
    let mut ox = (q[0] as f32 * INV_65535) * 2.0 - 1.0;
    let mut oy = (q[1] as f32 * INV_65535) * 2.0 - 1.0;
    let oz = 1.0 - ox.abs() - oy.abs();
    if oz < 0.0 {
        let old_x = ox;
        ox = (1.0 - oy.abs()) * sign_not_zero(old_x);
        oy = (1.0 - old_x.abs()) * sign_not_zero(oy);
    }
    normalize3_or([ox, oy, oz], [0.0, 1.0, 0.0])
}

/// Computes the axis-aligned bounding box `(min, max)` of a point slice.
pub fn compute_aabb(points: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    if points.is_empty() {
        return ([0.0; 3], [0.0; 3]);
    }
    let mut min = points[0];
    let mut max = points[0];
    for &p in &points[1..] {
        for k in 0..3 {
            if p[k] < min[k] {
                min[k] = p[k];
            }
            if p[k] > max[k] {
                max[k] = p[k];
            }
        }
    }
    (min, max)
}

/// Computes a tight bounding sphere `(center, radius)` enclosing all `points` using Ritter's algorithm
/// followed by an exact containment pass.
pub fn compute_bounding_sphere(points: &[[f32; 3]]) -> ([f32; 3], f32) {
    if points.is_empty() {
        return ([0.0; 3], 0.0);
    }
    if points.len() == 1 {
        return (points[0], 0.0);
    }

    // Find extreme points along each axis to seed Ritter's initial sphere.
    let mut min_idx = [0usize; 3];
    let mut max_idx = [0usize; 3];
    for (i, &p) in points.iter().enumerate() {
        for k in 0..3 {
            if p[k] < points[min_idx[k]][k] {
                min_idx[k] = i;
            }
            if p[k] > points[max_idx[k]][k] {
                max_idx[k] = i;
            }
        }
    }

    let mut best_span = -1.0_f32;
    let mut p_a = points[0];
    let mut p_b = points[0];
    for k in 0..3 {
        let a = points[min_idx[k]];
        let b = points[max_idx[k]];
        let d2 = len_sq3(sub3(b, a));
        if d2 > best_span {
            best_span = d2;
            p_a = a;
            p_b = b;
        }
    }

    let mut center = scale3(add3(p_a, p_b), 0.5);
    let mut radius = 0.5 * best_span.max(0.0).sqrt();

    // Expand incrementally to include all points.
    for &p in points {
        let diff = sub3(p, center);
        let d2 = len_sq3(diff);
        if d2 > radius * radius {
            let d = d2.sqrt();
            let new_r = 0.5 * (radius + d);
            let k = (new_r - radius) / d;
            center = add3(center, scale3(diff, k));
            radius = new_r;
        }
    }

    // Final exact containment safeguard against float rounding.
    let mut max_d2 = radius * radius;
    for &p in points {
        let d2 = len_sq3(sub3(p, center));
        if d2 > max_d2 {
            max_d2 = d2;
        }
    }
    radius = max_d2.sqrt();
    (center, radius)
}

/// Merges multiple bounding spheres `(center, radius)` into a single enclosing sphere.
pub fn merge_bounding_spheres(spheres: &[([f32; 3], f32)]) -> ([f32; 3], f32) {
    if spheres.is_empty() {
        return ([0.0; 3], 0.0);
    }
    let (mut center, mut radius) = spheres[0];
    for &(c, r) in &spheres[1..] {
        let diff = sub3(c, center);
        let dist = len3(diff);
        if dist + r <= radius {
            continue;
        }
        if dist + radius <= r {
            center = c;
            radius = r;
            continue;
        }
        let new_r = 0.5 * (dist + radius + r);
        if dist > 1e-12 {
            let shift = (new_r - radius) / dist;
            center = add3(center, scale3(diff, shift));
        }
        radius = new_r;
    }

    // Guarantee containment of all input spheres despite float rounding.
    for &(c, r) in spheres {
        let needed = len3(sub3(c, center)) + r;
        if needed > radius {
            radius = needed;
        }
    }
    (center, radius)
}

/// Computes a conservative backface normal cone `(axis, cos_half_angle)` bounding `normals`.
///
/// If the cone spans a hemisphere or more (`cos_half_angle <= 0.0`), backface culling is disabled.
pub fn compute_normal_cone(normals: &[[f32; 3]]) -> ([f32; 3], f32) {
    if normals.is_empty() {
        return ([0.0, 1.0, 0.0], -1.0);
    }
    let mut sum = [0.0_f32; 3];
    for &n in normals {
        let nn = normalize3_or(n, [0.0; 3]);
        sum = add3(sum, nn);
    }
    let sum_l2 = len_sq3(sum);
    if sum_l2 <= 1e-16 || !sum_l2.is_finite() {
        return ([0.0, 1.0, 0.0], -1.0);
    }
    let axis = scale3(sum, 1.0 / sum_l2.sqrt());
    let mut min_cos = 1.0_f32;
    for &n in normals {
        let nn = normalize3_or(n, axis);
        let c = dot3(nn, axis);
        if c < min_cos {
            min_cos = c;
        }
    }
    (axis, min_cos.clamp(-1.0, 1.0))
}

/// Conservative sphere-aware backface cone cull test.
///
/// Returns `true` iff every triangle whose normal lies inside `(cone_axis, cone_cos_half_angle)`
/// at any point inside `(sphere_center, sphere_radius)` is guaranteed to face away from `eye`.
#[inline]
pub fn is_cone_backfacing(
    eye: [f32; 3],
    sphere_center: [f32; 3],
    sphere_radius: f32,
    cone_axis: [f32; 3],
    cone_cos_half_angle: f32,
) -> bool {
    if cone_cos_half_angle <= 0.0 {
        return false;
    }
    let to_eye = sub3(eye, sphere_center);
    let dist_sq = len_sq3(to_eye);
    if dist_sq <= sphere_radius * sphere_radius {
        return false;
    }
    let dist = dist_sq.sqrt();
    let dir_to_eye = scale3(to_eye, 1.0 / dist);
    let sin_beta = (sphere_radius / dist).min(1.0);
    if cone_cos_half_angle <= sin_beta {
        return false;
    }
    let cos_beta = (1.0 - sin_beta * sin_beta).max(0.0).sqrt();
    let sin_alpha = (1.0 - cone_cos_half_angle * cone_cos_half_angle)
        .max(0.0)
        .sqrt();
    let sin_sum = sin_alpha * cos_beta + cone_cos_half_angle * sin_beta;
    dot3(cone_axis, dir_to_eye) < -sin_sum
}
