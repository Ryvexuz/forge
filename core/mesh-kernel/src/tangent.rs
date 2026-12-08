//! MikkTSpace-style per-corner tangent frame computation.

use crate::attr::AttrError;
use crate::vec3::Vec3;
use std::collections::BTreeMap;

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

fn canon_f64_bits(x: f64) -> u64 {
    if x == 0.0 {
        0.0_f64.to_bits()
    } else {
        x.to_bits()
    }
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

    type GroupKey = (usize, [u64; 3], [u64; 2], i8);
    let mut groups: BTreeMap<GroupKey, (Vec3, Vec3)> = BTreeMap::new();
    let mut corner_keys: Vec<(Vec3, Option<GroupKey>)> = Vec::with_capacity(corner_count);

    for (tri_idx, &tri) in indices.iter().enumerate() {
        let p = [positions[tri[0]], positions[tri[1]], positions[tri[2]]];
        let uv = [
            if uvs_per_corner {
                uvs[tri_idx * 3]
            } else {
                uvs[tri[0]]
            },
            if uvs_per_corner {
                uvs[tri_idx * 3 + 1]
            } else {
                uvs[tri[1]]
            },
            if uvs_per_corner {
                uvs[tri_idx * 3 + 2]
            } else {
                uvs[tri[2]]
            },
        ];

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

        for k in 0..3 {
            let n_raw = if normals_per_corner {
                normals[tri_idx * 3 + k]
            } else {
                normals[tri[k]]
            };
            let n = n_raw.normalized();
            if !finite_vec3(n) || n == Vec3::default() {
                return Err(AttrError::CancelledNormal);
            }

            if !has_uv_frame {
                corner_keys.push((n, None));
                continue;
            }

            let pa = p[k];
            let pb = p[(k + 1) % 3];
            let pc = p[(k + 2) % 3];
            let da = (pb - pa).normalized();
            let db = (pc - pa).normalized();
            let angle = if da == Vec3::default() || db == Vec3::default() {
                0.0
            } else {
                da.dot(db).clamp(-1.0, 1.0).acos()
            };

            let t_proj = (raw_t - n * raw_t.dot(n)).normalized();
            let b_proj = (raw_b - n * raw_b.dot(n)).normalized();

            if t_proj == Vec3::default() || angle == 0.0 || !angle.is_finite() {
                corner_keys.push((n, None));
                continue;
            }

            let key: GroupKey = (
                tri[k],
                [canon_f64_bits(n.x), canon_f64_bits(n.y), canon_f64_bits(n.z)],
                [canon_f64_bits(uv[k][0]), canon_f64_bits(uv[k][1])],
                det_sign,
            );
            let entry = groups.entry(key).or_insert((Vec3::default(), Vec3::default()));
            entry.0 = entry.0 + t_proj * angle;
            entry.1 = entry.1 + b_proj * angle;
            corner_keys.push((n, Some(key)));
        }
    }

    let mut out = Vec::with_capacity(corner_count);
    for (n, maybe_key) in corner_keys {
        let (t, w) = if let Some(key) = maybe_key {
            let (t_sum, b_sum) = groups[&key];
            let t_ortho = t_sum - n * t_sum.dot(n);
            let t = if t_ortho.length() > 1e-12 {
                t_ortho.normalized()
            } else {
                fallback_tangent(n)
            };
            let w = if b_sum.length() > 1e-12 && n.cross(t).dot(b_sum) < 0.0 {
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
