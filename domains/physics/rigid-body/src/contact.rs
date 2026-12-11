use std::cmp::Ordering;

use crate::body::{BodyArena, BodyId, Shape, TransformedShape};
use crate::epa::{epa_penetration_for_narrowphase, stabilize_touching_normal};
use crate::gjk::{GjkOutcome, gjk_with_hint};
use crate::settings::Rigid31Settings;
use crate::{Mat3, PhysicsError, Quat, Transform, Vec3};

#[derive(Debug, Clone, Copy)]
pub struct ContactPoint {
    pub feature_id: u32,
    pub local_a: Vec3,
    pub local_b: Vec3,
    pub world_a: Vec3,
    pub world_b: Vec3,
    pub depth: f64,
    pub lambda_n: f64,
    pub lambda_t1: f64,
    pub lambda_t2: f64,
    pub pseudo_lambda: f64,
    pub restitution_bias: f64,
    pub speculative_bias: f64,
    pub eff_mass_n: f64,
    pub eff_mass_t1: f64,
    pub eff_mass_t2: f64,
    pub shock_eff_n: f64,
    pub shock_eff_t1: f64,
    pub shock_eff_t2: f64,
    pub r_a: Vec3,
    pub r_b: Vec3,
}

impl Default for ContactPoint {
    fn default() -> Self {
        Self {
            feature_id: 0,
            local_a: Vec3::ZERO,
            local_b: Vec3::ZERO,
            world_a: Vec3::ZERO,
            world_b: Vec3::ZERO,
            depth: 0.0,
            lambda_n: 0.0,
            lambda_t1: 0.0,
            lambda_t2: 0.0,
            pseudo_lambda: 0.0,
            restitution_bias: 0.0,
            speculative_bias: 0.0,
            eff_mass_n: 0.0,
            eff_mass_t1: 0.0,
            eff_mass_t2: 0.0,
            shock_eff_n: 0.0,
            shock_eff_t1: 0.0,
            shock_eff_t2: 0.0,
            r_a: Vec3::ZERO,
            r_b: Vec3::ZERO,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContactManifold {
    pub body_a: BodyId,
    pub body_b: BodyId,
    pub slot_a: usize,
    pub slot_b: usize,
    pub inv_i_a: Mat3,
    pub inv_i_b: Mat3,
    pub normal: Vec3,
    pub local_normal_a: Vec3,
    pub t1: Vec3,
    pub t2: Vec3,
    pub friction: f64,
    pub restitution: f64,
    pub points: [ContactPoint; 4],
    pub point_count: u8,
    pub cached_rel_pos: Vec3,
    pub cached_rel_rot: Quat,
    pub has_full_cache: bool,
    pub has_active_restitution: bool,
    pub eff_valid: bool,
    pub max_depth: f64,
    pub min_depth: f64,
    pub level_a: Option<u32>,
    pub level_b: Option<u32>,
    pub static_level_min: u32,
    pub min_center_y: f64,
    pub max_center_y: f64,
}

#[derive(Debug, Clone, Copy)]
struct PolyVert {
    pos: Vec3,
    feature_id: u32,
}

impl Default for PolyVert {
    fn default() -> Self {
        Self {
            pos: Vec3::ZERO,
            feature_id: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FacePoly {
    verts: [PolyVert; 16],
    len: usize,
    normal: Vec3,
}

impl Default for FacePoly {
    fn default() -> Self {
        Self {
            verts: [PolyVert::default(); 16],
            len: 0,
            normal: Vec3::Y,
        }
    }
}

#[inline]
fn compute_tangent_basis(normal: Vec3) -> (Vec3, Vec3) {
    let ref_axis = if normal.x.abs() < 0.7 {
        Vec3::X
    } else {
        Vec3::Z
    };
    let t1 = normal.cross(ref_axis).normalized_or_zero();
    let t2 = normal.cross(t1).normalized_or_zero();
    (t1, t2)
}

fn extract_support_face(shape: &Shape, transform: Transform, world_dir: Vec3, shape_tag: u32) -> FacePoly {
    let local_dir = transform.inv_transform_dir(world_dir);
    let mut poly = FacePoly::default();

    match shape {
        Shape::Box { half_extents: h } => {
            let ax = local_dir.x.abs();
            let ay = local_dir.y.abs();
            let az = local_dir.z.abs();
            let (face_id, local_n, corners) = if ax >= ay && ax >= az {
                if local_dir.x >= 0.0 {
                    (
                        0u32,
                        Vec3::X,
                        [
                            Vec3::new(h.x, -h.y, -h.z),
                            Vec3::new(h.x, h.y, -h.z),
                            Vec3::new(h.x, h.y, h.z),
                            Vec3::new(h.x, -h.y, h.z),
                        ],
                    )
                } else {
                    (
                        1u32,
                        -Vec3::X,
                        [
                            Vec3::new(-h.x, -h.y, h.z),
                            Vec3::new(-h.x, h.y, h.z),
                            Vec3::new(-h.x, h.y, -h.z),
                            Vec3::new(-h.x, -h.y, -h.z),
                        ],
                    )
                }
            } else if ay >= az {
                if local_dir.y >= 0.0 {
                    (
                        2u32,
                        Vec3::Y,
                        [
                            Vec3::new(-h.x, h.y, h.z),
                            Vec3::new(h.x, h.y, h.z),
                            Vec3::new(h.x, h.y, -h.z),
                            Vec3::new(-h.x, h.y, -h.z),
                        ],
                    )
                } else {
                    (
                        3u32,
                        -Vec3::Y,
                        [
                            Vec3::new(-h.x, -h.y, -h.z),
                            Vec3::new(h.x, -h.y, -h.z),
                            Vec3::new(h.x, -h.y, h.z),
                            Vec3::new(-h.x, -h.y, h.z),
                        ],
                    )
                }
            } else if local_dir.z >= 0.0 {
                (
                    4u32,
                    Vec3::Z,
                    [
                        Vec3::new(-h.x, -h.y, h.z),
                        Vec3::new(h.x, -h.y, h.z),
                        Vec3::new(h.x, h.y, h.z),
                        Vec3::new(-h.x, h.y, h.z),
                    ],
                )
            } else {
                (
                    5u32,
                    -Vec3::Z,
                    [
                        Vec3::new(h.x, -h.y, -h.z),
                        Vec3::new(-h.x, -h.y, -h.z),
                        Vec3::new(-h.x, h.y, -h.z),
                        Vec3::new(h.x, h.y, -h.z),
                    ],
                )
            };

            poly.len = 4;
            poly.normal = transform.transform_dir(local_n).normalized_or_zero();
            for (ci, c) in corners.into_iter().enumerate() {
                poly.verts[ci] = PolyVert {
                    pos: transform.transform_point(c),
                    feature_id: (shape_tag << 8) | (face_id << 4) | (ci as u32),
                };
            }
        }
        Shape::Tetrahedron { vertices } => {
            let center = (vertices[0] + vertices[1] + vertices[2] + vertices[3]) * 0.25;
            let tris = [(0usize, 1usize, 2usize), (0, 1, 3), (0, 2, 3), (1, 2, 3)];
            let mut best_tri = tris[0];
            let mut best_n = Vec3::Y;
            let mut best_dot = -f64::INFINITY;
            for (i0, i1, i2) in tris {
                let mut n = (vertices[i1] - vertices[i0]).cross(vertices[i2] - vertices[i0]);
                if n.dot(vertices[i0] - center) < 0.0 {
                    n = -n;
                }
                let nu = n.normalized_or_zero();
                let d = nu.dot(local_dir);
                if d > best_dot {
                    best_dot = d;
                    best_n = nu;
                    best_tri = (i0, i1, i2);
                }
            }
            let (i0, mut i1, mut i2) = best_tri;
            if (vertices[i1] - vertices[i0])
                .cross(vertices[i2] - vertices[i0])
                .dot(best_n)
                < 0.0
            {
                std::mem::swap(&mut i1, &mut i2);
            }
            poly.len = 3;
            poly.normal = transform.transform_dir(best_n).normalized_or_zero();
            for (ci, vi) in [i0, i1, i2].into_iter().enumerate() {
                poly.verts[ci] = PolyVert {
                    pos: transform.transform_point(vertices[vi]),
                    feature_id: (shape_tag << 8) | (vi as u32),
                };
            }
        }
        Shape::ConvexHull { vertices } => {
            let mut max_d = -f64::INFINITY;
            let mut best_idx = 0usize;
            for (i, &v) in vertices.iter().enumerate() {
                let d = v.dot(local_dir);
                if d > max_d {
                    max_d = d;
                    best_idx = i;
                }
            }
            let mut cands = [PolyVert::default(); 16];
            let mut n_cand = 0usize;
            for (i, &v) in vertices.iter().enumerate() {
                if max_d - v.dot(local_dir) <= 1e-5 && n_cand < 16 {
                    cands[n_cand] = PolyVert {
                        pos: transform.transform_point(v),
                        feature_id: (shape_tag << 8) | (i as u32),
                    };
                    n_cand += 1;
                }
            }
            poly.normal = world_dir.normalized_or_zero();
            if n_cand <= 2 {
                poly.len = 1;
                poly.verts[0] = PolyVert {
                    pos: transform.transform_point(vertices[best_idx]),
                    feature_id: (shape_tag << 8) | (best_idx as u32),
                };
            } else {
                let mut centroid = Vec3::ZERO;
                for c in &cands[..n_cand] {
                    centroid += c.pos;
                }
                centroid *= 1.0 / n_cand as f64;
                let (u, v_ax) = compute_tangent_basis(poly.normal);
                let mut angles = [0.0f64; 16];
                for i in 0..n_cand {
                    let r = cands[i].pos - centroid;
                    angles[i] = r.dot(v_ax).atan2(r.dot(u));
                }
                for i in 1..n_cand {
                    let kv = cands[i];
                    let ka = angles[i];
                    let mut j = i;
                    while j > 0 && angles[j - 1] > ka {
                        cands[j] = cands[j - 1];
                        angles[j] = angles[j - 1];
                        j -= 1;
                    }
                    cands[j] = kv;
                    angles[j] = ka;
                }
                poly.len = n_cand;
                poly.verts[..n_cand].copy_from_slice(&cands[..n_cand]);
            }
        }
        Shape::Plane { .. } | Shape::TriMesh { .. } => {}
        Shape::Sphere { .. } | Shape::Capsule { .. } => {
            poly.normal = world_dir.normalized_or_zero();
            poly.len = 1;
            poly.verts[0] = PolyVert {
                pos: transform.transform_point(shape.support_local(local_dir)),
                feature_id: shape_tag << 8,
            };
        }
    }

    poly
}

fn clip_polygon_against_plane(
    input: &[PolyVert],
    plane_pt: Vec3,
    inward_normal: Vec3,
    output: &mut [PolyVert; 16],
) -> usize {
    if input.is_empty() {
        return 0;
    }
    let mut out_len = 0usize;
    let mut prev = input[input.len() - 1];
    let mut prev_dist = (prev.pos - plane_pt).dot(inward_normal);

    for &curr in input {
        let curr_dist = (curr.pos - plane_pt).dot(inward_normal);
        if curr_dist >= -1e-9 {
            if prev_dist < -1e-9 && out_len < 16 {
                let denom = prev_dist - curr_dist;
                let t = if denom.abs() > 1e-18 {
                    (prev_dist / denom).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                output[out_len] = PolyVert {
                    pos: prev.pos + (curr.pos - prev.pos) * t,
                    feature_id: curr.feature_id ^ (prev.feature_id.rotate_left(3)),
                };
                out_len += 1;
            }
            if out_len < 16 {
                output[out_len] = curr;
                out_len += 1;
            }
        } else if prev_dist >= -1e-9 && out_len < 16 {
            let denom = prev_dist - curr_dist;
            let t = if denom.abs() > 1e-18 {
                (prev_dist / denom).clamp(0.0, 1.0)
            } else {
                0.5
            };
            output[out_len] = PolyVert {
                pos: prev.pos + (curr.pos - prev.pos) * t,
                feature_id: prev.feature_id ^ (curr.feature_id.rotate_left(5)),
            };
            out_len += 1;
        }
        prev = curr;
        prev_dist = curr_dist;
    }

    out_len
}

struct CandContact {
    feature_id: u32,
    world_a: Vec3,
    world_b: Vec3,
    depth: f64,
}

fn reduce_to_4_contacts(
    cands: &[CandContact],
    normal: Vec3,
    out: &mut [ContactPoint; 4],
    ta: Transform,
    tb: Transform,
) -> u8 {
    if cands.is_empty() {
        return 0;
    }
    if cands.len() <= 4 {
        for (i, c) in cands.iter().enumerate() {
            out[i] = ContactPoint {
                feature_id: c.feature_id,
                local_a: ta.inv_transform_point(c.world_a),
                local_b: tb.inv_transform_point(c.world_b),
                world_a: c.world_a,
                world_b: c.world_b,
                depth: c.depth,
                ..ContactPoint::default()
            };
        }
        return cands.len() as u8;
    }

    // 1. Deepest point
    let mut i0 = 0usize;
    for (i, c) in cands.iter().enumerate().skip(1) {
        if c.depth > cands[i0].depth {
            i0 = i;
        }
    }
    // 2. Point farthest from p0
    let p0 = cands[i0].world_a;
    let mut i1 = i0;
    let mut best_d2 = -1.0f64;
    for (i, c) in cands.iter().enumerate() {
        let d2 = (c.world_a - p0).norm_sq();
        if d2 > best_d2 {
            best_d2 = d2;
            i1 = i;
        }
    }
    // 3. Point maximizing triangle area with (p0, p1)
    let p1 = cands[i1].world_a;
    let mut i2 = i0;
    let mut best_area = -1.0f64;
    for (i, c) in cands.iter().enumerate() {
        if i == i0 || i == i1 {
            continue;
        }
        let area = (p1 - p0).cross(c.world_a - p0).dot(normal).abs();
        if area > best_area {
            best_area = area;
            i2 = i;
        }
    }
    // 4. Point maximizing quad area outside triangle
    let p2 = cands[i2].world_a;
    let mut i3 = i0;
    let mut best_area4 = -1.0f64;
    let edges = [(p0, p1), (p1, p2), (p2, p0)];
    for (i, c) in cands.iter().enumerate() {
        if i == i0 || i == i1 || i == i2 {
            continue;
        }
        let mut max_edge_area = 0.0f64;
        for (ea, eb) in edges {
            let a = (eb - ea).cross(c.world_a - ea).dot(normal).abs();
            max_edge_area = max_edge_area.max(a);
        }
        if max_edge_area > best_area4 {
            best_area4 = max_edge_area;
            i3 = i;
        }
    }

    let mut chosen = [i0, i1, i2, i3];
    let mut count = 0usize;
    for k in 0..4 {
        let idx = chosen[k];
        if !chosen[..count].contains(&idx) {
            chosen[count] = idx;
            let c = &cands[idx];
            out[count] = ContactPoint {
                feature_id: c.feature_id,
                local_a: ta.inv_transform_point(c.world_a),
                local_b: tb.inv_transform_point(c.world_b),
                world_a: c.world_a,
                world_b: c.world_b,
                depth: c.depth,
                ..ContactPoint::default()
            };
            count += 1;
        }
    }
    count as u8
}

#[allow(clippy::too_many_arguments)]
fn build_clipped_manifold(
    shape_a: &Shape,
    ta: Transform,
    shape_b: &Shape,
    tb: Transform,
    normal: Vec3,
    fallback_a: Vec3,
    fallback_b: Vec3,
    fallback_depth: f64,
    min_depth: f64,
    out: &mut [ContactPoint; 4],
) -> u8 {
    let face_a = extract_support_face(shape_a, ta, normal, 1);
    let face_b = extract_support_face(shape_b, tb, -normal, 2);

    if face_a.len >= 3 && face_b.len >= 3 {
        let dot_a = face_a.normal.dot(normal).abs();
        let dot_b = face_b.normal.dot(normal).abs();
        let ref_is_a = dot_a >= dot_b;
        let (ref_face, inc_face) = if ref_is_a {
            (&face_a, &face_b)
        } else {
            (&face_b, &face_a)
        };

        let mut buf_a = inc_face.verts;
        let mut len_a = inc_face.len;
        let mut buf_b = [PolyVert::default(); 16];

        for i in 0..ref_face.len {
            let v0 = ref_face.verts[i].pos;
            let v1 = ref_face.verts[(i + 1) % ref_face.len].pos;
            let edge = v1 - v0;
            let inward = ref_face.normal.cross(edge).normalized_or_zero();
            if inward.norm_sq() > 0.5 {
                len_a = clip_polygon_against_plane(&buf_a[..len_a], v0, inward, &mut buf_b);
                if len_a == 0 {
                    break;
                }
                buf_a[..len_a].copy_from_slice(&buf_b[..len_a]);
            }
        }

        if len_a > 0 {
            let ref_pt = ref_face.verts[0].pos;
            let ref_n = ref_face.normal;
            let denom = ref_n.dot(normal);
            if denom.abs() > 1e-6 {
                let mut cands: [CandContact; 16] = std::array::from_fn(|_| CandContact {
                    feature_id: 0,
                    world_a: Vec3::ZERO,
                    world_b: Vec3::ZERO,
                    depth: 0.0,
                });
                let mut n_cands = 0usize;
                for v in &buf_a[..len_a] {
                    // Distance along normal from incident point to reference face plane
                    let signed_sep = (v.pos - ref_pt).dot(ref_n) / denom;
                    let depth = if ref_is_a { -signed_sep } else { signed_sep };
                    if depth >= min_depth && n_cands < 16 {
                        let (wa, wb) = if ref_is_a {
                            (v.pos + normal * depth, v.pos)
                        } else {
                            (v.pos, v.pos - normal * depth)
                        };
                        cands[n_cands] = CandContact {
                            feature_id: v.feature_id,
                            world_a: wa,
                            world_b: wb,
                            depth,
                        };
                        n_cands += 1;
                    }
                }
                if n_cands > 0 {
                    let max_d = cands[..n_cands]
                        .iter()
                        .map(|c| c.depth)
                        .fold(-f64::INFINITY, f64::max);
                    if max_d >= min_depth {
                        return reduce_to_4_contacts(&cands[..n_cands], normal, out, ta, tb);
                    }
                }
            }
        }
    }

    if fallback_depth >= min_depth {
        out[0] = ContactPoint {
            feature_id: 0,
            local_a: ta.inv_transform_point(fallback_a),
            local_b: tb.inv_transform_point(fallback_b),
            world_a: fallback_a,
            world_b: fallback_b,
            depth: fallback_depth,
            ..ContactPoint::default()
        };
        1
    } else {
        0
    }
}

#[allow(clippy::too_many_arguments)]
fn build_plane_convex_manifold(
    plane_normal: Vec3,
    plane_offset: f64,
    plane_is_a: bool,
    convex_shape: &Shape,
    convex_tf: Transform,
    min_depth: f64,
    out: &mut [ContactPoint; 4],
    ta: Transform,
    tb: Transform,
) -> (Vec3, u8) {
    let manifold_normal = if plane_is_a {
        plane_normal
    } else {
        -plane_normal
    };

    let mut local_verts = [Vec3::ZERO; 32];
    let n_verts = match convex_shape {
        Shape::Box { half_extents: h } => {
            let mut idx = 0;
            for sx in [-1.0, 1.0] {
                for sy in [-1.0, 1.0] {
                    for sz in [-1.0, 1.0] {
                        local_verts[idx] = Vec3::new(sx * h.x, sy * h.y, sz * h.z);
                        idx += 1;
                    }
                }
            }
            8
        }
        Shape::Tetrahedron { vertices } => {
            local_verts[..4].copy_from_slice(vertices);
            4
        }
        Shape::ConvexHull { vertices } => {
            let mut cands = [Vec3::ZERO; 32];
            let local_n = convex_tf.inv_transform_dir(-plane_normal);
            let mut best_d = -f64::INFINITY;
            for &v in vertices {
                best_d = best_d.max(v.dot(local_n));
            }
            let mut count = 0usize;
            for &v in vertices {
                if best_d - v.dot(local_n) <= 0.05 && count < 32 {
                    cands[count] = v;
                    count += 1;
                }
            }
            if count == 0 {
                let n = vertices.len().min(32);
                local_verts[..n].copy_from_slice(&vertices[..n]);
                n
            } else {
                local_verts[..count].copy_from_slice(&cands[..count]);
                count
            }
        }
        Shape::Sphere { radius } => {
            let local_n = convex_tf.inv_transform_dir(-plane_normal).normalized_or_zero();
            local_verts[0] = local_n * *radius;
            1
        }
        Shape::Capsule {
            half_height,
            radius,
        } => {
            let local_n = convex_tf.inv_transform_dir(-plane_normal).normalized_or_zero();
            local_verts[0] = Vec3::new(0.0, *half_height, 0.0) + local_n * *radius;
            local_verts[1] = Vec3::new(0.0, -*half_height, 0.0) + local_n * *radius;
            2
        }
        Shape::Plane { .. } | Shape::TriMesh { .. } => 0,
    };

    let mut cands: [CandContact; 32] = std::array::from_fn(|_| CandContact {
        feature_id: 0,
        world_a: Vec3::ZERO,
        world_b: Vec3::ZERO,
        depth: 0.0,
    });
    let mut n_cands = 0usize;
    for (vi, &lv) in local_verts[..n_verts].iter().enumerate() {
        let wv = convex_tf.transform_point(lv);
        let depth = plane_offset - plane_normal.dot(wv);
        if depth >= min_depth {
            let on_plane = wv + plane_normal * depth;
            let (wa, wb) = if plane_is_a {
                (on_plane, wv)
            } else {
                (wv, on_plane)
            };
            cands[n_cands] = CandContact {
                feature_id: 0x1000_0000 | (vi as u32),
                world_a: wa,
                world_b: wb,
                depth,
            };
            n_cands += 1;
        }
    }

    if n_cands == 0 {
        return (manifold_normal, 0);
    }
    let count = reduce_to_4_contacts(&cands[..n_cands], manifold_normal, out, ta, tb);
    (manifold_normal, count)
}

#[inline]
fn transfer_warm_start(old: &ContactManifold, points: &mut [ContactPoint; 4], count: u8) {
    for pt in &mut points[..count as usize] {
        let mut matched = None;
        for old_pt in old.points.iter().take(old.point_count as usize) {
            if old_pt.feature_id == pt.feature_id {
                matched = Some(*old_pt);
                break;
            }
        }
        if matched.is_none() {
            let mut best_d2 = 1e-4;
            for old_pt in old.points.iter().take(old.point_count as usize) {
                let d2 = (old_pt.local_a - pt.local_a).norm_sq()
                    + (old_pt.local_b - pt.local_b).norm_sq();
                if d2 < best_d2 {
                    best_d2 = d2;
                    matched = Some(*old_pt);
                }
            }
        }
        if let Some(m) = matched {
            pt.lambda_n = m.lambda_n;
            pt.lambda_t1 = m.lambda_t1;
            pt.lambda_t2 = m.lambda_t2;
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContactSolver {
    pub manifolds: Vec<ContactManifold>,
    next_manifolds: Vec<ContactManifold>,
    body_levels: Vec<Option<u32>>,
    adj_deg: Vec<u32>,
    adj_offset: Vec<u32>,
    adj_cursor: Vec<u32>,
    adj_neighbors: Vec<u32>,
    bfs_queue: Vec<u32>,
}

impl ContactSolver {
    pub fn new(max_bodies: usize, max_pairs: usize) -> Self {
        let bcap = max_bodies.min(4096);
        let pcap = max_pairs.min(4096);
        Self {
            manifolds: Vec::with_capacity(pcap),
            next_manifolds: Vec::with_capacity(pcap),
            body_levels: Vec::with_capacity(bcap),
            adj_deg: Vec::with_capacity(bcap),
            adj_offset: Vec::with_capacity(bcap + 1),
            adj_cursor: Vec::with_capacity(bcap),
            adj_neighbors: Vec::with_capacity(pcap * 2),
            bfs_queue: Vec::with_capacity(bcap),
        }
    }

    pub fn build_and_prepare(
        &mut self,
        arena: &BodyArena,
        pairs: &[(BodyId, BodyId)],
        settings: &Rigid31Settings,
    ) -> Result<(), PhysicsError> {
        self.manifolds.sort_unstable_by(|a, b| {
            a.body_a
                .raw()
                .cmp(&b.body_a.raw())
                .then_with(|| a.body_b.raw().cmp(&b.body_b.raw()))
        });
        self.next_manifolds.clear();

        let mut old_idx = 0usize;
        for &(id_a, id_b) in pairs {
            let key_new = (id_a.raw(), id_b.raw());
            while old_idx < self.manifolds.len()
                && (self.manifolds[old_idx].body_a.raw(), self.manifolds[old_idx].body_b.raw())
                    < key_new
            {
                old_idx += 1;
            }
            let old_opt = if old_idx < self.manifolds.len()
                && (self.manifolds[old_idx].body_a.raw(), self.manifolds[old_idx].body_b.raw())
                    == key_new
            {
                Some(&self.manifolds[old_idx])
            } else {
                None
            };

            let ba = arena.get(id_a)?;
            let bb = arena.get(id_b)?;
            if !ba.active && !bb.active {
                continue;
            }
            if ba.kind.is_static() && bb.kind.is_static() {
                continue;
            }

            let ta = ba.transform();
            let tb = bb.transform();
            let rel_pos = ta.inv_transform_point(tb.position);
            let rel_rot = ta.orientation.conjugate() * tb.orientation;
            let allow_speculative = ba.restitution.max(bb.restitution) == 0.0;
            let min_depth_thresh = if allow_speculative { -2e-3 } else { -1e-6 };

            let mut reused = false;
            if let Some(old) = old_opt
                && old.has_full_cache
                && old.point_count > 0
            {
                let dp = (rel_pos - old.cached_rel_pos).norm();
                let qdot = rel_rot.w * old.cached_rel_rot.w
                    + rel_rot.x * old.cached_rel_rot.x
                    + rel_rot.y * old.cached_rel_rot.y
                    + rel_rot.z * old.cached_rel_rot.z;
                let dq = (1.0 - qdot.abs()).max(0.0);

                if dp < 1e-5 && dq < 1e-10 {
                    let world_normal = ta.transform_dir(old.local_normal_a).normalized_or_zero();
                    let (t1, t2) = compute_tangent_basis(world_normal);
                    let mut pts = old.points;
                    let mut valid = true;
                    let mut any_contact = false;

                    for pt in &mut pts[..old.point_count as usize] {
                        let wa = ta.transform_point(pt.local_a);
                        let wb = tb.transform_point(pt.local_b);
                        let diff = wa - wb;
                        let depth = diff.dot(world_normal);
                        let lateral = (diff - world_normal * depth).norm();
                        if depth < min_depth_thresh || lateral > 1e-3 {
                            valid = false;
                            break;
                        }
                        if depth >= min_depth_thresh {
                            any_contact = true;
                        }
                        pt.world_a = wa;
                        pt.world_b = wb;
                        pt.depth = depth;
                        pt.pseudo_lambda = 0.0;
                    }

                    if valid && any_contact {
                        let mut m = old.clone();
                        m.slot_a = id_a.index as usize;
                        m.slot_b = id_b.index as usize;
                        m.normal = world_normal;
                        m.t1 = t1;
                        m.t2 = t2;
                        m.points = pts;
                        m.eff_valid = dp < 1e-7 && dq < 1e-12 && old.eff_valid;
                        m.min_center_y = ba.position.y.min(bb.position.y);
                        m.max_center_y = ba.position.y.max(bb.position.y);
                        self.next_manifolds.push(m);
                        reused = true;
                    }
                }
            }

            if reused {
                continue;
            }

            let mut points = [ContactPoint::default(); 4];
            let (normal, point_count) = match (&ba.shape, &bb.shape) {
                (Shape::TriMesh { .. }, _) | (_, Shape::TriMesh { .. }) => {
                    return Err(PhysicsError::InvalidBody {
                        detail: "TriMesh collision requires RigidBackend::Rapier3d".to_string(),
                    });
                }
                (Shape::Plane { normal, offset }, _) => {
                    build_plane_convex_manifold(
                        *normal,
                        *offset,
                        true,
                        &bb.shape,
                        tb,
                        min_depth_thresh,
                        &mut points,
                        ta,
                        tb,
                    )
                }
                (_, Shape::Plane { normal, offset }) => {
                    build_plane_convex_manifold(
                        *normal,
                        *offset,
                        false,
                        &ba.shape,
                        ta,
                        min_depth_thresh,
                        &mut points,
                        ta,
                        tb,
                    )
                }
                _ => {
                    let tsa = TransformedShape::new(&ba.shape, ta);
                    let tsb = TransformedShape::new(&bb.shape, tb);
                    let hint = old_opt
                        .map(|o| o.normal)
                        .or_else(|| (bb.position - ba.position).try_normalized(1e-12));
                    let gjk = gjk_with_hint(
                        &tsa,
                        &tsb,
                        hint,
                        settings.rigid31_numeric_absolute_tolerance,
                        settings.rigid31_max_gjk_iterations,
                    )?;
                    match gjk {
                        GjkOutcome::Separated {
                            distance,
                            closest_a,
                            closest_b,
                            normal,
                        } => {
                            if allow_speculative && distance <= 2e-3 {
                                let stab_n = stabilize_touching_normal(
                                    old_opt.map(|o| o.normal),
                                    normal,
                                    -distance,
                                    2e-3,
                                );
                                let count = build_clipped_manifold(
                                    &ba.shape,
                                    ta,
                                    &bb.shape,
                                    tb,
                                    stab_n,
                                    closest_a,
                                    closest_b,
                                    -distance,
                                    min_depth_thresh,
                                    &mut points,
                                );
                                (stab_n, count)
                            } else {
                                (Vec3::Y, 0)
                            }
                        }
                        GjkOutcome::Touching {
                            point_a,
                            point_b,
                            normal,
                        } => {
                            let stab_n = stabilize_touching_normal(
                                old_opt.map(|o| o.normal),
                                normal,
                                0.0,
                                settings.rigid31_numeric_absolute_tolerance,
                            );
                            let count = build_clipped_manifold(
                                &ba.shape,
                                ta,
                                &bb.shape,
                                tb,
                                stab_n,
                                point_a,
                                point_b,
                                0.0,
                                min_depth_thresh,
                                &mut points,
                            );
                            (stab_n, count)
                        }
                        GjkOutcome::Intersecting { simplex } => {
                            let epa = epa_penetration_for_narrowphase(
                                &tsa,
                                &tsb,
                                &simplex,
                                settings.rigid31_max_epa_iterations,
                                settings.rigid31_max_epa_faces,
                                settings.rigid31_numeric_absolute_tolerance,
                            )?;
                            let stab_n = stabilize_touching_normal(
                                old_opt.map(|o| o.normal),
                                epa.normal,
                                epa.depth,
                                settings.rigid31_numeric_absolute_tolerance,
                            );
                            let count = build_clipped_manifold(
                                &ba.shape,
                                ta,
                                &bb.shape,
                                tb,
                                stab_n,
                                epa.point_a,
                                epa.point_b,
                                epa.depth,
                                min_depth_thresh,
                                &mut points,
                            );
                            (stab_n, count)
                        }
                    }
                }
            };

            if point_count == 0 {
                continue;
            }

            if let Some(old) = old_opt {
                transfer_warm_start(old, &mut points, point_count);
            }

            let (t1, t2) = compute_tangent_basis(normal);
            let friction = (ba.friction * bb.friction).sqrt();
            let restitution = ba.restitution.max(bb.restitution);
            let local_normal_a = ta.inv_transform_dir(normal).normalized_or_zero();

            self.next_manifolds.push(ContactManifold {
                body_a: id_a,
                body_b: id_b,
                slot_a: id_a.index as usize,
                slot_b: id_b.index as usize,
                inv_i_a: Mat3::ZERO,
                inv_i_b: Mat3::ZERO,
                normal,
                local_normal_a,
                t1,
                t2,
                friction,
                restitution,
                points,
                point_count,
                cached_rel_pos: rel_pos,
                cached_rel_rot: rel_rot,
                has_full_cache: true,
                has_active_restitution: false,
                eff_valid: false,
                max_depth: 0.0,
                min_depth: 0.0,
                level_a: None,
                level_b: None,
                static_level_min: u32::MAX,
                min_center_y: ba.position.y.min(bb.position.y),
                max_center_y: ba.position.y.max(bb.position.y),
            });
        }

        std::mem::swap(&mut self.manifolds, &mut self.next_manifolds);
        self.compute_static_levels_and_sort(arena);
        Ok(())
    }

    pub fn rollback_manifolds(&mut self) {
        std::mem::swap(&mut self.manifolds, &mut self.next_manifolds);
    }

    fn compute_static_levels_and_sort(&mut self, arena: &BodyArena) {
        let n_slots = arena.slot_count();
        self.body_levels.resize(n_slots, None);
        self.body_levels.fill(None);
        self.adj_deg.resize(n_slots, 0);
        self.adj_deg.fill(0);
        self.bfs_queue.clear();

        for (slot, lvl) in self.body_levels.iter_mut().enumerate() {
            if let Some(b) = arena.get_slot(slot)
                && b.kind.is_static()
            {
                *lvl = Some(0);
                self.bfs_queue.push(slot as u32);
            }
        }

        for m in &self.manifolds {
            self.adj_deg[m.slot_a] += 1;
            self.adj_deg[m.slot_b] += 1;
        }

        self.adj_offset.resize(n_slots + 1, 0);
        let mut sum = 0u32;
        for i in 0..n_slots {
            self.adj_offset[i] = sum;
            sum += self.adj_deg[i];
        }
        self.adj_offset[n_slots] = sum;

        self.adj_cursor.resize(n_slots, 0);
        self.adj_cursor.copy_from_slice(&self.adj_offset[..n_slots]);
        self.adj_neighbors.resize(sum as usize, 0);

        for m in &self.manifolds {
            let ca = self.adj_cursor[m.slot_a] as usize;
            self.adj_neighbors[ca] = m.slot_b as u32;
            self.adj_cursor[m.slot_a] += 1;

            let cb = self.adj_cursor[m.slot_b] as usize;
            self.adj_neighbors[cb] = m.slot_a as u32;
            self.adj_cursor[m.slot_b] += 1;
        }

        let mut head = 0usize;
        while head < self.bfs_queue.len() {
            let u = self.bfs_queue[head] as usize;
            head += 1;
            let next_lvl = self.body_levels[u].unwrap_or(0) + 1;
            let start = self.adj_offset[u] as usize;
            let end = self.adj_offset[u + 1] as usize;
            for &v in &self.adj_neighbors[start..end] {
                let vs = v as usize;
                if self.body_levels[vs].is_none() {
                    self.body_levels[vs] = Some(next_lvl);
                    self.bfs_queue.push(v);
                }
            }
        }

        for m in &mut self.manifolds {
            let new_la = self.body_levels[m.slot_a];
            let new_lb = self.body_levels[m.slot_b];
            if new_la != m.level_a || new_lb != m.level_b {
                m.eff_valid = false;
            }
            m.level_a = new_la;
            m.level_b = new_lb;
            m.static_level_min = match (m.level_a, m.level_b) {
                (Some(la), Some(lb)) => la.min(lb),
                (Some(la), None) => la,
                (None, Some(lb)) => lb,
                (None, None) => u32::MAX,
            };
        }

        self.manifolds.sort_by(|a, b| {
            a.static_level_min
                .cmp(&b.static_level_min)
                .then_with(|| a.min_center_y.total_cmp(&b.min_center_y))
                .then_with(|| a.max_center_y.total_cmp(&b.max_center_y))
                .then_with(|| a.body_a.raw().cmp(&b.body_a.raw()))
                .then_with(|| a.body_b.raw().cmp(&b.body_b.raw()))
        });
    }

    pub fn precompute_and_warm_start(&mut self, arena: &mut BodyArena, dt: f64) -> f64 {
        let mut global_max_depth = 0.0f64;
        let inv_dt = 1.0 / dt;
        for m in &mut self.manifolds {
            let (ba_pos, ba_inv_m, ba_inv_i, ba_v, ba_w) = {
                let b = arena.get_slot(m.slot_a).unwrap();
                (
                    b.position,
                    b.kind.inv_mass(),
                    if m.eff_valid {
                        m.inv_i_a
                    } else {
                        b.world_inv_inertia()
                    },
                    b.linear_velocity,
                    b.angular_velocity,
                )
            };
            let (bb_pos, bb_inv_m, bb_inv_i, bb_v, bb_w) = {
                let b = arena.get_slot(m.slot_b).unwrap();
                (
                    b.position,
                    b.kind.inv_mass(),
                    if m.eff_valid {
                        m.inv_i_b
                    } else {
                        b.world_inv_inertia()
                    },
                    b.linear_velocity,
                    b.angular_velocity,
                )
            };
            m.inv_i_a = ba_inv_i;
            m.inv_i_b = bb_inv_i;

            let mut active_rest = false;
            let mut m_max_depth = -f64::INFINITY;
            let mut m_min_depth = f64::INFINITY;
            let n_pts = m.point_count as usize;
            if !m.eff_valid {
                let mut rxan = [Vec3::ZERO; 4];
                let mut rxbn = [Vec3::ZERO; 4];
                let mut rxat1 = [Vec3::ZERO; 4];
                let mut rxbt1 = [Vec3::ZERO; 4];
                let mut rxat2 = [Vec3::ZERO; 4];
                let mut rxbt2 = [Vec3::ZERO; 4];

                let mut irxan = [Vec3::ZERO; 4];
                let mut irxbn = [Vec3::ZERO; 4];
                let mut irxat1 = [Vec3::ZERO; 4];
                let mut irxbt1 = [Vec3::ZERO; 4];
                let mut irxat2 = [Vec3::ZERO; 4];
                let mut irxbt2 = [Vec3::ZERO; 4];

                let mut ra_sum = Vec3::ZERO;
                let mut rb_sum = Vec3::ZERO;
                for i in 0..n_pts {
                    let pt = &mut m.points[i];
                    pt.r_a = pt.world_a - ba_pos;
                    pt.r_b = pt.world_b - bb_pos;
                    ra_sum += pt.r_a;
                    rb_sum += pt.r_b;

                    rxan[i] = pt.r_a.cross(m.normal);
                    rxbn[i] = pt.r_b.cross(m.normal);
                    rxat1[i] = pt.r_a.cross(m.t1);
                    rxbt1[i] = pt.r_b.cross(m.t1);
                    rxat2[i] = pt.r_a.cross(m.t2);
                    rxbt2[i] = pt.r_b.cross(m.t2);

                    irxan[i] = ba_inv_i * rxan[i];
                    irxbn[i] = bb_inv_i * rxbn[i];
                    irxat1[i] = ba_inv_i * rxat1[i];
                    irxbt1[i] = bb_inv_i * rxbt1[i];
                    irxat2[i] = ba_inv_i * rxat2[i];
                    irxbt2[i] = bb_inv_i * rxbt2[i];
                }

                let inv_m_sum = ba_inv_m + bb_inv_m;
                let sum_lin = (n_pts as f64) * inv_m_sum;
                let inv_i_ra_n = ba_inv_i * ra_sum.cross(m.normal);
                let inv_i_rb_n = bb_inv_i * rb_sum.cross(m.normal);
                let shock_info = match (m.level_a, m.level_b) {
                    (Some(la), Some(lb)) if la != lb => Some(la < lb),
                    _ => None,
                };

                for i in 0..n_pts {
                    let w_ii_n = inv_m_sum + rxan[i].dot(irxan[i]) + rxbn[i].dot(irxbn[i]);
                    let sum_n = sum_lin + rxan[i].dot(inv_i_ra_n) + rxbn[i].dot(inv_i_rb_n);
                    let dn_denom = w_ii_n.max(sum_n);

                    let mut dt1_denom = 0.0f64;
                    let mut dt2_denom = 0.0f64;
                    let mut sw_ger = 0.0f64;

                    for j in 0..n_pts {
                        let gt11 =
                            inv_m_sum + rxat1[i].dot(irxat1[j]) + rxbt1[i].dot(irxbt1[j]);
                        let gt12 = rxat1[i].dot(irxat2[j]) + rxbt1[i].dot(irxbt2[j]);
                        dt1_denom += gt11.abs() + gt12.abs();

                        let gt22 =
                            inv_m_sum + rxat2[i].dot(irxat2[j]) + rxbt2[i].dot(irxbt2[j]);
                        let gt21 = rxat2[i].dot(irxat1[j]) + rxbt2[i].dot(irxbt1[j]);
                        dt2_denom += gt22.abs() + gt21.abs();

                        if let Some(a_lower) = shock_info {
                            if a_lower {
                                sw_ger += (bb_inv_m + rxbn[i].dot(irxbn[j])).abs();
                            } else {
                                sw_ger += (ba_inv_m + rxan[i].dot(irxan[j])).abs();
                            }
                        }
                    }

                    let pt = &mut m.points[i];
                    pt.eff_mass_n = if dn_denom > 1e-18 && dn_denom.is_finite() {
                        1.0 / dn_denom
                    } else {
                        0.0
                    };
                    pt.eff_mass_t1 = if dt1_denom > 1e-18 && dt1_denom.is_finite() {
                        1.0 / dt1_denom
                    } else {
                        0.0
                    };
                    pt.eff_mass_t2 = if dt2_denom > 1e-18 && dt2_denom.is_finite() {
                        1.0 / dt2_denom
                    } else {
                        0.0
                    };

                    if shock_info.is_some() {
                        pt.shock_eff_n = if sw_ger > 1e-18 && sw_ger.is_finite() {
                            1.0 / sw_ger
                        } else {
                            0.0
                        };
                        pt.shock_eff_t1 = 0.0;
                        pt.shock_eff_t2 = 0.0;
                    }
                }
                m.eff_valid = true;
            }

            let mut warm_lin = Vec3::ZERO;
            let mut warm_ang_a = Vec3::ZERO;
            let mut warm_ang_b = Vec3::ZERO;
            for pt in &mut m.points[..n_pts] {
                if pt.depth > m_max_depth {
                    m_max_depth = pt.depth;
                }
                if pt.depth < m_min_depth {
                    m_min_depth = pt.depth;
                }
                let v_rel = (bb_v + bb_w.cross(pt.r_b)) - (ba_v + ba_w.cross(pt.r_a));
                let v_n0 = v_rel.dot(m.normal);
                if pt.depth >= -1e-6 && m.restitution > 0.0 && v_n0 < -0.05 {
                    pt.restitution_bias = m.restitution * v_n0;
                    active_rest = true;
                } else {
                    pt.restitution_bias = 0.0;
                }
                pt.speculative_bias = if pt.depth < -1e-9 && m.restitution == 0.0 {
                    -pt.depth * inv_dt
                } else {
                    0.0
                };

                if pt.depth < -1e-5 {
                    pt.lambda_n = 0.0;
                    pt.lambda_t1 = 0.0;
                    pt.lambda_t2 = 0.0;
                } else {
                    pt.lambda_n = pt.lambda_n.max(0.0);
                    if pt.lambda_t1 != 0.0 || pt.lambda_t2 != 0.0 {
                        let max_t = m.friction * pt.lambda_n;
                        let t_mag =
                            (pt.lambda_t1 * pt.lambda_t1 + pt.lambda_t2 * pt.lambda_t2).sqrt();
                        if t_mag > max_t && t_mag > 1e-18 {
                            let s = max_t / t_mag;
                            pt.lambda_t1 *= s;
                            pt.lambda_t2 *= s;
                        }
                    }
                }

                let impulse = m.normal * pt.lambda_n + m.t1 * pt.lambda_t1 + m.t2 * pt.lambda_t2;
                if impulse.norm_sq() != 0.0 {
                    warm_lin += impulse;
                    warm_ang_a += pt.r_a.cross(impulse);
                    warm_ang_b += pt.r_b.cross(impulse);
                }
            }
            if (warm_lin.norm_sq() != 0.0 || warm_ang_a.norm_sq() != 0.0 || warm_ang_b.norm_sq() != 0.0)
                && let Some((ba, bb)) = arena.pair_mut(m.slot_a, m.slot_b)
            {
                ba.linear_velocity -= warm_lin * ba_inv_m;
                ba.angular_velocity -= ba_inv_i * warm_ang_a;
                bb.linear_velocity += warm_lin * bb_inv_m;
                bb.angular_velocity += bb_inv_i * warm_ang_b;
            }
            m.max_depth = if n_pts > 0 { m_max_depth } else { 0.0 };
            m.min_depth = if n_pts > 0 { m_min_depth } else { 0.0 };
            if m_max_depth > global_max_depth {
                global_max_depth = m_max_depth;
            }
            m.has_active_restitution = active_rest;
        }
        global_max_depth
    }

    pub fn solve_velocity_iteration(&mut self, arena: &mut BodyArena, _iter: usize) -> bool {
        let mut any_changed = false;
        for m in &mut self.manifolds {
            let Some((ba, bb)) = arena.pair_mut(m.slot_a, m.slot_b) else {
                continue;
            };
            let va = ba.linear_velocity;
            let wa = ba.angular_velocity;
            let vb = bb.linear_velocity;
            let wb = bb.angular_velocity;

            if !m.has_active_restitution
                && m.min_depth >= -1e-9
                && va.x == 0.0
                && va.y == 0.0
                && va.z == 0.0
                && wa.x == 0.0
                && wa.y == 0.0
                && wa.z == 0.0
                && vb.x == 0.0
                && vb.y == 0.0
                && vb.z == 0.0
                && wb.x == 0.0
                && wb.y == 0.0
                && wb.z == 0.0
            {
                continue;
            }

            let inv_i_a = m.inv_i_a;
            let inv_i_b = m.inv_i_b;
            let im_a = ba.kind.inv_mass();
            let im_b = bb.kind.inv_mass();
            let nx = m.normal.x;
            let ny = m.normal.y;
            let nz = m.normal.z;
            let t1x = m.t1.x;
            let t1y = m.t1.y;
            let t1z = m.t1.z;
            let t2x = m.t2.x;
            let t2y = m.t2.y;
            let t2z = m.t2.z;
            let mu = m.friction;
            let n_pts = m.point_count as usize;

            let mut net_lx = 0.0f64;
            let mut net_ly = 0.0f64;
            let mut net_lz = 0.0f64;
            let mut net_aax = 0.0f64;
            let mut net_aay = 0.0f64;
            let mut net_aaz = 0.0f64;
            let mut net_abx = 0.0f64;
            let mut net_aby = 0.0f64;
            let mut net_abz = 0.0f64;

            for pt in &mut m.points[..n_pts] {
                if pt.depth < -1e-6 && m.restitution > 0.0 {
                    continue;
                }
                let rax = pt.r_a.x;
                let ray = pt.r_a.y;
                let raz = pt.r_a.z;
                let rbx = pt.r_b.x;
                let rby = pt.r_b.y;
                let rbz = pt.r_b.z;

                let vrx = (vb.x + (wb.y * rbz - wb.z * rby)) - (va.x + (wa.y * raz - wa.z * ray));
                let vry = (vb.y + (wb.z * rbx - wb.x * rbz)) - (va.y + (wa.z * rax - wa.x * raz));
                let vrz = (vb.z + (wb.x * rby - wb.y * rbx)) - (va.z + (wa.x * ray - wa.y * rax));

                let vn = vrx * nx + vry * ny + vrz * nz;
                let j_n = -(vn + pt.restitution_bias + pt.speculative_bias) * pt.eff_mass_n;
                let new_n = (pt.lambda_n + j_n).max(0.0);
                let dn = new_n - pt.lambda_n;
                pt.lambda_n = new_n;

                let vt1 = vrx * t1x + vry * t1y + vrz * t1z;
                let vt2 = vrx * t2x + vry * t2y + vrz * t2z;
                let mut new_t1 = pt.lambda_t1 - vt1 * pt.eff_mass_t1;
                let mut new_t2 = pt.lambda_t2 - vt2 * pt.eff_mass_t2;
                let max_t = mu * new_n;
                let t_sq = new_t1 * new_t1 + new_t2 * new_t2;
                if t_sq > max_t * max_t {
                    let t_mag = t_sq.sqrt();
                    if t_mag > 1e-18 {
                        let s = max_t / t_mag;
                        new_t1 *= s;
                        new_t2 *= s;
                    } else {
                        new_t1 = 0.0;
                        new_t2 = 0.0;
                    }
                }
                let dt1 = new_t1 - pt.lambda_t1;
                let dt2 = new_t2 - pt.lambda_t2;
                pt.lambda_t1 = new_t1;
                pt.lambda_t2 = new_t2;

                let ix = nx * dn + t1x * dt1 + t2x * dt2;
                let iy = ny * dn + t1y * dt1 + t2y * dt2;
                let iz = nz * dn + t1z * dt1 + t2z * dt2;
                if ix * ix + iy * iy + iz * iz > 1e-28 {
                    any_changed = true;
                    net_lx += ix;
                    net_ly += iy;
                    net_lz += iz;
                    net_aax += ray * iz - raz * iy;
                    net_aay += raz * ix - rax * iz;
                    net_aaz += rax * iy - ray * ix;
                    net_abx += rby * iz - rbz * iy;
                    net_aby += rbz * ix - rbx * iz;
                    net_abz += rbx * iy - rby * ix;
                }
            }

            if net_lx != 0.0
                || net_ly != 0.0
                || net_lz != 0.0
                || net_aax != 0.0
                || net_aay != 0.0
                || net_aaz != 0.0
                || net_abx != 0.0
                || net_aby != 0.0
                || net_abz != 0.0
            {
                let net_lin = Vec3::new(net_lx, net_ly, net_lz);
                let net_ang_a = Vec3::new(net_aax, net_aay, net_aaz);
                let net_ang_b = Vec3::new(net_abx, net_aby, net_abz);
                ba.linear_velocity -= net_lin * im_a;
                ba.angular_velocity -= inv_i_a * net_ang_a;
                bb.linear_velocity += net_lin * im_b;
                bb.angular_velocity += inv_i_b * net_ang_b;
            }
        }
        any_changed
    }

    pub fn solve_position_iteration(&mut self, arena: &mut BodyArena, dt: f64, _iter: usize) -> bool {
        const SLOP: f64 = 1e-6;
        const ERP: f64 = 0.8;
        let inv_dt = 1.0 / dt;
        let mut any_changed = false;

        for m in &mut self.manifolds {
            if m.max_depth <= SLOP {
                continue;
            }
            let Some((ba, bb)) = arena.pair_mut(m.slot_a, m.slot_b) else {
                continue;
            };
            let inv_i_a = m.inv_i_a;
            let inv_i_b = m.inv_i_b;
            let im_a = ba.kind.inv_mass();
            let im_b = bb.kind.inv_mass();
            let pva = ba.pseudo_linear_velocity;
            let pwa = ba.pseudo_angular_velocity;
            let pvb = bb.pseudo_linear_velocity;
            let pwb = bb.pseudo_angular_velocity;
            let n_pts = m.point_count as usize;

            let mut net_lin = Vec3::ZERO;
            let mut net_ang_a = Vec3::ZERO;
            let mut net_ang_b = Vec3::ZERO;

            for pt in &mut m.points[..n_pts] {
                let err = (pt.depth - SLOP).max(0.0);
                if err <= 0.0 {
                    continue;
                }
                let target_pv = ERP * err * inv_dt;
                let pv_rel = (pvb + pwb.cross(pt.r_b)) - (pva + pwa.cross(pt.r_a));
                let dp = (target_pv - pv_rel.dot(m.normal)) * pt.eff_mass_n;
                let new_p = (pt.pseudo_lambda + dp).max(0.0);
                let applied = new_p - pt.pseudo_lambda;
                pt.pseudo_lambda = new_p;

                if applied.abs() > 1e-14 {
                    any_changed = true;
                    let imp = m.normal * applied;
                    net_lin += imp;
                    net_ang_a += pt.r_a.cross(imp);
                    net_ang_b += pt.r_b.cross(imp);
                }
            }

            if net_lin.norm_sq() != 0.0
                || net_ang_a.norm_sq() != 0.0
                || net_ang_b.norm_sq() != 0.0
            {
                ba.pseudo_linear_velocity -= net_lin * im_a;
                ba.pseudo_angular_velocity -= inv_i_a * net_ang_a;
                bb.pseudo_linear_velocity += net_lin * im_b;
                bb.pseudo_angular_velocity += inv_i_b * net_ang_b;
            }
        }
        any_changed
    }

    /// Guendelman static-rooted shock-propagation pass:
    /// Runs ONLY on resting/compressive contacts rooted at `Static` (`level_a != level_b`,
    /// both `Some`) with inactive restitution. Free-space/zero-g dynamic pairs (`None`)
    /// and active restitution rebounds are completely untouched.
    pub fn shock_propagation_pass(&mut self, arena: &mut BodyArena, dt: f64) {
        const SLOP: f64 = 1e-6;
        const ERP: f64 = 0.25;
        let inv_dt = 1.0 / dt;

        // `self.manifolds` is already sorted ascending by `static_level_min` (bottom-up).
        for m in &mut self.manifolds {
            if m.has_active_restitution {
                continue;
            }
            let (Some(la), Some(lb)) = (m.level_a, m.level_b) else {
                continue;
            };
            if la == lb {
                continue;
            }
            let a_is_lower = la < lb;
            let Some((ba, bb)) = arena.pair_mut(m.slot_a, m.slot_b) else {
                continue;
            };

            let (upper_inv_m, upper_inv_i) = if a_is_lower {
                (bb.kind.inv_mass(), m.inv_i_b)
            } else {
                (ba.kind.inv_mass(), m.inv_i_a)
            };
            if upper_inv_m == 0.0 {
                continue;
            }

            let n_pts = m.point_count as usize;
            let mut va = ba.linear_velocity;
            let mut wa = ba.angular_velocity;
            let mut vb = bb.linear_velocity;
            let mut wb = bb.angular_velocity;
            let mut pva = ba.pseudo_linear_velocity;
            let mut pwa = ba.pseudo_angular_velocity;
            let mut pvb = bb.pseudo_linear_velocity;
            let mut pwb = bb.pseudo_angular_velocity;

            if m.max_depth <= SLOP
                && m.min_depth >= -1e-9
                && va.x == 0.0
                && va.y == 0.0
                && va.z == 0.0
                && wa.x == 0.0
                && wa.y == 0.0
                && wa.z == 0.0
                && vb.x == 0.0
                && vb.y == 0.0
                && vb.z == 0.0
                && wb.x == 0.0
                && wb.y == 0.0
                && wb.z == 0.0
            {
                continue;
            }

            // Stage 1: Exact uniform centroid normal impulse when all manifold points share the
            // same compressive error (stops flat stacked columns cleanly in one shot so Stage 2
            // exits immediately without 6x corner iterations).
            if n_pts > 1 {
                let mut min_err = f64::INFINITY;
                let mut max_err = -f64::INFINITY;
                let mut sum_r_u = Vec3::ZERO;
                let mut all_active = true;
                for pt in &m.points[..n_pts] {
                    if pt.depth < -1e-6 && m.restitution > 0.0 {
                        all_active = false;
                        break;
                    }
                    let v_rel = (vb + wb.cross(pt.r_b)) - (va + wa.cross(pt.r_a));
                    let err_v = -(v_rel.dot(m.normal) + pt.speculative_bias);
                    if err_v <= 0.0 {
                        all_active = false;
                        break;
                    }
                    min_err = min_err.min(err_v);
                    max_err = max_err.max(err_v);
                    sum_r_u += if a_is_lower { pt.r_b } else { pt.r_a };
                }
                if all_active && min_err > 1e-14 && (max_err - min_err) <= 1e-6 {
                    let inv_k = 1.0 / (n_pts as f64);
                    let r_avg = sum_r_u * inv_k;
                    let rxn = r_avg.cross(m.normal);
                    let denom = upper_inv_m + rxn.dot(upper_inv_i * rxn);
                    if denom > 1e-18 && denom.is_finite() {
                        let j_tot = min_err / denom;
                        let j_each = j_tot * inv_k;
                        for pt in &mut m.points[..n_pts] {
                            pt.lambda_n += j_each;
                        }
                        let imp = m.normal * j_tot;
                        if a_is_lower {
                            vb += imp * upper_inv_m;
                            wb += upper_inv_i * rxn * j_tot;
                        } else {
                            va -= imp * upper_inv_m;
                            wa -= upper_inv_i * rxn * j_tot;
                        }
                    }
                }

                let mut min_perr = f64::INFINITY;
                let mut max_perr = -f64::INFINITY;
                let mut sum_pr_u = Vec3::ZERO;
                let mut all_pos = true;
                for pt in &m.points[..n_pts] {
                    let err = (pt.depth - SLOP).max(0.0);
                    if err <= 0.0 {
                        all_pos = false;
                        break;
                    }
                    let target_pv = ERP * err * inv_dt;
                    let pv_rel = (pvb + pwb.cross(pt.r_b)) - (pva + pwa.cross(pt.r_a));
                    let perr = target_pv - pv_rel.dot(m.normal);
                    if perr <= 0.0 {
                        all_pos = false;
                        break;
                    }
                    min_perr = min_perr.min(perr);
                    max_perr = max_perr.max(perr);
                    sum_pr_u += if a_is_lower { pt.r_b } else { pt.r_a };
                }
                if all_pos && min_perr > 1e-14 && (max_perr - min_perr) <= 1e-6 {
                    let inv_k = 1.0 / (n_pts as f64);
                    let r_avg = sum_pr_u * inv_k;
                    let rxn = r_avg.cross(m.normal);
                    let denom = upper_inv_m + rxn.dot(upper_inv_i * rxn);
                    if denom > 1e-18 && denom.is_finite() {
                        let p_tot = min_perr / denom;
                        let pimp = m.normal * p_tot;
                        if a_is_lower {
                            pvb += pimp * upper_inv_m;
                            pwb += upper_inv_i * rxn * p_tot;
                        } else {
                            pva -= pimp * upper_inv_m;
                            pwa -= upper_inv_i * rxn * p_tot;
                        }
                    }
                }
            }

            // Stage 2: Gershgorin-bounded corner normal sub-iterations (handles tilt/edge contacts
            // without any rotational overshoot; breaks on iter 0 when flat contact already converged).
            for _sub in 0..6 {
                let mut net_v = Vec3::ZERO;
                let mut net_w = Vec3::ZERO;
                let mut net_pv = Vec3::ZERO;
                let mut net_pw = Vec3::ZERO;
                let mut sub_changed = false;

                for pt in &mut m.points[..n_pts] {
                    if pt.depth < -1e-6 && m.restitution > 0.0 {
                        continue;
                    }
                    let r_upper = if a_is_lower { pt.r_b } else { pt.r_a };

                    let v_rel = (vb + wb.cross(pt.r_b)) - (va + wa.cross(pt.r_a));
                    let v_n = v_rel.dot(m.normal);
                    let dn = (-(v_n + pt.speculative_bias) * pt.shock_eff_n).max(0.0);
                    if dn > 1e-14 {
                        sub_changed = true;
                        pt.lambda_n += dn;
                        let imp = m.normal * dn;
                        net_v += imp;
                        net_w += r_upper.cross(imp);
                    }

                    let err = (pt.depth - SLOP).max(0.0);
                    if err > 0.0 {
                        let target_pv = ERP * err * inv_dt;
                        let pv_rel = (pvb + pwb.cross(pt.r_b)) - (pva + pwa.cross(pt.r_a));
                        let dp = ((target_pv - pv_rel.dot(m.normal)) * pt.shock_eff_n).max(0.0);
                        if dp > 1e-14 {
                            sub_changed = true;
                            let pimp = m.normal * dp;
                            net_pv += pimp;
                            net_pw += r_upper.cross(pimp);
                        }
                    }
                }

                if !sub_changed {
                    break;
                }
                if a_is_lower {
                    vb += net_v * upper_inv_m;
                    wb += upper_inv_i * net_w;
                    pvb += net_pv * upper_inv_m;
                    pwb += upper_inv_i * net_pw;
                } else {
                    va -= net_v * upper_inv_m;
                    wa -= upper_inv_i * net_w;
                    pva -= net_pv * upper_inv_m;
                    pwa -= upper_inv_i * net_pw;
                }
            }

            if a_is_lower {
                bb.linear_velocity = vb;
                bb.angular_velocity = wb;
                bb.pseudo_linear_velocity = pvb;
                bb.pseudo_angular_velocity = pwb;
            } else {
                ba.linear_velocity = va;
                ba.angular_velocity = wa;
                ba.pseudo_linear_velocity = pva;
                ba.pseudo_angular_velocity = pwa;
            }
        }
    }

    pub fn sorted_manifolds_iter(&self) -> impl Iterator<Item = &ContactManifold> {
        let mut refs: Vec<&ContactManifold> = self.manifolds.iter().collect();
        refs.sort_by(|a, b| {
            a.body_a
                .raw()
                .cmp(&b.body_a.raw())
                .then_with(|| a.body_b.raw().cmp(&b.body_b.raw()))
        });
        refs.into_iter()
    }

    pub fn sort_manifolds_by_pair_key(manifolds: &mut [&ContactManifold]) {
        manifolds.sort_by(|a, b| match a.body_a.raw().cmp(&b.body_a.raw()) {
            Ordering::Equal => a.body_b.raw().cmp(&b.body_b.raw()),
            other => other,
        });
    }
}
