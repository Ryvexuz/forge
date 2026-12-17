use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::FRAC_1_SQRT_2;

use crate::assembly::{PartId, PartShape};
use crate::error::AsmError;
use crate::hlr::{DrawingProjector, RustHybridHlrProjector, project_point};
use crate::math::{Vec2, add3, check_finite_f64, normalize3, scale3};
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

fn update_bounds_point(bmin: &mut Vec2, bmax: &mut Vec2, p: Vec2) {
    bmin[0] = bmin[0].min(p[0]);
    bmin[1] = bmin[1].min(p[1]);
    bmax[0] = bmax[0].max(p[0]);
    bmax[1] = bmax[1].max(p[1]);
}

fn angle_in_ccw_arc(angle_deg: f64, start_deg: f64, end_deg: f64) -> bool {
    let norm = |a: f64| {
        let mut x = a % 360.0;
        if x < 0.0 {
            x += 360.0;
        }
        x
    };
    let s = norm(start_deg);
    let e = norm(end_deg);
    let a = norm(angle_deg);
    let sweep = if e > s { e - s } else { 360.0 - (s - e) };
    let rel = if a >= s { a - s } else { 360.0 - (s - a) };
    rel <= sweep + 1e-9
}

fn update_bounds_arc(bmin: &mut Vec2, bmax: &mut Vec2, arc: &ProjectedArc2D) {
    let s_rad = arc.start_angle_deg.to_radians();
    let e_rad = arc.end_angle_deg.to_radians();
    update_bounds_point(
        bmin,
        bmax,
        [
            arc.center[0] + arc.radius * s_rad.cos(),
            arc.center[1] + arc.radius * s_rad.sin(),
        ],
    );
    update_bounds_point(
        bmin,
        bmax,
        [
            arc.center[0] + arc.radius * e_rad.cos(),
            arc.center[1] + arc.radius * e_rad.sin(),
        ],
    );
    for (deg, dir) in [
        (0.0, [1.0, 0.0]),
        (90.0, [0.0, 1.0]),
        (180.0, [-1.0, 0.0]),
        (270.0, [0.0, -1.0]),
    ] {
        if angle_in_ccw_arc(deg, arc.start_angle_deg, arc.end_angle_deg) {
            update_bounds_point(
                bmin,
                bmax,
                [
                    arc.center[0] + arc.radius * dir[0],
                    arc.center[1] + arc.radius * dir[1],
                ],
            );
        }
    }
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
        update_bounds_point(
            &mut bmin,
            &mut bmax,
            [c.center[0] - c.radius, c.center[1] - c.radius],
        );
        update_bounds_point(
            &mut bmin,
            &mut bmax,
            [c.center[0] + c.radius, c.center[1] + c.radius],
        );
    }
    for a in arcs {
        update_bounds_arc(&mut bmin, &mut bmax, a);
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

/// Generates an orthographic [`DrawingSheet`] using the default [`RustHybridHlrProjector`].
pub fn generate_orthographic_drawing(
    solved: &SolvedAssembly,
    views: &[ViewKind],
    title: &str,
) -> Result<DrawingSheet, AsmError> {
    generate_orthographic_drawing_with_projector(
        solved,
        views,
        title,
        &RustHybridHlrProjector::default(),
    )
}

/// Generates an orthographic [`DrawingSheet`] using an explicit [`DrawingProjector`] backend.
pub fn generate_orthographic_drawing_with_projector(
    solved: &SolvedAssembly,
    views: &[ViewKind],
    title: &str,
    projector: &dyn DrawingProjector,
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

    let mut is_brep_part: BTreeMap<PartId, bool> = BTreeMap::new();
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
        is_brep_part.insert(part.id, matches!(part.shape, PartShape::BrepMesh(_)));
    }

    let mut raw_views: Vec<OrthographicView> = Vec::with_capacity(views.len());
    let mut dimensioned_cylinders: Vec<PartId> = Vec::new();
    let mut dimensioned_brep_radii: BTreeSet<(PartId, i64)> = BTreeSet::new();

    for &kind in views {
        let proj = projector.project_view(solved, kind)?;
        let edges = proj.edges;
        let circles = proj.circles;
        let arcs = proj.arcs;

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
                let is_brep = is_brep_part.get(&c.part_id).copied().unwrap_or(false);
                if is_brep {
                    if c.visibility != EdgeVisibility::Visible {
                        continue;
                    }
                    let r_key = (c.radius * 1e4).round() as i64;
                    if dimensioned_brep_radii.insert((c.part_id, r_key)) {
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
                } else if !dimensioned_cylinders.contains(&c.part_id) {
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
        for part in &solved.parts {
            if let PartShape::Cylinder {
                origin,
                axis,
                radius,
                length,
            } = part.shape
                && !dimensioned_cylinders.contains(&part.id)
            {
                let pose = solved.poses[&part.id];
                dimensioned_cylinders.push(part.id);
                let axis_l = normalize3(axis, "cylinder axis")?;
                let mid3 = pose.transform_point(add3(origin, scale3(axis_l, 0.5 * length)));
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
