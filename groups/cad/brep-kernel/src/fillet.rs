use std::f64::consts::PI;

use crate::brep::{
    Axis, CurveGeom, Edge, EdgeHandle, EdgeId, EdgeLoop, EdgePredicate, Face, FaceId,
    OrientedEdge, SemanticTag, Solid, SurfaceGeom, TopoRole, Vertex, VertexId,
    allocate_solid_id, plane_with_normal,
};
use crate::config::{BrepConfig, validate_physical_f64};
use crate::error::CadError;
use crate::math::{
    Vec3, add3, check_finite_f64, check_vec3_bounded, check_vec3_finite, cross3, dist3, dot3,
    norm3, normalize3, scale3, sub3,
};

impl Solid {
    pub fn select_edge(&self, pred: &EdgePredicate) -> Result<EdgeHandle, CadError> {
        let vmap = self.vertex_map();
        let mut matches = Vec::new();

        for edge in self.edges() {
            let matched = match pred {
                EdgePredicate::MidpointNear { target, tol } => {
                    let target = check_vec3_finite(*target, "edge_predicate.target")?;
                    let tol = check_finite_f64(*tol, "edge_predicate.tol")?;
                    if tol < 0.0 {
                        return Err(CadError::invalid_input(
                            "edge_predicate.tol",
                            "negative tolerance",
                        ));
                    }
                    let mid = edge.evaluate(0.5 * (edge.t_start + edge.t_end))?;
                    dist3(mid, target) <= tol
                }
                EdgePredicate::EndpointsMatch { a, b, tol } => {
                    let a = check_vec3_finite(*a, "edge_predicate.a")?;
                    let b = check_vec3_finite(*b, "edge_predicate.b")?;
                    let tol = check_finite_f64(*tol, "edge_predicate.tol")?;
                    if tol < 0.0 {
                        return Err(CadError::invalid_input(
                            "edge_predicate.tol",
                            "negative tolerance",
                        ));
                    }
                    let p0 = vmap
                        .get(&edge.start)
                        .ok_or_else(|| CadError::topology("missing start vertex"))?
                        .point;
                    let p1 = vmap
                        .get(&edge.end)
                        .ok_or_else(|| CadError::topology("missing end vertex"))?
                        .point;
                    (dist3(p0, a) <= tol && dist3(p1, b) <= tol)
                        || (dist3(p0, b) <= tol && dist3(p1, a) <= tol)
                }
                EdgePredicate::AxisAlignedThrough {
                    axis,
                    coord_a,
                    coord_b,
                    tol,
                } => {
                    let ca = check_finite_f64(*coord_a, "edge_predicate.coord_a")?;
                    let cb = check_finite_f64(*coord_b, "edge_predicate.coord_b")?;
                    let tol = check_finite_f64(*tol, "edge_predicate.tol")?;
                    if tol < 0.0 {
                        return Err(CadError::invalid_input(
                            "edge_predicate.tol",
                            "negative tolerance",
                        ));
                    }
                    match &edge.curve {
                        CurveGeom::Line { dir, .. } => {
                            let (ax_i, i_a, i_b) = match axis {
                                Axis::X => (0usize, 1usize, 2usize),
                                Axis::Y => (1usize, 0usize, 2usize),
                                Axis::Z => (2usize, 0usize, 1usize),
                            };
                            if dir[ax_i].abs() < 1.0 - 1e-6 {
                                false
                            } else {
                                let p0 = vmap[&edge.start].point;
                                let p1 = vmap[&edge.end].point;
                                (p0[i_a] - ca).abs() <= tol
                                    && (p0[i_b] - cb).abs() <= tol
                                    && (p1[i_a] - ca).abs() <= tol
                                    && (p1[i_b] - cb).abs() <= tol
                            }
                        }
                        _ => false,
                    }
                }
                EdgePredicate::SemanticTagMatch {
                    feature_id,
                    role,
                    local_id,
                } => edge.tag.is_some_and(|t| {
                    t.feature_id == *feature_id && t.role == *role && t.local_id == *local_id
                }),
            };

            if matched {
                matches.push(self.edge_handle(edge.id));
            }
        }

        match matches.len() {
            1 => Ok(matches[0]),
            0 => Err(CadError::selection("edge predicate matched 0 edges")),
            n => Err(CadError::selection(format!(
                "edge predicate ambiguous: matched {n} edges"
            ))),
        }
    }
}

pub fn fillet_edge(
    solid: &Solid,
    edge: EdgeHandle,
    radius: f64,
    config: &BrepConfig,
) -> Result<Solid, CadError> {
    validate_physical_f64("fillet.radius", radius, config.radius_min_mm, config.radius_max_mm)?;
    apply_edge_transition(solid, edge, TransitionKind::Fillet { radius }, config)
}

