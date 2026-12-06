use crate::body::ConvexSupport;
use crate::gjk::{GjkSimplex, SimplexVertex};
use crate::{PhysicsError, Vec3};

pub const MAX_EPA_VERTICES: usize = 256;
pub const MAX_EPA_FACES: usize = 512;
pub const MAX_EPA_EDGES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EpaContact {
    pub normal: Vec3,
    pub depth: f64,
    pub point_a: Vec3,
    pub point_b: Vec3,
}

#[derive(Debug, Clone, Copy)]
struct EpaVertex {
    v: SimplexVertex,
}

impl Default for EpaVertex {
    fn default() -> Self {
        Self {
            v: SimplexVertex {
                p: Vec3::ZERO,
                sup_a: Vec3::ZERO,
                sup_b: Vec3::ZERO,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct EpaFace {
    idx: [usize; 3],
    normal: Vec3,
    distance: f64,
    active: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct EpaEdge {
    a: usize,
    b: usize,
    removed: bool,
}

#[inline]
fn support_diff<A: ConvexSupport, B: ConvexSupport>(a: &A, b: &B, dir: Vec3) -> SimplexVertex {
    let d = dir.try_normalized(1e-18).unwrap_or(Vec3::X);
    let sup_a = a.support_world(d);
    let sup_b = b.support_world(-d);
    SimplexVertex {
        p: sup_a - sup_b,
        sup_a,
        sup_b,
    }
}

fn make_face(
    verts: &[EpaVertex; MAX_EPA_VERTICES],
    i0: usize,
    i1: usize,
    i2: usize,
    interior: Vec3,
) -> Result<EpaFace, PhysicsError> {
    let p0 = verts[i0].v.p;
    let p1 = verts[i1].v.p;
    let p2 = verts[i2].v.p;

    let mut raw_n = (p1 - p0).cross(p2 - p0);
    let a = i0;
    let mut b = i1;
    let mut c = i2;

    if raw_n.dot(p0 - interior) < 0.0 {
        std::mem::swap(&mut b, &mut c);
        raw_n = -raw_n;
    }

    let len = raw_n.norm();
    if !len.is_finite() || len <= 1e-16 {
        return Err(PhysicsError::EpaFailure {
            detail: "degenerate zero-area EPA face".to_string(),
        });
    }
    let normal = raw_n * (1.0 / len);
    let distance = normal.dot(verts[a].v.p);
    if !distance.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "EPA face distance".to_string(),
        });
    }

    Ok(EpaFace {
        idx: [a, b, c],
        normal,
        distance,
        active: true,
    })
}

fn inflate_to_tetrahedron<A: ConvexSupport, B: ConvexSupport>(
    a: &A,
    b: &B,
    simplex: &GjkSimplex,
    verts: &mut [EpaVertex; MAX_EPA_VERTICES],
) -> Result<usize, PhysicsError> {
    if simplex.len == 0 {
        return Err(PhysicsError::EpaFailure {
            detail: "empty GJK simplex passed to EPA".to_string(),
        });
    }

    let mut count = simplex.len.min(4);
    for i in 0..count {
        verts[i].v = simplex.verts[i];
    }

    if count == 4 {
        let vol6 = (verts[1].v.p - verts[0].v.p)
            .dot((verts[2].v.p - verts[0].v.p).cross(verts[3].v.p - verts[0].v.p))
            .abs();
        if !vol6.is_finite() || vol6 <= 1e-15 {
            // Coplanar 4-simplex: pick largest non-degenerate triangle and re-inflate.
            let tris = [(0usize, 1usize, 2usize), (0, 1, 3), (0, 2, 3), (1, 2, 3)];
            let mut best_tri = (0, 1, 2);
            let mut best_area2 = -1.0f64;
            for (i, j, k) in tris {
                let a2 = (verts[j].v.p - verts[i].v.p)
                    .cross(verts[k].v.p - verts[i].v.p)
                    .norm_sq();
                if a2 > best_area2 {
                    best_area2 = a2;
                    best_tri = (i, j, k);
                }
            }
            if best_area2 > 1e-24 {
                let s0 = verts[best_tri.0].v;
                let s1 = verts[best_tri.1].v;
                let s2 = verts[best_tri.2].v;
                verts[0].v = s0;
                verts[1].v = s1;
                verts[2].v = s2;
                count = 3;
            } else {
                count = 1;
            }
        }
    }

    if count == 1 {
        let p0 = verts[0].v.p;
        let dirs = [
            Vec3::X,
            -Vec3::X,
            Vec3::Y,
            -Vec3::Y,
            Vec3::Z,
            -Vec3::Z,
        ];
        let mut best_v = None;
        let mut best_d2 = 1e-24;
        for d in dirs {
            let cand = support_diff(a, b, d);
            let d2 = (cand.p - p0).norm_sq();
            if d2 > best_d2 {
                best_d2 = d2;
                best_v = Some(cand);
            }
        }
        let Some(v1) = best_v else {
            return Err(PhysicsError::EpaFailure {
                detail: "degenerate 1-simplex cannot expand".to_string(),
            });
        };
        verts[1].v = v1;
        count = 2;
    }

    if count == 2 {
        let p0 = verts[0].v.p;
        let p1 = verts[1].v.p;
        let edge = p1 - p0;
        let Some(e_unit) = edge.try_normalized(1e-15) else {
            return Err(PhysicsError::EpaFailure {
                detail: "degenerate zero-length 2-simplex".to_string(),
            });
        };
        let cand_axis = if e_unit.x.abs() < 0.8 { Vec3::X } else { Vec3::Y };
        let u1 = e_unit.cross(cand_axis).normalized_or_zero();
        let u2 = e_unit.cross(u1).normalized_or_zero();
        let dirs = [u1, -u1, u2, -u2];

        let mut best_v = None;
        let mut best_area2 = 1e-24;
        for d in dirs {
            let cand = support_diff(a, b, d);
            let area2 = edge.cross(cand.p - p0).norm_sq();
            if area2 > best_area2 {
                best_area2 = area2;
                best_v = Some(cand);
            }
        }
        let Some(v2) = best_v else {
            return Err(PhysicsError::EpaFailure {
                detail: "degenerate 2-simplex cannot form triangle".to_string(),
            });
        };
        verts[2].v = v2;
        count = 3;
    }

    if count == 3 {
        let p0 = verts[0].v.p;
        let p1 = verts[1].v.p;
        let p2 = verts[2].v.p;
        let Some(n) = (p1 - p0).cross(p2 - p0).try_normalized(1e-15) else {
            return Err(PhysicsError::EpaFailure {
                detail: "degenerate collinear 3-simplex".to_string(),
            });
        };
        let wp = support_diff(a, b, n);
        let wn = support_diff(a, b, -n);
        let vp = (p1 - p0).dot((p2 - p0).cross(wp.p - p0)).abs();
        let vn = (p1 - p0).dot((p2 - p0).cross(wn.p - p0)).abs();
        let chosen = if vp >= vn { wp } else { wn };
        if vp.max(vn) <= 1e-15 {
            return Err(PhysicsError::EpaFailure {
                detail: "degenerate coplanar Minkowski difference".to_string(),
            });
        }
        verts[3].v = chosen;
        count = 4;
    }

    let vol6 = (verts[1].v.p - verts[0].v.p)
        .dot((verts[2].v.p - verts[0].v.p).cross(verts[3].v.p - verts[0].v.p))
        .abs();
    if !vol6.is_finite() || vol6 <= 1e-15 {
        return Err(PhysicsError::EpaFailure {
            detail: "degenerate zero-volume EPA tetrahedron".to_string(),
        });
    }

    Ok(count)
}

fn barycentric_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> [f64; 3] {
    let v0 = b - a;
    let v1 = c - a;
    let v2 = p - a;
    let d00 = v0.dot(v0);
    let d01 = v0.dot(v1);
    let d11 = v1.dot(v1);
    let d20 = v2.dot(v0);
    let d21 = v2.dot(v1);
    let denom = d00 * d11 - d01 * d01;
    if !denom.is_finite() || denom.abs() <= 1e-24 {
        return [1.0 / 3.0; 3];
    }
    let inv = 1.0 / denom;
    let v = ((d11 * d20 - d01 * d21) * inv).clamp(0.0, 1.0);
    let w = ((d00 * d21 - d01 * d20) * inv).clamp(0.0, 1.0);
    let u = (1.0 - v - w).max(0.0);
    let sum = u + v + w;
    if sum <= 1e-24 {
        [1.0 / 3.0; 3]
    } else {
        [u / sum, v / sum, w / sum]
    }
}

pub fn epa_penetration<A: ConvexSupport, B: ConvexSupport>(
    a: &A,
    b: &B,
    simplex: &GjkSimplex,
    max_iterations: usize,
    max_faces: usize,
) -> Result<EpaContact, PhysicsError> {
    let c = epa_penetration_raw(a, b, simplex, max_iterations, max_faces)?;
    if !c.depth.is_finite() || c.depth <= 1e-12 {
        return Err(PhysicsError::EpaFailure {
            detail: format!(
                "EPA converged with non-positive/degenerate depth {}",
                c.depth
            ),
        });
    }
    Ok(c)
}

/// Narrowphase EPA entry point that treats valid nonzero-volume boundary contact
/// (`-touching_tol <= depth <= 1e-12`) as a zero-depth touching contact while still
/// rejecting truly degenerate/coplanar inputs with `EpaFailure`.
pub fn epa_penetration_for_narrowphase<A: ConvexSupport, B: ConvexSupport>(
    a: &A,
    b: &B,
    simplex: &GjkSimplex,
    max_iterations: usize,
    max_faces: usize,
    touching_tol: f64,
) -> Result<EpaContact, PhysicsError> {
    let mut c = epa_penetration_raw(a, b, simplex, max_iterations, max_faces)?;
    if !c.depth.is_finite() || c.depth < -touching_tol {
        return Err(PhysicsError::EpaFailure {
            detail: format!("EPA converged with negative depth {}", c.depth),
        });
    }
    if c.depth <= 0.0 {
        c.depth = 0.0;
    }
    Ok(c)
}

fn epa_penetration_raw<A: ConvexSupport, B: ConvexSupport>(
    a: &A,
    b: &B,
    simplex: &GjkSimplex,
    max_iterations: usize,
    max_faces: usize,
) -> Result<EpaContact, PhysicsError> {
    if max_iterations == 0 {
        return Err(PhysicsError::EpaFailure {
            detail: "max_epa_iterations must be > 0".to_string(),
        });
    }
    let face_cap = max_faces.min(MAX_EPA_FACES);
    if face_cap < 4 {
        return Err(PhysicsError::EpaFailure {
            detail: "max_epa_faces must be >= 4".to_string(),
        });
    }

    let mut verts = [EpaVertex::default(); MAX_EPA_VERTICES];
    let mut faces = [EpaFace::default(); MAX_EPA_FACES];
    let mut edges = [EpaEdge::default(); MAX_EPA_EDGES];

    let mut vert_count = inflate_to_tetrahedron(a, b, simplex, &mut verts)?;
    let interior =
        (verts[0].v.p + verts[1].v.p + verts[2].v.p + verts[3].v.p) * 0.25;

    let init_tris = [(0usize, 1usize, 2usize), (0, 2, 3), (0, 3, 1), (1, 3, 2)];
    let mut face_slot_end = 4usize;
    for (fi, (i0, i1, i2)) in init_tris.into_iter().enumerate() {
        faces[fi] = make_face(&verts, i0, i1, i2, interior)?;
    }

    for _iter in 0..max_iterations {
        let mut best_idx = None;
        let mut best_dist = f64::INFINITY;
        for (fi, face) in faces[..face_slot_end].iter().enumerate() {
            if face.active && face.distance < best_dist {
                best_dist = face.distance;
                best_idx = Some(fi);
            }
        }
        let Some(min_fi) = best_idx else {
            return Err(PhysicsError::EpaFailure {
                detail: "no active faces in EPA polytope".to_string(),
            });
        };

        let min_face = faces[min_fi];
        let w = support_diff(a, b, min_face.normal);
        if !w.p.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: "EPA support point".to_string(),
            });
        }
        let w_dist = w.p.dot(min_face.normal);

