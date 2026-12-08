use std::f64::consts::{FRAC_1_SQRT_2, PI};

use crate::assembly::{PartId, PartShape, RigidPart};
use crate::error::AsmError;
use crate::math::{
    Se3, Vec2, Vec3, add3, canonical_tangent_basis, check_finite_f64, cross3, dot3, normalize3,
    scale3, sub3,
};
use crate::solver::SolvedAssembly;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ViewKind {
    Front,
    Top,
    Right,
    Iso,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeVisibility {
    Visible,
    Hidden,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedEdge2D {
    pub start: Vec2,
    pub end: Vec2,
    pub visibility: EdgeVisibility,
    pub part_id: PartId,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedCircle2D {
    pub center: Vec2,
    pub radius: f64,
    pub visibility: EdgeVisibility,
    pub part_id: PartId,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedArc2D {
    pub center: Vec2,
    pub radius: f64,
    pub start_angle_deg: f64,
    pub end_angle_deg: f64,
    pub visibility: EdgeVisibility,
    pub part_id: PartId,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Dimension2D {
    Linear {
        p1: Vec2,
        p2: Vec2,
        dim_line_pos: Vec2,
        value_mm: f64,
        label: String,
    },
    Diameter {
        center: Vec2,
        radius_mm: f64,
        leader_pos: Vec2,
        value_mm: f64,
        label: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawingText2D {
    pub position: Vec2,
    pub height_mm: f64,
    pub content: String,
    pub layer: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrthographicView {
    pub kind: ViewKind,
    pub offset_mm: Vec2,
    pub bounds_min: Vec2,
    pub bounds_max: Vec2,
    pub edges: Vec<ProjectedEdge2D>,
    pub circles: Vec<ProjectedCircle2D>,
    pub arcs: Vec<ProjectedArc2D>,
    pub dimensions: Vec<Dimension2D>,
    pub labels: Vec<DrawingText2D>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrawingSheet {
    pub title: String,
    pub views: Vec<OrthographicView>,
    pub sheet_min: Vec2,
    pub sheet_max: Vec2,
}

#[derive(Debug, Clone)]
struct WorldPart {
    part: RigidPart,
    pose: Se3,
    inv_pose: Se3,
}

#[derive(Debug, Clone, Copy)]
struct Edge3D {
    a: Vec3,
    b: Vec3,
    part_id: PartId,
}

#[derive(Debug, Clone, Copy)]
struct Circle3D {
    center: Vec3,
    radius: f64,
    part_id: PartId,
}

fn view_basis(kind: ViewKind) -> (Vec3, Vec3, Vec3) {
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

fn project_point(kind: ViewKind, p: Vec3) -> Vec2 {
    let (u, v, _) = view_basis(kind);
    [dot3(u, p), dot3(v, p)]
}

fn ray_hits_shrunken_box(
    ro: Vec3,
    rd: Vec3,
    min: Vec3,
    max: Vec3,
    t_min_start: f64,
) -> bool {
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

    // Axial slab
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

    // Radial quadratic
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
    world_parts: &[WorldPart],
) -> Result<bool, AsmError> {
    let dir_to_viewer = scale3(view_ray, -1.0);
    for wp in world_parts {
        let ro_local = wp.inv_pose.transform_point(world_point);
        let rd_local = wp.inv_pose.transform_dir(dir_to_viewer);
        let hit = match wp.part.shape {
            PartShape::Box { min, max } => ray_hits_shrunken_box(ro_local, rd_local, min, max, 1e-3),
            PartShape::Cylinder {
                origin,
                axis,
                radius,
                length,
            } => ray_hits_shrunken_cylinder(
                ro_local, rd_local, origin, axis, radius, length, 1e-3,
            )?,
        };
        if hit {
            return Ok(true);
        }
    }
    Ok(false)
}

fn extract_world_primitives(
    kind: ViewKind,
    world_parts: &[WorldPart],
) -> Result<(Vec<Edge3D>, Vec<Circle3D>), AsmError> {
    let (_, _, view_ray) = view_basis(kind);
    let mut edges = Vec::new();
    let mut circles = Vec::new();

    for wp in world_parts {
        let pid = wp.part.id;
        match wp.part.shape {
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
                    edges.push(Edge3D {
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
                let axis_local = normalize3(axis, "cylinder axis")?;
                let c0_local = origin;
                let c1_local = add3(origin, scale3(axis_local, length));
                let c0 = wp.pose.transform_point(c0_local);
                let c1 = wp.pose.transform_point(c1_local);
                let w_axis = normalize3(wp.pose.transform_dir(axis_local), "world cylinder axis")?;
                let alignment = dot3(w_axis, view_ray).abs();

                if alignment > 0.999 {
                    circles.push(Circle3D {
                        center: c0,
                        radius,
                        part_id: pid,
                    });
                    circles.push(Circle3D {
                        center: c1,
                        radius,
                        part_id: pid,
                    });
                } else if alignment < 1e-3 {
                    let side_dir =
                        normalize3(cross3(view_ray, w_axis), "cylinder silhouette side_dir")?;
                    let off = scale3(side_dir, radius);
                    let a0 = sub3(c0, off);
                    let a1 = add3(c0, off);
                    let b0 = sub3(c1, off);
                    let b1 = add3(c1, off);
                    edges.push(Edge3D {
                        a: a0,
                        b: b0,
                        part_id: pid,
                    });
                    edges.push(Edge3D {
                        a: a1,
                        b: b1,
                        part_id: pid,
                    });
                    edges.push(Edge3D {
                        a: a0,
                        b: a1,
                        part_id: pid,
                    });
                    edges.push(Edge3D {
                        a: b0,
                        b: b1,
                        part_id: pid,
                    });
                } else {
                    let (u, v) = canonical_tangent_basis(w_axis)?;
                    let segs = 24usize;
                    for &center in &[c0, c1] {
                        let mut prev = add3(center, scale3(u, radius));
                        for s in 1..=segs {
                            let theta = (s as f64) * 2.0 * PI / (segs as f64);
                            let pt = add3(
                                center,
                                add3(
                                    scale3(u, radius * theta.cos()),
                                    scale3(v, radius * theta.sin()),
                                ),
                            );
                            edges.push(Edge3D {
                                a: prev,
                                b: pt,
                                part_id: pid,
                            });
                            prev = pt;
                        }
                    }
                    let side_dir =
                        normalize3(cross3(view_ray, w_axis), "oblique silhouette side_dir")?;
                    let off = scale3(side_dir, radius);
                    edges.push(Edge3D {
                        a: sub3(c0, off),
                        b: sub3(c1, off),
                        part_id: pid,
                    });
                    edges.push(Edge3D {
                        a: add3(c0, off),
                        b: add3(c1, off),
                        part_id: pid,
                    });
                }
            }
        }
    }

    Ok((edges, circles))
}

fn classify_edges(
    kind: ViewKind,
    edges_3d: &[Edge3D],
    world_parts: &[WorldPart],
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

            let vis = if is_point_occluded(pm, view_ray, world_parts)? {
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

fn classify_circles(
    kind: ViewKind,
    circles_3d: &[Circle3D],
    world_parts: &[WorldPart],
) -> Result<Vec<ProjectedCircle2D>, AsmError> {
    let (_, _, view_ray) = view_basis(kind);
    let mut out = Vec::with_capacity(circles_3d.len());
    for c in circles_3d {
        let vis = if is_point_occluded(c.center, view_ray, world_parts)? {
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

fn update_bounds_point(bmin: &mut Vec2, bmax: &mut Vec2, p: Vec2) {
    bmin[0] = bmin[0].min(p[0]);
    bmin[1] = bmin[1].min(p[1]);
    bmax[0] = bmax[0].max(p[0]);
    bmax[1] = bmax[1].max(p[1]);
}

fn compute_view_bounds(
    edges: &[ProjectedEdge2D],
    circles: &[ProjectedCircle2D],
    arcs: &[ProjectedArc2D],
    dimensions: &[Dimension2D],
    labels: &[DrawingText2D],
) -> (Vec2, Vec2) {
    let mut bmin = [f64::INFINITY, f64::INFINITY];
    let mut bmax = [f64::NEG_INFINITY, f64::NEG_INFINITY];

    for e in edges {
        update_bounds_point(&mut bmin, &mut bmax, e.start);
        update_bounds_point(&mut bmin, &mut bmax, e.end);
    }
    for c in circles {
        update_bounds_point(&mut bmin, &mut bmax, [c.center[0] - c.radius, c.center[1] - c.radius]);
        update_bounds_point(&mut bmin, &mut bmax, [c.center[0] + c.radius, c.center[1] + c.radius]);
    }
    for a in arcs {
        update_bounds_point(&mut bmin, &mut bmax, [a.center[0] - a.radius, a.center[1] - a.radius]);
        update_bounds_point(&mut bmin, &mut bmax, [a.center[0] + a.radius, a.center[1] + a.radius]);
    }
    for d in dimensions {
        match d {
            Dimension2D::Linear {
                p1,
                p2,
                dim_line_pos,
                ..
            } => {
                update_bounds_point(&mut bmin, &mut bmax, *p1);
                update_bounds_point(&mut bmin, &mut bmax, *p2);
                update_bounds_point(&mut bmin, &mut bmax, *dim_line_pos);
            }
            Dimension2D::Diameter {
                center,
                radius_mm,
                leader_pos,
                ..
            } => {
                update_bounds_point(
                    &mut bmin,
                    &mut bmax,
                    [center[0] - radius_mm, center[1] - radius_mm],
                );
                update_bounds_point(
                    &mut bmin,
                    &mut bmax,
                    [center[0] + radius_mm, center[1] + radius_mm],
                );
                update_bounds_point(&mut bmin, &mut bmax, *leader_pos);
            }
        }
    }
    for lbl in labels {
        update_bounds_point(&mut bmin, &mut bmax, lbl.position);
        update_bounds_point(
            &mut bmin,
            &mut bmax,
            [
                lbl.position[0] + (lbl.content.len() as f64) * lbl.height_mm * 0.6,
                lbl.position[1] + lbl.height_mm,
            ],
        );
    }
    if !bmin[0].is_finite() {
        bmin = [0.0, 0.0];
        bmax = [0.0, 0.0];
    }
    (bmin, bmax)
}

fn translate_view(view: &mut OrthographicView, shift: Vec2) {
    view.offset_mm = shift;
    view.bounds_min[0] += shift[0];
    view.bounds_min[1] += shift[1];
    view.bounds_max[0] += shift[0];
    view.bounds_max[1] += shift[1];
    for e in &mut view.edges {
        e.start[0] += shift[0];
        e.start[1] += shift[1];
        e.end[0] += shift[0];
        e.end[1] += shift[1];
    }
    for c in &mut view.circles {
        c.center[0] += shift[0];
        c.center[1] += shift[1];
    }
    for a in &mut view.arcs {
        a.center[0] += shift[0];
        a.center[1] += shift[1];
    }
    for d in &mut view.dimensions {
        match d {
            Dimension2D::Linear {
                p1,
                p2,
                dim_line_pos,
                ..
            } => {
                p1[0] += shift[0];
                p1[1] += shift[1];
                p2[0] += shift[0];
                p2[1] += shift[1];
                dim_line_pos[0] += shift[0];
                dim_line_pos[1] += shift[1];
            }
            Dimension2D::Diameter {
                center, leader_pos, ..
            } => {
                center[0] += shift[0];
                center[1] += shift[1];
                leader_pos[0] += shift[0];
                leader_pos[1] += shift[1];
            }
        }
    }
    for l in &mut view.labels {
        l.position[0] += shift[0];
        l.position[1] += shift[1];
    }
}

fn view_label(kind: ViewKind) -> &'static str {
    match kind {
        ViewKind::Front => "FRONT",
        ViewKind::Top => "TOP",
        ViewKind::Right => "RIGHT",
        ViewKind::Iso => "ISO",
    }
}

pub fn generate_orthographic_drawing(
    solved: &SolvedAssembly,
    views: &[ViewKind],
    title: &str,
) -> Result<DrawingSheet, AsmError> {
    if solved.parts.is_empty() {
        return Err(AsmError::InvalidInput {
            context: "generate_orthographic_drawing".to_string(),
            detail: "solved assembly has no parts".to_string(),
        });
    }
    if views.is_empty() {
        return Err(AsmError::InvalidInput {
            context: "generate_orthographic_drawing".to_string(),
            detail: "at least one ViewKind is required".to_string(),
        });
    }
    if title.trim().is_empty() {
        return Err(AsmError::InvalidInput {
            context: "generate_orthographic_drawing".to_string(),
            detail: "drawing title must not be empty".to_string(),
        });
    }

    let mut world_parts = Vec::with_capacity(solved.parts.len());
    for part in &solved.parts {
        part.shape.validate()?;
        let pose = solved
            .poses
            .get(&part.id)
            .ok_or_else(|| AsmError::InvalidInput {
                context: "generate_orthographic_drawing".to_string(),
                detail: format!("missing solved pose for PartId({})", part.id.0),
            })?;
        pose.validate()?;
        world_parts.push(WorldPart {
            part: part.clone(),
            pose: *pose,
            inv_pose: pose.inverse(),
        });
    }

    let mut raw_views: Vec<OrthographicView> = Vec::with_capacity(views.len());
    let mut dimensioned_cylinders: Vec<PartId> = Vec::new();

    for &kind in views {
        let (edges_3d, circles_3d) = extract_world_primitives(kind, &world_parts)?;
        let edges = classify_edges(kind, &edges_3d, &world_parts)?;
        let circles = classify_circles(kind, &circles_3d, &world_parts)?;
        let arcs = Vec::new();

        let (gmin, gmax) = compute_view_bounds(&edges, &circles, &arcs, &[], &[]);
        let width = (gmax[0] - gmin[0]).max(0.0);
        let height = (gmax[1] - gmin[1]).max(0.0);

        let mut dimensions = Vec::new();
        if kind != ViewKind::Iso {
            if width > 1e-4 {
                let dim_y = match kind {
                    ViewKind::Top => gmax[1] + 10.0,
                    _ => gmin[1] - 10.0,
                };
                dimensions.push(Dimension2D::Linear {
                    p1: [gmin[0], gmin[1]],
                    p2: [gmax[0], gmin[1]],
                    dim_line_pos: [0.5 * (gmin[0] + gmax[0]), dim_y],
                    value_mm: width,
                    label: format!("{width:.2}"),
                });
            }
            if height > 1e-4 {
                let dim_x = match kind {
                    ViewKind::Right => gmax[0] + 10.0,
                    _ => gmin[0] - 10.0,
                };
                dimensions.push(Dimension2D::Linear {
                    p1: [gmin[0], gmin[1]],
                    p2: [gmin[0], gmax[1]],
                    dim_line_pos: [dim_x, 0.5 * (gmin[1] + gmax[1])],
                    value_mm: height,
                    label: format!("{height:.2}"),
                });
            }
            for c in &circles {
                if !dimensioned_cylinders.contains(&c.part_id) {
                    dimensioned_cylinders.push(c.part_id);
                    let diam = 2.0 * c.radius;
                    dimensions.push(Dimension2D::Diameter {
                        center: c.center,
                        radius_mm: c.radius,
                        leader_pos: [
                            c.center[0] + c.radius * FRAC_1_SQRT_2 + 8.0,
                            c.center[1] + c.radius * FRAC_1_SQRT_2 + 8.0,
                        ],
                        value_mm: diam,
                        label: format!("D{diam:.2}"),
                    });
                }
            }
        }

        let label_y = match kind {
            ViewKind::Top => gmax[1] + 18.0,
            _ => gmin[1] - 18.0,
        };
        let labels = vec![DrawingText2D {
            position: [gmin[0], label_y],
            height_mm: 4.0,
            content: view_label(kind).to_string(),
            layer: "TEXT".to_string(),
        }];

        let (bmin, bmax) = compute_view_bounds(&edges, &circles, &arcs, &dimensions, &labels);
        raw_views.push(OrthographicView {
            kind,
            offset_mm: [0.0, 0.0],
            bounds_min: bmin,
            bounds_max: bmax,
            edges,
            circles,
            arcs,
            dimensions,
            labels,
        });
    }

    // If any cylindrical part had no head-on circle in any requested view, add its Diameter dim to the first non-Iso view
    if let Some(first_ortho) = raw_views.iter_mut().find(|v| v.kind != ViewKind::Iso) {
        for wp in &world_parts {
            if let PartShape::Cylinder {
                origin,
                axis,
                radius,
                length,
            } = wp.part.shape
                && !dimensioned_cylinders.contains(&wp.part.id)
            {
                dimensioned_cylinders.push(wp.part.id);
                let axis_l = normalize3(axis, "cylinder axis")?;
                let mid3 = wp
                    .pose
                    .transform_point(add3(origin, scale3(axis_l, 0.5 * length)));
                let c2 = project_point(first_ortho.kind, mid3);
                let diam = 2.0 * radius;
                first_ortho.dimensions.push(Dimension2D::Diameter {
                    center: c2,
                    radius_mm: radius,
                    leader_pos: [c2[0] + radius + 8.0, c2[1] + radius + 8.0],
                    value_mm: diam,
                    label: format!("D{diam:.2}"),
                });
                let (bmin, bmax) = compute_view_bounds(
                    &first_ortho.edges,
                    &first_ortho.circles,
                    &first_ortho.arcs,
                    &first_ortho.dimensions,
                    &first_ortho.labels,
                );
                first_ortho.bounds_min = bmin;
                first_ortho.bounds_max = bmax;
            }
        }
    }

    // Non-overlapping view layout (gap = 25 mm):
    // Front at origin, Top above Front, Right to the right of Front, Iso to the right of Top
    let gap = 25.0_f64;
    let mut front_bounds: Option<(Vec2, Vec2)> = None;
    let mut top_bounds: Option<(Vec2, Vec2)> = None;
    let mut right_bounds: Option<(Vec2, Vec2)> = None;

    if let Some(front) = raw_views.iter_mut().find(|v| v.kind == ViewKind::Front) {
        let shift = [-front.bounds_min[0], -front.bounds_min[1]];
        translate_view(front, shift);
        front_bounds = Some((front.bounds_min, front.bounds_max));
    }
    if let Some(top) = raw_views.iter_mut().find(|v| v.kind == ViewKind::Top) {
        let base_y = front_bounds.map_or(0.0, |(_, fmax)| fmax[1] + gap);
        let shift = [-top.bounds_min[0], base_y - top.bounds_min[1]];
        translate_view(top, shift);
        top_bounds = Some((top.bounds_min, top.bounds_max));
    }
    if let Some(right) = raw_views.iter_mut().find(|v| v.kind == ViewKind::Right) {
        let base_x = front_bounds
            .map(|(_, fmax)| fmax[0] + gap)
            .or_else(|| top_bounds.map(|(_, tmax)| tmax[0] + gap))
            .unwrap_or(0.0);
        let shift = [base_x - right.bounds_min[0], -right.bounds_min[1]];
        translate_view(right, shift);
        right_bounds = Some((right.bounds_min, right.bounds_max));
    }
    if let Some(iso) = raw_views.iter_mut().find(|v| v.kind == ViewKind::Iso) {
        let base_x = top_bounds
            .map(|(_, tmax)| tmax[0] + gap)
            .or_else(|| front_bounds.map(|(_, fmax)| fmax[0] + gap))
            .unwrap_or(0.0);
        let base_y = right_bounds
            .map(|(_, rmax)| rmax[1] + gap)
            .or_else(|| top_bounds.map(|(tmin, _)| tmin[1]))
            .unwrap_or(0.0);
        let shift = [base_x - iso.bounds_min[0], base_y - iso.bounds_min[1]];
        translate_view(iso, shift);
    }

    let mut sheet_min = [f64::INFINITY, f64::INFINITY];
    let mut sheet_max = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    for v in &raw_views {
        for &val in v
            .bounds_min
            .iter()
            .chain(v.bounds_max.iter())
            .chain(v.offset_mm.iter())
        {
            check_finite_f64(val, "DrawingSheet view bounds")?;
        }
        sheet_min[0] = sheet_min[0].min(v.bounds_min[0]);
        sheet_min[1] = sheet_min[1].min(v.bounds_min[1]);
        sheet_max[0] = sheet_max[0].max(v.bounds_max[0]);
        sheet_max[1] = sheet_max[1].max(v.bounds_max[1]);
    }

    Ok(DrawingSheet {
        title: title.to_string(),
        views: raw_views,
        sheet_min,
        sheet_max,
    })
}
