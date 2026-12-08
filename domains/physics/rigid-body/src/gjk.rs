use crate::body::ConvexSupport;
use crate::{PhysicsError, Vec3};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimplexVertex {
    pub p: Vec3,
    pub sup_a: Vec3,
    pub sup_b: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GjkSimplex {
    pub verts: [SimplexVertex; 4],
    pub len: usize,
}

impl GjkSimplex {
    pub const fn empty() -> Self {
        let z = SimplexVertex {
            p: Vec3::ZERO,
            sup_a: Vec3::ZERO,
            sup_b: Vec3::ZERO,
        };
        Self {
            verts: [z; 4],
            len: 0,
        }
    }

    #[inline]
    pub fn push(&mut self, v: SimplexVertex) {
        debug_assert!(self.len < 4);
        self.verts[self.len] = v;
        self.len += 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum GjkOutcome {
    Separated {
        distance: f64,
        closest_a: Vec3,
        closest_b: Vec3,
        normal: Vec3,
    },
    Touching {
        point_a: Vec3,
        point_b: Vec3,
        normal: Vec3,
    },
    Intersecting {
        simplex: GjkSimplex,
    },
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

#[inline]
fn perpendicular_unit(e: Vec3) -> Vec3 {
    let cand = if e.x.abs() < 0.8 { Vec3::X } else { Vec3::Y };
    e.cross(cand).normalized_or_zero()
}

pub fn gjk_distance_or_intersect<A: ConvexSupport, B: ConvexSupport>(
    a: &A,
    b: &B,
    touching_tol: f64,
    max_iterations: usize,
) -> Result<GjkOutcome, PhysicsError> {
    gjk_with_hint(a, b, None, touching_tol, max_iterations)
}

pub fn gjk_with_hint<A: ConvexSupport, B: ConvexSupport>(
    a: &A,
    b: &B,
    hint: Option<Vec3>,
    touching_tol: f64,
    max_iterations: usize,
) -> Result<GjkOutcome, PhysicsError> {
    if max_iterations == 0 {
        return Err(PhysicsError::GjkNonConvergence { iterations: 0 });
    }
    if !touching_tol.is_finite() || touching_tol < 0.0 {
        return Err(PhysicsError::OutOfBand {
            field: "touching_tol".to_string(),
            detail: format!("invalid touching tolerance {touching_tol}"),
        });
    }

    let init_dir = hint
        .and_then(|h| h.try_normalized(1e-15))
        .unwrap_or(Vec3::X);

    let mut simplex = GjkSimplex::empty();
    let s0 = support_diff(a, b, init_dir);
    if !s0.p.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: "GJK initial support".to_string(),
        });
    }
    simplex.push(s0);

    let mut recent_w = [Vec3::ZERO; 4];
    let mut recent_len = 0usize;
    let mut recent_head = 0usize;
    let mut best_v_norm = f64::INFINITY;
    let mut stall_iters = 0usize;

    for _iter in 0..max_iterations {
        let (v, bary, enclosed) = closest_point_and_reduce(&mut simplex);
        if enclosed {
            return Ok(GjkOutcome::Intersecting { simplex });
        }

        let v_norm = v.norm();
        if !v_norm.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: "GJK closest point".to_string(),
            });
        }

        if v_norm <= touching_tol {
            match classify_origin_boundary(a, b, &mut simplex, init_dir, &bary, touching_tol) {
                BoundaryResult::Outcome(outcome) => return Ok(outcome),
                BoundaryResult::Continue => continue,
            }
        }

        if v_norm < best_v_norm * (1.0 - 1e-12) {
            best_v_norm = v_norm;
            stall_iters = 0;
        } else {
            stall_iters += 1;
        }

        let dir = (-v) * (1.0 / v_norm);
        let w = support_diff(a, b, dir);
        if !w.p.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: "GJK support point".to_string(),
            });
        }

        // Distance gap along search direction `dir = -v / ||v||`:
        // gap = dir . (w.p - v) = (v^2 - v . w.p) / ||v||
        let dir_gap = dir.dot(w.p - v);
        let scale_tol = 1e-12 * (v_norm + w.p.norm()).max(1e-12);
        let duplicate_in_simplex =
            (0..simplex.len).any(|i| (simplex.verts[i].p - w.p).norm_sq() <= 1e-26);
        let duplicate_recent =
            (0..recent_len).any(|i| (recent_w[i] - w.p).norm_sq() <= 1e-26);

        if duplicate_in_simplex || duplicate_recent || dir_gap <= scale_tol || stall_iters >= 4 {
            let (closest_a, closest_b) = reconstruct_points(&simplex, &bary);
            let diff = closest_b - closest_a;
            let dist = diff.norm();
            if dist <= touching_tol {
                let n = diff.try_normalized(1e-18).unwrap_or(dir);
                return Ok(GjkOutcome::Touching {
                    point_a: closest_a,
                    point_b: closest_b,
                    normal: n,
                });
            }
            let normal = diff * (1.0 / dist);
            return Ok(GjkOutcome::Separated {
                distance: dist,
                closest_a,
                closest_b,
                normal,
            });
        }

        recent_w[recent_head] = w.p;
        recent_head = (recent_head + 1) % 4;
        recent_len = (recent_len + 1).min(4);

        if simplex.len == 4 {
            return Err(PhysicsError::GjkNonConvergence {
                iterations: max_iterations,
            });
        }
        simplex.push(w);
    }

    Err(PhysicsError::GjkNonConvergence {
        iterations: max_iterations,
    })
}

