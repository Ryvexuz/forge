use std::collections::BTreeMap;
use std::f64::consts::PI;

use brep_kernel::brep::{CurveGeom, Edge, EdgeId, EdgeLoop, Face, Solid, SurfaceGeom};
use brep_kernel::occt_native::{OcctEdgeCurve, OcctShape, OcctSurfaceKind};

use crate::assembly::{
    Assembly, BrepAnalyticSurface, BrepCurve3D, BrepMeshData, PartId, PartShape, RigidPart,
};
use crate::drawing::{
    DrawingSheet, ViewKind, generate_orthographic_drawing,
    generate_orthographic_drawing_with_projector,
};
use crate::dxf::export_dxf_r12;
use crate::error::AsmError;
use crate::hlr::DrawingProjector;
use crate::math::{
    Se3, Vec2, Vec3, add3, check_finite_f64, cross3, dot3, norm3, normalize3, scale3, sub3,
};
use crate::solver::{SolverOptions, solve_assembly};

/// Options controlling OCCT B-rep tessellation and curve extraction for drawing projection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcctProjectionOptions {
    /// Linear chordal deflection (mm) passed to OCCT `BRepMesh_IncrementalMesh`.
    pub lin_deflection_mm: f64,
    /// Angular deflection (radians) passed to OCCT `BRepMesh_IncrementalMesh`.
    pub ang_deflection_rad: f64,
    /// Fallback curve sampling deflection (mm) for non-analytic B-rep edges (NURBS/splines).
    pub curve_sample_deflection_mm: f64,
    /// Whether OCCT meshing may use internal parallel threads.
    pub run_parallel: bool,
}

impl Default for OcctProjectionOptions {
    fn default() -> Self {
        Self {
            lin_deflection_mm: 0.05,
            ang_deflection_rad: 0.15,
            curve_sample_deflection_mm: 0.05,
            run_parallel: false,
        }
    }
}

impl OcctProjectionOptions {
    pub fn validate(&self) -> Result<(), AsmError> {
        let lin = check_finite_f64(
            self.lin_deflection_mm,
            "OcctProjectionOptions.lin_deflection_mm",
        )?;
        let ang = check_finite_f64(
            self.ang_deflection_rad,
            "OcctProjectionOptions.ang_deflection_rad",
        )?;
        let cur = check_finite_f64(
            self.curve_sample_deflection_mm,
            "OcctProjectionOptions.curve_sample_deflection_mm",
        )?;
        if lin <= 0.0 || ang <= 0.0 || cur <= 0.0 {
            return Err(AsmError::InvalidInput {
                context: "OcctProjectionOptions".to_string(),
                detail: format!("deflections must be > 0 (lin={lin}, ang={ang}, curve={cur})"),
            });
        }
        Ok(())
    }
}

fn sample_loop_3d(
    edge_loop: &EdgeLoop,
    edge_map: &BTreeMap<EdgeId, &Edge>,
    circle_segs_per_full: usize,
) -> Result<Vec<Vec3>, AsmError> {
    let mut pts: Vec<Vec3> = Vec::new();
    for oe in &edge_loop.edges {
        let edge = edge_map
            .get(&oe.edge_id)
            .ok_or_else(|| AsmError::InvalidInput {
                context: "from_brep_solid".to_string(),
                detail: format!("missing EdgeId({}) in solid", oe.edge_id.0),
            })?;
        let (t0, t1) = if oe.forward {
            (edge.t_start, edge.t_end)
        } else {
            (edge.t_end, edge.t_start)
        };
        let steps = match &edge.curve {
            CurveGeom::Line { .. } => 1usize,
            CurveGeom::Circle { .. } => {
                let span = (t1 - t0).abs();
                ((span / (2.0 * PI) * circle_segs_per_full as f64).ceil() as usize).max(4)
            }
            CurveGeom::Nurbs(_) => 16usize,
        };
        for s in 0..steps {
            let frac = (s as f64) / (steps as f64);
            let t = t0 + frac * (t1 - t0);
            let p = edge.evaluate(t).map_err(|e| AsmError::DegenerateGeometry {
                detail: format!("failed to evaluate B-rep edge {}: {e}", edge.id.0),
            })?;
            if let Some(&last) = pts.last()
                && norm3(sub3(p, last)) < 1e-9
            {
                continue;
            }
            pts.push(p);
        }
    }
    if pts.len() >= 2
        && let (Some(&first), Some(&last)) = (pts.first(), pts.last())
        && norm3(sub3(first, last)) < 1e-9
    {
        pts.pop();
    }
    Ok(pts)
}

