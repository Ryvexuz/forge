use std::collections::{BTreeMap, BTreeSet};

use brep_kernel::brep::{Edge, EdgeHandle, Face, FaceHandle, SketchPlaneFrame, Solid, TopoRole};
use brep_kernel::config::BrepConfig;
use brep_kernel::fillet::{chamfer_edge, fillet_edge};

use crate::constrained_sketch::{ConstrainedSketchSpec, solve_constrained_sketch_on_frame};
use crate::model::{
    DimensionAxis, FeatureId, FeatureKind, FeatureNode, SemanticRef, SketchConstraint, SketchPlane,
    SketchSpec,
};
use crate::settings::{ParametricConfig, ParametricError};

#[derive(Debug, Clone, PartialEq)]
pub struct SolvedSketch {
    pub plane_frame: SketchPlaneFrame,
    pub profile_ccw: Vec<[f64; 2]>,
    pub segment_tags: Vec<u32>,
    pub solved_points: BTreeMap<u32, [f64; 2]>,
}

#[derive(Debug, Clone)]
pub enum FeatureOutput {
    Sketch(SolvedSketch),
    Solid(Solid),
}

pub fn solve_sketch(
    spec: &SketchSpec,
    parent_solids: &BTreeMap<FeatureId, Solid>,
    requester_id: FeatureId,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<SolvedSketch, ParametricError> {
    let plane_frame = match &spec.plane {
        SketchPlane::XY => SketchPlaneFrame::xy(),
        SketchPlane::XZ => SketchPlaneFrame::xz(),
        SketchPlane::YZ => SketchPlaneFrame::yz(),
        SketchPlane::OnParentFace { parent, face } => {
            let parent_solid =
                parent_solids
                    .get(parent)
                    .ok_or(ParametricError::DanglingDependency {
                        feature_id: requester_id.0,
                        missing_parent: parent.0,
                    })?;
            let fh = resolve_semantic_face(parent_solid, face, requester_id)?;
            let f = parent_solid.face(fh)?;
            SketchPlaneFrame::from_plane_face(f)?
        }
    };

    solve_sketch_on_frame(spec, plane_frame, config, brep_config)
}

/// Solves a [`ConstrainedSketchSpec`] on its (possibly face-attached) plane for the native
/// B-rep evaluation path.
pub fn solve_constrained_sketch(
    spec: &ConstrainedSketchSpec,
    parent_solids: &BTreeMap<FeatureId, Solid>,
    requester_id: FeatureId,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<SolvedSketch, ParametricError> {
    let plane_frame = match &spec.plane {
        SketchPlane::XY => SketchPlaneFrame::xy(),
        SketchPlane::XZ => SketchPlaneFrame::xz(),
        SketchPlane::YZ => SketchPlaneFrame::yz(),
        SketchPlane::OnParentFace { parent, face } => {
            let parent_solid =
                parent_solids
                    .get(parent)
                    .ok_or(ParametricError::DanglingDependency {
                        feature_id: requester_id.0,
                        missing_parent: parent.0,
                    })?;
            let fh = resolve_semantic_face(parent_solid, face, requester_id)?;
            let f = parent_solid.face(fh)?;
            SketchPlaneFrame::from_plane_face(f)?
        }
    };
    solve_constrained_sketch_on_frame(spec, plane_frame, config, brep_config)
}

pub(crate) fn solve_sketch_on_frame(
    spec: &SketchSpec,
    plane_frame: SketchPlaneFrame,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<SolvedSketch, ParametricError> {
    let n_pts = spec.points.len();
    let n_vars = n_pts * 2;
    let mut pt_index: BTreeMap<u32, usize> = BTreeMap::new();
    let mut x = Vec::with_capacity(n_vars);
    for (idx, pt) in spec.points.iter().enumerate() {
        if pt_index.insert(pt.id, idx).is_some() {
            return Err(ParametricError::duplicate_id(
                "sketch point",
                pt.id.to_string(),
            ));
        }
        x.push(config.validate_coord(pt.x, "sketch.init.x")?);
        x.push(config.validate_coord(pt.y, "sketch.init.y")?);
    }

    let n_eqs = count_constraint_equations(&spec.constraints);
    if n_eqs < n_vars {
        return Err(ParametricError::sketch_solve_failed(format!(
            "under-constrained sketch: {n_eqs} scalar equations < {n_vars} degrees of freedom"
        )));
    }

    let mut converged = false;
    for _iter in 0..config.max_sketch_iterations {
        let (r, j) = evaluate_constraints(spec, &pt_index, &x, n_eqs, n_vars)?;
        let res_inf = r.iter().fold(0.0_f64, |acc, &v| acc.max(v.abs()));

        // Always verify Jacobian column rank via dense Householder QR before accepting!
        let dx = householder_qr_solve(&j, &r, n_eqs, n_vars, config.sketch_rank_tol)?;

        if res_inf <= config.sketch_residual_tol {
            converged = true;
            break;
        }

        let res_norm2 = dot_vec(&r, &r);
        let dx_inf = dx.iter().fold(0.0_f64, |acc, &v| acc.max(v.abs()));
        if !dx_inf.is_finite() {
            return Err(ParametricError::sketch_solve_failed(
                "non-finite Gauss-Newton step",
            ));
        }

        let mut accepted = false;
        let mut alpha = 1.0_f64;
        for _ls in 0..8 {
            let mut x_try = Vec::with_capacity(n_vars);
            for k in 0..n_vars {
                let v = x[k] + alpha * dx[k];
                if !v.is_finite() {
                    return Err(ParametricError::sketch_solve_failed(
                        "non-finite candidate coordinates during line search",
                    ));
                }
                x_try.push(v);
            }
            if let Ok((r_try, _)) = evaluate_constraints(spec, &pt_index, &x_try, n_eqs, n_vars) {
                let norm2_try = dot_vec(&r_try, &r_try);
                if norm2_try <= res_norm2 + 1e-24 || dx_inf < 1e-14 {
                    x = x_try;
                    accepted = true;
                    break;
                }
            }
            alpha *= 0.5;
        }
        if !accepted {
            return Err(ParametricError::sketch_solve_failed(format!(
                "Gauss-Newton line search failed to decrease residual (||r||_inf={res_inf:.3e})"
            )));
        }
    }

    if !converged {
        let (r_final, _) = evaluate_constraints(spec, &pt_index, &x, n_eqs, n_vars)?;
        let res_inf = r_final.iter().fold(0.0_f64, |acc, &v| acc.max(v.abs()));
        if res_inf > config.sketch_residual_tol {
            return Err(ParametricError::sketch_solve_failed(format!(
                "sketch solver did not converge within {} iterations (||r||_inf={res_inf:.3e} > tol={:.3e})",
                config.max_sketch_iterations, config.sketch_residual_tol
            )));
        }
        // Final rank verification
        let (_, j_final) = evaluate_constraints(spec, &pt_index, &x, n_eqs, n_vars)?;
        let _ = householder_qr_solve(&j_final, &r_final, n_eqs, n_vars, config.sketch_rank_tol)?;
    }

    let mut solved_points = BTreeMap::new();
    for (idx, pt) in spec.points.iter().enumerate() {
        let px = config.validate_coord(x[2 * idx], "sketch.solved.x")?;
        let py = config.validate_coord(x[2 * idx + 1], "sketch.solved.y")?;
        solved_points.insert(pt.id, [px, py]);
    }

    let mut profile_ccw = Vec::with_capacity(spec.segments.len());
    let mut segment_tags = Vec::with_capacity(spec.segments.len());
    for seg in &spec.segments {
        let p = solved_points.get(&seg.start).ok_or_else(|| {
            ParametricError::sketch_solve_failed("segment references missing point")
        })?;
        profile_ccw.push(*p);
        segment_tags.push(seg.id);
    }

    validate_solved_ccw_polygon(&profile_ccw, config, brep_config)?;

    Ok(SolvedSketch {
        plane_frame,
        profile_ccw,
        segment_tags,
        solved_points,
    })
}

fn count_constraint_equations(constraints: &[SketchConstraint]) -> usize {
    constraints
        .iter()
        .map(|c| match c {
            SketchConstraint::FixedPoint { .. } | SketchConstraint::Coincident { .. } => 2,
            SketchConstraint::Horizontal { .. }
            | SketchConstraint::Vertical { .. }
            | SketchConstraint::DistanceX { .. }
            | SketchConstraint::DistanceY { .. }
            | SketchConstraint::Distance { .. }
            | SketchConstraint::NamedDimension { .. } => 1,
        })
        .sum()
}

fn evaluate_constraints(
    spec: &SketchSpec,
    pt_index: &BTreeMap<u32, usize>,
    x: &[f64],
    n_eqs: usize,
    n_vars: usize,
) -> Result<(Vec<f64>, Vec<f64>), ParametricError> {
    let mut r = vec![0.0; n_eqs];
    // Column-major or row-major? We use row-major j[row * n_vars + col].
    let mut j = vec![0.0; n_eqs * n_vars];
    let mut row = 0usize;

    let get_idx = |pid: u32| -> Result<usize, ParametricError> {
        pt_index.get(&pid).copied().ok_or_else(|| {
            ParametricError::invalid_input("sketch.constraint", format!("unknown point {pid}"))
        })
    };

    for c in &spec.constraints {
        match c {
            SketchConstraint::FixedPoint {
                point,
                x: tx,
                y: ty,
            } => {
                let idx = get_idx(*point)?;
                r[row] = x[2 * idx] - *tx;
                j[row * n_vars + 2 * idx] = 1.0;
                row += 1;

                r[row] = x[2 * idx + 1] - *ty;
                j[row * n_vars + 2 * idx + 1] = 1.0;
                row += 1;
            }
            SketchConstraint::Coincident { p1, p2 } => {
                let i1 = get_idx(*p1)?;
                let i2 = get_idx(*p2)?;
                r[row] = x[2 * i1] - x[2 * i2];
                j[row * n_vars + 2 * i1] = 1.0;
                j[row * n_vars + 2 * i2] = -1.0;
                row += 1;

                r[row] = x[2 * i1 + 1] - x[2 * i2 + 1];
                j[row * n_vars + 2 * i1 + 1] = 1.0;
                j[row * n_vars + 2 * i2 + 1] = -1.0;
                row += 1;
            }
            SketchConstraint::Horizontal { p1, p2 } => {
                let i1 = get_idx(*p1)?;
                let i2 = get_idx(*p2)?;
                r[row] = x[2 * i2 + 1] - x[2 * i1 + 1];
                j[row * n_vars + 2 * i1 + 1] = -1.0;
                j[row * n_vars + 2 * i2 + 1] = 1.0;
                row += 1;
            }
            SketchConstraint::Vertical { p1, p2 } => {
                let i1 = get_idx(*p1)?;
                let i2 = get_idx(*p2)?;
                r[row] = x[2 * i2] - x[2 * i1];
                j[row * n_vars + 2 * i1] = -1.0;
                j[row * n_vars + 2 * i2] = 1.0;
                row += 1;
            }
            SketchConstraint::DistanceX { p1, p2, value_mm } => {
                let i1 = get_idx(*p1)?;
                let i2 = get_idx(*p2)?;
                r[row] = (x[2 * i2] - x[2 * i1]) - *value_mm;
                j[row * n_vars + 2 * i1] = -1.0;
                j[row * n_vars + 2 * i2] = 1.0;
                row += 1;
            }
            SketchConstraint::DistanceY { p1, p2, value_mm } => {
                let i1 = get_idx(*p1)?;
                let i2 = get_idx(*p2)?;
                r[row] = (x[2 * i2 + 1] - x[2 * i1 + 1]) - *value_mm;
                j[row * n_vars + 2 * i1 + 1] = -1.0;
                j[row * n_vars + 2 * i2 + 1] = 1.0;
                row += 1;
            }
            SketchConstraint::Distance { p1, p2, value_mm } => {
                eval_euclid_row(
                    *p1, *p2, *value_mm, &get_idx, x, &mut r, &mut j, row, n_vars,
                )?;
                row += 1;
            }
            SketchConstraint::NamedDimension {
                p1,
                p2,
                axis,
                value_mm,
                ..
            } => {
                match axis {
                    DimensionAxis::X => {
                        let i1 = get_idx(*p1)?;
                        let i2 = get_idx(*p2)?;
                        r[row] = (x[2 * i2] - x[2 * i1]) - *value_mm;
                        j[row * n_vars + 2 * i1] = -1.0;
                        j[row * n_vars + 2 * i2] = 1.0;
                    }
                    DimensionAxis::Y => {
                        let i1 = get_idx(*p1)?;
                        let i2 = get_idx(*p2)?;
                        r[row] = (x[2 * i2 + 1] - x[2 * i1 + 1]) - *value_mm;
                        j[row * n_vars + 2 * i1 + 1] = -1.0;
                        j[row * n_vars + 2 * i2 + 1] = 1.0;
                    }
                    DimensionAxis::Euclidean => {
                        eval_euclid_row(
                            *p1, *p2, *value_mm, &get_idx, x, &mut r, &mut j, row, n_vars,
                        )?;
                    }
                }
                row += 1;
            }
        }
    }

    Ok((r, j))
}

#[allow(clippy::too_many_arguments)]
fn eval_euclid_row<F>(
    p1: u32,
    p2: u32,
    value_mm: f64,
    get_idx: &F,
    x: &[f64],
    r: &mut [f64],
    j: &mut [f64],
    row: usize,
    n_vars: usize,
) -> Result<(), ParametricError>
where
    F: Fn(u32) -> Result<usize, ParametricError>,
{
    let i1 = get_idx(p1)?;
    let i2 = get_idx(p2)?;
    let dx = x[2 * i2] - x[2 * i1];
    let dy = x[2 * i2 + 1] - x[2 * i1 + 1];
    let dist = (dx * dx + dy * dy).sqrt();
    if !dist.is_finite() || dist <= 1e-12 {
        return Err(ParametricError::sketch_solve_failed(format!(
            "zero distance between points {p1} and {p2} during Euclidean constraint evaluation"
        )));
    }
    let ux = dx / dist;
    let uy = dy / dist;
    r[row] = dist - value_mm;
    j[row * n_vars + 2 * i1] = -ux;
    j[row * n_vars + 2 * i1 + 1] = -uy;
    j[row * n_vars + 2 * i2] = ux;
    j[row * n_vars + 2 * i2 + 1] = uy;
    Ok(())
}

/// Solves min ||J * dx + r||_2 via dense Householder QR decomposition of J (m x n, m >= n).
fn householder_qr_solve(
    j_row_major: &[f64],
    r: &[f64],
    m: usize,
    n: usize,
    rank_tol: f64,
) -> Result<Vec<f64>, ParametricError> {
    if m < n {
        return Err(ParametricError::sketch_solve_failed(
            "under-constrained system (rows < cols)",
        ));
    }
    let mut a = j_row_major.to_vec();
    let mut b: Vec<f64> = r.iter().map(|&v| -v).collect();

    for k in 0..n {
        let mut norm_sq = 0.0_f64;
        for i in k..m {
            let v = a[i * n + k];
            norm_sq += v * v;
        }
        let sigma = norm_sq.sqrt();
        if !sigma.is_finite() || sigma <= rank_tol {
            return Err(ParametricError::sketch_solve_failed(format!(
                "rank-deficient constraint Jacobian at column {k} (|R[{k},{k}]|={sigma:.3e} <= rank_tol={rank_tol:.3e})"
            )));
        }

        let alpha = if a[k * n + k] >= 0.0 { -sigma } else { sigma };
        let v0 = a[k * n + k] - alpha;
        let mut v = vec![0.0; m - k];
        v[0] = v0;
        let mut v_norm_sq = v0 * v0;
        for i in (k + 1)..m {
            let val = a[i * n + k];
            v[i - k] = val;
            v_norm_sq += val * val;
        }

        if v_norm_sq > 0.0 {
            let beta = 2.0 / v_norm_sq;
            // Apply (I - beta * v * v^T) to columns k..n of A
            for col in k..n {
                let mut dot = 0.0;
                for (off, &vi) in v.iter().enumerate() {
                    dot += vi * a[(k + off) * n + col];
                }
                let scale = beta * dot;
                for (off, &vi) in v.iter().enumerate() {
                    a[(k + off) * n + col] -= scale * vi;
                }
            }
            // Apply (I - beta * v * v^T) to b
            let mut dot_b = 0.0;
            for (off, &vi) in v.iter().enumerate() {
                dot_b += vi * b[k + off];
            }
            let scale_b = beta * dot_b;
            for (off, &vi) in v.iter().enumerate() {
                b[k + off] -= scale_b * vi;
            }
        }
    }

    // Back-substitution on R[0..n, 0..n] * dx = b[0..n]
    let mut dx = vec![0.0; n];
    for k in (0..n).rev() {
        let diag = a[k * n + k];
        if !diag.is_finite() || diag.abs() <= rank_tol {
            return Err(ParametricError::sketch_solve_failed(format!(
                "singular upper triangular factor R[{k},{k}]={diag:.3e}"
            )));
        }
        let mut sum = b[k];
        for col in (k + 1)..n {
            sum -= a[k * n + col] * dx[col];
        }
        dx[k] = sum / diag;
    }

    Ok(dx)
}

fn dot_vec(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

pub(crate) fn validate_solved_ccw_polygon(
    pts: &[[f64; 2]],
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<(), ParametricError> {
    let n = pts.len();
    if n < 3 {
        return Err(ParametricError::sketch_solve_failed(
            "solved profile has < 3 vertices",
        ));
    }
    for (i, &p) in pts.iter().enumerate() {
        let _ = config.validate_coord(p[0], &format!("solved_profile[{i}][0]"))?;
        let _ = config.validate_coord(p[1], &format!("solved_profile[{i}][1]"))?;
    }
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        if !len.is_finite() || len < brep_config.length_min_mm {
            return Err(ParametricError::sketch_solve_failed(format!(
                "solved segment {i} length {len} < length_min_mm {}",
                brep_config.length_min_mm
            )));
        }
    }
    for i in 0..n {
        let a1 = pts[i];
        let a2 = pts[(i + 1) % n];
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let b1 = pts[j];
            let b2 = pts[(j + 1) % n];
            if segments_intersect_2d(a1, a2, b1, b2) {
                return Err(ParametricError::sketch_solve_failed(format!(
                    "solved sketch profile self-intersects between segments {i} and {j}"
                )));
            }
        }
    }

    let mut signed_area = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        signed_area += a[0] * b[1] - b[0] * a[1];
    }
    signed_area *= 0.5;
    if !signed_area.is_finite() || signed_area <= 1e-9 {
        return Err(ParametricError::sketch_solve_failed(format!(
            "solved sketch profile must be strictly CCW with positive area, got {signed_area}"
        )));
    }
    Ok(())
}

fn segments_intersect_2d(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> bool {
    let orient = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> f64 {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    let o1 = orient(a1, a2, b1);
    let o2 = orient(a1, a2, b2);
    let o3 = orient(b1, b2, a1);
    let o4 = orient(b1, b2, a2);

    if (o1 > 1e-12 && o2 < -1e-12 || o1 < -1e-12 && o2 > 1e-12)
        && (o3 > 1e-12 && o4 < -1e-12 || o3 < -1e-12 && o4 > 1e-12)
    {
        return true;
    }
    let on_seg = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| -> bool {
        q[0] >= p[0].min(r[0]) - 1e-12
            && q[0] <= p[0].max(r[0]) + 1e-12
            && q[1] >= p[1].min(r[1]) - 1e-12
            && q[1] <= p[1].max(r[1]) + 1e-12
    };
    (o1.abs() <= 1e-12 && on_seg(a1, b1, a2))
        || (o2.abs() <= 1e-12 && on_seg(a1, b2, a2))
        || (o3.abs() <= 1e-12 && on_seg(b1, a1, b2))
        || (o4.abs() <= 1e-12 && on_seg(b1, a2, b2))
}

pub fn resolve_semantic_face(
    solid: &Solid,
    sem_ref: &SemanticRef,
    requester_feature_id: FeatureId,
) -> Result<FaceHandle, ParametricError> {
    let SemanticRef::FaceByProvenance {
        owner_feature,
        role,
        local_id,
    } = sem_ref
    else {
        return Err(ParametricError::invalid_input(
            "semantic_face",
            format!("expected FaceByProvenance, got {}", sem_ref.describe()),
        ));
    };

    let mut matches = Vec::new();
    for face in solid.faces() {
        if let Some(tag) = face.tag
            && tag.feature_id == owner_feature.0
            && tag.role == *role
            && tag.local_id == *local_id
        {
            matches.push(solid.face_handle(face.id));
        }
    }

    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(ParametricError::missing_reference(
            requester_feature_id.0,
            sem_ref.describe(),
        )),
        n => Err(ParametricError::ambiguous_reference(
            requester_feature_id.0,
            sem_ref.describe(),
            n,
        )),
    }
}

pub fn resolve_semantic_edge(
    solid: &Solid,
    sem_ref: &SemanticRef,
    requester_feature_id: FeatureId,
) -> Result<EdgeHandle, ParametricError> {
    match sem_ref {
        SemanticRef::EdgeByProvenance {
            owner_feature,
            role,
            local_id,
        } => {
            let mut matches = Vec::new();
            for edge in solid.edges() {
                if let Some(tag) = edge.tag
                    && tag.feature_id == owner_feature.0
                    && tag.role == *role
                    && tag.local_id == *local_id
                {
                    matches.push(solid.edge_handle(edge.id));
                }
            }
            match matches.len() {
                1 => Ok(matches[0]),
                0 => Err(ParametricError::missing_reference(
                    requester_feature_id.0,
                    sem_ref.describe(),
                )),
                n => Err(ParametricError::ambiguous_reference(
                    requester_feature_id.0,
                    sem_ref.describe(),
                    n,
                )),
            }
        }
        SemanticRef::EdgeBySharedFaces {
            face_a,
            face_b,
            tag,
        } => {
            let fh_a = resolve_semantic_face(solid, face_a, requester_feature_id)?;
            let fh_b = resolve_semantic_face(solid, face_b, requester_feature_id)?;
            if fh_a.face_id == fh_b.face_id {
                return Err(ParametricError::invalid_input(
                    "semantic_edge",
                    "EdgeBySharedFaces resolved both endpoints to the same face",
                ));
            }
            let fa = solid.face(fh_a)?;
            let fb = solid.face(fh_b)?;

            let edges_a: BTreeSet<_> = fa
                .all_loops()
                .flat_map(|lp| lp.edges.iter().map(|oe| oe.edge_id))
                .collect();
            let edges_b: BTreeSet<_> = fb
                .all_loops()
                .flat_map(|lp| lp.edges.iter().map(|oe| oe.edge_id))
                .collect();

            let shared_ids: Vec<_> = edges_a.intersection(&edges_b).copied().collect();
            let mut matches = Vec::new();
            for eid in shared_ids {
                let eh = solid.edge_handle(eid);
                let edge = solid.edge(eh)?;
                if let Some(expected_local_id) = tag {
                    if edge.tag.is_some_and(|st| st.local_id == *expected_local_id) {
                        matches.push(eh);
                    }
                } else {
                    matches.push(eh);
                }
            }

            match matches.len() {
                1 => Ok(matches[0]),
                0 => Err(ParametricError::missing_reference(
                    requester_feature_id.0,
                    sem_ref.describe(),
                )),
                n => Err(ParametricError::ambiguous_reference(
                    requester_feature_id.0,
                    sem_ref.describe(),
                    n,
                )),
            }
        }
        SemanticRef::FaceByProvenance { .. } => Err(ParametricError::invalid_input(
            "semantic_edge",
            format!("expected edge SemanticRef, got {}", sem_ref.describe()),
        )),
    }
}

pub fn execute_feature(
    node: &FeatureNode,
    solved_sketches: &BTreeMap<FeatureId, SolvedSketch>,
    parent_solids: &BTreeMap<FeatureId, Solid>,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<FeatureOutput, ParametricError> {
    node.validate(config)?;

    match &node.kind {
        FeatureKind::Sketch(spec) => {
            let solved = solve_sketch(spec, parent_solids, node.id, config, brep_config)?;
            Ok(FeatureOutput::Sketch(solved))
        }
        FeatureKind::ConstrainedSketch(spec) => {
            let solved =
                solve_constrained_sketch(spec, parent_solids, node.id, config, brep_config)?;
            Ok(FeatureOutput::Sketch(solved))
        }
        FeatureKind::Extrude(spec) => {
            let solved =
                solved_sketches
                    .get(&spec.sketch)
                    .ok_or(ParametricError::DanglingDependency {
                        feature_id: node.id.0,
                        missing_parent: spec.sketch.0,
                    })?;
            let solid = match (&spec.base_solid, &spec.attach_face) {
                (None, None) => Solid::extrude_profile_on_plane(
                    solved.plane_frame,
                    &solved.profile_ccw,
                    spec.height_mm,
                    spec.direction_sign,
                    node.id.0,
                    brep_config,
                )?,
                (Some(base_id), Some(face_ref)) => {
                    let parent =
                        parent_solids
                            .get(base_id)
                            .ok_or(ParametricError::DanglingDependency {
                                feature_id: node.id.0,
                                missing_parent: base_id.0,
                            })?;
                    let fh = resolve_semantic_face(parent, face_ref, node.id)?;
                    Solid::attach_extrude_boss(
                        parent,
                        fh,
                        &solved.profile_ccw,
                        spec.height_mm,
                        node.id.0,
                        brep_config,
                    )?
                }
                _ => {
                    return Err(ParametricError::invalid_input(
                        "extrude",
                        "inconsistent base_solid/attach_face pairing",
                    ));
                }
            };
            validate_solid_output(&solid, config, brep_config)?;
            Ok(FeatureOutput::Solid(solid))
        }
        FeatureKind::Revolve(spec) => {
            let solved =
                solved_sketches
                    .get(&spec.sketch)
                    .ok_or(ParametricError::DanglingDependency {
                        feature_id: node.id.0,
                        missing_parent: spec.sketch.0,
                    })?;
            let solid = Solid::revolve_profile_rz(
                &solved.profile_ccw,
                spec.axis_origin,
                spec.axis_dir,
                spec.angle_deg,
                node.id.0,
                brep_config,
            )?;
            validate_solid_output(&solid, config, brep_config)?;
            Ok(FeatureOutput::Solid(solid))
        }
        FeatureKind::Fillet(spec) => {
            let target = parent_solids.get(&spec.target_solid).ok_or(
                ParametricError::DanglingDependency {
                    feature_id: node.id.0,
                    missing_parent: spec.target_solid.0,
                },
            )?;
            let eh = resolve_semantic_edge(target, &spec.edge, node.id)?;
            let raw_solid = fillet_edge(target, eh, spec.radius_mm, brep_config)?;
            let solid = stamp_transition_feature_id(&raw_solid, node.id, brep_config)?;
            validate_solid_output(&solid, config, brep_config)?;
            Ok(FeatureOutput::Solid(solid))
        }
        FeatureKind::Chamfer(spec) => {
            let target = parent_solids.get(&spec.target_solid).ok_or(
                ParametricError::DanglingDependency {
                    feature_id: node.id.0,
                    missing_parent: spec.target_solid.0,
                },
            )?;
            let eh = resolve_semantic_edge(target, &spec.edge, node.id)?;
            let raw_solid = chamfer_edge(target, eh, spec.distance_mm, brep_config)?;
            let solid = stamp_transition_feature_id(&raw_solid, node.id, brep_config)?;
            validate_solid_output(&solid, config, brep_config)?;
            Ok(FeatureOutput::Solid(solid))
        }
        FeatureKind::CircleSketch(_)
        | FeatureKind::ProfileSketch(_)
        | FeatureKind::ExtrudeCut(_)
        | FeatureKind::Boolean(_)
        | FeatureKind::Hole(_)
        | FeatureKind::FilletSet(_) => Err(ParametricError::geometry(format!(
            "feature {} requires OCCT evaluation (`evaluate_document_occt` / `OcctPartSession`)",
            node.id.0
        ))),
    }
}

fn stamp_transition_feature_id(
    solid: &Solid,
    feature_id: FeatureId,
    brep_config: &BrepConfig,
) -> Result<Solid, ParametricError> {
    let vertices = solid.vertices().to_vec();
    let mut edges: Vec<Edge> = solid.edges().to_vec();
    let mut faces: Vec<Face> = solid.faces().to_vec();

    for e in &mut edges {
        if let Some(tag) = &mut e.tag
            && tag.feature_id == 0
            && matches!(tag.role, TopoRole::FilletCyl(_) | TopoRole::ChamferBevel(_))
        {
            tag.feature_id = feature_id.0;
        }
    }
    for f in &mut faces {
        if let Some(tag) = &mut f.tag
            && tag.feature_id == 0
            && matches!(tag.role, TopoRole::FilletCyl(_) | TopoRole::ChamferBevel(_))
        {
            tag.feature_id = feature_id.0;
        }
    }

    Solid::from_parts(
        solid.id(),
        solid.generation(),
        vertices,
        edges,
        faces,
        brep_config,
    )
    .map_err(ParametricError::from)
}

pub fn validate_solid_output(
    solid: &Solid,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<(), ParametricError> {
    solid.validate(brep_config)?;
    let mp = solid.mass_properties()?;
    if !mp.volume_mm3.is_finite()
        || !mp.surface_area_mm2.is_finite()
        || mp.volume_mm3 <= 0.0
        || mp.surface_area_mm2 <= 0.0
    {
        return Err(ParametricError::geometry(format!(
            "invalid solid mass properties: vol={}, area={}",
            mp.volume_mm3, mp.surface_area_mm2
        )));
    }
    for c in mp.centroid_mm {
        let _ = config.validate_coord(c, "solid.centroid")?;
    }
    let bb = solid.bounds()?;
    for c in bb.min.into_iter().chain(bb.max) {
        let _ = config.validate_coord(c, "solid.bounds")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SketchPoint, SketchSegment};
    use std::path::PathBuf;

    fn test_configs() -> (ParametricConfig, BrepConfig) {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let pc = ParametricConfig::load_from_crate_dir(&crate_dir).unwrap();
        let bc = pc.to_brep_config().unwrap();
        (pc, bc)
    }

    #[test]
    fn sketch_solver_solves_euclidean_and_rejects_under_and_over_constrained() {
        let (pc, bc) = test_configs();
        let empty_solids = BTreeMap::new();

        // Valid 3-4-5 right triangle with Euclidean hypotenuse constraint starting from perturbed guess
        let valid_tri = SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: 0.2,
                    y: -0.1,
                },
                SketchPoint {
                    id: 1,
                    x: 2.5,
                    y: 0.3,
                },
                SketchPoint {
                    id: 2,
                    x: 0.4,
                    y: 3.1,
                },
            ],
            segments: vec![
                SketchSegment {
                    id: 0,
                    start: 0,
                    end: 1,
                },
                SketchSegment {
                    id: 1,
                    start: 1,
                    end: 2,
                },
                SketchSegment {
                    id: 2,
                    start: 2,
                    end: 0,
                },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "base".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: 3.0,
                },
                SketchConstraint::Vertical { p1: 0, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "hyp".into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Euclidean,
                    value_mm: 5.0,
                },
            ],
        };
        let solved = solve_sketch(&valid_tri, &empty_solids, FeatureId(1), &pc, &bc).unwrap();
        assert!((solved.solved_points[&1][0] - 3.0).abs() < 1e-10);
        assert!((solved.solved_points[&2][1] - 4.0).abs() < 1e-10);

        // Under-constrained (missing hyp) must fail even if initial coordinates happen to match
        let mut under = valid_tri.clone();
        under.points[0] = SketchPoint {
            id: 0,
            x: 0.0,
            y: 0.0,
        };
        under.points[1] = SketchPoint {
            id: 1,
            x: 3.0,
            y: 0.0,
        };
        under.points[2] = SketchPoint {
            id: 2,
            x: 0.0,
            y: 4.0,
        };
        under.constraints.pop();
        assert!(matches!(
            solve_sketch(&under, &empty_solids, FeatureId(1), &pc, &bc),
            Err(ParametricError::SketchSolveFailed { .. })
        ));

        // Redundant rank-deficient (6 equations with duplicate Horizontal) -> still full column rank?
        // Actually if we drop Vertical(0,2) and add duplicate Horizontal(0,1), 6 eqs but rank 5 < 6!
        let mut rank_def = valid_tri.clone();
        rank_def.constraints[3] = SketchConstraint::Horizontal { p1: 0, p2: 1 };
        assert!(matches!(
            solve_sketch(&rank_def, &empty_solids, FeatureId(1), &pc, &bc),
            Err(ParametricError::SketchSolveFailed { .. })
        ));

        // Over-constrained incompatible (add DistanceY(0, 2, 10.0) conflicting with hyp=5, base=3)
        let mut over_bad = valid_tri;
        over_bad.constraints.push(SketchConstraint::DistanceY {
            p1: 0,
            p2: 2,
            value_mm: 10.0,
        });
        assert!(matches!(
            solve_sketch(&over_bad, &empty_solids, FeatureId(1), &pc, &bc),
            Err(ParametricError::SketchSolveFailed { .. })
        ));
    }

    #[test]
    fn semantic_ref_is_invariant_under_enumeration_permutation() {
        let (pc, bc) = test_configs();
        let hub = Solid::revolve_profile_rz(
            &[
                [0.0, 0.0],
                [30.0, 0.0],
                [30.0, 10.0],
                [20.0, 10.0],
                [20.0, 22.0],
                [0.0, 22.0],
            ],
            [0.0, 0.0],
            [0.0, 1.0],
            360.0,
            2,
            &bc,
        )
        .unwrap();
        let cap_ref = SemanticRef::FaceByProvenance {
            owner_feature: FeatureId(2),
            role: TopoRole::CapEnd,
            local_id: 0,
        };
        let cap_fh = resolve_semantic_face(&hub, &cap_ref, FeatureId(3)).unwrap();
        let mut boss = Solid::attach_extrude_boss(
            &hub,
            cap_fh,
            &[[-7.0, -6.0], [7.0, -6.0], [7.0, 6.0], [-7.0, 6.0]],
            10.0,
            4,
            &bc,
        )
        .unwrap();

        let edge_ref = SemanticRef::EdgeBySharedFaces {
            face_a: Box::new(SemanticRef::FaceByProvenance {
                owner_feature: FeatureId(4),
                role: TopoRole::BossWall(0),
                local_id: 0,
            }),
            face_b: Box::new(SemanticRef::FaceByProvenance {
                owner_feature: FeatureId(4),
                role: TopoRole::BossWall(1),
                local_id: 1,
            }),
            tag: None,
        };

        let before = resolve_semantic_edge(&boss, &edge_ref, FeatureId(5)).unwrap();
        boss.permute_enumeration_for_test(pc.seed);
        let after = resolve_semantic_edge(&boss, &edge_ref, FeatureId(5)).unwrap();
        assert_eq!(before, after);

        // Missing reference check
        let missing_ref = SemanticRef::FaceByProvenance {
            owner_feature: FeatureId(99),
            role: TopoRole::CapEnd,
            local_id: 0,
        };
        assert!(matches!(
            resolve_semantic_face(&boss, &missing_ref, FeatureId(5)),
            Err(ParametricError::MissingReference { feature_id: 5, .. })
        ));
    }
}