#[allow(clippy::large_enum_variant)]
enum BoundaryResult {
    Outcome(GjkOutcome),
    Continue,
}

fn classify_origin_boundary<A: ConvexSupport, B: ConvexSupport>(
    a: &A,
    b: &B,
    simplex: &mut GjkSimplex,
    init_dir: Vec3,
    bary: &[f64; 4],
    touching_tol: f64,
) -> BoundaryResult {
    let (pa, pb) = reconstruct_points(simplex, bary);
    match simplex.len {
        1 => {
            let wp = support_diff(a, b, init_dir);
            if wp.p.dot(init_dir) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: init_dir,
                });
            }
            let wn = support_diff(a, b, -init_dir);
            if wn.p.dot(-init_dir) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: -init_dir,
                });
            }
            if (wp.p - simplex.verts[0].p).norm_sq() > 1e-26 {
                simplex.push(wp);
            } else {
                simplex.push(wn);
            }
            BoundaryResult::Continue
        }
        2 => {
            let edge = simplex.verts[1].p - simplex.verts[0].p;
            let Some(e) = edge.try_normalized(1e-15) else {
                simplex.len = 1;
                return BoundaryResult::Continue;
            };
            let u1 = perpendicular_unit(e);
            let u2 = e.cross(u1).normalized_or_zero();

            let w1 = support_diff(a, b, u1);
            if w1.p.dot(u1) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: u1,
                });
            }
            let w1_neg = support_diff(a, b, -u1);
            if w1_neg.p.dot(-u1) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: -u1,
                });
            }
            let w2p = support_diff(a, b, u2);
            if w2p.p.dot(u2) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: u2,
                });
            }
            let w2n = support_diff(a, b, -u2);
            if w2n.p.dot(-u2) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: -u2,
                });
            }
            let u3 = (u1 + u2).normalized_or_zero();
            if support_diff(a, b, u3).p.dot(u3) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: u3,
                });
            }
            if support_diff(a, b, -u3).p.dot(-u3) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: -u3,
                });
            }
            let u4 = (u1 - u2).normalized_or_zero();
            if support_diff(a, b, u4).p.dot(u4) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: u4,
                });
            }
            if support_diff(a, b, -u4).p.dot(-u4) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: -u4,
                });
            }

            // Pick pair from {w1, w1_neg} x {w2p, w2n} giving maximum non-zero tetrahedron volume
            let mut best_pair = None;
            let mut best_vol = 1e-15;
            let p0 = simplex.verts[0].p;
            for wa in [w1, w1_neg] {
                for wb in [w2p, w2n] {
                    let vol = edge.dot((wa.p - p0).cross(wb.p - p0)).abs();
                    if vol > best_vol {
                        best_vol = vol;
                        best_pair = Some((wa, wb));
                    }
                }
            }
            if let Some((wa, wb)) = best_pair {
                simplex.push(wa);
                simplex.push(wb);
                BoundaryResult::Outcome(GjkOutcome::Intersecting { simplex: *simplex })
            } else {
                BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: u1,
                })
            }
        }
        3 => {
            let ab = simplex.verts[1].p - simplex.verts[0].p;
            let ac = simplex.verts[2].p - simplex.verts[0].p;
            let Some(n) = ab.cross(ac).try_normalized(1e-15) else {
                simplex.len = 2;
                return BoundaryResult::Continue;
            };
            let wp = support_diff(a, b, n);
            if wp.p.dot(n) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: n,
                });
            }
            let wn = support_diff(a, b, -n);
            if wn.p.dot(-n) <= touching_tol {
                return BoundaryResult::Outcome(GjkOutcome::Touching {
                    point_a: pa,
                    point_b: pb,
                    normal: -n,
                });
            }
            simplex.push(wp);
            BoundaryResult::Outcome(GjkOutcome::Intersecting { simplex: *simplex })
        }
        _ => BoundaryResult::Outcome(GjkOutcome::Intersecting { simplex: *simplex }),
    }
}

