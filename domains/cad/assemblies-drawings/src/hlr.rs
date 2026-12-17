//! Hybrid analytic + triangle-mesh hidden-line removal (HLR) and orthographic projection.
//!
//! Defines the pluggable [`DrawingProjector`] trait so the default Rust hybrid projector
//! ([`RustHybridHlrProjector`]) can be cleanly swapped for or complemented by an OCCT
//! `HLRBRep_Algo` backend in the future without altering [`crate::DrawingSheet`],
//! view layout, auto-dimensioning, or DXF R12 export.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::{FRAC_1_SQRT_2, PI};

use crate::assembly::{
    BrepAnalyticSurface, BrepCurve3D, BrepMeshData, PartId, PartShape, RigidPart,
};
use crate::drawing::{
    EdgeVisibility, ProjectedArc2D, ProjectedCircle2D, ProjectedEdge2D, ViewKind,
};
use crate::error::AsmError;
use crate::math::{
    Se3, Vec2, Vec3, add3, canonical_tangent_basis, cross3, dot3, norm3, normalize3, scale3, sub3,
};
use crate::solver::SolvedAssembly;

/// Projected 2D geometry for a single orthographic view before layout and dimensioning.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ViewProjectionResult {
    pub edges: Vec<ProjectedEdge2D>,
    pub circles: Vec<ProjectedCircle2D>,
    pub arcs: Vec<ProjectedArc2D>,
}

/// Pluggable orthographic projection and hidden-line removal (HLR) backend.
///
/// The default implementation is [`RustHybridHlrProjector`], which projects exact analytic
/// B-rep curves (`Line`, `Circle`, `Arc`) and curved-surface silhouettes (`Cylinder`, `Torus`)
/// while classifying visibility against a BVH-accelerated triangle mesh. Future OCCT
/// `HLRBRep_Algo` integration can implement this same trait directly.
pub trait DrawingProjector {
    fn project_view(
        &self,
        solved: &SolvedAssembly,
        kind: ViewKind,
    ) -> Result<ViewProjectionResult, AsmError>;
}

/// Configuration for [`RustHybridHlrProjector`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlrConfig {
    /// Dihedral angle threshold (degrees) for extracting crease edges when a `BrepMesh`
    /// has no explicit `analytic_edges`.
    pub crease_angle_deg: f64,
    /// Number of initial sample intervals along a line edge for visibility splitting.
    pub line_samples: usize,
    /// Number of initial sample intervals around a full circle for visibility splitting.
    pub circle_samples: usize,
    /// Number of bisection refinement steps at visibility transitions (`< 1e-6 mm`).
    pub bisection_steps: usize,
    /// Minimum ray parameter `t` (mm) to avoid self-intersection on surface edges.
    pub ray_bias_mm: f64,
    /// Segment count when tessellating oblique circles (e.g. in `ViewKind::Iso`).
    pub oblique_circle_segments: usize,
}

impl Default for HlrConfig {
    fn default() -> Self {
        Self {
            crease_angle_deg: 25.0,
            line_samples: 32,
            circle_samples: 64,
            bisection_steps: 24,
            ray_bias_mm: 1e-3,
            oblique_circle_segments: 64,
        }
    }
}

/// Default Rust HLR backend combining analytic curve/silhouette projection with BVH ray-casting.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RustHybridHlrProjector {
    pub config: HlrConfig,
}

impl RustHybridHlrProjector {
    pub fn new(config: HlrConfig) -> Self {
        Self { config }
    }
}

pub(crate) fn view_basis(kind: ViewKind) -> (Vec3, Vec3, Vec3) {
    match kind {
        ViewKind::Front => ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        ViewKind::Top => ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]),
        ViewKind::Right => ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [-1.0, 0.0, 0.0]),
        ViewKind::Iso => {
            let inv_sqrt6 = 1.0 / 6.0_f64.sqrt();
            let inv_sqrt3 = 1.0 / 3.0_f64.sqrt();
            (
                [FRAC_1_SQRT_2, -FRAC_1_SQRT_2, 0.0],
                [inv_sqrt6, inv_sqrt6, 2.0 * inv_sqrt6],
                [inv_sqrt3, inv_sqrt3, -inv_sqrt3],
            )
        }
    }
}

pub(crate) fn project_point(kind: ViewKind, p: Vec3) -> Vec2 {
    let (u, v, _) = view_basis(kind);
    [dot3(u, p), dot3(v, p)]
}

#[derive(Debug, Clone, Copy)]
struct TriAccel {
    v0: Vec3,
    v1: Vec3,
    v2: Vec3,
    unit_normal: Vec3,
    bmin: Vec3,
    bmax: Vec3,
    centroid: Vec3,
    face_id: Option<u32>,
}

#[derive(Debug, Clone)]
enum BvhNode {
    Leaf {
        bmin: Vec3,
        bmax: Vec3,
        start: usize,
        count: usize,
    },
    Internal {
        bmin: Vec3,
        bmax: Vec3,
        left: usize,
        right: usize,
    },
}

#[derive(Debug, Clone)]
struct TriBvh {
    tris: Vec<TriAccel>,
    nodes: Vec<BvhNode>,
}

impl TriBvh {
    fn build(mesh: &BrepMeshData) -> Self {
        let has_fids = mesh.face_ids.len() == mesh.triangles.len();
        let mut tris = Vec::with_capacity(mesh.triangles.len());
        for (ti, &[ia, ib, ic]) in mesh.triangles.iter().enumerate() {
            let v0 = mesh.vertices[ia as usize];
            let v1 = mesh.vertices[ib as usize];
            let v2 = mesh.vertices[ic as usize];
            let raw_n = cross3(sub3(v1, v0), sub3(v2, v0));
            let len = norm3(raw_n);
            if len < 1e-14 {
                continue;
            }
            let unit_normal = scale3(raw_n, 1.0 / len);
            let bmin = [
                v0[0].min(v1[0]).min(v2[0]),
                v0[1].min(v1[1]).min(v2[1]),
                v0[2].min(v1[2]).min(v2[2]),
            ];
            let bmax = [
                v0[0].max(v1[0]).max(v2[0]),
                v0[1].max(v1[1]).max(v2[1]),
                v0[2].max(v1[2]).max(v2[2]),
            ];
            let centroid = [
                (v0[0] + v1[0] + v2[0]) / 3.0,
                (v0[1] + v1[1] + v2[1]) / 3.0,
                (v0[2] + v1[2] + v2[2]) / 3.0,
            ];
            tris.push(TriAccel {
                v0,
                v1,
                v2,
                unit_normal,
                bmin,
                bmax,
                centroid,
                face_id: if has_fids {
                    Some(mesh.face_ids[ti])
                } else {
                    None
                },
            });
        }
        let mut nodes = Vec::new();
        if !tris.is_empty() {
            let n = tris.len();
            Self::build_node(&mut tris, &mut nodes, 0, n);
        }
        Self { tris, nodes }
    }

    fn bounds_range(tris: &[TriAccel], start: usize, count: usize) -> (Vec3, Vec3) {
        let mut bmin = [f64::INFINITY; 3];
        let mut bmax = [f64::NEG_INFINITY; 3];
        for t in &tris[start..start + count] {
            for k in 0..3 {
                bmin[k] = bmin[k].min(t.bmin[k]);
                bmax[k] = bmax[k].max(t.bmax[k]);
            }
        }
        (bmin, bmax)
    }

