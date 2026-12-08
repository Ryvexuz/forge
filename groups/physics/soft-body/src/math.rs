use rigid_body::{Quat, Vec3};
use scene::character::{BonePoseTarget, BoneSpec, PoseSpec, SkeletonAsset};

pub const MIN_TOL: f64 = numerics::tol::EPS * 1024.0;

#[inline]
pub fn v3_from_f32(p: [f32; 3]) -> Vec3 {
    Vec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2]))
}

#[inline]
pub fn v3_to_f32(v: Vec3) -> [f32; 3] {
    [v.x as f32, v.y as f32, v.z as f32]
}

#[inline]
pub fn v3_from_f64(p: [f64; 3]) -> Vec3 {
    Vec3::new(p[0], p[1], p[2])
}

#[inline]
pub fn v3_to_f64(v: Vec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

/// Convert `[x, y, z, w]` (used by `scene::character`) to `rigid_body::Quat` (`w, x, y, z`).
#[inline]
pub fn quat_from_xyzw(q: [f64; 4]) -> Quat {
    let raw = Quat::new(q[3], q[0], q[1], q[2]);
    normalize_quat_or_identity(raw)
}

/// Convert `rigid_body::Quat` (`w, x, y, z`) to `[x, y, z, w]` (used by `scene::character`).
#[inline]
pub fn quat_to_xyzw(q: Quat) -> [f64; 4] {
    let u = normalize_quat_or_identity(q);
    [u.x, u.y, u.z, u.w]
}

#[inline]
pub fn normalize_quat_or_identity(q: Quat) -> Quat {
    let n2 = q.norm_sq();
    if !n2.is_finite() || n2 <= MIN_TOL * MIN_TOL {
        Quat::IDENTITY
    } else {
        let inv = 1.0 / n2.sqrt();
        Quat::new(q.w * inv, q.x * inv, q.y * inv, q.z * inv)
    }
}

#[inline]
pub fn quat_dot(a: Quat, b: Quat) -> f64 {
    a.w * b.w + a.x * b.x + a.y * b.y + a.z * b.z
}

#[inline]
pub fn quat_from_axis_angle(axis: Vec3, angle_rad: f64) -> Quat {
    if angle_rad.abs() <= 1e-15 {
        return Quat::IDENTITY;
    }
    let Some(u) = axis.try_normalized(1e-15) else {
        return Quat::IDENTITY;
    };
    let (s, c) = (0.5 * angle_rad).sin_cos();
    normalize_quat_or_identity(Quat::new(c, u.x * s, u.y * s, u.z * s))
}

#[inline]
pub fn quat_to_axis_angle(q: Quat) -> (Vec3, f64) {
    let mut u = normalize_quat_or_identity(q);
    if u.w < 0.0 {
        u = Quat::new(-u.w, -u.x, -u.y, -u.z);
    }
    let v = Vec3::new(u.x, u.y, u.z);
    let v_len = v.norm();
    let angle = 2.0 * v_len.atan2(u.w);
    if v_len > 1e-14 {
        (v * (1.0 / v_len), angle)
    } else {
        (Vec3::Y, 0.0)
    }
}

#[inline]
pub fn quat_angular_distance(a: Quat, b: Quat) -> f64 {
    let d = quat_dot(a, b).abs().clamp(0.0, 1.0);
    2.0 * d.acos()
}

/// Returns a topological ordering (parent before child) of `skeleton.bones`.
pub fn topological_bone_order(skeleton: &SkeletonAsset) -> Vec<usize> {
    let n = skeleton.bones.len();
    let mut visited = vec![false; n];
    let mut order = Vec::with_capacity(n);
    while order.len() < n {
        let mut progressed = false;
        for i in 0..n {
            if visited[i] {
                continue;
            }
            let ready = match skeleton.bones[i].parent {
                None => true,
                Some(p) => visited[p],
            };
            if ready {
                visited[i] = true;
                order.push(i);
                progressed = true;
            }
        }
        if !progressed {
            for (i, v) in visited.iter_mut().enumerate().take(n) {
                if !*v {
                    *v = true;
                    order.push(i);
                }
            }
        }
    }
    order
}

/// Evaluates rest world `(pos, rot)` for every bone in `skeleton`.
pub fn compute_rest_world_poses(skeleton: &SkeletonAsset) -> Vec<(Vec3, Quat)> {
    let n = skeleton.bones.len();
    let mut world = vec![(Vec3::ZERO, Quat::IDENTITY); n];
    let order = topological_bone_order(skeleton);
    for idx in order {
        let b = &skeleton.bones[idx];
        let lp = v3_from_f64(b.rest_local_pos);
        let lr = quat_from_xyzw(b.rest_local_rot);
        match b.parent {
            None => {
                world[idx] = (lp, lr);
            }
            Some(p) => {
                let (pp, pr) = world[p];
                world[idx] = (pp + pr.rotate_vec3(lp), normalize_quat_or_identity(pr * lr));
            }
        }
    }
    world
}

/// Evaluates target world `(pos, rot)` for every bone given a `PoseSpec`.
pub fn compute_target_world_poses(skeleton: &SkeletonAsset, pose: &PoseSpec) -> Vec<(Vec3, Quat)> {
    let n = skeleton.bones.len();
    let mut targets: Vec<Option<&BonePoseTarget>> = vec![None; n];
    for bt in &pose.bone_targets {
        if bt.bone_index < n {
            targets[bt.bone_index] = Some(bt);
        }
    }

    let root_pos = v3_from_f64(pose.root_pos);
    let root_rot = quat_from_xyzw(pose.root_rot);

    let mut world = vec![(Vec3::ZERO, Quat::IDENTITY); n];
    let order = topological_bone_order(skeleton);
    for idx in order {
        let b = &skeleton.bones[idx];
        let mut lp = v3_from_f64(b.rest_local_pos);
        let mut lr = quat_from_xyzw(b.rest_local_rot);
        if let Some(bt) = targets[idx] {
            lp += v3_from_f64(bt.local_pos_offset);
            lr = quat_from_xyzw(bt.local_rot);
        }
        match b.parent {
            None => {
                world[idx] = (
                    root_pos + root_rot.rotate_vec3(lp),
                    normalize_quat_or_identity(root_rot * lr),
                );
            }
            Some(p) => {
                let (pp, pr) = world[p];
                world[idx] = (pp + pr.rotate_vec3(lp), normalize_quat_or_identity(pr * lr));
            }
        }
    }
    world
}

/// Result of swing-twist limit clamping for a joint relative rotation `q_local`.
#[derive(Debug, Clone, Copy)]
pub struct SwingTwistClampResult {
    pub clamped_local_rot: Quat,
    pub violation_rad: f64,
}

#[inline]
fn orthonormal_perp_pair(axis: Vec3) -> (Vec3, Vec3) {
    let cand = if axis.x.abs() < 0.7 { Vec3::X } else { Vec3::Y };
    let u = axis.cross(cand).normalized_or_zero();
    let v = axis.cross(u).normalized_or_zero();
    (u, v)
}

/// Clamps `q_local` (child orientation in parent local frame) to `bone`'s swing cone and
/// twist limits relative to `bone.rest_local_rot`.
pub fn swing_twist_clamp(bone: &BoneSpec, q_local: Quat) -> SwingTwistClampResult {
    let q_rest = quat_from_xyzw(bone.rest_local_rot);
    let mut q_rel = normalize_quat_or_identity(q_rest.conjugate() * q_local);
    if q_rel.w < 0.0 {
        q_rel = Quat::new(-q_rel.w, -q_rel.x, -q_rel.y, -q_rel.z);
    }

    let axis = bone
        .hinge_axis
        .map(v3_from_f64)
        .and_then(|v| v.try_normalized(1e-12))
        .unwrap_or(Vec3::Y);

    let qv = Vec3::new(q_rel.x, q_rel.y, q_rel.z);
    let proj = axis * qv.dot(axis);
    let mut q_twist = Quat::new(q_rel.w, proj.x, proj.y, proj.z);
    if q_twist.norm_sq() > 1e-24 {
        q_twist = normalize_quat_or_identity(q_twist);
    } else {
        q_twist = Quat::IDENTITY;
    }
    if q_twist.w < 0.0 {
        q_twist = Quat::new(-q_twist.w, -q_twist.x, -q_twist.y, -q_twist.z);
    }

    let mut q_swing = normalize_quat_or_identity(q_rel * q_twist.conjugate());
    if q_swing.w < 0.0 {
        q_swing = Quat::new(-q_swing.w, -q_swing.x, -q_swing.y, -q_swing.z);
    }

    // Twist angle in [-pi, pi]
    let twist_v = Vec3::new(q_twist.x, q_twist.y, q_twist.z);
    let twist_ang = 2.0 * twist_v.dot(axis).atan2(q_twist.w);
    let t_min = bone.twist_limit_rad[0].min(bone.twist_limit_rad[1]);
    let t_max = bone.twist_limit_rad[0].max(bone.twist_limit_rad[1]);
    let twist_clamped = twist_ang.clamp(t_min, t_max);
    let twist_viol = (twist_ang - twist_clamped).abs();
    let q_twist_c = quat_from_axis_angle(axis, twist_clamped);

    // Swing components in (u, v) perpendicular to axis
    let (u, v) = orthonormal_perp_pair(axis);
    let sv = Vec3::new(q_swing.x, q_swing.y, q_swing.z);
    let sv_len = sv.norm();
    let swing_ang = 2.0 * sv_len.atan2(q_swing.w);

    let sx = bone.swing_limit_rad[0].max(0.0);
    let sz = bone.swing_limit_rad[1].max(0.0);

    let (q_swing_c, swing_viol) = if sv_len <= 1e-14 || swing_ang <= 1e-14 {
        (Quat::IDENTITY, 0.0)
    } else {
        let dir = sv * (1.0 / sv_len);
        let ax = swing_ang * dir.dot(u);
        let az = swing_ang * dir.dot(v);

        let (ax_c, az_c) = if sx <= 1e-12 && sz <= 1e-12 {
            (0.0, 0.0)
        } else if sx <= 1e-12 {
            (0.0, az.clamp(-sz, sz))
        } else if sz <= 1e-12 {
            (ax.clamp(-sx, sx), 0.0)
        } else {
            let rx = ax / sx;
            let rz = az / sz;
            let norm_ell = (rx * rx + rz * rz).sqrt();
            if norm_ell > 1.0 {
                let s = 1.0 / norm_ell;
                (ax * s, az * s)
            } else {
                (ax, az)
            }
        };

        let clamped_ang = (ax_c * ax_c + az_c * az_c).sqrt();
        let clamped_q = if clamped_ang <= 1e-14 {
            Quat::IDENTITY
        } else {
            let swing_axis = (u * ax_c + v * az_c) * (1.0 / clamped_ang);
            quat_from_axis_angle(swing_axis, clamped_ang)
        };
        let viol = if (ax - ax_c).abs() <= 1e-14 && (az - az_c).abs() <= 1e-14 {
            0.0
        } else {
            quat_angular_distance(q_swing, clamped_q)
        };
        (clamped_q, viol)
    };

    let q_rel_c = normalize_quat_or_identity(q_swing_c * q_twist_c);
    let clamped_local_rot = normalize_quat_or_identity(q_rest * q_rel_c);
    SwingTwistClampResult {
        clamped_local_rot,
        violation_rad: twist_viol.max(swing_viol),
    }
}

/// Dual-Quaternion Skinning (DQS) of vertex positions from `rest_world` to `curr_world`.
pub fn dqs_skin_positions(
    rest_positions: &[[f32; 3]],
    skin_indices: &[[u16; 4]],
    skin_weights: &[[f32; 4]],
    rest_world: &[(Vec3, Quat)],
    curr_world: &[(Vec3, Quat)],
) -> Vec<Vec3> {
    let mut out = Vec::with_capacity(rest_positions.len());
    dqs_skin_positions_into(
        rest_positions,
        skin_indices,
        skin_weights,
        rest_world,
        curr_world,
        &mut out,
        1,
    );
    out
}

/// Zero-allocation parallelizable DQS skinning into `out`.
pub fn dqs_skin_positions_into(
    rest_positions: &[[f32; 3]],
    skin_indices: &[[u16; 4]],
    skin_weights: &[[f32; 4]],
    rest_world: &[(Vec3, Quat)],
    curr_world: &[(Vec3, Quat)],
    out: &mut Vec<Vec3>,
    threads: usize,
) {
    let v_count = rest_positions.len();
    out.resize(v_count, Vec3::ZERO);
    let bone_count = rest_world.len();
    if bone_count == 0 {
        for (dst, &src) in out.iter_mut().zip(rest_positions.iter()) {
            *dst = v3_from_f32(src);
        }
        return;
    }

    // Precompute per-bone dual quaternion (qr, qd) for rest -> curr rigid transform.
    let mut bone_dq: Vec<(Quat, Quat)> = Vec::with_capacity(bone_count);
    for b in 0..bone_count {
        let (rp, rr) = rest_world[b];
        let (cp, cr) = curr_world[b];
        let qr = normalize_quat_or_identity(cr * rr.conjugate());
        let t = cp - qr.rotate_vec3(rp);
        let qt = Quat::new(0.0, t.x, t.y, t.z);
        let dq = qt * qr;
        let qd = Quat::new(0.5 * dq.w, 0.5 * dq.x, 0.5 * dq.y, 0.5 * dq.z);
        bone_dq.push((qr, qd));
    }

    let skin_range = |start: usize,
                      rp_slice: &[[f32; 3]],
                      si_slice: &[[u16; 4]],
                      sw_slice: &[[f32; 4]],
                      dst_slice: &mut [Vec3]| {
        let _ = start;
        for i in 0..rp_slice.len() {
            let p = v3_from_f32(rp_slice[i]);
            let idx = si_slice[i];
            let w = sw_slice[i];

            let mut qr_sum = Quat::new(0.0, 0.0, 0.0, 0.0);
            let mut qd_sum = Quat::new(0.0, 0.0, 0.0, 0.0);
            let mut ref_q: Option<Quat> = None;

            for k in 0..4 {
                let wk = f64::from(w[k]);
                if wk <= 0.0 {
                    continue;
                }
                let bi = idx[k] as usize;
                if bi >= bone_count {
                    continue;
                }
                let (mut qr, mut qd) = bone_dq[bi];
                if let Some(rq) = ref_q {
                    if quat_dot(rq, qr) < 0.0 {
                        qr = Quat::new(-qr.w, -qr.x, -qr.y, -qr.z);
                        qd = Quat::new(-qd.w, -qd.x, -qd.y, -qd.z);
                    }
                } else {
                    ref_q = Some(qr);
                }
                qr_sum.w += wk * qr.w;
                qr_sum.x += wk * qr.x;
                qr_sum.y += wk * qr.y;
                qr_sum.z += wk * qr.z;
                qd_sum.w += wk * qd.w;
                qd_sum.x += wk * qd.x;
                qd_sum.y += wk * qd.y;
                qd_sum.z += wk * qd.z;
            }

            let norm = qr_sum.norm();
            dst_slice[i] = if norm <= 1e-12 || !norm.is_finite() {
                p
            } else {
                let inv = 1.0 / norm;
                let qr = Quat::new(
                    qr_sum.w * inv,
                    qr_sum.x * inv,
                    qr_sum.y * inv,
                    qr_sum.z * inv,
                );
                let qd = Quat::new(
                    qd_sum.w * inv,
                    qd_sum.x * inv,
                    qd_sum.y * inv,
                    qd_sum.z * inv,
                );
                let tq = qd * qr.conjugate();
                let t = Vec3::new(2.0 * tq.x, 2.0 * tq.y, 2.0 * tq.z);
                qr.rotate_vec3(p) + t
            };
        }
    };

    if v_count >= 2048 && threads > 1 {
        let t = threads.min(8);
        let chunk = v_count.div_ceil(t);
        std::thread::scope(|scope| {
            let mut rem = out.as_mut_slice();
            let mut off = 0usize;
            while off < v_count {
                let take = chunk.min(v_count - off);
                let rp = &rest_positions[off..off + take];
                let si = &skin_indices[off..off + take];
                let sw = &skin_weights[off..off + take];
                let (head, tail) = rem.split_at_mut(take);
                rem = tail;
                let s = off;
                off += take;
                scope.spawn(move || skin_range(s, rp, si, sw, head));
            }
        });
    } else {
        skin_range(0, rest_positions, skin_indices, skin_weights, out);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriFeature {
    Vertex(usize),
    Edge(usize),
    Face,
}

/// Closest point on triangle `(a, b, c)` to point `p` (Ericson Voronoi regions).
pub fn closest_point_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> (Vec3, [f64; 3], TriFeature) {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;

    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0], TriFeature::Vertex(0));
    }

    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0], TriFeature::Vertex(1));
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let denom = d1 - d3;
        let v = if denom.abs() > 1e-18 { d1 / denom } else { 0.0 };
        return (a + ab * v, [1.0 - v, v, 0.0], TriFeature::Edge(0));
    }

    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0], TriFeature::Vertex(2));
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let denom = d2 - d6;
        let w = if denom.abs() > 1e-18 { d2 / denom } else { 0.0 };
        return (a + ac * w, [1.0 - w, 0.0, w], TriFeature::Edge(2));
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let denom = (d4 - d3) + (d5 - d6);
        let w = if denom.abs() > 1e-18 {
            (d4 - d3) / denom
        } else {
            0.0
        };
        return (
            b + (c - b) * w,
            [0.0, 1.0 - w, w],
            TriFeature::Edge(1),
        );
    }

    let denom = va + vb + vc;
    if denom.abs() <= 1e-24 {
        return (a, [1.0, 0.0, 0.0], TriFeature::Vertex(0));
    }
    let inv = 1.0 / denom;
    let v = vb * inv;
    let w = vc * inv;
    let u = 1.0 - v - w;
    (a + ab * v + ac * w, [u, v, w], TriFeature::Face)
}

/// Closest points between segment `p1..q1` and `p2..q2`. Returns `(s, t, c1, c2)`.
pub fn closest_points_segment_segment(
    p1: Vec3,
    q1: Vec3,
    p2: Vec3,
    q2: Vec3,
) -> (f64, f64, Vec3, Vec3) {
    let d1 = q1 - p1;
    let d2 = q2 - p2;
    let r = p1 - p2;
    let a = d1.dot(d1);
    let e = d2.dot(d2);
    let f = d2.dot(r);

    let (s, t) = if a <= 1e-18 && e <= 1e-18 {
        (0.0, 0.0)
    } else if a <= 1e-18 {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else {
        let c = d1.dot(r);
        if e <= 1e-18 {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else {
            let b = d1.dot(d2);
            let denom = a * e - b * b;
            let mut s_val = if denom.abs() > 1e-18 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t_val = (b * s_val + f) / e;
            if t_val < 0.0 {
                t_val = 0.0;
                s_val = (-c / a).clamp(0.0, 1.0);
            } else if t_val > 1.0 {
                t_val = 1.0;
                s_val = ((b - c) / a).clamp(0.0, 1.0);
            }
            (s_val, t_val)
        }
    };

    (s, t, p1 + d1 * s, p2 + d2 * t)
}