pub fn chamfer_edge(
    solid: &Solid,
    edge: EdgeHandle,
    distance: f64,
    config: &BrepConfig,
) -> Result<Solid, CadError> {
    validate_physical_f64(
        "chamfer.distance",
        distance,
        config.length_min_mm,
        config.length_max_mm,
    )?;
    apply_edge_transition(solid, edge, TransitionKind::Chamfer { distance }, config)
}

#[derive(Clone, Copy)]
enum TransitionKind {
    Fillet { radius: f64 },
    Chamfer { distance: f64 },
}

struct LoopOccurrence {
    face_idx: usize,
    loop_idx: Option<usize>, // None = outer_loop, Some(k) = inner_loops[k]
    edge_pos: usize,
}

fn find_edge_occurrence(
    faces: &[Face],
    target_id: EdgeId,
    want_forward: bool,
) -> Result<LoopOccurrence, CadError> {
    let mut found = None;
    for (fi, face) in faces.iter().enumerate() {
        for (ei, oe) in face.outer_loop.edges.iter().enumerate() {
            if oe.edge_id == target_id && oe.forward == want_forward {
                if found.is_some() {
                    return Err(CadError::fillet(format!(
                        "edge {:?} appears multiple times with forward={want_forward}",
                        target_id
                    )));
                }
                found = Some(LoopOccurrence {
                    face_idx: fi,
                    loop_idx: None,
                    edge_pos: ei,
                });
            }
        }
        for (li, ilp) in face.inner_loops.iter().enumerate() {
            for (ei, oe) in ilp.edges.iter().enumerate() {
                if oe.edge_id == target_id && oe.forward == want_forward {
                    if found.is_some() {
                        return Err(CadError::fillet(format!(
                            "edge {:?} appears multiple times with forward={want_forward}",
                            target_id
                        )));
                    }
                    found = Some(LoopOccurrence {
                        face_idx: fi,
                        loop_idx: Some(li),
                        edge_pos: ei,
                    });
                }
            }
        }
    }
    found.ok_or_else(|| {
        CadError::fillet(format!(
            "edge {:?} missing orientation forward={want_forward}",
            target_id
        ))
    })
}

fn loop_ref(face: &Face, loop_idx: Option<usize>) -> &EdgeLoop {
    match loop_idx {
        None => &face.outer_loop,
        Some(k) => &face.inner_loops[k],
    }
}

fn loop_mut(face: &mut Face, loop_idx: Option<usize>) -> &mut EdgeLoop {
    match loop_idx {
        None => &mut face.outer_loop,
        Some(k) => &mut face.inner_loops[k],
    }
}

fn find_other_face_with_opp_edge(
    faces: &[Face],
    exclude_face_idx: usize,
    edge_id: EdgeId,
    opp_forward: bool,
) -> Result<LoopOccurrence, CadError> {
    for (fi, face) in faces.iter().enumerate() {
        if fi == exclude_face_idx {
            continue;
        }
        for (ei, oe) in face.outer_loop.edges.iter().enumerate() {
            if oe.edge_id == edge_id && oe.forward == opp_forward {
                return Ok(LoopOccurrence {
                    face_idx: fi,
                    loop_idx: None,
                    edge_pos: ei,
                });
            }
        }
        for (li, ilp) in face.inner_loops.iter().enumerate() {
            for (ei, oe) in ilp.edges.iter().enumerate() {
                if oe.edge_id == edge_id && oe.forward == opp_forward {
                    return Ok(LoopOccurrence {
                        face_idx: fi,
                        loop_idx: Some(li),
                        edge_pos: ei,
                    });
                }
            }
        }
    }
    Err(CadError::fillet(format!(
        "missing end-cap face sharing edge {:?} with forward={opp_forward}",
        edge_id
    )))
}