    fn build_node(
        tris: &mut [TriAccel],
        nodes: &mut Vec<BvhNode>,
        start: usize,
        count: usize,
    ) -> usize {
        let (bmin, bmax) = Self::bounds_range(tris, start, count);
        let node_idx = nodes.len();
        if count <= 8 {
            nodes.push(BvhNode::Leaf {
                bmin,
                bmax,
                start,
                count,
            });
            return node_idx;
        }
        let ext = [bmax[0] - bmin[0], bmax[1] - bmin[1], bmax[2] - bmin[2]];
        let axis = if ext[0] >= ext[1] && ext[0] >= ext[2] {
            0
        } else if ext[1] >= ext[2] {
            1
        } else {
            2
        };
        let slice = &mut tris[start..start + count];
        slice.sort_by(|a, b| a.centroid[axis].total_cmp(&b.centroid[axis]));
        let mid = count / 2;
        nodes.push(BvhNode::Leaf {
            bmin,
            bmax,
            start,
            count,
        });
        let left = Self::build_node(tris, nodes, start, mid);
        let right = Self::build_node(tris, nodes, start + mid, count - mid);
        nodes[node_idx] = BvhNode::Internal {
            bmin,
            bmax,
            left,
            right,
        };
        node_idx
    }

    fn ray_hits_aabb(ro: Vec3, rd: Vec3, bmin: Vec3, bmax: Vec3, t_min_start: f64) -> bool {
        let mut t_lo = t_min_start;
        let mut t_hi = f64::INFINITY;
        let pad = 1e-6;
        for i in 0..3 {
            let lo = bmin[i] - pad;
            let hi = bmax[i] + pad;
            if rd[i].abs() < 1e-12 {
                if ro[i] < lo || ro[i] > hi {
                    return false;
                }
            } else {
                let inv = 1.0 / rd[i];
                let mut t1 = (lo - ro[i]) * inv;
                let mut t2 = (hi - ro[i]) * inv;
                if t1 > t2 {
                    std::mem::swap(&mut t1, &mut t2);
                }
                t_lo = t_lo.max(t1);
                t_hi = t_hi.min(t2);
                if t_hi < t_lo {
                    return false;
                }
            }
        }
        t_hi >= t_min_start
    }

    fn ray_occludes(&self, ro: Vec3, rd: Vec3, t_min: f64, ignore_face_id: Option<u32>) -> bool {
        if self.nodes.is_empty() {
            return false;
        }
        let mut stack = [0usize; 64];
        let mut sp = 1usize;
        while sp > 0 {
            sp -= 1;
            let idx = stack[sp];
            match self.nodes[idx] {
                BvhNode::Leaf {
                    bmin,
                    bmax,
                    start,
                    count,
                } => {
                    if !Self::ray_hits_aabb(ro, rd, bmin, bmax, t_min) {
                        continue;
                    }
                    for tri in &self.tris[start..start + count] {
                        if ignore_face_id.is_some() && tri.face_id == ignore_face_id {
                            continue;
                        }
                        // Ignore grazing triangles nearly parallel to the view ray
                        if dot3(tri.unit_normal, rd).abs() < 1e-5 {
                            continue;
                        }
                        let e1 = sub3(tri.v1, tri.v0);
                        let e2 = sub3(tri.v2, tri.v0);
                        let pvec = cross3(rd, e2);
                        let det = dot3(e1, pvec);
                        if det.abs() < 1e-12 {
                            continue;
                        }
                        let inv_det = 1.0 / det;
                        let tvec = sub3(ro, tri.v0);
                        let u = dot3(tvec, pvec) * inv_det;
                        if !(-1e-9..=1.0 + 1e-9).contains(&u) {
                            continue;
                        }
                        let qvec = cross3(tvec, e1);
                        let v = dot3(rd, qvec) * inv_det;
                        if v < -1e-9 || u + v > 1.0 + 1e-9 {
                            continue;
                        }
                        let t = dot3(e2, qvec) * inv_det;
                        if t > t_min {
                            return true;
                        }
                    }
                }
                BvhNode::Internal {
                    bmin,
                    bmax,
                    left,
                    right,
                } => {
                    if !Self::ray_hits_aabb(ro, rd, bmin, bmax, t_min) {
                        continue;
                    }
                    if sp + 2 <= stack.len() {
                        stack[sp] = right;
                        stack[sp + 1] = left;
                        sp += 2;
                    }
                }
            }
        }
        false
    }
}

struct WorldPartAccel {
    part: RigidPart,
    pose: Se3,
    inv_pose: Se3,
    bvh: Option<TriBvh>,
}

#[derive(Debug, Clone, Copy)]
struct LegacyEdge3D {
    a: Vec3,
    b: Vec3,
    part_id: PartId,
}

#[derive(Debug, Clone, Copy)]
struct LegacyCircle3D {
    center: Vec3,
    radius: f64,
    part_id: PartId,
}

fn ray_hits_shrunken_box(ro: Vec3, rd: Vec3, min: Vec3, max: Vec3, t_min_start: f64) -> bool {
    let eps = 1e-3_f64;
    let mut bmin = [0.0; 3];
    let mut bmax = [0.0; 3];
    for i in 0..3 {
        let e = eps.min((max[i] - min[i]) * 0.1);
        bmin[i] = min[i] + e;
        bmax[i] = max[i] - e;
    }

    let mut t_lo = t_min_start;
    let mut t_hi = f64::INFINITY;
    for i in 0..3 {
        if rd[i].abs() < 1e-12 {
            if ro[i] < bmin[i] || ro[i] > bmax[i] {
                return false;
            }
        } else {
            let inv = 1.0 / rd[i];
            let mut t1 = (bmin[i] - ro[i]) * inv;
            let mut t2 = (bmax[i] - ro[i]) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            t_lo = t_lo.max(t1);
            t_hi = t_hi.min(t2);
            if t_hi <= t_lo {
                return false;
            }
        }
    }
    t_hi - t_lo > 1e-6
}

fn ray_hits_shrunken_cylinder(
    ro: Vec3,
    rd: Vec3,
    origin: Vec3,
    axis: Vec3,
    radius: f64,
    length: f64,
    t_min_start: f64,
) -> Result<bool, AsmError> {
    let axis_u = normalize3(axis, "cylinder axis")?;
    let eps_r = 1e-3_f64.min(radius * 0.1);
    let eps_z = 1e-3_f64.min(length * 0.05);
    let r_inner = radius - eps_r;

    let p0 = sub3(ro, origin);
    let p_par = dot3(p0, axis_u);
    let d_par = dot3(rd, axis_u);

    let p_perp = sub3(p0, scale3(axis_u, p_par));
    let d_perp = sub3(rd, scale3(axis_u, d_par));

    let (mut t_lo, mut t_hi) = (t_min_start, f64::INFINITY);

    if d_par.abs() < 1e-12 {
        if p_par < eps_z || p_par > (length - eps_z) {
            return Ok(false);
        }
    } else {
        let mut tz1 = (eps_z - p_par) / d_par;
        let mut tz2 = (length - eps_z - p_par) / d_par;
        if tz1 > tz2 {
            std::mem::swap(&mut tz1, &mut tz2);
        }
        t_lo = t_lo.max(tz1);
        t_hi = t_hi.min(tz2);
        if t_hi <= t_lo {
            return Ok(false);
        }
    }

    let a = dot3(d_perp, d_perp);
    let c = dot3(p_perp, p_perp) - r_inner * r_inner;
    if a < 1e-12 {
        if c > 0.0 {
            return Ok(false);
        }
    } else {
        let b = 2.0 * dot3(p_perp, d_perp);
        let disc = b * b - 4.0 * a * c;
        if disc <= 0.0 {
            return Ok(false);
        }
        let sq = disc.sqrt();
        let tr1 = (-b - sq) / (2.0 * a);
        let tr2 = (-b + sq) / (2.0 * a);
        t_lo = t_lo.max(tr1);
        t_hi = t_hi.min(tr2);
        if t_hi <= t_lo {
            return Ok(false);
        }
    }

    Ok(t_hi - t_lo > 1e-6)
}

