//! MikkTSpace-style per-corner tangent frame computation.

use crate::attr::AttrError;
use crate::vec3::Vec3;

fn finite_vec3(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

fn finite_uv(uv: [f64; 2]) -> bool {
    uv[0].is_finite() && uv[1].is_finite()
}

fn fallback_tangent(n: Vec3) -> Vec3 {
    let axis = if n.x.abs() < 0.9 {
        Vec3::new(1.0, 0.0, 0.0)
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    };
    let t = n.cross(axis).normalized();
    if t == Vec3::default() {
        Vec3::new(1.0, 0.0, 0.0)
    } else {
        t
    }
}

#[inline]
fn canon_f64_bits(x: f64) -> u64 {
    if x == 0.0 {
        0.0_f64.to_bits()
    } else {
        x.to_bits()
    }
}

struct GroupEntry {
    n_bits: [u64; 3],
    uv_bits: [u64; 2],
    det_sign: i8,
    t_sum: Vec3,
    b_sum: Vec3,
    next: u32,
}

/// Compute orthonormal per-corner tangent frames `[tx, ty, tz, w]` with handedness
/// `w in {-1.0, +1.0}` such that `B = w * (N x T)`.
///
/// `normals` and `uvs` may each be either per-vertex (`len == positions.len()`)
/// or per-corner (`len == indices.len() * 3`).
/// Degenerate or collapsed UVs fall back safely to an arbitrary unit tangent
/// orthogonal to the corner normal with `w = 1.0`.
pub fn compute_corner_tangents(
    positions: &[Vec3],
    normals: &[Vec3],
    uvs: &[[f64; 2]],
    indices: &[[usize; 3]],
) -> Result<Vec<[f64; 4]>, AttrError> {
    if positions.iter().any(|&p| !finite_vec3(p))
        || normals.iter().any(|&n| !finite_vec3(n))
        || uvs.iter().any(|&uv| !finite_uv(uv))
    {
        return Err(AttrError::NonFinite);
    }

    let corner_count = indices.len().checked_mul(3).ok_or(AttrError::InvalidTopology)?;
    let normals_per_corner = if normals.len() == positions.len() {
        false
    } else if normals.len() == corner_count {
        true
    } else {
        return Err(AttrError::InvalidTopology);
    };
    let uvs_per_corner = if uvs.len() == positions.len() {
        false
    } else if uvs.len() == corner_count {
        true
    } else {
        return Err(AttrError::InvalidTopology);
    };

    for &[a, b, c] in indices {
        if a >= positions.len()
            || b >= positions.len()
            || c >= positions.len()
            || a == b
            || b == c
            || c == a
        {
            return Err(AttrError::InvalidTopology);
        }
    }

    if indices.is_empty() {
        return Ok(Vec::new());
    }

    // Flat per-vertex linked list of tangent accumulation groups: almost every vertex has
    // 1-2 unique (normal, uv, det_sign) groups, giving O(1) lookup with zero tree overhead.
    let mut head = vec![u32::MAX; positions.len()];
    let mut groups: Vec<GroupEntry> = Vec::with_capacity(positions.len() + positions.len() / 8);
    let mut corner_groups: Vec<(Vec3, u32)> = Vec::with_capacity(corner_count);

    // Cache normalized per-vertex normals on first use to avoid repeating sqrt per incident corner.
    let mut vert_normals: Vec<Vec3> = if normals_per_corner {
        Vec::new()
    } else {
        vec![Vec3::new(f64::NAN, 0.0, 0.0); positions.len()]
    };

    for (tri_idx, &tri) in indices.iter().enumerate() {
        let p = [positions[tri[0]], positions[tri[1]], positions[tri[2]]];
        let uv = if uvs_per_corner {
            let base = tri_idx * 3;
            [uvs[base], uvs[base + 1], uvs[base + 2]]
        } else {
            [uvs[tri[0]], uvs[tri[1]], uvs[tri[2]]]
        };

        let e1 = p[1] - p[0];
        let e2 = p[2] - p[0];
        let du1 = uv[1][0] - uv[0][0];
        let dv1 = uv[1][1] - uv[0][1];
        let du2 = uv[2][0] - uv[0][0];
        let dv2 = uv[2][1] - uv[0][1];
        let det = du1 * dv2 - du2 * dv1;
        let has_uv_frame = det.is_finite() && det.abs() > 1e-24;
        let det_sign: i8 = if det >= 0.0 { 1 } else { -1 };
        let sign_f = f64::from(det_sign);

        let raw_t = (e1 * dv2 - e2 * dv1) * sign_f;
        let raw_b = (e2 * du1 - e1 * du2) * sign_f;

        // Normalize the three triangle edges once instead of six directed edges per triangle.
        let (u01, u12, u20) = if has_uv_frame {
            (
                e1.normalized(),
                (p[2] - p[1]).normalized(),
                (p[0] - p[2]).normalized(),
            )
        } else {
            (Vec3::default(), Vec3::default(), Vec3::default())
        };
        let corner_edges = [(u01, -u20), (u12, -u01), (u20, -u12)];

        for k in 0..3 {
            let vi = tri[k];
            let n = if normals_per_corner {
                let n = normals[tri_idx * 3 + k].normalized();
                if !finite_vec3(n) || n == Vec3::default() {
                    return Err(AttrError::CancelledNormal);
                }
                n
            } else {
                let cached = vert_normals[vi];
                if cached.x.is_nan() {
                    let n = normals[vi].normalized();
                    if !finite_vec3(n) || n == Vec3::default() {
                        return Err(AttrError::CancelledNormal);
                    }
                    vert_normals[vi] = n;
                    n
                } else {
                    cached
                }
            };

            if !has_uv_frame {
                corner_groups.push((n, u32::MAX));
                continue;
            }

            let (da, db) = corner_edges[k];
            let angle = if da == Vec3::default() || db == Vec3::default() {
                0.0
            } else {
                da.dot(db).clamp(-1.0, 1.0).acos()
            };

            let t_proj = (raw_t - n * raw_t.dot(n)).normalized();
            let b_proj = (raw_b - n * raw_b.dot(n)).normalized();

            if t_proj == Vec3::default() || angle == 0.0 || !angle.is_finite() {
                corner_groups.push((n, u32::MAX));
                continue;
            }

            let n_bits = [canon_f64_bits(n.x), canon_f64_bits(n.y), canon_f64_bits(n.z)];
            let uv_bits = [canon_f64_bits(uv[k][0]), canon_f64_bits(uv[k][1])];

            let mut cur = head[vi];
            let mut found = u32::MAX;
            while cur != u32::MAX {
                let g = &mut groups[cur as usize];
                if g.n_bits == n_bits && g.uv_bits == uv_bits && g.det_sign == det_sign {
                    g.t_sum = g.t_sum + t_proj * angle;
                    g.b_sum = g.b_sum + b_proj * angle;
                    found = cur;
                    break;
                }
                cur = g.next;
            }
            if found == u32::MAX {
                let idx = groups.len() as u32;
                groups.push(GroupEntry {
                    n_bits,
                    uv_bits,
                    det_sign,
                    t_sum: t_proj * angle,
                    b_sum: b_proj * angle,
                    next: head[vi],
                });
                head[vi] = idx;
                found = idx;
            }
            corner_groups.push((n, found));
        }
    }

    let mut out = Vec::with_capacity(corner_count);
    for (n, group_idx) in corner_groups {
        let (t, w) = if group_idx != u32::MAX {
            let g = &groups[group_idx as usize];
            let t_ortho = g.t_sum - n * g.t_sum.dot(n);
            let t_sq = t_ortho.dot(t_ortho);
            let t = if t_sq > 1e-24 && t_sq < 1e200 {
                let inv = 1.0 / t_sq.sqrt();
                t_ortho * inv
            } else if t_ortho.length() > 1e-12 {
                t_ortho.normalized()
            } else {
                fallback_tangent(n)
            };
            let b_sq = g.b_sum.dot(g.b_sum);
            let b_valid = (b_sq > 1e-24 && b_sq < 1e200) || g.b_sum.length() > 1e-12;
            let w = if b_valid && n.cross(t).dot(g.b_sum) < 0.0 {
                -1.0
            } else {
                1.0
            };
            (t, w)
        } else {
            (fallback_tangent(n), 1.0)
        };
        out.push([t.x, t.y, t.z, w]);
    }

    Ok(out)
}