        if w_dist - min_face.distance <= 1e-12 {
            if !min_face.distance.is_finite() {
                return Err(PhysicsError::NonFinite {
                    context: "EPA depth".to_string(),
                });
            }
            let closest_m = min_face.normal * min_face.distance;
            let [i0, i1, i2] = min_face.idx;
            let bary = barycentric_on_triangle(
                closest_m,
                verts[i0].v.p,
                verts[i1].v.p,
                verts[i2].v.p,
            );
            let point_a = verts[i0].v.sup_a * bary[0]
                + verts[i1].v.sup_a * bary[1]
                + verts[i2].v.sup_a * bary[2];
            let point_b = verts[i0].v.sup_b * bary[0]
                + verts[i1].v.sup_b * bary[1]
                + verts[i2].v.sup_b * bary[2];

            return Ok(EpaContact {
                normal: min_face.normal,
                depth: min_face.distance,
                point_a,
                point_b,
            });
        }

        if vert_count >= MAX_EPA_VERTICES {
            return Err(PhysicsError::ResourceLimit {
                context: "EPA vertex capacity reached".to_string(),
            });
        }
        let new_vi = vert_count;
        verts[new_vi] = EpaVertex { v: w };
        vert_count += 1;

        let mut edge_count = 0usize;
        for (fi, face) in faces[..face_slot_end].iter_mut().enumerate() {
            if !face.active {
                continue;
            }
            let vis = fi == min_fi
                || (w.p - verts[face.idx[0]].v.p).dot(face.normal) > 1e-12;
            if vis {
                face.active = false;
                let tri_edges = [
                    (face.idx[0], face.idx[1]),
                    (face.idx[1], face.idx[2]),
                    (face.idx[2], face.idx[0]),
                ];
                for (ea, eb) in tri_edges {
                    let mut canceled = false;
                    for e in &mut edges[..edge_count] {
                        if !e.removed && e.a == eb && e.b == ea {
                            e.removed = true;
                            canceled = true;
                            break;
                        }
                    }
                    if !canceled {
                        if edge_count >= MAX_EPA_EDGES {
                            return Err(PhysicsError::ResourceLimit {
                                context: "EPA horizon edge capacity reached".to_string(),
                            });
                        }
                        edges[edge_count] = EpaEdge {
                            a: ea,
                            b: eb,
                            removed: false,
                        };
                        edge_count += 1;
                    }
                }
            }
        }