fn is_point_occluded(
    world_point: Vec3,
    view_ray: Vec3,
    world_parts: &[WorldPartAccel],
    ray_bias_mm: f64,
    ignore_face: Option<(PartId, u32)>,
) -> Result<bool, AsmError> {
    let dir_to_viewer = scale3(view_ray, -1.0);
    for wp in world_parts {
        let ro_local = wp.inv_pose.transform_point(world_point);
        let rd_local = wp.inv_pose.transform_dir(dir_to_viewer);
        let ignore_fid = ignore_face.and_then(|(pid, fid)| (pid == wp.part.id).then_some(fid));
        let hit = match &wp.part.shape {
            PartShape::Box { min, max } => {
                ray_hits_shrunken_box(ro_local, rd_local, *min, *max, ray_bias_mm)
            }
            PartShape::Cylinder {
                origin,
                axis,
                radius,
                length,
            } => ray_hits_shrunken_cylinder(
                ro_local,
                rd_local,
                *origin,
                *axis,
                *radius,
                *length,
                ray_bias_mm,
            )?,
            PartShape::BrepMesh(_) => wp
                .bvh
                .as_ref()
                .is_some_and(|bvh| bvh.ray_occludes(ro_local, rd_local, ray_bias_mm, ignore_fid)),
        };
        if hit {
            return Ok(true);
        }
    }
    Ok(false)
}

fn classify_legacy_edges(
    kind: ViewKind,
    edges_3d: &[LegacyEdge3D],
    world_parts: &[WorldPartAccel],
    ray_bias_mm: f64,
) -> Result<Vec<ProjectedEdge2D>, AsmError> {
    let (_, _, view_ray) = view_basis(kind);
    let mut out = Vec::new();
    let sub_n = 16usize;

    for e in edges_3d {
        let p_a2 = project_point(kind, e.a);
        let p_b2 = project_point(kind, e.b);
        let dx = p_b2[0] - p_a2[0];
        let dy = p_b2[1] - p_a2[1];
        if (dx * dx + dy * dy).sqrt() < 1e-6 {
            continue;
        }

        let mut run_vis: Option<EdgeVisibility> = None;
        let mut run_start = p_a2;
        let mut run_end = p_a2;

        for s in 0..sub_n {
            let t0 = (s as f64) / (sub_n as f64);
            let t1 = ((s + 1) as f64) / (sub_n as f64);
            let tm = 0.5 * (t0 + t1);
            let p0 = add3(e.a, scale3(sub3(e.b, e.a), t0));
            let p1 = add3(e.a, scale3(sub3(e.b, e.a), t1));
            let pm = add3(e.a, scale3(sub3(e.b, e.a), tm));

            let vis = if is_point_occluded(pm, view_ray, world_parts, ray_bias_mm, None)? {
                EdgeVisibility::Hidden
            } else {
                EdgeVisibility::Visible
            };
            let q0 = project_point(kind, p0);
            let q1 = project_point(kind, p1);

            match run_vis {
                Some(cur_v) if cur_v == vis => {
                    run_end = q1;
                }
                Some(cur_v) => {
                    out.push(ProjectedEdge2D {
                        start: run_start,
                        end: run_end,
                        visibility: cur_v,
                        part_id: e.part_id,
                    });
                    run_vis = Some(vis);
                    run_start = q0;
                    run_end = q1;
                }
                None => {
                    run_vis = Some(vis);
                    run_start = q0;
                    run_end = q1;
                }
            }
        }
        if let Some(cur_v) = run_vis {
            out.push(ProjectedEdge2D {
                start: run_start,
                end: run_end,
                visibility: cur_v,
                part_id: e.part_id,
            });
        }
    }

    Ok(out)
}

fn classify_legacy_circles(
    kind: ViewKind,
    circles_3d: &[LegacyCircle3D],
    world_parts: &[WorldPartAccel],
    ray_bias_mm: f64,
) -> Result<Vec<ProjectedCircle2D>, AsmError> {
    let (_, _, view_ray) = view_basis(kind);
    let mut out = Vec::with_capacity(circles_3d.len());
    for c in circles_3d {
        let vis = if is_point_occluded(c.center, view_ray, world_parts, ray_bias_mm, None)? {
            EdgeVisibility::Hidden
        } else {
            EdgeVisibility::Visible
        };
        out.push(ProjectedCircle2D {
            center: project_point(kind, c.center),
            radius: c.radius,
            visibility: vis,
            part_id: c.part_id,
        });
    }
    Ok(out)
}

fn normalize_angle_deg(deg: f64) -> f64 {
    let mut a = deg % 360.0;
    if a < 0.0 {
        a += 360.0;
    }
    if (360.0 - a).abs() < 1e-11 || a.abs() < 1e-11 {
        0.0
    } else {
        a
    }
}