fn signed_area_2d(poly: &[Vec2]) -> f64 {
    let n = poly.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

fn cross2(a: Vec2, b: Vec2, c: Vec2) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn point_in_tri_2d(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    let c1 = cross2(a, b, p);
    let c2 = cross2(b, c, p);
    let c3 = cross2(c, a, p);
    c1 >= -1e-11 && c2 >= -1e-11 && c3 >= -1e-11
}

/// Bridges a CW hole polygon into a CCW outer polygon using standard rightmost-vertex visibility.
fn splice_hole_into_outer(outer: &mut Vec<Vec2>, hole: &[Vec2]) {
    if hole.len() < 3 || outer.len() < 3 {
        return;
    }
    // Rightmost vertex of hole
    let mut h_idx = 0usize;
    for (i, &p) in hole.iter().enumerate() {
        if p[0] > hole[h_idx][0]
            || ((p[0] - hole[h_idx][0]).abs() <= 1e-12 && p[1] > hole[h_idx][1])
        {
            h_idx = i;
        }
    }
    let m = hole[h_idx];

    // Find closest visible intersection on outer along +X ray from m, or nearest outer vertex.
    let mut best_outer = 0usize;
    let mut best_dist = f64::INFINITY;
    let n = outer.len();

    // First look for horizontal +X ray intersection with outer edges.
    let mut ray_best_x = f64::INFINITY;
    let mut ray_edge: Option<(usize, usize)> = None;
    for i in 0..n {
        let a = outer[i];
        let b = outer[(i + 1) % n];
        if (a[1] <= m[1] && b[1] > m[1]) || (b[1] <= m[1] && a[1] > m[1]) {
            let t = (m[1] - a[1]) / (b[1] - a[1]);
            let x_int = a[0] + t * (b[0] - a[0]);
            if x_int >= m[0] - 1e-12 && x_int < ray_best_x {
                ray_best_x = x_int;
                ray_edge = Some((i, (i + 1) % n));
            }
        }
    }

    if let Some((i0, i1)) = ray_edge {
        let cand = if outer[i0][0] >= outer[i1][0] { i0 } else { i1 };
        let q = [ray_best_x, m[1]];
        let p_cand = outer[cand];
        // Check if any reflex vertex of outer lies inside triangle (m, q, p_cand)
        let mut chosen = cand;
        let mut min_angle = f64::INFINITY;
        let area_mqp = cross2(m, q, p_cand);
        let (t0, t1, t2) = if area_mqp >= 0.0 {
            (m, q, p_cand)
        } else {
            (m, p_cand, q)
        };
        for (idx, &v) in outer.iter().enumerate() {
            if idx == cand {
                continue;
            }
            if v[0] >= m[0] - 1e-12 && point_in_tri_2d(v, t0, t1, t2) {
                let dx = v[0] - m[0];
                let dy = (v[1] - m[1]).abs();
                let ang = dy.atan2(dx.max(1e-15));
                if ang < min_angle {
                    min_angle = ang;
                    chosen = idx;
                }
            }
        }
        best_outer = chosen;
    } else {
        for (i, &v) in outer.iter().enumerate() {
            let d = (v[0] - m[0]).hypot(v[1] - m[1]);
            if d < best_dist {
                best_dist = d;
                best_outer = i;
            }
        }
    }

    let mut combined = Vec::with_capacity(outer.len() + hole.len() + 2);
    combined.extend_from_slice(&outer[..=best_outer]);
    for k in 0..hole.len() {
        combined.push(hole[(h_idx + k) % hole.len()]);
    }
    combined.push(hole[h_idx]);
    combined.push(outer[best_outer]);
    if best_outer + 1 < outer.len() {
        combined.extend_from_slice(&outer[(best_outer + 1)..]);
    }
    *outer = combined;
}

/// Simple deterministic ear-clipping triangulation of a 2D CCW polygon (no self-intersections).
fn ear_clip_2d(poly: &[Vec2]) -> Vec<[usize; 3]> {
    let n = poly.len();
    if n < 3 {
        return Vec::new();
    }
    let mut indices: Vec<usize> = (0..n).collect();
    if signed_area_2d(poly) < 0.0 {
        indices.reverse();
    }
    let mut tris = Vec::with_capacity(n.saturating_sub(2));
    let mut guard = 0usize;
    let max_guard = n * n + 16;

    while indices.len() > 3 && guard < max_guard {
        guard += 1;
        let m = indices.len();
        let mut clipped = false;
        for i in 0..m {
            let prev = indices[(i + m - 1) % m];
            let curr = indices[i];
            let next = indices[(i + 1) % m];
            let a = poly[prev];
            let b = poly[curr];
            let c = poly[next];
            if cross2(a, b, c) <= 1e-12 {
                continue;
            }
            let mut contains_other = false;
            for &other in &indices {
                if other == prev || other == curr || other == next {
                    continue;
                }
                let p = poly[other];
                if (p[0] - a[0]).hypot(p[1] - a[1]) < 1e-11
                    || (p[0] - b[0]).hypot(p[1] - b[1]) < 1e-11
                    || (p[0] - c[0]).hypot(p[1] - c[1]) < 1e-11
                {
                    continue;
                }
                if point_in_tri_2d(p, a, b, c) {
                    contains_other = true;
                    break;
                }
            }
            if !contains_other {
                tris.push([prev, curr, next]);
                indices.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            // Degenerate or collinear vertex fallback: clip largest positive-area triangle or remove collinear vertex
            let mut best = None;
            let mut best_area = -1.0_f64;
            for i in 0..m {
                let prev = indices[(i + m - 1) % m];
                let curr = indices[i];
                let next = indices[(i + 1) % m];
                let area = cross2(poly[prev], poly[curr], poly[next]);
                if area > best_area {
                    best_area = area;
                    best = Some((i, prev, curr, next));
                }
            }
            if let Some((i, prev, curr, next)) = best {
                if best_area > 1e-14 {
                    tris.push([prev, curr, next]);
                }
                indices.remove(i);
            } else {
                break;
            }
        }
    }

    if indices.len() == 3 {
        let a = poly[indices[0]];
        let b = poly[indices[1]];
        let c = poly[indices[2]];
        if cross2(a, b, c).abs() > 1e-14 {
            tris.push([indices[0], indices[1], indices[2]]);
        }
    }
    tris
}

#[derive(Default)]
struct MeshBuilder {
    vertices: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    face_ids: Vec<u32>,
    analytic_surfaces: Vec<BrepAnalyticSurface>,
}

impl MeshBuilder {
    fn push_triangle_oriented(
        &mut self,
        a: Vec3,
        b: Vec3,
        c: Vec3,
        expected_normal: Vec3,
        face_id: u32,
    ) {
        let n = cross3(sub3(b, a), sub3(c, a));
        if norm3(n) < 1e-14 {
            return;
        }
        let base = self.vertices.len() as u32;
        if dot3(n, expected_normal) >= 0.0 {
            self.vertices.push(a);
            self.vertices.push(b);
            self.vertices.push(c);
        } else {
            self.vertices.push(a);
            self.vertices.push(c);
            self.vertices.push(b);
        }
        self.triangles.push([base, base + 1, base + 2]);
        self.face_ids.push(face_id);
    }
}

fn tessellate_planar_face(
    face: &Face,
    face_id: u32,
    edge_map: &BTreeMap<EdgeId, &Edge>,
    plane: (Vec3, Vec3, Vec3),
    out: &mut MeshBuilder,
) -> Result<(), AsmError> {
    let (origin, normal, ref_dir) = plane;
    let out_normal = if face.same_sense {
        normal
    } else {
        scale3(normal, -1.0)
    };
    let u_axis = normalize3(ref_dir, "planar face u_axis")?;
    let v_axis = normalize3(cross3(out_normal, u_axis), "planar face v_axis")?;
    let project = |p: Vec3| -> Vec2 {
        let rel = sub3(p, origin);
        [dot3(rel, u_axis), dot3(rel, v_axis)]
    };
    let unproject =
        |q: Vec2| -> Vec3 { add3(origin, add3(scale3(u_axis, q[0]), scale3(v_axis, q[1]))) };

    let outer_3d = sample_loop_3d(&face.outer_loop, edge_map, 32)?;
    if outer_3d.len() < 3 {
        return Ok(());
    }
    let mut outer_2d: Vec<Vec2> = outer_3d.iter().map(|&p| project(p)).collect();
    if signed_area_2d(&outer_2d) < 0.0 {
        outer_2d.reverse();
    }

    let mut holes_2d: Vec<(f64, Vec<Vec2>)> = Vec::with_capacity(face.inner_loops.len());
    for inner in &face.inner_loops {
        let inner_3d = sample_loop_3d(inner, edge_map, 32)?;
        if inner_3d.len() < 3 {
            continue;
        }
        let mut h2: Vec<Vec2> = inner_3d.iter().map(|&p| project(p)).collect();
        if signed_area_2d(&h2) > 0.0 {
            h2.reverse();
        }
        let max_x = h2.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
        holes_2d.push((max_x, h2));
    }
    holes_2d.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, hole) in holes_2d {
        splice_hole_into_outer(&mut outer_2d, &hole);
    }

    let base_idx = out.vertices.len() as u32;
    for &q in &outer_2d {
        out.vertices.push(unproject(q));
    }
    for [i0, i1, i2] in ear_clip_2d(&outer_2d) {
        let a = out.vertices[base_idx as usize + i0];
        let b = out.vertices[base_idx as usize + i1];
        let c = out.vertices[base_idx as usize + i2];
        let n = cross3(sub3(b, a), sub3(c, a));
        if norm3(n) < 1e-14 {
            continue;
        }
        if dot3(n, out_normal) >= 0.0 {
            out.triangles.push([
                base_idx + i0 as u32,
                base_idx + i1 as u32,
                base_idx + i2 as u32,
            ]);
        } else {
            out.triangles.push([
                base_idx + i0 as u32,
                base_idx + i2 as u32,
                base_idx + i1 as u32,
            ]);
        }
        out.face_ids.push(face_id);
    }
    Ok(())
}

fn tessellate_cylinder_face(
    face: &Face,
    face_id: u32,
    edge_map: &BTreeMap<EdgeId, &Edge>,
    frame: (Vec3, Vec3, Vec3),
    radius: f64,
    out: &mut MeshBuilder,
) -> Result<(), AsmError> {
    let (origin, axis, ref_dir) = frame;
    let axis_u = normalize3(axis, "cylinder face axis")?;
    let x_u = normalize3(ref_dir, "cylinder face ref_dir")?;
    let y_u = normalize3(cross3(axis_u, x_u), "cylinder face y_axis")?;

    let mut v_min = f64::INFINITY;
    let mut v_max = f64::NEG_INFINITY;
    let mut loop_pts: Vec<Vec<Vec3>> = Vec::new();
    for lp in face.all_loops() {
        let pts = sample_loop_3d(lp, edge_map, 32)?;
        for &p in &pts {
            let v = dot3(sub3(p, origin), axis_u);
            v_min = v_min.min(v);
            v_max = v_max.max(v);
        }
        if !pts.is_empty() {
            loop_pts.push(pts);
        }
    }
    if !v_min.is_finite() || !v_max.is_finite() || v_max - v_min < 1e-9 {
        return Ok(());
    }

    // Determine whether this cylindrical face covers a full 2*PI revolution.
    let mut is_full = false;
    let mut u_min = f64::INFINITY;
    let mut u_max = f64::NEG_INFINITY;
    for oe in face.all_loops().flat_map(|l| l.edges.iter()) {
        if let Some(edge) = edge_map.get(&oe.edge_id)
            && let CurveGeom::Circle { .. } = &edge.curve
            && (edge.t_end - edge.t_start).abs() >= 2.0 * PI - 1e-3
        {
            is_full = true;
        }
    }

    if !is_full {
        // Compute unwrapped continuous angular range from loop points
        if let Some(pts) = loop_pts.first() {
            let mut prev_u: Option<f64> = None;
            for &p in pts {
                let rel = sub3(p, origin);
                let raw_u = dot3(rel, y_u).atan2(dot3(rel, x_u));
                let u = if let Some(pu) = prev_u {
                    let mut cand = raw_u;
                    while cand - pu > PI {
                        cand -= 2.0 * PI;
                    }
                    while cand - pu < -PI {
                        cand += 2.0 * PI;
                    }
                    cand
                } else {
                    raw_u
                };
                prev_u = Some(u);
                u_min = u_min.min(u);
                u_max = u_max.max(u);
            }
            if u_max - u_min >= 2.0 * PI - 1e-2 {
                is_full = true;
            }
        }
    }

    let is_internal = !face.same_sense;
    out.analytic_surfaces.push(BrepAnalyticSurface::Cylinder {
        face_id: Some(face_id),
        origin,
        axis: axis_u,
        radius,
        v_min,
        v_max,
        is_full_revolution: is_full,
        is_internal,
    });

    let (u0, u1, segs) = if is_full {
        (0.0, 2.0 * PI, 48usize)
    } else if u_min.is_finite() && u_max > u_min + 1e-6 {
        let span = u_max - u_min;
        let s = ((span / (2.0 * PI) * 48.0).ceil() as usize).max(8);
        (u_min, u_max, s)
    } else {
        (0.0, 2.0 * PI, 48usize)
    };

    let cyl_pt = |u: f64, v: f64| -> Vec3 {
        let (su, cu) = u.sin_cos();
        add3(
            add3(origin, scale3(axis_u, v)),
            scale3(add3(scale3(x_u, cu), scale3(y_u, su)), radius),
        )
    };

    for i in 0..segs {
        let ua = u0 + (i as f64 / segs as f64) * (u1 - u0);
        let ub = u0 + ((i + 1) as f64 / segs as f64) * (u1 - u0);
        let um = 0.5 * (ua + ub);
        let (sm, cm) = um.sin_cos();
        let radial = add3(scale3(x_u, cm), scale3(y_u, sm));
        let expected_n = if face.same_sense {
            radial
        } else {
            scale3(radial, -1.0)
        };
        let p00 = cyl_pt(ua, v_min);
        let p10 = cyl_pt(ub, v_min);
        let p11 = cyl_pt(ub, v_max);
        let p01 = cyl_pt(ua, v_max);
        out.push_triangle_oriented(p00, p10, p11, expected_n, face_id);
        out.push_triangle_oriented(p00, p11, p01, expected_n, face_id);
    }

    Ok(())
}

impl BrepMeshData {
    /// Convert a pure-Rust `brep_kernel::brep::Solid` into a `BrepMeshData` containing
    /// both a triangulated occlusion mesh and exact analytic 3D edges/surfaces.
    pub fn from_brep_solid(solid: &Solid) -> Result<Self, AsmError> {
        let edge_map: BTreeMap<EdgeId, &Edge> = solid.edges().iter().map(|e| (e.id, e)).collect();

        let mut analytic_edges = Vec::with_capacity(solid.edges().len());
        for edge in solid.edges() {
            match &edge.curve {
                CurveGeom::Line { .. } => {
                    let start =
                        edge.evaluate(edge.t_start)
                            .map_err(|e| AsmError::DegenerateGeometry {
                                detail: format!("failed to evaluate line edge {}: {e}", edge.id.0),
                            })?;
                    let end =
                        edge.evaluate(edge.t_end)
                            .map_err(|e| AsmError::DegenerateGeometry {
                                detail: format!("failed to evaluate line edge {}: {e}", edge.id.0),
                            })?;
                    if norm3(sub3(end, start)) > 1e-9 {
                        analytic_edges.push(BrepCurve3D::Line { start, end });
                    }
                }
                CurveGeom::Circle {
                    center,
                    axis,
                    ref_dir,
                    radius,
                } => {
                    let t0 = edge.t_start.min(edge.t_end);
                    let t1 = edge.t_start.max(edge.t_end);
                    let span = t1 - t0;
                    if span >= 2.0 * PI - 1e-4 {
                        analytic_edges.push(BrepCurve3D::Circle {
                            center: *center,
                            axis: *axis,
                            radius: *radius,
                        });
                    } else if span > 1e-7 {
                        analytic_edges.push(BrepCurve3D::Arc {
                            center: *center,
                            axis: *axis,
                            ref_dir: *ref_dir,
                            radius: *radius,
                            start_angle_rad: t0,
                            end_angle_rad: t1,
                        });
                    }
                }
                CurveGeom::Nurbs(_) => {
                    let segs = 32usize;
                    let mut pts = Vec::with_capacity(segs + 1);
                    for i in 0..=segs {
                        let t =
                            edge.t_start + (i as f64 / segs as f64) * (edge.t_end - edge.t_start);
                        pts.push(edge.evaluate(t).map_err(|e| AsmError::DegenerateGeometry {
                            detail: format!("failed to evaluate NURBS edge {}: {e}", edge.id.0),
                        })?);
                    }
                    analytic_edges.push(BrepCurve3D::Polyline { points: pts });
                }
            }
        }

        let mut builder = MeshBuilder::default();

        for (idx, face) in solid.faces().iter().enumerate() {
            let fid = idx as u32;
            match &face.surface {
                SurfaceGeom::Plane {
                    origin,
                    normal,
                    ref_dir,
                } => {
                    tessellate_planar_face(
                        face,
                        fid,
                        &edge_map,
                        (*origin, *normal, *ref_dir),
                        &mut builder,
                    )?;
                }
                SurfaceGeom::Cylinder {
                    origin,
                    axis,
                    ref_dir,
                    radius,
                } => {
                    tessellate_cylinder_face(
                        face,
                        fid,
                        &edge_map,
                        (*origin, *axis, *ref_dir),
                        *radius,
                        &mut builder,
                    )?;
                }
                SurfaceGeom::Nurbs(surf) => {
                    let ((u_min, u_max), (v_min, v_max)) = surf.domain();
                    let nu = 12usize;
                    let nv = 12usize;
                    for iu in 0..nu {
                        let u0 = u_min + (iu as f64 / nu as f64) * (u_max - u_min);
                        let u1 = u_min + ((iu + 1) as f64 / nu as f64) * (u_max - u_min);
                        let um = 0.5 * (u0 + u1);
                        for iv in 0..nv {
                            let v0 = v_min + (iv as f64 / nv as f64) * (v_max - v_min);
                            let v1 = v_min + ((iv + 1) as f64 / nv as f64) * (v_max - v_min);
                            let vm = 0.5 * (v0 + v1);
                            let p00 = surf.evaluate(u0, v0).map_err(|e| {
                                AsmError::DegenerateGeometry {
                                    detail: format!("NURBS surface eval failed: {e}"),
                                }
                            })?;
                            let p10 = surf.evaluate(u1, v0).map_err(|e| {
                                AsmError::DegenerateGeometry {
                                    detail: format!("NURBS surface eval failed: {e}"),
                                }
                            })?;
                            let p11 = surf.evaluate(u1, v1).map_err(|e| {
                                AsmError::DegenerateGeometry {
                                    detail: format!("NURBS surface eval failed: {e}"),
                                }
                            })?;
                            let p01 = surf.evaluate(u0, v1).map_err(|e| {
                                AsmError::DegenerateGeometry {
                                    detail: format!("NURBS surface eval failed: {e}"),
                                }
                            })?;
                            let deriv = surf.derivatives(um, vm).map_err(|e| {
                                AsmError::DegenerateGeometry {
                                    detail: format!("NURBS surface normal failed: {e}"),
                                }
                            })?;
                            let expected_n = if face.same_sense {
                                deriv.normal
                            } else {
                                scale3(deriv.normal, -1.0)
                            };
                            builder.push_triangle_oriented(p00, p10, p11, expected_n, fid);
                            builder.push_triangle_oriented(p00, p11, p01, expected_n, fid);
                        }
                    }
                }
            }
        }

        let data = Self {
            vertices: builder.vertices,
            triangles: builder.triangles,
            face_ids: builder.face_ids,
            analytic_edges,
            analytic_surfaces: builder.analytic_surfaces,
        };
        data.validate()?;
        Ok(data)
    }

    /// Extracts a triangulated occlusion mesh plus exact analytic 3D edges (`Line`/`Circle`/`Arc`)
    /// and curved surface descriptors (`Cylinder`/`Torus`) from an OCCT B-rep shape.
    pub fn from_occt_shape(
        shape: &OcctShape,
        options: &OcctProjectionOptions,
    ) -> Result<Self, AsmError> {
        options.validate()?;
        let tess = shape
            .tessellate(
                options.lin_deflection_mm,
                options.ang_deflection_rad,
                options.run_parallel,
                1e-7,
            )
            .map_err(|e| AsmError::DegenerateGeometry {
                detail: format!("OCCT tessellate failed: {e}"),
            })?;
        let edge_infos = shape
            .inspect_edges(options.curve_sample_deflection_mm)
            .map_err(|e| AsmError::DegenerateGeometry {
                detail: format!("OCCT inspect_edges failed: {e}"),
            })?;
        let face_infos = shape
            .inspect_faces()
            .map_err(|e| AsmError::DegenerateGeometry {
                detail: format!("OCCT inspect_faces failed: {e}"),
            })?;

        if tess.vertices.len() > u32::MAX as usize {
            return Err(AsmError::ResourceLimit {
                context: format!(
                    "OCCT tessellation vertex count {} exceeds u32::MAX",
                    tess.vertices.len()
                ),
            });
        }
        let vertices: Vec<Vec3> = tess.vertices.iter().map(|v| [v.x, v.y, v.z]).collect();
        let triangles: Vec<[u32; 3]> = tess
            .triangles
            .iter()
            .map(|&[a, b, c]| [a as u32, b as u32, c as u32])
            .collect();
        let face_ids = tess.face_ids;

        let mut analytic_edges = Vec::with_capacity(edge_infos.len());
        for info in edge_infos {
            // Skip periodic topological seam edges on cylinders/tori; true view-dependent
            // silhouettes are computed analytically from `analytic_surfaces`.
            if info.is_seam {
                continue;
            }
            match info.curve {
                OcctEdgeCurve::Line { start, end } => {
                    if norm3(sub3(end, start)) > 1e-9 {
                        analytic_edges.push(BrepCurve3D::Line { start, end });
                    }
                }
                OcctEdgeCurve::Circle {
                    center,
                    normal,
                    x_axis,
                    radius,
                    start_angle,
                    end_angle,
                    is_full,
                } => {
                    let span = (end_angle - start_angle).abs();
                    if is_full || span >= 2.0 * PI - 1e-4 {
                        analytic_edges.push(BrepCurve3D::Circle {
                            center,
                            axis: normal,
                            radius,
                        });
                    } else if span > 1e-7 {
                        let t0 = start_angle.min(end_angle);
                        let t1 = start_angle.max(end_angle);
                        analytic_edges.push(BrepCurve3D::Arc {
                            center,
                            axis: normal,
                            ref_dir: x_axis,
                            radius,
                            start_angle_rad: t0,
                            end_angle_rad: t1,
                        });
                    }
                }
                OcctEdgeCurve::Polyline { points } => {
                    if points.len() >= 2 {
                        analytic_edges.push(BrepCurve3D::Polyline { points });
                    }
                }
            }
        }

        let mut analytic_surfaces = Vec::new();
        for face in face_infos {
            match face.surface {
                OcctSurfaceKind::Cylinder {
                    origin,
                    axis,
                    radius,
                    is_internal,
                } => {
                    let v_min = face.v_bounds[0].min(face.v_bounds[1]);
                    let v_max = face.v_bounds[0].max(face.v_bounds[1]);
                    if v_max > v_min + 1e-9 && radius > 0.0 {
                        analytic_surfaces.push(BrepAnalyticSurface::Cylinder {
                            face_id: Some(face.face_id),
                            origin,
                            axis,
                            radius,
                            v_min,
                            v_max,
                            is_full_revolution: face.is_full_cylinder_revolution(),
                            is_internal,
                        });
                    }
                }
                OcctSurfaceKind::Torus {
                    center,
                    axis,
                    major_radius,
                    minor_radius,
                    is_internal,
                } => {
                    let v_min = face.v_bounds[0].min(face.v_bounds[1]);
                    let v_max = face.v_bounds[0].max(face.v_bounds[1]);
                    if v_max > v_min + 1e-9 && major_radius > 0.0 && minor_radius > 0.0 {
                        analytic_surfaces.push(BrepAnalyticSurface::Torus {
                            face_id: Some(face.face_id),
                            center,
                            axis,
                            major_radius,
                            minor_radius,
                            v_min,
                            v_max,
                            is_full_revolution: face.u_span() >= 2.0 * PI - 1e-3,
                            is_internal,
                        });
                    }
                }
                _ => {}
            }
        }

        let data = Self {
            vertices,
            triangles,
            face_ids,
            analytic_edges,
            analytic_surfaces,
        };
        data.validate()?;
        Ok(data)
    }
}

impl PartShape {
    /// Build a `PartShape::BrepMesh` from a pure-Rust `brep_kernel::brep::Solid`.
    pub fn from_brep_solid(solid: &Solid) -> Result<Self, AsmError> {
        Ok(Self::BrepMesh(BrepMeshData::from_brep_solid(solid)?))
    }

    /// Build a `PartShape::BrepMesh` from an OCCT B-rep `OcctShape`.
    pub fn from_occt_shape(
        shape: &OcctShape,
        options: &OcctProjectionOptions,
    ) -> Result<Self, AsmError> {
        Ok(Self::BrepMesh(BrepMeshData::from_occt_shape(
            shape, options,
        )?))
    }
}

fn solve_single_occt_part(
    shape: &OcctShape,
    title: &str,
    options: &OcctProjectionOptions,
) -> Result<crate::solver::SolvedAssembly, AsmError> {
    let part_shape = PartShape::from_occt_shape(shape, options)?;
    let mut asm = Assembly::new();
    let part_name = if title.trim().is_empty() {
        "OcctPart"
    } else {
        title.trim()
    };
    asm.add_part(RigidPart {
        id: PartId(1),
        name: part_name.to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: part_shape,
    })?;
    solve_assembly(&asm, &SolverOptions::default())
}

/// Projects a single OCCT B-rep shape into an orthographic [`DrawingSheet`] using the default
/// [`crate::RustHybridHlrProjector`].
pub fn generate_occt_drawing(
    shape: &OcctShape,
    views: &[ViewKind],
    title: &str,
    options: &OcctProjectionOptions,
) -> Result<DrawingSheet, AsmError> {
    let solved = solve_single_occt_part(shape, title, options)?;
    generate_orthographic_drawing(&solved, views, title)
}

/// Projects a single OCCT B-rep shape into an orthographic [`DrawingSheet`] using a custom
/// [`DrawingProjector`] backend.
pub fn generate_occt_drawing_with_projector(
    shape: &OcctShape,
    views: &[ViewKind],
    title: &str,
    options: &OcctProjectionOptions,
    projector: &dyn DrawingProjector,
) -> Result<DrawingSheet, AsmError> {
    let solved = solve_single_occt_part(shape, title, options)?;
    generate_orthographic_drawing_with_projector(&solved, views, title, projector)
}

/// Projects a single OCCT B-rep shape into an orthographic [`DrawingSheet`] and exports ASCII
/// DXF R12 (`AC1009`) with exact projected `ARC`/`CIRCLE` entities and `HIDDEN` lines.
pub fn generate_occt_drawing_dxf(
    shape: &OcctShape,
    views: &[ViewKind],
    title: &str,
    options: &OcctProjectionOptions,
) -> Result<(DrawingSheet, String), AsmError> {
    let sheet = generate_occt_drawing(shape, views, title, options)?;
    let dxf = export_dxf_r12(&sheet)?;
    Ok((sheet, dxf))
}