#[inline]
fn reconstruct_points(simplex: &GjkSimplex, bary: &[f64; 4]) -> (Vec3, Vec3) {
    let mut ca = Vec3::ZERO;
    let mut cb = Vec3::ZERO;
    for i in 0..simplex.len {
        let w = bary[i];
        ca += simplex.verts[i].sup_a * w;
        cb += simplex.verts[i].sup_b * w;
    }
    (ca, cb)
}

fn closest_point_and_reduce(simplex: &mut GjkSimplex) -> (Vec3, [f64; 4], bool) {
    match simplex.len {
        1 => (simplex.verts[0].p, [1.0, 0.0, 0.0, 0.0], false),
        2 => closest_on_segment(simplex),
        3 => closest_on_triangle(simplex),
        4 => closest_on_tetrahedron(simplex),
        _ => (Vec3::ZERO, [0.0; 4], false),
    }
}

fn closest_on_segment(simplex: &mut GjkSimplex) -> (Vec3, [f64; 4], bool) {
    let a = simplex.verts[0];
    let b = simplex.verts[1];
    let ab = b.p - a.p;
    let denom = ab.norm_sq();
    if denom <= 1e-30 {
        simplex.len = 1;
        return (a.p, [1.0, 0.0, 0.0, 0.0], false);
    }
    let t = (-a.p).dot(ab) / denom;
    if t <= 0.0 {
        simplex.len = 1;
        (a.p, [1.0, 0.0, 0.0, 0.0], false)
    } else if t >= 1.0 {
        simplex.verts[0] = b;
        simplex.len = 1;
        (b.p, [1.0, 0.0, 0.0, 0.0], false)
    } else {
        (a.p + ab * t, [1.0 - t, t, 0.0, 0.0], false)
    }
}