fn apply_edge_transition(
    solid: &Solid,
    handle: EdgeHandle,
    kind: TransitionKind,
    config: &BrepConfig,
) -> Result<Solid, CadError> {
    let target_edge = solid.edge(handle)?.clone();
    if !matches!(target_edge.curve, CurveGeom::Line { .. }) {
        return Err(CadError::fillet("only straight Line edges can be filleted/chamfered"));
    }

    let v_start = target_edge.start;
    let v_end = target_edge.end;
    if v_start == v_end {
        return Err(CadError::fillet("degenerate closed edge"));
    }

    let vertices_orig = solid.vertices();
    let edges_orig = solid.edges();
    let faces_orig = solid.faces();

    let p_start = vertices_orig
        .iter()
        .find(|v| v.id == v_start)
        .ok_or_else(|| CadError::topology("missing start vertex"))?
        .point;
    let p_end = vertices_orig
        .iter()
        .find(|v| v.id == v_end)
        .ok_or_else(|| CadError::topology("missing end vertex"))?
        .point;
    let edge_vec = sub3(p_end, p_start);
    let edge_len = norm3(edge_vec);
    if edge_len <= config.length_min_mm {
        return Err(CadError::fillet(format!(
            "edge length {edge_len} <= length_min_mm {}",
            config.length_min_mm
        )));
    }
    let e_dir = normalize3(edge_vec, "fillet.e_dir")?;

    let occ_fwd = find_edge_occurrence(faces_orig, target_edge.id, true)?;
    let occ_rev = find_edge_occurrence(faces_orig, target_edge.id, false)?;
    if occ_fwd.face_idx == occ_rev.face_idx {
        return Err(CadError::fillet("seam edge on a single face cannot be filleted"));
    }

    let f_fwd = &faces_orig[occ_fwd.face_idx];
    let f_rev = &faces_orig[occ_rev.face_idx];
    if !matches!(f_fwd.surface, SurfaceGeom::Plane { .. })
        || !matches!(f_rev.surface, SurfaceGeom::Plane { .. })
    {
        return Err(CadError::fillet(
            "both faces adjacent to target edge must be planar",
        ));
    }

    let n_fwd = f_fwd.surface.unit_normal_at(p_start, f_fwd.same_sense)?;
    let n_rev = f_rev.surface.unit_normal_at(p_start, f_rev.same_sense)?;

    // Signed convexity test
    let conv = dot3(e_dir, cross3(n_fwd, n_rev));
    if conv <= 1e-6 {
        return Err(CadError::fillet(format!(
            "edge is not strictly convex (signed convexity={conv:.6e})"
        )));
    }

    let t_fwd = normalize3(cross3(n_fwd, e_dir), "fillet.t_fwd")?;
    let t_rev = normalize3(cross3(e_dir, n_rev), "fillet.t_rev")?;

    let dot_n = dot3(n_fwd, n_rev).clamp(-1.0 + 1e-12, 1.0 - 1e-12);
    let setback = match kind {
        TransitionKind::Fillet { radius } => radius * ((1.0 - dot_n) / (1.0 + dot_n)).sqrt(),
        TransitionKind::Chamfer { distance } => distance,
    };

    // Adjacent edges in F_fwd and F_rev around target_edge
    let lp_fwd = loop_ref(f_fwd, occ_fwd.loop_idx);
    let n_lp_fwd = lp_fwd.edges.len();
    if n_lp_fwd < 3 {
        return Err(CadError::fillet("degenerate face loop on F_fwd"));
    }
    let oe_fwd_start = lp_fwd.edges[(occ_fwd.edge_pos + n_lp_fwd - 1) % n_lp_fwd];
    let oe_fwd_end = lp_fwd.edges[(occ_fwd.edge_pos + 1) % n_lp_fwd];

    let lp_rev = loop_ref(f_rev, occ_rev.loop_idx);
    let n_lp_rev = lp_rev.edges.len();
    if n_lp_rev < 3 {
        return Err(CadError::fillet("degenerate face loop on F_rev"));
    }
    let oe_rev_end = lp_rev.edges[(occ_rev.edge_pos + n_lp_rev - 1) % n_lp_rev];
    let oe_rev_start = lp_rev.edges[(occ_rev.edge_pos + 1) % n_lp_rev];

    let cap_start_occ = find_other_face_with_opp_edge(
        faces_orig,
        occ_fwd.face_idx,
        oe_fwd_start.edge_id,
        !oe_fwd_start.forward,
    )?;
    let cap_start_opp_rev = find_other_face_with_opp_edge(
        faces_orig,
        occ_rev.face_idx,
        oe_rev_start.edge_id,
        !oe_rev_start.forward,
    )?;
    if cap_start_occ.face_idx != cap_start_opp_rev.face_idx
        || cap_start_occ.loop_idx != cap_start_opp_rev.loop_idx
    {
        return Err(CadError::fillet(
            "start vertex is not a clean 3-face corner suitable for fillet/chamfer",
        ));
    }

    let cap_end_occ = find_other_face_with_opp_edge(
        faces_orig,
        occ_fwd.face_idx,
        oe_fwd_end.edge_id,
        !oe_fwd_end.forward,
    )?;
    let cap_end_opp_rev = find_other_face_with_opp_edge(
        faces_orig,
        occ_rev.face_idx,
        oe_rev_end.edge_id,
        !oe_rev_end.forward,
    )?;
    if cap_end_occ.face_idx != cap_end_opp_rev.face_idx
        || cap_end_occ.loop_idx != cap_end_opp_rev.loop_idx
    {
        return Err(CadError::fillet(
            "end vertex is not a clean 3-face corner suitable for fillet/chamfer",
        ));
    }

    let f_cap_start = &faces_orig[cap_start_occ.face_idx];
    let f_cap_end = &faces_orig[cap_end_occ.face_idx];
    if !matches!(f_cap_start.surface, SurfaceGeom::Plane { .. })
        || !matches!(f_cap_end.surface, SurfaceGeom::Plane { .. })
    {
        return Err(CadError::fillet("both end-cap faces must be planar"));
    }

    let n_cap_start = f_cap_start.surface.unit_normal_at(p_start, f_cap_start.same_sense)?;
    let n_cap_end = f_cap_end.surface.unit_normal_at(p_end, f_cap_end.same_sense)?;
    if matches!(kind, TransitionKind::Fillet { .. })
        && (dot3(n_cap_start, e_dir).abs() < 1.0 - 1e-6
            || dot3(n_cap_end, e_dir).abs() < 1.0 - 1e-6)
    {
        return Err(CadError::fillet(
            "end-cap planes must be orthogonal to filleted edge",
        ));
    }

    // Verify all 4 adjacent edges are Line edges and have sufficient span > setback + length_min_mm
    let edge_by_id = |id: EdgeId| -> Result<&Edge, CadError> {
        edges_orig
            .iter()
            .find(|e| e.id == id)
            .ok_or_else(|| CadError::topology(format!("missing edge {id:?}")))
    };
    let e_fwd_s = edge_by_id(oe_fwd_start.edge_id)?;
    let e_fwd_e = edge_by_id(oe_fwd_end.edge_id)?;
    let e_rev_s = edge_by_id(oe_rev_start.edge_id)?;
    let e_rev_e = edge_by_id(oe_rev_end.edge_id)?;
    for &adj in &[e_fwd_s, e_fwd_e, e_rev_s, e_rev_e] {
        if !matches!(adj.curve, CurveGeom::Line { .. }) {
            return Err(CadError::fillet(
                "adjacent edges at corner must be straight Line edges",
            ));
        }
    }

    // Compute exact intersection points on each of the 4 adjacent edges
    let vertex_pt = |vid: VertexId| -> Vec3 {
        vertices_orig.iter().find(|v| v.id == vid).unwrap().point
    };
    let trim_along_edge = |adj: &Edge, corner_vid: VertexId, tangent_inward: Vec3| -> Result<Vec3, CadError> {
        let other_vid = if adj.start == corner_vid {
            adj.end
        } else if adj.end == corner_vid {
            adj.start
        } else {
            return Err(CadError::fillet("adjacent edge does not touch corner vertex"));
        };
        let p_c = vertex_pt(corner_vid);
        let p_o = vertex_pt(other_vid);
        let total_len = dist3(p_c, p_o);
        let u = normalize3(sub3(p_o, p_c), "fillet.adj_dir")?;
        let cos_ang = dot3(u, tangent_inward);
        if cos_ang <= 1e-6 {
            return Err(CadError::fillet(
                "adjacent edge does not extend inward into face",
            ));
        }
        let s = setback / cos_ang;
        if total_len <= s + config.length_min_mm {
            return Err(CadError::fillet(format!(
                "face span {total_len} insufficient for setback {s} + min_len {}",
                config.length_min_mm
            )));
        }
        Ok(add3(p_c, scale3(u, s)))
    };

    let q_fwd_start = trim_along_edge(e_fwd_s, v_start, t_fwd)?;
    let q_fwd_end = trim_along_edge(e_fwd_e, v_end, t_fwd)?;
    let q_rev_start = trim_along_edge(e_rev_s, v_start, t_rev)?;
    let q_rev_end = trim_along_edge(e_rev_e, v_end, t_rev)?;

    let _ = check_vec3_bounded(q_fwd_start, config.coord_abs_max_mm, "fillet.q_fwd_start")?;
    let _ = check_vec3_bounded(q_fwd_end, config.coord_abs_max_mm, "fillet.q_fwd_end")?;
    let _ = check_vec3_bounded(q_rev_start, config.coord_abs_max_mm, "fillet.q_rev_start")?;
    let _ = check_vec3_bounded(q_rev_end, config.coord_abs_max_mm, "fillet.q_rev_end")?;

    // Check that neither v_start nor v_end is touched by any other edge in the solid
    let allowed_eids = [
        target_edge.id,
        e_fwd_s.id,
        e_fwd_e.id,
        e_rev_s.id,
        e_rev_e.id,
    ];
    for e in edges_orig {
        if !allowed_eids.contains(&e.id)
            && (e.start == v_start || e.end == v_start || e.start == v_end || e.end == v_end)
        {
            return Err(CadError::fillet(
                "corner vertex has >3 incident edges; complex vertex blend unsupported",
            ));
        }
    }

    // Clone topology and perform atomic rebuild
    let mut vertices = vertices_orig.to_vec();
    let mut edges = edges_orig.to_vec();
    let mut faces = faces_orig.to_vec();

    // Remove v_start, v_end, and target_edge
    vertices.retain(|v| v.id != v_start && v.id != v_end);
    edges.retain(|e| e.id != target_edge.id);

    let mut next_vid = vertices_orig.iter().map(|v| v.id.0).max().unwrap_or(0) + 1;
    let mut next_eid = edges_orig.iter().map(|e| e.id.0).max().unwrap_or(0) + 1;
    let next_fid = faces_orig.iter().map(|f| f.id.0).max().unwrap_or(0) + 1;

    let v_fs = VertexId(next_vid);
    next_vid += 1;
    let v_fe = VertexId(next_vid);
    next_vid += 1;
    let v_rs = VertexId(next_vid);
    next_vid += 1;
    let v_re = VertexId(next_vid);

    vertices.push(Vertex {
        id: v_fs,
        point: q_fwd_start,
    });
    vertices.push(Vertex {
        id: v_fe,
        point: q_fwd_end,
    });
    vertices.push(Vertex {
        id: v_rs,
        point: q_rev_start,
    });
    vertices.push(Vertex {
        id: v_re,
        point: q_rev_end,
    });

    // Update the 4 shortened adjacent edges
    let update_trimmed_edge = |edges_vec: &mut Vec<Edge>,
                               eid: EdgeId,
                               old_vid: VertexId,
                               new_vid: VertexId,
                               new_pt: Vec3|
     -> Result<(), CadError> {
        let e = edges_vec
            .iter_mut()
            .find(|x| x.id == eid)
            .ok_or_else(|| CadError::topology("missing adjacent edge"))?;
        if e.start == old_vid {
            let p_end_old = vertices
                .iter()
                .find(|v| v.id == e.end)
                .ok_or_else(|| CadError::topology("missing vertex"))?
                .point;
            let len = dist3(new_pt, p_end_old);
            let dir = normalize3(sub3(p_end_old, new_pt), "trimmed_edge.dir")?;
            e.start = new_vid;
            e.curve = CurveGeom::Line {
                origin: new_pt,
                dir,
            };
            e.t_start = 0.0;
            e.t_end = len;
        } else if e.end == old_vid {
            let p_start_old = vertices
                .iter()
                .find(|v| v.id == e.start)
                .ok_or_else(|| CadError::topology("missing vertex"))?
                .point;
            let len = dist3(p_start_old, new_pt);
            let dir = normalize3(sub3(new_pt, p_start_old), "trimmed_edge.dir")?;
            e.end = new_vid;
            e.curve = CurveGeom::Line {
                origin: p_start_old,
                dir,
            };
            e.t_start = 0.0;
            e.t_end = len;
        } else {
            return Err(CadError::fillet("trimmed edge vertex mismatch"));
        }
        Ok(())
    };

    update_trimmed_edge(&mut edges, e_fwd_s.id, v_start, v_fs, q_fwd_start)?;
    update_trimmed_edge(&mut edges, e_fwd_e.id, v_end, v_fe, q_fwd_end)?;
    update_trimmed_edge(&mut edges, e_rev_s.id, v_start, v_rs, q_rev_start)?;
    update_trimmed_edge(&mut edges, e_rev_e.id, v_end, v_re, q_rev_end)?;

    // Add L_fwd, L_rev, C_start/B_start, C_end/B_end, and new face
    let l_fwd_id = EdgeId(next_eid);
    next_eid += 1;
    let l_rev_id = EdgeId(next_eid);
    next_eid += 1;
    let c_start_id = EdgeId(next_eid);
    next_eid += 1;
    let c_end_id = EdgeId(next_eid);

    let l_fwd_len = dist3(q_fwd_start, q_fwd_end);
    let l_fwd_dir = normalize3(sub3(q_fwd_end, q_fwd_start), "fillet.l_fwd")?;
    let l_rev_len = dist3(q_rev_start, q_rev_end);
    let l_rev_dir = normalize3(sub3(q_rev_end, q_rev_start), "fillet.l_rev")?;

    let (new_face_surf, c_start_curve, c_start_te, c_end_curve, c_end_te, new_role) = match kind {
        TransitionKind::Fillet { radius } => {
            let o_cyl = sub3(q_fwd_start, scale3(n_fwd, radius));
            let o_cyl_end = sub3(q_fwd_end, scale3(n_fwd, radius));
            let beta = dot_n.acos().clamp(1e-9, PI - 1e-9);
            let cyl = SurfaceGeom::Cylinder {
                origin: o_cyl,
                axis: e_dir,
                ref_dir: n_fwd,
                radius,
            };
            let cs = CurveGeom::Circle {
                center: o_cyl,
                axis: e_dir,
                ref_dir: n_fwd,
                radius,
            };
            let ce = CurveGeom::Circle {
                center: o_cyl_end,
                axis: e_dir,
                ref_dir: n_fwd,
                radius,
            };
            let next_idx = faces
                .iter()
                .filter_map(|f| match f.tag {
                    Some(SemanticTag {
                        role: TopoRole::FilletCyl(i),
                        ..
                    }) => Some(i + 1),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            (cyl, cs, beta, ce, beta, TopoRole::FilletCyl(next_idx))
        }
        TransitionKind::Chamfer { .. } => {
            let bevel_n = normalize3(add3(n_fwd, n_rev), "chamfer.normal")?;
            let bevel_surf = plane_with_normal(q_fwd_start, bevel_n)?;
            let bs_len = dist3(q_fwd_start, q_rev_start);
            let bs_dir = normalize3(sub3(q_rev_start, q_fwd_start), "chamfer.b_start")?;
            let be_len = dist3(q_fwd_end, q_rev_end);
            let be_dir = normalize3(sub3(q_rev_end, q_fwd_end), "chamfer.b_end")?;
            let next_idx = faces
                .iter()
                .filter_map(|f| match f.tag {
                    Some(SemanticTag {
                        role: TopoRole::ChamferBevel(i),
                        ..
                    }) => Some(i + 1),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            (
                bevel_surf,
                CurveGeom::Line {
                    origin: q_fwd_start,
                    dir: bs_dir,
                },
                bs_len,
                CurveGeom::Line {
                    origin: q_fwd_end,
                    dir: be_dir,
                },
                be_len,
                TopoRole::ChamferBevel(next_idx),
            )
        }
    };

    let new_tag = Some(SemanticTag {
        feature_id: 0,
        role: new_role,
        local_id: 0,
    });

    edges.push(Edge {
        id: l_fwd_id,
        start: v_fs,
        end: v_fe,
        curve: CurveGeom::Line {
            origin: q_fwd_start,
            dir: l_fwd_dir,
        },
        t_start: 0.0,
        t_end: l_fwd_len,
        tag: new_tag,
    });
    edges.push(Edge {
        id: l_rev_id,
        start: v_rs,
        end: v_re,
        curve: CurveGeom::Line {
            origin: q_rev_start,
            dir: l_rev_dir,
        },
        t_start: 0.0,
        t_end: l_rev_len,
        tag: new_tag,
    });
    edges.push(Edge {
        id: c_start_id,
        start: v_fs,
        end: v_rs,
        curve: c_start_curve,
        t_start: 0.0,
        t_end: c_start_te,
        tag: new_tag,
    });
    edges.push(Edge {
        id: c_end_id,
        start: v_fe,
        end: v_re,
        curve: c_end_curve,
        t_start: 0.0,
        t_end: c_end_te,
        tag: new_tag,
    });

    // Replace target_edge in F_fwd and F_rev
    loop_mut(&mut faces[occ_fwd.face_idx], occ_fwd.loop_idx).edges[occ_fwd.edge_pos] =
        OrientedEdge {
            edge_id: l_fwd_id,
            forward: true,
        };
    loop_mut(&mut faces[occ_rev.face_idx], occ_rev.loop_idx).edges[occ_rev.edge_pos] =
        OrientedEdge {
            edge_id: l_rev_id,
            forward: false,
        };

    // Insert (c_start_id, forward=false) into F_cap_start between opp(e_rev_s) and opp(e_fwd_s)
    {
        let lp = loop_mut(&mut faces[cap_start_occ.face_idx], cap_start_occ.loop_idx);
        let len = lp.edges.len();
        let pos_rev = cap_start_opp_rev.edge_pos;
        let expected_fwd_pos = (pos_rev + 1) % len;
        if expected_fwd_pos != cap_start_occ.edge_pos {
            return Err(CadError::fillet(
                "start cap loop ordering mismatch around corner vertex",
            ));
        }
        lp.edges.insert(
            pos_rev + 1,
            OrientedEdge {
                edge_id: c_start_id,
                forward: false,
            },
        );
    }

    // Insert (c_end_id, forward=true) into F_cap_end between opp(e_fwd_e) and opp(e_rev_e)
    {
        let lp = loop_mut(&mut faces[cap_end_occ.face_idx], cap_end_occ.loop_idx);
        let len = lp.edges.len();
        let pos_fwd = cap_end_occ.edge_pos;
        let expected_rev_pos = (pos_fwd + 1) % len;
        if expected_rev_pos != cap_end_opp_rev.edge_pos {
            return Err(CadError::fillet(
                "end cap loop ordering mismatch around corner vertex",
            ));
        }
        lp.edges.insert(
            pos_fwd + 1,
            OrientedEdge {
                edge_id: c_end_id,
                forward: true,
            },
        );
    }

    // Append the new fillet/chamfer face
    let new_face_id = FaceId(next_fid);
    faces.push(Face {
        id: new_face_id,
        surface: new_face_surf,
        same_sense: true,
        outer_loop: EdgeLoop {
            edges: vec![
                OrientedEdge {
                    edge_id: c_start_id,
                    forward: true,
                },
                OrientedEdge {
                    edge_id: l_rev_id,
                    forward: true,
                },
                OrientedEdge {
                    edge_id: c_end_id,
                    forward: false,
                },
                OrientedEdge {
                    edge_id: l_fwd_id,
                    forward: false,
                },
            ],
        },
        inner_loops: Vec::new(),
        tag: new_tag,
    });

    let result = Solid::from_parts(
        allocate_solid_id(),
        solid.generation() + 1,
        vertices,
        edges,
        faces,
        config,
    )?;

    if matches!(kind, TransitionKind::Fillet { .. }) {
        let fh = result.face_handle(new_face_id);
        let witnesses = result.tangency_witnesses_for_face(fh)?;
        for w in &witnesses {
            if w.normal_diff > config.normal_tol {
                return Err(CadError::fillet(format!(
                    "tangency normal diff {} > normal_tol {}",
                    w.normal_diff, config.normal_tol
                )));
            }
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brep::{FacePredicate, SketchPlaneFrame};
    use std::path::PathBuf;

    fn test_config() -> BrepConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        BrepConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    #[test]
    fn box_fillet_and_chamfer_match_analytic_volumes_and_tangency() {
        let cfg = test_config();
        let box_s = Solid::box_mm(20.0, 30.0, 40.0, &cfg).unwrap();
        let eh = box_s
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: 20.0,
                coord_b: 30.0,
                tol: 1e-6,
            })
            .unwrap();

        let r = 2.0;
        let filleted = fillet_edge(&box_s, eh, r, &cfg).unwrap();
        let fmp = filleted.mass_properties().unwrap();
        let exp_fillet_vol = 20.0 * 30.0 * 40.0 - (1.0 - PI / 4.0) * r * r * 40.0;
        assert!((fmp.volume_mm3 - exp_fillet_vol).abs() < 1e-10);
        let counts = filleted.surface_type_counts();
        assert_eq!(counts.planar, 6);
        assert_eq!(counts.cylindrical, 1);

        let fillet_face = filleted
            .select_face(&FacePredicate::SemanticTagMatch {
                feature_id: 0,
                role: TopoRole::FilletCyl(0),
                local_id: 0,
            })
            .unwrap();
        let witnesses = filleted.tangency_witnesses_for_face(fillet_face).unwrap();
        assert_eq!(witnesses.len(), 6);
        for w in witnesses {
            assert!(w.normal_diff <= cfg.normal_tol);
        }

        // Chamfer on opposite edge
        let eh2 = filleted
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: 0.0,
                coord_b: 0.0,
                tol: 1e-6,
            })
            .unwrap();
        let c = 1.5;
        let chamfered = chamfer_edge(&filleted, eh2, c, &cfg).unwrap();
        let cmp = chamfered.mass_properties().unwrap();
        let exp_chamfer_vol = exp_fillet_vol - 0.5 * c * c * 40.0;
        assert!((cmp.volume_mm3 - exp_chamfer_vol).abs() < 1e-10);
    }

    #[test]
    fn angled_dihedral_fillet_and_inner_loop_boss_fillet() {
        let cfg = test_config();
        // Equilateral triangle prism: base side 20 mm, height 10 mm -> 60 deg interior dihedral angle
        let h_tri = 10.0 * 3.0_f64.sqrt();
        let tri = Solid::extrude_profile_on_plane(
            SketchPlaneFrame::xy(),
            &[[0.0, 0.0], [20.0, 0.0], [10.0, h_tri]],
            10.0,
            1,
            1,
            &cfg,
        )
        .unwrap();
        let eh = tri
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: 20.0,
                coord_b: 0.0,
                tol: 1e-6,
            })
            .unwrap();
        let r = 1.5;
        let filleted = fillet_edge(&tri, eh, r, &cfg).unwrap();
        // At alpha = pi/3, removed cross-sectional area = r^2 * (1/tan(pi/6) - pi/3) = r^2 * (sqrt(3) - pi/3)
        let base_vol = 0.5 * 20.0 * h_tri * 10.0;
        let cut_vol = r * r * (3.0_f64.sqrt() - PI / 3.0) * 10.0;
        let mp = filleted.mass_properties().unwrap();
        assert!((mp.volume_mm3 - (base_vol - cut_vol)).abs() < 1e-9);

        // Concave L-bracket inner edge MUST be rejected
        let l_shape = Solid::extrude_profile_on_plane(
            SketchPlaneFrame::xy(),
            &[
                [0.0, 0.0],
                [20.0, 0.0],
                [20.0, 10.0],
                [10.0, 10.0],
                [10.0, 20.0],
                [0.0, 20.0],
            ],
            10.0,
            1,
            2,
            &cfg,
        )
        .unwrap();
        let concave_eh = l_shape
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: 10.0,
                coord_b: 10.0,
                tol: 1e-6,
            })
            .unwrap();
        assert!(matches!(
            fillet_edge(&l_shape, concave_eh, 1.0, &cfg),
            Err(CadError::FilletError { .. })
        ));
    }

    #[test]
    fn mixed_stepped_hub_boss_fillet_chamfer_inner_loops_and_step_roundtrip() {
        let cfg = test_config();
        let r1 = 30.0;
        let h1 = 10.0;
        let r2 = 20.0;
        let h2 = 12.0;
        let profile = vec![
            [0.0, 0.0],
            [r1, 0.0],
            [r1, h1],
            [r2, h1],
            [r2, h1 + h2],
            [0.0, h1 + h2],
        ];
        let hub = Solid::revolve_profile_rz(&profile, [0.0, 0.0], [0.0, 1.0], 360.0, 2, &cfg)
            .unwrap();
        let top_cap = hub
            .select_face(&FacePredicate::SemanticTagMatch {
                feature_id: 2,
                role: TopoRole::CapEnd,
                local_id: 0,
            })
            .unwrap();

        let w = 14.0;
        let d = 12.0;
        let h = 10.0;
        let boss_prof = vec![
            [-w / 2.0, -d / 2.0],
            [w / 2.0, -d / 2.0],
            [w / 2.0, d / 2.0],
            [-w / 2.0, d / 2.0],
        ];
        let with_boss = Solid::attach_extrude_boss(&hub, top_cap, &boss_prof, h, 4, &cfg)
            .unwrap();

        // Fillet corner (w/2, -d/2, z in [h1+h2, h1+h2+h]) -> touches BossWall(0) and BossWall(1)
        let e1 = with_boss
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: w / 2.0,
                coord_b: -d / 2.0,
                tol: 1e-6,
            })
            .unwrap();
        let r_fil = 2.0;
        let filleted = fillet_edge(&with_boss, e1, r_fil, &cfg).unwrap();

        // Chamfer opposite corner (-w/2, d/2, z in [h1+h2, h1+h2+h]) -> touches BossWall(2) and BossWall(3)
        let e2 = filleted
            .select_edge(&EdgePredicate::AxisAlignedThrough {
                axis: Axis::Z,
                coord_a: -w / 2.0,
                coord_b: d / 2.0,
                tol: 1e-6,
            })
            .unwrap();
        let c_cham = 1.5;
        let finished = chamfer_edge(&filleted, e2, c_cham, &cfg).unwrap();

        let mp = finished.mass_properties().unwrap();
        let exp_vol = PI * r1 * r1 * h1
            + PI * r2 * r2 * h2
            + w * d * h
            - (1.0 - PI / 4.0) * r_fil * r_fil * h
            - 0.5 * c_cham * c_cham * h;
        let exp_area = 2.0 * PI * r1 * r1
            + 2.0 * PI * r1 * h1
            + 2.0 * PI * r2 * h2
            + 2.0 * (w + d) * h
            + (PI / 2.0 - 2.0) * r_fil * h
            + (2.0_f64.sqrt() - 2.0) * c_cham * h;

        assert!(
            (mp.volume_mm3 - exp_vol).abs() < 1e-7,
            "vol {} != {exp_vol}",
            mp.volume_mm3
        );
        assert!(
            (mp.surface_area_mm2 - exp_area).abs() < 1e-7,
            "area {} != {exp_area}",
            mp.surface_area_mm2
        );

        // Full STEP round-trip including inner hole loops (FACE_BOUND)
        let step_text = crate::step::export_step_solid(&finished, &cfg).unwrap();
        let re = crate::step::import_step_solid(&step_text, &cfg).unwrap();
        let rmp = re.solid.mass_properties().unwrap();
        assert!((rmp.volume_mm3 - exp_vol).abs() < 1e-7);
        assert!((rmp.surface_area_mm2 - exp_area).abs() < 1e-7);
    }
}