        let mut added_faces = 0usize;
        for e in &edges[..edge_count] {
            if e.removed {
                continue;
            }
            let new_face = make_face(&verts, e.a, e.b, new_vi, interior)?;
            if let Some(slot) = faces[..face_slot_end].iter_mut().find(|f| !f.active) {
                *slot = new_face;
            } else {
                if face_slot_end >= face_cap {
                    return Err(PhysicsError::ResourceLimit {
                        context: format!("EPA face cap {face_cap} exceeded"),
                    });
                }
                faces[face_slot_end] = new_face;
                face_slot_end += 1;
            }
            added_faces += 1;
        }

        if added_faces < 3 {
            return Err(PhysicsError::EpaFailure {
                detail: "EPA failed to rebuild closed horizon".to_string(),
            });
        }
    }

    Err(PhysicsError::EpaFailure {
        detail: format!("EPA did not converge within {max_iterations} iterations"),
    })
}

/// Stabilizes contact normal in the near-zero-depth touching band for persistent
/// narrowphase manifolds, preventing normal jitter when `depth <= touching_tol`.
#[inline]
pub fn stabilize_touching_normal(
    prior_normal: Option<Vec3>,
    candidate_normal: Vec3,
    depth: f64,
    touching_tol: f64,
) -> Vec3 {
    if depth <= touching_tol
        && let Some(prev) = prior_normal
        && let Some(unit_prev) = prev.try_normalized(1e-12)
        && unit_prev.dot(candidate_normal) > 0.5
    {
        return unit_prev;
    }
    candidate_normal
        .try_normalized(1e-12)
        .unwrap_or(Vec3::Y)
}