#[allow(clippy::too_many_arguments)]
fn bisect_transition<F>(
    t_a: f64,
    vis_a: EdgeVisibility,
    t_b: f64,
    eval_3d: &F,
    view_ray: Vec3,
    world_parts: &[WorldPartAccel],
    config: &HlrConfig,
    ignore_face: Option<(PartId, u32)>,
) -> Result<f64, AsmError>
where
    F: Fn(f64) -> Vec3,
{
    let mut lo = t_a;
    let mut hi = t_b;
    for _ in 0..config.bisection_steps {
        let mid = 0.5 * (lo + hi);
        let p_lo = eval_3d(lo);
        let p_hi = eval_3d(hi);
        if norm3(sub3(p_hi, p_lo)) < 1e-6 {
            return Ok(mid);
        }
        let pm = eval_3d(mid);
        let vm = if is_point_occluded(pm, view_ray, world_parts, config.ray_bias_mm, ignore_face)? {
            EdgeVisibility::Hidden
        } else {
            EdgeVisibility::Visible
        };
        if vm == vis_a {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Ok(0.5 * (lo + hi))
}

/// Splits a parametric 3D curve `eval_3d(t)` on `[t_start, t_end]` into visibility runs
/// with bisection-refined transition parameters (`< 1e-6 mm`).
#[allow(clippy::too_many_arguments)]
fn split_parametric_visibility<F>(
    t_start: f64,
    t_end: f64,
    samples: usize,
    eval_3d: &F,
    view_ray: Vec3,
    world_parts: &[WorldPartAccel],
    config: &HlrConfig,
    ignore_face: Option<(PartId, u32)>,
) -> Result<Vec<(f64, f64, EdgeVisibility)>, AsmError>
where
    F: Fn(f64) -> Vec3,
{
    let n = samples.max(2);
    let mut mid_vis = Vec::with_capacity(n);
    let mut mid_t = Vec::with_capacity(n);
    for i in 0..n {
        let tm = t_start + ((i as f64 + 0.5) / n as f64) * (t_end - t_start);
        let pm = eval_3d(tm);
        let vis = if is_point_occluded(pm, view_ray, world_parts, config.ray_bias_mm, ignore_face)?
        {
            EdgeVisibility::Hidden
        } else {
            EdgeVisibility::Visible
        };
        mid_t.push(tm);
        mid_vis.push(vis);
    }

    let mut runs = Vec::new();
    let mut cur_start = t_start;
    let mut cur_vis = mid_vis[0];
    for i in 1..n {
        if mid_vis[i] != cur_vis {
            let split_t = bisect_transition(
                mid_t[i - 1],
                cur_vis,
                mid_t[i],
                eval_3d,
                view_ray,
                world_parts,
                config,
                ignore_face,
            )?;
            if split_t > cur_start + 1e-12 {
                runs.push((cur_start, split_t, cur_vis));
            }
            cur_start = split_t;
            cur_vis = mid_vis[i];
        }
    }
    if t_end > cur_start + 1e-12 {
        runs.push((cur_start, t_end, cur_vis));
    }
    Ok(runs)
}

#[allow(clippy::too_many_arguments)]
fn project_line_segment_refined(
    kind: ViewKind,
    a: Vec3,
    b: Vec3,
    part_id: PartId,
    world_parts: &[WorldPartAccel],
    config: &HlrConfig,
    ignore_face: Option<(PartId, u32)>,
    out_edges: &mut Vec<ProjectedEdge2D>,
) -> Result<(), AsmError> {
    let p_a2 = project_point(kind, a);
    let p_b2 = project_point(kind, b);
    if (p_b2[0] - p_a2[0]).hypot(p_b2[1] - p_a2[1]) < 1e-6 {
        return Ok(());
    }
    let (_, _, view_ray) = view_basis(kind);
    let delta = sub3(b, a);
    let eval = |t: f64| add3(a, scale3(delta, t));
    let runs = split_parametric_visibility(
        0.0,
        1.0,
        config.line_samples,
        &eval,
        view_ray,
        world_parts,
        config,
        ignore_face,
    )?;
    for (t0, t1, vis) in runs {
        let q0 = project_point(kind, eval(t0));
        let q1 = project_point(kind, eval(t1));
        if (q1[0] - q0[0]).hypot(q1[1] - q0[1]) > 1e-6 {
            out_edges.push(ProjectedEdge2D {
                start: q0,
                end: q1,
                visibility: vis,
                part_id,
            });
        }
    }
    Ok(())
}

/// Projects a 3D circular arc `center + r*(cos(t)*ref_u + sin(t)*(axis_u × ref_u))`
/// over `[t_start, t_end]` into exact 2D `ARC`s (head-on), exact `LINE`s (edge-on),
/// or refined polyline segments (oblique).
#[allow(clippy::too_many_arguments)]
fn project_arc_3d(
    kind: ViewKind,
    center: Vec3,
    axis_u: Vec3,
    ref_u: Vec3,
    radius: f64,
    t_start: f64,
    t_end: f64,
    part_id: PartId,
    world_parts: &[WorldPartAccel],
    config: &HlrConfig,
    ignore_face: Option<(PartId, u32)>,
    out_edges: &mut Vec<ProjectedEdge2D>,
    out_arcs: &mut Vec<ProjectedArc2D>,
) -> Result<(), AsmError> {
    let (_, _, view_ray) = view_basis(kind);
    let view_normal = scale3(view_ray, -1.0);
    let y_u = normalize3(cross3(axis_u, ref_u), "arc y_u")?;
    let eval = |t: f64| -> Vec3 {
        let (st, ct) = t.sin_cos();
        add3(
            center,
            scale3(add3(scale3(ref_u, ct), scale3(y_u, st)), radius),
        )
    };
    let span = t_end - t_start;
    if span <= 1e-8 {
        return Ok(());
    }

    let alignment = dot3(axis_u, view_ray).abs();
    if alignment > 1.0 - 1e-5 {
        // Head-on: exact 2D projected ARC(s)
        let samples = ((span / (2.0 * PI) * config.circle_samples as f64).ceil() as usize).max(8);
        let runs = split_parametric_visibility(
            t_start,
            t_end,
            samples,
            &eval,
            view_ray,
            world_parts,
            config,
            ignore_face,
        )?;
        let c2 = project_point(kind, center);
        let ccw_in_view = dot3(axis_u, view_normal) > 0.0;
        for (a_t, b_t, vis) in runs {
            if b_t - a_t <= 1e-7 {
                continue;
            }
            let p0 = project_point(kind, eval(a_t));
            let p1 = project_point(kind, eval(b_t));
            let ang0 = normalize_angle_deg((p0[1] - c2[1]).atan2(p0[0] - c2[0]).to_degrees());
            let ang1 = normalize_angle_deg((p1[1] - c2[1]).atan2(p1[0] - c2[0]).to_degrees());
            let (start_angle_deg, end_angle_deg) = if ccw_in_view {
                (ang0, ang1)
            } else {
                (ang1, ang0)
            };
            out_arcs.push(ProjectedArc2D {
                center: c2,
                radius,
                start_angle_deg,
                end_angle_deg,
                visibility: vis,
                part_id,
            });
        }
    } else if alignment < 1e-5 {
        // Edge-on: arc projects onto a straight line along `side_dir = normalize(view_ray × axis_u)`.
        // Split at extrema along `side_dir` so each monotonic sub-arc maps 1:1 to a straight segment
        // while occlusion is tested on the true 3D arc points!
        let side_dir = normalize3(cross3(view_ray, axis_u), "arc edge-on side_dir")?;
        let a_coeff = dot3(ref_u, side_dir);
        let b_coeff = dot3(y_u, side_dir);
        // Extremum where d/dt (a*cos t + b*sin t) = -a*sin t + b*cos t = 0 => tan t = b/a
        let mut splits = vec![t_start, t_end];
        if a_coeff * a_coeff + b_coeff * b_coeff > 1e-18 {
            let theta0 = b_coeff.atan2(a_coeff);
            for k in -4..=4 {
                let cand = theta0 + (k as f64) * PI;
                if cand > t_start + 1e-7 && cand < t_end - 1e-7 {
                    splits.push(cand);
                }
            }
        }
        splits.sort_by(f64::total_cmp);
        for w in splits.windows(2) {
            let sub_start = w[0];
            let sub_end = w[1];
            if sub_end - sub_start < 1e-7 {
                continue;
            }
            let samples =
                (((sub_end - sub_start) / PI * config.line_samples as f64).ceil() as usize).max(8);
            let runs = split_parametric_visibility(
                sub_start,
                sub_end,
                samples,
                &eval,
                view_ray,
                world_parts,
                config,
                ignore_face,
            )?;
            for (r0, r1, vis) in runs {
                let q0 = project_point(kind, eval(r0));
                let q1 = project_point(kind, eval(r1));
                if (q1[0] - q0[0]).hypot(q1[1] - q0[1]) > 1e-6 {
                    out_edges.push(ProjectedEdge2D {
                        start: q0,
                        end: q1,
                        visibility: vis,
                        part_id,
                    });
                }
            }
        }
    } else {
        // Oblique (e.g. Iso): adaptive polyline along exact 3D arc
        let segs =
            ((span / (2.0 * PI) * config.oblique_circle_segments as f64).ceil() as usize).max(6);
        let mut prev = eval(t_start);
        for s in 1..=segs {
            let t = t_start + (s as f64 / segs as f64) * span;
            let curr = eval(t);
            project_line_segment_refined(
                kind,
                prev,
                curr,
                part_id,
                world_parts,
                config,
                ignore_face,
                out_edges,
            )?;
            prev = curr;
        }
    }
    Ok(())
}

/// Projects a full 3D circle into exact 2D `CIRCLE` (or visibility-split `ARC`s) when head-on,
/// exact front-semicircle `LINE`(s) when edge-on, or polyline when oblique.
#[allow(clippy::too_many_arguments)]
fn project_circle_3d(
    kind: ViewKind,
    center: Vec3,
    axis_u: Vec3,
    radius: f64,
    part_id: PartId,
    world_parts: &[WorldPartAccel],
    config: &HlrConfig,
    out_edges: &mut Vec<ProjectedEdge2D>,
    out_circles: &mut Vec<ProjectedCircle2D>,
    out_arcs: &mut Vec<ProjectedArc2D>,
) -> Result<(), AsmError> {
    let (_, _, view_ray) = view_basis(kind);
    let view_normal = scale3(view_ray, -1.0);
    let alignment = dot3(axis_u, view_ray).abs();

    if alignment > 1.0 - 1e-5 {
        let (ref_u, y_u) = canonical_tangent_basis(axis_u)?;
        let eval = |t: f64| -> Vec3 {
            let (st, ct) = t.sin_cos();
            add3(
                center,
                scale3(add3(scale3(ref_u, ct), scale3(y_u, st)), radius),
            )
        };
        let runs = split_parametric_visibility(
            0.0,
            2.0 * PI,
            config.circle_samples,
            &eval,
            view_ray,
            world_parts,
            config,
            None,
        )?;
        let c2 = project_point(kind, center);
        if runs.len() == 1 {
            out_circles.push(ProjectedCircle2D {
                center: c2,
                radius,
                visibility: runs[0].2,
                part_id,
            });
        } else {
            // Merge wrap-around runs at t=0 and t=2*PI if they share the same visibility
            let mut merged = runs;
            if merged.len() >= 2 && merged.first().unwrap().2 == merged.last().unwrap().2 {
                let last = merged.pop().unwrap();
                merged[0].0 = last.0 - 2.0 * PI;
            }
            if merged.len() == 1 {
                out_circles.push(ProjectedCircle2D {
                    center: c2,
                    radius,
                    visibility: merged[0].2,
                    part_id,
                });
            } else {
                let ccw_in_view = dot3(axis_u, view_normal) > 0.0;
                for (a_t, b_t, vis) in merged {
                    if b_t - a_t <= 1e-7 {
                        continue;
                    }
                    let p0 = project_point(kind, eval(a_t));
                    let p1 = project_point(kind, eval(b_t));
                    let ang0 =
                        normalize_angle_deg((p0[1] - c2[1]).atan2(p0[0] - c2[0]).to_degrees());
                    let ang1 =
                        normalize_angle_deg((p1[1] - c2[1]).atan2(p1[0] - c2[0]).to_degrees());
                    let (start_angle_deg, end_angle_deg) = if ccw_in_view {
                        (ang0, ang1)
                    } else {
                        (ang1, ang0)
                    };
                    out_arcs.push(ProjectedArc2D {
                        center: c2,
                        radius,
                        start_angle_deg,
                        end_angle_deg,
                        visibility: vis,
                        part_id,
                    });
                }
            }
        }
    } else if alignment < 1e-5 {
        // Edge-on full circle: project along the front semicircle (closest to viewer) so
        // occlusion tests points on the true 3D circle rather than an interior chord!
        let side_dir = normalize3(cross3(view_ray, axis_u), "circle edge-on side_dir")?;
        let depth_dir = normalize3(
            sub3(view_ray, scale3(axis_u, dot3(view_ray, axis_u))),
            "circle edge-on depth_dir",
        )?;
        let eval_front = |theta: f64| -> Vec3 {
            let (st, ct) = theta.sin_cos();
            add3(
                center,
                scale3(sub3(scale3(side_dir, st), scale3(depth_dir, ct)), radius),
            )
        };
        let runs = split_parametric_visibility(
            -0.5 * PI,
            0.5 * PI,
            config.line_samples,
            &eval_front,
            view_ray,
            world_parts,
            config,
            None,
        )?;
        for (r0, r1, vis) in runs {
            let q0 = project_point(kind, eval_front(r0));
            let q1 = project_point(kind, eval_front(r1));
            if (q1[0] - q0[0]).hypot(q1[1] - q0[1]) > 1e-6 {
                out_edges.push(ProjectedEdge2D {
                    start: q0,
                    end: q1,
                    visibility: vis,
                    part_id,
                });
            }
        }
    } else {
        // Oblique circle (e.g. Iso)
        let (u, v) = canonical_tangent_basis(axis_u)?;
        let segs = config.oblique_circle_segments.max(16);
        let mut prev = add3(center, scale3(u, radius));
        for s in 1..=segs {
            let theta = (s as f64) * 2.0 * PI / (segs as f64);
            let (st, ct) = theta.sin_cos();
            let pt = add3(center, scale3(add3(scale3(u, ct), scale3(v, st)), radius));
            project_line_segment_refined(
                kind,
                prev,
                pt,
                part_id,
                world_parts,
                config,
                None,
                out_edges,
            )?;
            prev = pt;
        }
    }
    Ok(())
}

/// Checks whether a partial cylindrical face actually spans the candidate radial direction `cand_dir`
/// (in local coordinates) by inspecting vertices on triangles belonging to `face_id`.
fn partial_cylinder_covers_direction(
    mesh: &BrepMeshData,
    face_id: Option<u32>,
    origin: Vec3,
    axis_u: Vec3,
    cand_dir_local: Vec3,
) -> Option<(f64, f64)> {
    let fid = face_id?;
    if mesh.face_ids.len() != mesh.triangles.len() {
        return None;
    }
    let mut v_lo = f64::INFINITY;
    let mut v_hi = f64::NEG_INFINITY;
    let mut hit = false;
    for (ti, &[ia, ib, ic]) in mesh.triangles.iter().enumerate() {
        if mesh.face_ids[ti] != fid {
            continue;
        }
        for idx in [ia, ib, ic] {
            let p = mesh.vertices[idx as usize];
            let rel = sub3(p, origin);
            let v = dot3(rel, axis_u);
            let rad = sub3(rel, scale3(axis_u, v));
            let rlen = norm3(rad);
            if rlen > 1e-9 && dot3(scale3(rad, 1.0 / rlen), cand_dir_local) > 0.96 {
                hit = true;
                v_lo = v_lo.min(v);
                v_hi = v_hi.max(v);
            }
        }
    }
    if hit && v_hi > v_lo + 1e-6 {
        Some((v_lo, v_hi))
    } else {
        None
    }
}

/// Extracts crease and/or silhouette edges from a triangle mesh in world coordinates.
///
/// If `include_creases` is true (mesh-only mode without `analytic_edges`), emits boundary,
/// dihedral-crease, and face-id boundary edges plus silhouette edges.
/// Otherwise emits silhouette edges ONLY for faces NOT in `handled_analytic_faces`.
fn extract_mesh_edges_world(
    mesh: &BrepMeshData,
    pose: &Se3,
    view_ray: Vec3,
    include_creases: bool,
    handled_analytic_faces: &BTreeSet<u32>,
    crease_cos: f64,
) -> Vec<(Vec3, Vec3)> {
    let n_tris = mesh.triangles.len();
    let has_fids = mesh.face_ids.len() == n_tris;

    // Quantize vertices to weld duplicate vertices across face boundaries for adjacency detection
    let mut vert_canon: BTreeMap<[i64; 3], u32> = BTreeMap::new();
    let mut canon_pos: Vec<Vec3> = Vec::new();
    let mut v_map: Vec<u32> = Vec::with_capacity(mesh.vertices.len());
    for &p in &mesh.vertices {
        let key = [
            (p[0] * 1e5).round() as i64,
            (p[1] * 1e5).round() as i64,
            (p[2] * 1e5).round() as i64,
        ];
        let id = *vert_canon.entry(key).or_insert_with(|| {
            let next = canon_pos.len() as u32;
            canon_pos.push(p);
            next
        });
        v_map.push(id);
    }

    let mut tri_normals: Vec<Vec3> = Vec::with_capacity(n_tris);
    for &[ia, ib, ic] in &mesh.triangles {
        let a = pose.transform_point(mesh.vertices[ia as usize]);
        let b = pose.transform_point(mesh.vertices[ib as usize]);
        let c = pose.transform_point(mesh.vertices[ic as usize]);
        let raw = cross3(sub3(b, a), sub3(c, a));
        let len = norm3(raw);
        tri_normals.push(if len > 1e-14 {
            scale3(raw, 1.0 / len)
        } else {
            [0.0, 0.0, 0.0]
        });
    }

    let mut edge_tris: BTreeMap<(u32, u32), Vec<usize>> = BTreeMap::new();
    for (ti, &[ia, ib, ic]) in mesh.triangles.iter().enumerate() {
        if norm3(tri_normals[ti]) < 0.5 {
            continue;
        }
        let ca = v_map[ia as usize];
        let cb = v_map[ib as usize];
        let cc = v_map[ic as usize];
        for (u, v) in [(ca, cb), (cb, cc), (cc, ca)] {
            if u == v {
                continue;
            }
            let key = if u < v { (u, v) } else { (v, u) };
            edge_tris.entry(key).or_default().push(ti);
        }
    }

    let mut out = Vec::new();
    for ((u, v), adj) in edge_tris {
        let mut emit = false;
        if adj.len() == 1 {
            if include_creases {
                emit = true;
            }
        } else {
            let t0 = adj[0];
            let t1 = adj[1];
            let n0 = tri_normals[t0];
            let n1 = tri_normals[t1];
            let d0 = dot3(n0, view_ray);
            let d1 = dot3(n1, view_ray);
            let is_silhouette = (d0 <= 1e-6 && d1 > 1e-6) || (d1 <= 1e-6 && d0 > 1e-6);

            if include_creases {
                let is_crease = dot3(n0, n1) < crease_cos;
                let diff_face = has_fids && mesh.face_ids[t0] != mesh.face_ids[t1];
                if is_crease || diff_face || is_silhouette {
                    emit = true;
                }
            } else if is_silhouette {
                let both_handled = has_fids
                    && handled_analytic_faces.contains(&mesh.face_ids[t0])
                    && handled_analytic_faces.contains(&mesh.face_ids[t1]);
                let diff_face = has_fids && mesh.face_ids[t0] != mesh.face_ids[t1];
                let is_smooth = dot3(n0, n1) > 0.5;
                // Skip silhouette edges on faces already represented by exact analytic surfaces,
                // face-boundary edges, and sharp creases already represented in analytic_edges.
                if is_smooth && !both_handled && !diff_face {
                    emit = true;
                }
            }
        }
        if emit {
            let a = pose.transform_point(canon_pos[u as usize]);
            let b = pose.transform_point(canon_pos[v as usize]);
            out.push((a, b));
        }
    }
    out
}

fn dist2(a: Vec2, b: Vec2) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn deduplicate_brep_primitives(
    edges: &mut Vec<ProjectedEdge2D>,
    circles: &mut Vec<ProjectedCircle2D>,
    arcs: &mut Vec<ProjectedArc2D>,
) {
    let tol = 1e-4_f64;

    // 1. Deduplicate circles (Visible wins over Hidden)
    let mut uniq_circles: Vec<ProjectedCircle2D> = Vec::with_capacity(circles.len());
    for c in circles.drain(..) {
        if let Some(existing) = uniq_circles.iter_mut().find(|e| {
            e.part_id == c.part_id
                && dist2(e.center, c.center) < tol
                && (e.radius - c.radius).abs() < tol
        }) {
            if c.visibility == EdgeVisibility::Visible {
                existing.visibility = EdgeVisibility::Visible;
            }
        } else {
            uniq_circles.push(c);
        }
    }
    *circles = uniq_circles;

    // 2. Deduplicate arcs and drop hidden arcs covered by an identical visible circle
    let mut uniq_arcs: Vec<ProjectedArc2D> = Vec::with_capacity(arcs.len());
    for a in arcs.drain(..) {
        if a.visibility == EdgeVisibility::Hidden
            && circles.iter().any(|c| {
                c.part_id == a.part_id
                    && c.visibility == EdgeVisibility::Visible
                    && dist2(c.center, a.center) < tol
                    && (c.radius - a.radius).abs() < tol
            })
        {
            continue;
        }
        if let Some(existing) = uniq_arcs.iter_mut().find(|e| {
            e.part_id == a.part_id
                && dist2(e.center, a.center) < tol
                && (e.radius - a.radius).abs() < tol
                && (e.start_angle_deg - a.start_angle_deg).abs() < 1e-3
                && (e.end_angle_deg - a.end_angle_deg).abs() < 1e-3
        }) {
            if a.visibility == EdgeVisibility::Visible {
                existing.visibility = EdgeVisibility::Visible;
            }
        } else {
            uniq_arcs.push(a);
        }
    }
    // 2b. Merge contiguous concentric arcs of identical visibility; promote full 360° spans to CIRCLE
    let mut consumed = vec![false; uniq_arcs.len()];
    let mut merged_arcs: Vec<ProjectedArc2D> = Vec::with_capacity(uniq_arcs.len());
    for i in 0..uniq_arcs.len() {
        if consumed[i] {
            continue;
        }
        consumed[i] = true;
        let seed = uniq_arcs[i].clone();
        let mut group = vec![seed.clone()];
        for j in (i + 1)..uniq_arcs.len() {
            if !consumed[j]
                && uniq_arcs[j].part_id == seed.part_id
                && uniq_arcs[j].visibility == seed.visibility
                && dist2(uniq_arcs[j].center, seed.center) < tol
                && (uniq_arcs[j].radius - seed.radius).abs() < tol
            {
                consumed[j] = true;
                group.push(uniq_arcs[j].clone());
            }
        }
        if group.len() == 1 {
            merged_arcs.push(seed);
            continue;
        }
        let mut intervals: Vec<(f64, f64)> = Vec::new();
        for a in &group {
            let s = normalize_angle_deg(a.start_angle_deg);
            let e = normalize_angle_deg(a.end_angle_deg);
            if (e - s).abs() < 1e-6 {
                intervals.push((0.0, 360.0));
            } else if e > s {
                intervals.push((s, e));
            } else {
                intervals.push((s, 360.0));
                if e > 1e-6 {
                    intervals.push((0.0, e));
                }
            }
        }
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut coalesced: Vec<(f64, f64)> = Vec::new();
        for (s, e) in intervals {
            if let Some(last) = coalesced.last_mut()
                && s <= last.1 + 1e-2
            {
                last.1 = last.1.max(e);
            } else {
                coalesced.push((s, e));
            }
        }
        if coalesced.len() == 1 && coalesced[0].0 <= 1e-2 && coalesced[0].1 >= 360.0 - 1e-2 {
            // Full 360° circle reconstructed from split arcs (e.g., two 180° revolve semicircles)
            if let Some(existing) = circles.iter_mut().find(|c| {
                c.part_id == seed.part_id
                    && dist2(c.center, seed.center) < tol
                    && (c.radius - seed.radius).abs() < tol
            }) {
                if seed.visibility == EdgeVisibility::Visible {
                    existing.visibility = EdgeVisibility::Visible;
                }
            } else {
                circles.push(ProjectedCircle2D {
                    center: seed.center,
                    radius: seed.radius,
                    visibility: seed.visibility,
                    part_id: seed.part_id,
                });
            }
        } else {
            // Merge wrap-around interval if first starts at 0 and last ends at 360
            if coalesced.len() >= 2
                && coalesced[0].0 <= 1e-2
                && coalesced.last().unwrap().1 >= 360.0 - 1e-2
            {
                let last = coalesced.pop().unwrap();
                let first_end = coalesced[0].1;
                coalesced[0] = (last.0, first_end);
            }
            for (s, e) in coalesced {
                merged_arcs.push(ProjectedArc2D {
                    center: seed.center,
                    radius: seed.radius,
                    start_angle_deg: normalize_angle_deg(s),
                    end_angle_deg: normalize_angle_deg(e),
                    visibility: seed.visibility,
                    part_id: seed.part_id,
                });
            }
        }
    }
    *arcs = merged_arcs;

    // 3. Deduplicate identical edge segments (unordered endpoints; Visible wins over Hidden)
    let mut uniq_edges: Vec<ProjectedEdge2D> = Vec::with_capacity(edges.len());
    for e in edges.drain(..) {
        if let Some(existing) = uniq_edges.iter_mut().find(|ex| {
            ex.part_id == e.part_id
                && ((dist2(ex.start, e.start) < tol && dist2(ex.end, e.end) < tol)
                    || (dist2(ex.start, e.end) < tol && dist2(ex.end, e.start) < tol))
        }) {
            if e.visibility == EdgeVisibility::Visible {
                existing.visibility = EdgeVisibility::Visible;
            }
        } else {
            uniq_edges.push(e);
        }
    }

    // 4. Drop hidden edges strictly covered by a collinear visible edge of the same part
    let visible_edges: Vec<ProjectedEdge2D> = uniq_edges
        .iter()
        .filter(|e| e.visibility == EdgeVisibility::Visible)
        .cloned()
        .collect();
    uniq_edges.retain(|e| {
        if e.visibility == EdgeVisibility::Visible {
            return true;
        }
        !visible_edges.iter().any(|ve| {
            if ve.part_id != e.part_id {
                return false;
            }
            let vx = ve.end[0] - ve.start[0];
            let vy = ve.end[1] - ve.start[1];
            let len = vx.hypot(vy);
            if len < 1e-9 {
                return false;
            }
            let ux = vx / len;
            let uy = vy / len;
            let project_onto = |p: Vec2| -> (f64, f64) {
                let dx = p[0] - ve.start[0];
                let dy = p[1] - ve.start[1];
                let along = dx * ux + dy * uy;
                let perp = (-dx * uy + dy * ux).abs();
                (along, perp)
            };
            let (s0, p0) = project_onto(e.start);
            let (s1, p1) = project_onto(e.end);
            p0 < tol && p1 < tol && s0 >= -tol && s0 <= len + tol && s1 >= -tol && s1 <= len + tol
        })
    });

    *edges = uniq_edges;
}

#[allow(clippy::too_many_arguments)]
fn project_brep_part(
    kind: ViewKind,
    wp: &WorldPartAccel,
    mesh: &BrepMeshData,
    world_parts: &[WorldPartAccel],
    config: &HlrConfig,
    out_edges: &mut Vec<ProjectedEdge2D>,
    out_circles: &mut Vec<ProjectedCircle2D>,
    out_arcs: &mut Vec<ProjectedArc2D>,
) -> Result<(), AsmError> {
    let (_, _, view_ray) = view_basis(kind);
    let pid = wp.part.id;
    let mut part_edges = Vec::new();
    let mut part_circles = Vec::new();
    let mut part_arcs = Vec::new();

    // 1. Project exact analytic 3D edges if present
    for curve in &mesh.analytic_edges {
        match curve {
            BrepCurve3D::Line { start, end } => {
                let a = wp.pose.transform_point(*start);
                let b = wp.pose.transform_point(*end);
                project_line_segment_refined(
                    kind,
                    a,
                    b,
                    pid,
                    world_parts,
                    config,
                    None,
                    &mut part_edges,
                )?;
            }
            BrepCurve3D::Circle {
                center,
                axis,
                radius,
            } => {
                let w_center = wp.pose.transform_point(*center);
                let w_axis = normalize3(wp.pose.transform_dir(*axis), "brep circle axis")?;
                project_circle_3d(
                    kind,
                    w_center,
                    w_axis,
                    *radius,
                    pid,
                    world_parts,
                    config,
                    &mut part_edges,
                    &mut part_circles,
                    &mut part_arcs,
                )?;
            }
            BrepCurve3D::Arc {
                center,
                axis,
                ref_dir,
                radius,
                start_angle_rad,
                end_angle_rad,
            } => {
                let w_center = wp.pose.transform_point(*center);
                let w_axis = normalize3(wp.pose.transform_dir(*axis), "brep arc axis")?;
                let w_ref = normalize3(wp.pose.transform_dir(*ref_dir), "brep arc ref_dir")?;
                project_arc_3d(
                    kind,
                    w_center,
                    w_axis,
                    w_ref,
                    *radius,
                    *start_angle_rad,
                    *end_angle_rad,
                    pid,
                    world_parts,
                    config,
                    None,
                    &mut part_edges,
                    &mut part_arcs,
                )?;
            }
            BrepCurve3D::Polyline { points } => {
                for w in points.windows(2) {
                    let a = wp.pose.transform_point(w[0]);
                    let b = wp.pose.transform_point(w[1]);
                    project_line_segment_refined(
                        kind,
                        a,
                        b,
                        pid,
                        world_parts,
                        config,
                        None,
                        &mut part_edges,
                    )?;
                }
            }
        }
    }

    // 2. Project exact analytic curved-surface silhouettes (cylinders & tori)
    let mut handled_analytic_faces: BTreeSet<u32> = BTreeSet::new();
    for surf in &mesh.analytic_surfaces {
        if let Some(fid) = surf.face_id() {
            handled_analytic_faces.insert(fid);
        }
        match surf {
            BrepAnalyticSurface::Cylinder {
                face_id,
                origin,
                axis,
                radius,
                v_min,
                v_max,
                is_full_revolution,
                ..
            } => {
                let axis_l = normalize3(*axis, "analytic cylinder axis")?;
                let w_axis = normalize3(wp.pose.transform_dir(axis_l), "world cylinder axis")?;
                let alignment = dot3(w_axis, view_ray).abs();
                if alignment < 1.0 - 1e-4 {
                    let side_w =
                        normalize3(cross3(view_ray, w_axis), "analytic cylinder side_dir")?;
                    let side_l =
                        normalize3(wp.inv_pose.transform_dir(side_w), "local cylinder side_dir")?;
                    for sign in [-1.0_f64, 1.0_f64] {
                        let dir_l = scale3(side_l, sign);
                        let (lo, hi) = if *is_full_revolution {
                            (*v_min, *v_max)
                        } else if let Some(span) = partial_cylinder_covers_direction(
                            mesh, *face_id, *origin, axis_l, dir_l,
                        ) {
                            span
                        } else {
                            continue;
                        };
                        let off = scale3(dir_l, *radius);
                        let p0 = wp
                            .pose
                            .transform_point(add3(add3(*origin, scale3(axis_l, lo)), off));
                        let p1 = wp
                            .pose
                            .transform_point(add3(add3(*origin, scale3(axis_l, hi)), off));
                        project_line_segment_refined(
                            kind,
                            p0,
                            p1,
                            pid,
                            world_parts,
                            config,
                            face_id.map(|fid| (pid, fid)),
                            &mut part_edges,
                        )?;
                    }
                }
            }
            BrepAnalyticSurface::Torus {
                face_id,
                center,
                axis,
                major_radius,
                minor_radius,
                v_min,
                v_max,
                is_full_revolution,
                ..
            } => {
                let axis_l = normalize3(*axis, "analytic torus axis")?;
                let w_axis = normalize3(wp.pose.transform_dir(axis_l), "world torus axis")?;
                let alignment = dot3(w_axis, view_ray).abs();
                // Perpendicular view of a full-revolution torus (e.g. boss-to-flange fillet):
                // the two silhouette curves are exact circular arcs of radius `minor_radius`!
                if *is_full_revolution && alignment < 1e-4 {
                    let w_center = wp.pose.transform_point(*center);
                    let side_w = normalize3(cross3(view_ray, w_axis), "torus silhouette side")?;
                    for sign in [-1.0_f64, 1.0_f64] {
                        let radial_w = scale3(side_w, sign);
                        let arc_center = add3(w_center, scale3(radial_w, *major_radius));
                        let arc_axis =
                            normalize3(cross3(radial_w, w_axis), "torus silhouette arc_axis")?;
                        // Verify: arc_axis × radial_w = (radial_w × w_axis) × radial_w = w_axis
                        project_arc_3d(
                            kind,
                            arc_center,
                            arc_axis,
                            radial_w,
                            *minor_radius,
                            *v_min,
                            *v_max,
                            pid,
                            world_parts,
                            config,
                            face_id.map(|fid| (pid, fid)),
                            &mut part_edges,
                            &mut part_arcs,
                        )?;
                    }
                }
            }
        }
    }

    // 3. Mesh crease & silhouette fallback (always when analytic_edges is empty; silhouette-only
    // for non-analytic faces otherwise).
    let include_creases = mesh.analytic_edges.is_empty();
    let crease_cos = config.crease_angle_deg.to_radians().cos();
    let mesh_edges = extract_mesh_edges_world(
        mesh,
        &wp.pose,
        view_ray,
        include_creases,
        &handled_analytic_faces,
        crease_cos,
    );
    for (a, b) in mesh_edges {
        project_line_segment_refined(kind, a, b, pid, world_parts, config, None, &mut part_edges)?;
    }

    deduplicate_brep_primitives(&mut part_edges, &mut part_circles, &mut part_arcs);
    out_edges.extend(part_edges);
    out_circles.extend(part_circles);
    out_arcs.extend(part_arcs);
    Ok(())
}

impl DrawingProjector for RustHybridHlrProjector {
    fn project_view(
        &self,
        solved: &SolvedAssembly,
        kind: ViewKind,
    ) -> Result<ViewProjectionResult, AsmError> {
        let mut world_parts = Vec::with_capacity(solved.parts.len());
        for part in &solved.parts {
            part.shape.validate()?;
            let pose = solved
                .poses
                .get(&part.id)
                .ok_or_else(|| AsmError::InvalidInput {
                    context: "RustHybridHlrProjector::project_view".to_string(),
                    detail: format!("missing solved pose for PartId({})", part.id.0),
                })?;
            pose.validate()?;
            let bvh = match &part.shape {
                PartShape::BrepMesh(mesh) => Some(TriBvh::build(mesh)),
                _ => None,
            };
            world_parts.push(WorldPartAccel {
                part: part.clone(),
                pose: *pose,
                inv_pose: pose.inverse(),
                bvh,
            });
        }

        let (_, _, view_ray) = view_basis(kind);
        let mut legacy_edges_3d = Vec::new();
        let mut legacy_circles_3d = Vec::new();
        let mut result = ViewProjectionResult::default();

        for wp in &world_parts {
            let pid = wp.part.id;
            match &wp.part.shape {
                PartShape::Box { min, max } => {
                    let corners_local = [
                        [min[0], min[1], min[2]],
                        [max[0], min[1], min[2]],
                        [max[0], max[1], min[2]],
                        [min[0], max[1], min[2]],
                        [min[0], min[1], max[2]],
                        [max[0], min[1], max[2]],
                        [max[0], max[1], max[2]],
                        [min[0], max[1], max[2]],
                    ];
                    let mut corners = [[0.0; 3]; 8];
                    for (i, &c) in corners_local.iter().enumerate() {
                        corners[i] = wp.pose.transform_point(c);
                    }
                    let edge_pairs = [
                        (0, 1),
                        (1, 2),
                        (2, 3),
                        (3, 0),
                        (4, 5),
                        (5, 6),
                        (6, 7),
                        (7, 4),
                        (0, 4),
                        (1, 5),
                        (2, 6),
                        (3, 7),
                    ];
                    for &(i0, i1) in &edge_pairs {
                        legacy_edges_3d.push(LegacyEdge3D {
                            a: corners[i0],
                            b: corners[i1],
                            part_id: pid,
                        });
                    }
                }
                PartShape::Cylinder {
                    origin,
                    axis,
                    radius,
                    length,
                } => {
                    let axis_local = normalize3(*axis, "cylinder axis")?;
                    let c0_local = *origin;
                    let c1_local = add3(*origin, scale3(axis_local, *length));
                    let c0 = wp.pose.transform_point(c0_local);
                    let c1 = wp.pose.transform_point(c1_local);
                    let w_axis =
                        normalize3(wp.pose.transform_dir(axis_local), "world cylinder axis")?;
                    let alignment = dot3(w_axis, view_ray).abs();

                    if alignment > 0.999 {
                        legacy_circles_3d.push(LegacyCircle3D {
                            center: c0,
                            radius: *radius,
                            part_id: pid,
                        });
                        legacy_circles_3d.push(LegacyCircle3D {
                            center: c1,
                            radius: *radius,
                            part_id: pid,
                        });
                    } else if alignment < 1e-3 {
                        let side_dir =
                            normalize3(cross3(view_ray, w_axis), "cylinder silhouette side_dir")?;
                        let off = scale3(side_dir, *radius);
                        let a0 = sub3(c0, off);
                        let a1 = add3(c0, off);
                        let b0 = sub3(c1, off);
                        let b1 = add3(c1, off);
                        legacy_edges_3d.push(LegacyEdge3D {
                            a: a0,
                            b: b0,
                            part_id: pid,
                        });
                        legacy_edges_3d.push(LegacyEdge3D {
                            a: a1,
                            b: b1,
                            part_id: pid,
                        });
                        legacy_edges_3d.push(LegacyEdge3D {
                            a: a0,
                            b: a1,
                            part_id: pid,
                        });
                        legacy_edges_3d.push(LegacyEdge3D {
                            a: b0,
                            b: b1,
                            part_id: pid,
                        });
                    } else {
                        let (u, v) = canonical_tangent_basis(w_axis)?;
                        let segs = 24usize;
                        for &center in &[c0, c1] {
                            let mut prev = add3(center, scale3(u, *radius));
                            for s in 1..=segs {
                                let theta = (s as f64) * 2.0 * PI / (segs as f64);
                                let pt = add3(
                                    center,
                                    add3(
                                        scale3(u, *radius * theta.cos()),
                                        scale3(v, *radius * theta.sin()),
                                    ),
                                );
                                legacy_edges_3d.push(LegacyEdge3D {
                                    a: prev,
                                    b: pt,
                                    part_id: pid,
                                });
                                prev = pt;
                            }
                        }
                        let side_dir =
                            normalize3(cross3(view_ray, w_axis), "oblique silhouette side_dir")?;
                        let off = scale3(side_dir, *radius);
                        legacy_edges_3d.push(LegacyEdge3D {
                            a: sub3(c0, off),
                            b: sub3(c1, off),
                            part_id: pid,
                        });
                        legacy_edges_3d.push(LegacyEdge3D {
                            a: add3(c0, off),
                            b: add3(c1, off),
                            part_id: pid,
                        });
                    }
                }
                PartShape::BrepMesh(mesh) => {
                    project_brep_part(
                        kind,
                        wp,
                        mesh,
                        &world_parts,
                        &self.config,
                        &mut result.edges,
                        &mut result.circles,
                        &mut result.arcs,
                    )?;
                }
            }
        }

        if !legacy_edges_3d.is_empty() {
            let mut leg_edges = classify_legacy_edges(
                kind,
                &legacy_edges_3d,
                &world_parts,
                self.config.ray_bias_mm,
            )?;
            leg_edges.extend(result.edges);
            result.edges = leg_edges;
        }
        if !legacy_circles_3d.is_empty() {
            let mut leg_circles = classify_legacy_circles(
                kind,
                &legacy_circles_3d,
                &world_parts,
                self.config.ray_bias_mm,
            )?;
            leg_circles.extend(result.circles);
            result.circles = leg_circles;
        }

        Ok(result)
    }
}