fn closest_on_triangle(simplex: &mut GjkSimplex) -> (Vec3, [f64; 4], bool) {
    let va = simplex.verts[0];
    let vb = simplex.verts[1];
    let vc = simplex.verts[2];
    let a = va.p;
    let b = vb.p;
    let c = vc.p;

    let ab = b - a;
    let ac = c - a;
    let ap = -a;

    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        simplex.len = 1;
        return (a, [1.0, 0.0, 0.0, 0.0], false);
    }

    let bp = -b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        simplex.verts[0] = vb;
        simplex.len = 1;
        return (b, [1.0, 0.0, 0.0, 0.0], false);
    }

    let vc_val = d1 * d4 - d3 * d2;
    if vc_val <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        simplex.len = 2;
        return (a + ab * v, [1.0 - v, v, 0.0, 0.0], false);
    }

    let cp = -c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        simplex.verts[0] = vc;
        simplex.len = 1;
        return (c, [1.0, 0.0, 0.0, 0.0], false);
    }

    let vb_val = d5 * d2 - d1 * d6;
    if vb_val <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        simplex.verts[1] = vc;
        simplex.len = 2;
        return (a + ac * w, [1.0 - w, w, 0.0, 0.0], false);
    }

    let va_val = d3 * d6 - d5 * d4;
    if va_val <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        simplex.verts[0] = vb;
        simplex.verts[1] = vc;
        simplex.len = 2;
        return (b + (c - b) * w, [1.0 - w, w, 0.0, 0.0], false);
    }

    let denom = 1.0 / (va_val + vb_val + vc_val);
    let v = vb_val * denom;
    let w = vc_val * denom;
    let u = 1.0 - v - w;
    (a * u + b * v + c * w, [u, v, w, 0.0], false)
}

fn closest_on_tetrahedron(simplex: &mut GjkSimplex) -> (Vec3, [f64; 4], bool) {
    let v = simplex.verts;
    let vol6 = (v[1].p - v[0].p)
        .dot((v[2].p - v[0].p).cross(v[3].p - v[0].p))
        .abs();
    if !vol6.is_finite() || vol6 <= 1e-15 {
        // Coplanar 4-simplex: reduce to the triangle with largest area and solve as 3-simplex.
        let tris = [(0usize, 1usize, 2usize), (0, 1, 3), (0, 2, 3), (1, 2, 3)];
        let mut best_tri = (0, 1, 2);
        let mut best_area2 = -1.0f64;
        for (i, j, k) in tris {
            let a2 = (v[j].p - v[i].p).cross(v[k].p - v[i].p).norm_sq();
            if a2 > best_area2 {
                best_area2 = a2;
                best_tri = (i, j, k);
            }
        }
        *simplex = GjkSimplex {
            verts: [v[best_tri.0], v[best_tri.1], v[best_tri.2], v[0]],
            len: 3,
        };
        return closest_on_triangle(simplex);
    }

    let faces = [
        (0usize, 1usize, 2usize, 3usize),
        (0, 2, 3, 1),
        (0, 3, 1, 2),
        (1, 3, 2, 0),
    ];

    let mut best_dist_sq = f64::INFINITY;
    let mut best_simplex = *simplex;
    let mut best_point = Vec3::ZERO;
    let mut best_bary = [0.0; 4];
    let mut any_outside = false;

    for (i0, i1, i2, i_opp) in faces {
        let a = v[i0].p;
        let b = v[i1].p;
        let c = v[i2].p;
        let d = v[i_opp].p;

        let mut n = (b - a).cross(c - a);
        if n.dot(d - a) > 0.0 {
            n = -n;
        }
        // Origin is on the outside half-space of face (i0, i1, i2) if n . (-a) > 0
        if n.dot(-a) > 0.0 {
            any_outside = true;
            let mut tri = GjkSimplex {
                verts: [v[i0], v[i1], v[i2], v[i0]],
                len: 3,
            };
            let (pt, bary, _) = closest_on_triangle(&mut tri);
            let d2 = pt.norm_sq();
            if d2 < best_dist_sq {
                best_dist_sq = d2;
                best_simplex = tri;
                best_point = pt;
                best_bary = bary;
            }
        }
    }

    if !any_outside {
        (Vec3::ZERO, [0.25; 4], true)
    } else {
        *simplex = best_simplex;
        (best_point, best_bary, false)
    }
}
