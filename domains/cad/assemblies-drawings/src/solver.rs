use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f64::consts::FRAC_PI_2;

use crate::assembly::{
    Assembly, CoincidentAlignment, DistanceMode, LocalDatum, Mate, MateKind, PartId, RigidPart,
};
use crate::error::AsmError;
use crate::math::{
    Se3, Vec3, canonical_tangent_basis, check_finite_f64, cross3, dot3, norm3, normalize3,
    orthonormalize_mat3, rodrigues_rotate, scale3, sub3,
};

#[derive(Debug, Clone, PartialEq)]
pub struct SolverOptions {
    pub max_iterations: usize,
    pub residual_tol: f64,    // default <= 1e-6 (e.g. 1e-9, must be <= 1e-6)
    pub rank_tol: f64,        // relative QR threshold, e.g. 1e-9
    pub initial_damping: f64, // Levenberg-Marquardt lambda, e.g. 1e-6
}

impl Default for SolverOptions {
    fn default() -> Self {
        Self {
            max_iterations: 128,
            residual_tol: 1e-9,
            rank_tol: 1e-9,
            initial_damping: 1e-6,
        }
    }
}

impl SolverOptions {
    pub fn validate(&self) -> Result<(), AsmError> {
        if self.max_iterations == 0 {
            return Err(AsmError::InvalidInput {
                context: "SolverOptions".to_string(),
                detail: "max_iterations must be > 0".to_string(),
            });
        }
        let res_tol = check_finite_f64(self.residual_tol, "SolverOptions.residual_tol")?;
        if res_tol <= 0.0 || res_tol > 1e-6 {
            return Err(AsmError::InvalidInput {
                context: "SolverOptions".to_string(),
                detail: format!("residual_tol ({res_tol}) must be in (0.0, 1e-6]"),
            });
        }
        let rank_tol = check_finite_f64(self.rank_tol, "SolverOptions.rank_tol")?;
        if rank_tol <= 0.0 || rank_tol > 1.0 {
            return Err(AsmError::InvalidInput {
                context: "SolverOptions".to_string(),
                detail: format!("rank_tol ({rank_tol}) must be in (0.0, 1.0]"),
            });
        }
        let damping = check_finite_f64(self.initial_damping, "SolverOptions.initial_damping")?;
        if damping <= 0.0 {
            return Err(AsmError::InvalidInput {
                context: "SolverOptions".to_string(),
                detail: format!("initial_damping ({damping}) must be > 0.0"),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SolvedAssembly {
    pub parts: Vec<RigidPart>,
    pub poses: BTreeMap<PartId, Se3>,
    pub residual_inf: f64,
    pub residual_l2: f64,
    pub iterations: usize,
    pub equation_count: usize,
    /// Total rigid-body DOFs of all non-grounded parts (`6 * n_moving_parts`).
    pub moving_dof_count: usize,
}

fn datum_world_frame(
    pose: &Se3,
    datum: &LocalDatum,
    force_ref_basis: bool,
) -> Result<(Vec3, Vec3, Vec3, Vec3), AsmError> {
    let p = pose.transform_point(datum.point);
    let n = normalize3(pose.transform_dir(datum.axis), "world datum axis")?;
    let (u_local, v_local) = if force_ref_basis {
        if let Some(ref_local) = datum.ref_dir {
            let n_l = normalize3(datum.axis, "local datum axis")?;
            let r_l = normalize3(ref_local, "local ref_dir")?;
            let proj = dot3(n_l, r_l);
            let u_l = normalize3(sub3(r_l, scale3(n_l, proj)), "local slider u")?;
            let v_l = normalize3(cross3(n_l, u_l), "local slider v")?;
            (u_l, v_l)
        } else {
            canonical_tangent_basis(datum.axis)?
        }
    } else {
        canonical_tangent_basis(datum.axis)?
    };
    let u = normalize3(pose.transform_dir(u_local), "world datum u")?;
    let v = normalize3(cross3(n, u), "world datum v")?;
    let _ = v_local;
    Ok((p, n, u, v))
}

#[derive(Debug, Clone, Copy)]
struct AlignmentCheck {
    mate_idx: usize,
    dot: f64,
    kick_axis_world: Vec3,
}

type EvalSummary = (Vec<f64>, Vec<AlignmentCheck>, Vec<usize>);

fn eval_single_mate(
    mate: &Mate,
    mate_idx: usize,
    pose_a: &Se3,
    pose_b: &Se3,
    residuals_out: &mut Vec<f64>,
    alignments_out: &mut Vec<AlignmentCheck>,
) -> Result<(), AsmError> {
    match &mate.kind {
        MateKind::Coincident {
            datum_a,
            datum_b,
            alignment,
        } => {
            let (p_a, n_a, u_a, v_a) = datum_world_frame(pose_a, datum_a, false)?;
            let (p_b, n_b, _, _) = datum_world_frame(pose_b, datum_b, false)?;
            let dp = sub3(p_b, p_a);
            residuals_out.push(dot3(dp, n_a));
            residuals_out.push(dot3(n_b, u_a));
            residuals_out.push(dot3(n_b, v_a));
            let s = match alignment {
                CoincidentAlignment::Aligned => 1.0,
                CoincidentAlignment::Opposed => -1.0,
            };
            alignments_out.push(AlignmentCheck {
                mate_idx,
                dot: s * dot3(n_a, n_b),
                kick_axis_world: u_a,
            });
        }
        MateKind::Concentric { datum_a, datum_b } => {
            let (p_a, n_a, u_a, v_a) = datum_world_frame(pose_a, datum_a, false)?;
            let (p_b, n_b, _, _) = datum_world_frame(pose_b, datum_b, false)?;
            let dp = sub3(p_b, p_a);
            residuals_out.push(dot3(dp, u_a));
            residuals_out.push(dot3(dp, v_a));
            residuals_out.push(dot3(n_b, u_a));
            residuals_out.push(dot3(n_b, v_a));
            alignments_out.push(AlignmentCheck {
                mate_idx,
                dot: dot3(n_a, n_b),
                kick_axis_world: u_a,
            });
        }
        MateKind::Distance {
            datum_a,
            datum_b,
            distance_mm,
            mode,
        } => {
            let (p_a, n_a, u_a, v_a) = datum_world_frame(pose_a, datum_a, false)?;
            let (p_b, n_b, _, _) = datum_world_frame(pose_b, datum_b, false)?;
            let dp = sub3(p_b, p_a);
            match mode {
                DistanceMode::PointToPoint => {
                    let dist = norm3(dp);
                    residuals_out.push(dist - *distance_mm);
                }
                DistanceMode::PlaneOffset => {
                    residuals_out.push(dot3(dp, n_a) - *distance_mm);
                    residuals_out.push(dot3(n_b, u_a));
                    residuals_out.push(dot3(n_b, v_a));
                    alignments_out.push(AlignmentCheck {
                        mate_idx,
                        dot: dot3(n_a, n_b),
                        kick_axis_world: u_a,
                    });
                }
            }
        }
        MateKind::Revolute {
            datum_a,
            datum_b,
            angle_rad,
        } => {
            let (p_a, n_a, u_a, v_a) = datum_world_frame(pose_a, datum_a, false)?;
            let (p_b, n_b, _, _) = datum_world_frame(pose_b, datum_b, false)?;
            let dp = sub3(p_b, p_a);
            residuals_out.push(dp[0]);
            residuals_out.push(dp[1]);
            residuals_out.push(dp[2]);
            residuals_out.push(dot3(n_b, u_a));
            residuals_out.push(dot3(n_b, v_a));
            alignments_out.push(AlignmentCheck {
                mate_idx,
                dot: dot3(n_a, n_b),
                kick_axis_world: u_a,
            });
            if let Some(theta) = angle_rad {
                let ref_a_local = datum_a.ref_dir.ok_or_else(|| AsmError::InvalidInput {
                    context: "evaluate_mate_residuals".to_string(),
                    detail: "Revolute with angle_rad requires datum_a.ref_dir".to_string(),
                })?;
                let ref_b_local = datum_b.ref_dir.ok_or_else(|| AsmError::InvalidInput {
                    context: "evaluate_mate_residuals".to_string(),
                    detail: "Revolute with angle_rad requires datum_b.ref_dir".to_string(),
                })?;
                let ref_a = normalize3(pose_a.transform_dir(ref_a_local), "world ref_a")?;
                let ref_b = normalize3(pose_b.transform_dir(ref_b_local), "world ref_b")?;
                let target_ref = normalize3(rodrigues_rotate(ref_a, n_a, *theta), "target_ref")?;
                let perp_target = normalize3(cross3(n_a, target_ref), "perp_target")?;
                residuals_out.push(dot3(ref_b, perp_target));
                alignments_out.push(AlignmentCheck {
                    mate_idx,
                    dot: dot3(ref_b, target_ref),
                    kick_axis_world: n_a,
                });
            }
        }
        MateKind::Slider {
            datum_a,
            datum_b,
            offset_mm,
        } => {
            let use_refs = datum_a.ref_dir.is_some() && datum_b.ref_dir.is_some();
            let (p_a, n_a, u_a, v_a) = datum_world_frame(pose_a, datum_a, use_refs)?;
            let (p_b, n_b, u_b, v_b) = datum_world_frame(pose_b, datum_b, use_refs)?;
            let dp = sub3(p_b, p_a);
            residuals_out.push(dot3(dp, u_a));
            residuals_out.push(dot3(dp, v_a));
            residuals_out.push(dot3(u_b, v_a));
            residuals_out.push(dot3(u_b, n_a));
            residuals_out.push(dot3(v_b, n_a));
            if let Some(s) = offset_mm {
                residuals_out.push(dot3(dp, n_a) - *s);
            }
            alignments_out.push(AlignmentCheck {
                mate_idx,
                dot: dot3(n_a, n_b),
                kick_axis_world: u_a,
            });
            alignments_out.push(AlignmentCheck {
                mate_idx,
                dot: dot3(u_a, u_b),
                kick_axis_world: n_a,
            });
            alignments_out.push(AlignmentCheck {
                mate_idx,
                dot: dot3(v_a, v_b),
                kick_axis_world: n_a,
            });
        }
    }
    Ok(())
}

pub fn evaluate_mate_residuals(
    assembly: &Assembly,
    poses: &BTreeMap<PartId, Se3>,
) -> Result<Vec<f64>, AsmError> {
    let mut part_ids = BTreeSet::new();
    for part in &assembly.parts {
        if !part_ids.insert(part.id) {
            return Err(AsmError::InvalidInput {
                context: "evaluate_mate_residuals".to_string(),
                detail: format!("duplicate PartId({})", part.id.0),
            });
        }
        let pose = poses.get(&part.id).ok_or_else(|| AsmError::InvalidInput {
            context: "evaluate_mate_residuals".to_string(),
            detail: format!("missing pose for PartId({})", part.id.0),
        })?;
        pose.validate()?;
    }

    let mut residuals = Vec::new();
    let mut alignments = Vec::new();
    for (idx, mate) in assembly.mates.iter().enumerate() {
        if mate.part_a == mate.part_b {
            return Err(AsmError::InvalidInput {
                context: "evaluate_mate_residuals".to_string(),
                detail: format!("self-mate on PartId({})", mate.part_a.0),
            });
        }
        mate.kind.validate()?;
        let pose_a = poses
            .get(&mate.part_a)
            .ok_or_else(|| AsmError::InvalidInput {
                context: "evaluate_mate_residuals".to_string(),
                detail: format!("unknown part_a PartId({})", mate.part_a.0),
            })?;
        let pose_b = poses
            .get(&mate.part_b)
            .ok_or_else(|| AsmError::InvalidInput {
                context: "evaluate_mate_residuals".to_string(),
                detail: format!("unknown part_b PartId({})", mate.part_b.0),
            })?;
        eval_single_mate(mate, idx, pose_a, pose_b, &mut residuals, &mut alignments)?;
    }
    Ok(residuals)
}

fn validate_assembly_structure(assembly: &Assembly) -> Result<usize, AsmError> {
    if assembly.parts.is_empty() {
        return Err(AsmError::InvalidInput {
            context: "solve_assembly".to_string(),
            detail: "assembly contains no parts".to_string(),
        });
    }

    let mut id_to_idx: BTreeMap<PartId, usize> = BTreeMap::new();
    for (idx, part) in assembly.parts.iter().enumerate() {
        if part.name.trim().is_empty() {
            return Err(AsmError::InvalidInput {
                context: "solve_assembly".to_string(),
                detail: format!("PartId({}) has empty name", part.id.0),
            });
        }
        part.initial_pose.validate()?;
        part.shape.validate()?;
        if id_to_idx.insert(part.id, idx).is_some() {
            return Err(AsmError::InvalidInput {
                context: "solve_assembly".to_string(),
                detail: format!("duplicate PartId({})", part.id.0),
            });
        }
    }

    let mut mate_ids = BTreeSet::new();
    let n_parts = assembly.parts.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_parts];
    let mut total_eqs = 0usize;

    for mate in &assembly.mates {
        if !mate_ids.insert(mate.id) {
            return Err(AsmError::InvalidInput {
                context: "solve_assembly".to_string(),
                detail: format!("duplicate MateId({})", mate.id.0),
            });
        }
        if mate.part_a == mate.part_b {
            return Err(AsmError::InvalidInput {
                context: "solve_assembly".to_string(),
                detail: format!("self-mate on PartId({})", mate.part_a.0),
            });
        }
        mate.kind.validate()?;
        let &ia = id_to_idx
            .get(&mate.part_a)
            .ok_or_else(|| AsmError::InvalidInput {
                context: "solve_assembly".to_string(),
                detail: format!("unknown part_a PartId({})", mate.part_a.0),
            })?;
        let &ib = id_to_idx
            .get(&mate.part_b)
            .ok_or_else(|| AsmError::InvalidInput {
                context: "solve_assembly".to_string(),
                detail: format!("unknown part_b PartId({})", mate.part_b.0),
            })?;
        adj[ia].push(ib);
        adj[ib].push(ia);
        total_eqs += mate.kind.equation_count();
    }

    // Connected-component check
    let mut visited = vec![false; n_parts];
    let mut comp_id = vec![usize::MAX; n_parts];
    let mut comp_count = 0usize;

    for start in 0..n_parts {
        if visited[start] {
            continue;
        }
        let mut stack = vec![start];
        visited[start] = true;
        let mut has_grounded = false;
        let mut moving_in_comp = 0usize;
        let mut comp_parts = Vec::new();
        while let Some(u) = stack.pop() {
            comp_id[u] = comp_count;
            comp_parts.push(u);
            if assembly.parts[u].grounded {
                has_grounded = true;
            } else {
                moving_in_comp += 1;
            }
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        if moving_in_comp > 0 && !has_grounded {
            return Err(AsmError::UnderConstrainedComponent {
                component_index: comp_count,
                detail: format!(
                    "component {comp_count} has {moving_in_comp} moving part(s) and 0 grounded parts"
                ),
            });
        }
        let mut eqs_in_comp = 0usize;
        for mate in &assembly.mates {
            let ia = id_to_idx[&mate.part_a];
            if comp_id[ia] == comp_count {
                eqs_in_comp += mate.kind.equation_count();
            }
        }
        let dof_in_comp = 6 * moving_in_comp;
        if eqs_in_comp > dof_in_comp {
            return Err(AsmError::OverConstrained {
                detail: format!(
                    "component {comp_count} has {eqs_in_comp} mate equations > {dof_in_comp} moving DOFs"
                ),
            });
        }
        comp_count += 1;
    }

    Ok(total_eqs)
}

fn eval_all_with_alignments(
    assembly: &Assembly,
    poses: &[Se3],
    id_to_idx: &BTreeMap<PartId, usize>,
) -> Result<EvalSummary, AsmError> {
    let mut residuals = Vec::new();
    let mut alignments = Vec::new();
    let mut mate_offsets = Vec::with_capacity(assembly.mates.len() + 1);
    mate_offsets.push(0);
    for (idx, mate) in assembly.mates.iter().enumerate() {
        let ia = id_to_idx[&mate.part_a];
        let ib = id_to_idx[&mate.part_b];
        eval_single_mate(
            mate,
            idx,
            &poses[ia],
            &poses[ib],
            &mut residuals,
            &mut alignments,
        )?;
        mate_offsets.push(residuals.len());
    }
    Ok((residuals, alignments, mate_offsets))
}

fn residual_norms(r: &[f64]) -> (f64, f64) {
    let mut inf = 0.0_f64;
    let mut sq = 0.0_f64;
    for &v in r {
        let av = v.abs();
        if av > inf {
            inf = av;
        }
        sq += v * v;
    }
    (inf, sq.sqrt())
}

fn solve_augmented_qr(
    j_mat: &[f64], // m rows x n cols, row-major
    m: usize,
    n: usize,
    r_vec: &[f64], // len m
    lambda: f64,
) -> Result<Vec<f64>, AsmError> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let rows = m + n;
    let cols = n;
    let mut a = vec![0.0_f64; rows * cols];
    let mut rhs = vec![0.0_f64; rows];
    for row in 0..m {
        rhs[row] = -r_vec[row];
        let src_off = row * cols;
        let dst_off = row * cols;
        a[dst_off..dst_off + cols].copy_from_slice(&j_mat[src_off..src_off + cols]);
    }
    let sqrt_lambda = lambda.sqrt();
    for i in 0..n {
        a[(m + i) * cols + i] = sqrt_lambda;
    }

    // Householder QR on (rows x cols) in-place
    for k in 0..cols {
        let mut norm_sq = 0.0_f64;
        for i in k..rows {
            let v = a[i * cols + k];
            norm_sq += v * v;
        }
        let norm_x = norm_sq.sqrt();
        if norm_x == 0.0 {
            continue;
        }
        let x0 = a[k * cols + k];
        let alpha = if x0 >= 0.0 { -norm_x } else { norm_x };
        let v0 = x0 - alpha;
        let mut v_vec = vec![0.0_f64; rows - k];
        v_vec[0] = v0;
        let mut v_sq = v0 * v0;
        for i in (k + 1)..rows {
            let val = a[i * cols + k];
            v_vec[i - k] = val;
            v_sq += val * val;
        }
        if v_sq == 0.0 {
            continue;
        }
        let beta = 2.0 / v_sq;
        a[k * cols + k] = alpha;
        for i in (k + 1)..rows {
            a[i * cols + k] = 0.0;
        }

        for j in (k + 1)..cols {
            let mut dot = 0.0_f64;
            for i in k..rows {
                dot += v_vec[i - k] * a[i * cols + j];
            }
            let factor = beta * dot;
            for i in k..rows {
                a[i * cols + j] -= factor * v_vec[i - k];
            }
        }

        let mut dot_rhs = 0.0_f64;
        for i in k..rows {
            dot_rhs += v_vec[i - k] * rhs[i];
        }
        let factor_rhs = beta * dot_rhs;
        for i in k..rows {
            rhs[i] -= factor_rhs * v_vec[i - k];
        }
    }

    // Back-substitution on upper-triangular R (n x n)
    let mut delta = vec![0.0_f64; n];
    for i in (0..n).rev() {
        let mut sum = rhs[i];
        for j in (i + 1)..n {
            sum -= a[i * cols + j] * delta[j];
        }
        let diag = a[i * cols + i];
        if diag.abs() < 1e-18 || !diag.is_finite() {
            return Err(AsmError::Unsolvable {
                residual_inf: f64::INFINITY,
                iterations: 0,
                detail: "singular damped normal matrix in LM step".to_string(),
            });
        }
        delta[i] = sum / diag;
    }
    Ok(delta)
}

fn compute_row_rank_qr(j_mat: &[f64], m: usize, n: usize, rank_tol: f64) -> usize {
    if m == 0 || n == 0 {
        return 0;
    }
    // B = J^T (n rows x m cols, row-major)
    let rows = n;
    let cols = m;
    let mut b = vec![0.0_f64; rows * cols];
    for r in 0..m {
        for c in 0..n {
            b[c * cols + r] = j_mat[r * n + c];
        }
    }

    let mut col_norms = vec![0.0_f64; cols];
    let mut max_col_norm = 0.0_f64;
    for j in 0..cols {
        let mut sq = 0.0_f64;
        for i in 0..rows {
            let v = b[i * cols + j];
            sq += v * v;
        }
        let nm = sq.sqrt();
        col_norms[j] = nm;
        if nm > max_col_norm {
            max_col_norm = nm;
        }
    }
    if max_col_norm <= 1e-15 {
        return 0;
    }
    let thresh = rank_tol * max_col_norm;

    let limit = rows.min(cols);
    let mut rank = 0usize;
    for k in 0..limit {
        // Column pivoting
        let mut best_col = k;
        let mut best_norm = -1.0_f64;
        for j in k..cols {
            let mut sq = 0.0_f64;
            for i in k..rows {
                let v = b[i * cols + j];
                sq += v * v;
            }
            let nm = sq.sqrt();
            if nm > best_norm {
                best_norm = nm;
                best_col = j;
            }
        }
        if best_norm <= thresh {
            break;
        }
        if best_col != k {
            for i in 0..rows {
                b.swap(i * cols + k, i * cols + best_col);
            }
        }

        let mut norm_sq = 0.0_f64;
        for i in k..rows {
            let v = b[i * cols + k];
            norm_sq += v * v;
        }
        let norm_x = norm_sq.sqrt();
        if norm_x <= thresh {
            break;
        }

        let x0 = b[k * cols + k];
        let alpha = if x0 >= 0.0 { -norm_x } else { norm_x };
        let v0 = x0 - alpha;
        let mut v_vec = vec![0.0_f64; rows - k];
        v_vec[0] = v0;
        let mut v_sq = v0 * v0;
        for i in (k + 1)..rows {
            let val = b[i * cols + k];
            v_vec[i - k] = val;
            v_sq += val * val;
        }
        if v_sq > 0.0 {
            let beta = 2.0 / v_sq;
            b[k * cols + k] = alpha;
            for i in (k + 1)..rows {
                b[i * cols + k] = 0.0;
            }
            for j in (k + 1)..cols {
                let mut dot = 0.0_f64;
                for i in k..rows {
                    dot += v_vec[i - k] * b[i * cols + j];
                }
                let factor = beta * dot;
                for i in k..rows {
                    b[i * cols + j] -= factor * v_vec[i - k];
                }
            }
        }

        if alpha.abs() <= thresh {
            break;
        }
        rank += 1;
    }

    rank
}

fn compute_jacobian(
    assembly: &Assembly,
    poses: &[Se3],
    id_to_idx: &BTreeMap<PartId, usize>,
    moving_part_indices: &[usize],
    part_to_mates: &[Vec<usize>],
    mate_offsets: &[usize],
    m: usize,
) -> Result<Vec<f64>, AsmError> {
    let k = moving_part_indices.len();
    let n = 6 * k;
    let mut j_mat = vec![0.0_f64; m * n];
    let h = 1e-7_f64;

    for (var_idx, &p_idx) in moving_part_indices.iter().enumerate() {
        let base_pose = poses[p_idx];
        let touching = &part_to_mates[p_idx];
        if touching.is_empty() {
            continue;
        }
        for d in 0..6 {
            let mut twist_p = [0.0_f64; 6];
            let mut twist_m = [0.0_f64; 6];
            twist_p[d] = h;
            twist_m[d] = -h;
            let pose_p = base_pose.compose(&Se3::exp(twist_p)?);
            let pose_m = base_pose.compose(&Se3::exp(twist_m)?);

            let col = 6 * var_idx + d;
            for &mate_idx in touching {
                let mate = &assembly.mates[mate_idx];
                let ia = id_to_idx[&mate.part_a];
                let ib = id_to_idx[&mate.part_b];

                let (pa_p, pb_p) = if ia == p_idx {
                    (&pose_p, &poses[ib])
                } else {
                    (&poses[ia], &pose_p)
                };
                let (pa_m, pb_m) = if ia == p_idx {
                    (&pose_m, &poses[ib])
                } else {
                    (&poses[ia], &pose_m)
                };

                let mut rp = Vec::with_capacity(6);
                let mut rm = Vec::with_capacity(6);
                let mut dummy_align = Vec::with_capacity(3);
                eval_single_mate(mate, mate_idx, pa_p, pb_p, &mut rp, &mut dummy_align)?;
                dummy_align.clear();
                eval_single_mate(mate, mate_idx, pa_m, pb_m, &mut rm, &mut dummy_align)?;

                let row_start = mate_offsets[mate_idx];
                for (local_r, (&vp, &vm)) in rp.iter().zip(rm.iter()).enumerate() {
                    let row = row_start + local_r;
                    j_mat[row * n + col] = (vp - vm) / (2.0 * h);
                }
            }
        }
    }
    Ok(j_mat)
}

fn apply_orthogonal_kick(
    assembly: &Assembly,
    poses: &mut [Se3],
    id_to_idx: &BTreeMap<PartId, usize>,
    check: &AlignmentCheck,
    preferred_target_idx: Option<usize>,
) -> Result<bool, AsmError> {
    let mate = &assembly.mates[check.mate_idx];
    let ia = id_to_idx[&mate.part_a];
    let ib = id_to_idx[&mate.part_b];

    let target_idx = if let Some(pref) = preferred_target_idx {
        if (pref == ia || pref == ib) && !assembly.parts[pref].grounded {
            pref
        } else if !assembly.parts[ib].grounded {
            ib
        } else if !assembly.parts[ia].grounded {
            ia
        } else {
            return Ok(false);
        }
    } else if !assembly.parts[ib].grounded {
        ib
    } else if !assembly.parts[ia].grounded {
        ia
    } else {
        return Ok(false);
    };

    let pivot_local = if target_idx == ib {
        match &mate.kind {
            MateKind::Coincident { datum_b, .. }
            | MateKind::Concentric { datum_b, .. }
            | MateKind::Distance { datum_b, .. }
            | MateKind::Revolute { datum_b, .. }
            | MateKind::Slider { datum_b, .. } => datum_b.point,
        }
    } else {
        match &mate.kind {
            MateKind::Coincident { datum_a, .. }
            | MateKind::Concentric { datum_a, .. }
            | MateKind::Distance { datum_a, .. }
            | MateKind::Revolute { datum_a, .. }
            | MateKind::Slider { datum_a, .. } => datum_a.point,
        }
    };

    let pivot_world = poses[target_idx].transform_point(pivot_local);
    let rot_world = Se3::from_axis_angle(check.kick_axis_world, FRAC_PI_2, [0.0, 0.0, 0.0])?;
    let to_pivot = Se3::from_translation(pivot_world);
    let from_pivot = Se3::from_translation(scale3(pivot_world, -1.0));
    let mut new_pose = to_pivot
        .compose(&rot_world)
        .compose(&from_pivot)
        .compose(&poses[target_idx]);
    new_pose.rotation = orthonormalize_mat3(&new_pose.rotation)?;
    poses[target_idx] = new_pose;
    Ok(true)
}

fn run_lm_core(
    assembly: &Assembly,
    options: &SolverOptions,
) -> Result<(Vec<Se3>, f64, f64, usize), AsmError> {
    let mut id_to_idx: BTreeMap<PartId, usize> = BTreeMap::new();
    let mut moving_part_indices = Vec::new();
    let mut poses: Vec<Se3> = Vec::with_capacity(assembly.parts.len());

    for (idx, part) in assembly.parts.iter().enumerate() {
        id_to_idx.insert(part.id, idx);
        let mut p = part.initial_pose;
        p.rotation = orthonormalize_mat3(&p.rotation)?;
        poses.push(p);
        if !part.grounded {
            moving_part_indices.push(idx);
        }
    }

    let equation_count: usize = assembly.mates.iter().map(|m| m.kind.equation_count()).sum();
    let moving_dof_count = 6 * moving_part_indices.len();
    if equation_count > moving_dof_count {
        return Err(AsmError::OverConstrained {
            detail: format!(
                "total mate equations ({equation_count}) exceeds moving DOFs ({moving_dof_count})"
            ),
        });
    }

    let mut part_to_mates: Vec<Vec<usize>> = vec![Vec::new(); assembly.parts.len()];
    for (m_idx, mate) in assembly.mates.iter().enumerate() {
        part_to_mates[id_to_idx[&mate.part_a]].push(m_idx);
        part_to_mates[id_to_idx[&mate.part_b]].push(m_idx);
    }

    let (mut r_vec, mut alignments, mate_offsets) =
        eval_all_with_alignments(assembly, &poses, &id_to_idx)?;
    let (mut res_inf, mut res_l2) = residual_norms(&r_vec);

    if equation_count == 0 {
        return Ok((poses, res_inf, res_l2, 0));
    }

    // Topological BFS ordering of mates from grounded parts so chains unflip root-to-leaf
    let mut bfs_edges: Vec<(usize, usize)> = Vec::with_capacity(assembly.mates.len());
    {
        let mut visited_part = vec![false; assembly.parts.len()];
        let mut seen_mate = vec![false; assembly.mates.len()];
        let mut queue = VecDeque::new();
        for (idx, part) in assembly.parts.iter().enumerate() {
            if part.grounded {
                visited_part[idx] = true;
                queue.push_back(idx);
            }
        }
        while let Some(u) = queue.pop_front() {
            for &m_idx in &part_to_mates[u] {
                if seen_mate[m_idx] {
                    continue;
                }
                seen_mate[m_idx] = true;
                let mate = &assembly.mates[m_idx];
                let ia = id_to_idx[&mate.part_a];
                let ib = id_to_idx[&mate.part_b];
                let v = if ia == u { ib } else { ia };
                bfs_edges.push((m_idx, v));
                if !visited_part[v] {
                    visited_part[v] = true;
                    queue.push_back(v);
                }
            }
        }
    }

    // Escape any initial 180-degree flipped orientations in topological order before LM
    let mut kicks_used = 0usize;
    let max_kicks = (8 * alignments.len()).max(48);
    for &(m_idx, child_idx) in &bfs_edges {
        for _ in 0..4 {
            if kicks_used >= max_kicks {
                break;
            }
            if let Some(bad) = alignments
                .iter()
                .find(|a| a.mate_idx == m_idx && a.dot < 0.15)
                .copied()
            {
                if apply_orthogonal_kick(assembly, &mut poses, &id_to_idx, &bad, Some(child_idx))? {
                    kicks_used += 1;
                    let (nr, na, _) = eval_all_with_alignments(assembly, &poses, &id_to_idx)?;
                    r_vec = nr;
                    alignments = na;
                    (res_inf, res_l2) = residual_norms(&r_vec);
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }
    while kicks_used < max_kicks {
        if let Some(bad) = alignments.iter().find(|a| a.dot < 0.0).copied() {
            if apply_orthogonal_kick(assembly, &mut poses, &id_to_idx, &bad, None)? {
                kicks_used += 1;
                let (nr, na, _) = eval_all_with_alignments(assembly, &poses, &id_to_idx)?;
                r_vec = nr;
                alignments = na;
                (res_inf, res_l2) = residual_norms(&r_vec);
            } else {
                break;
            }
        } else {
            break;
        }
    }

    let k = moving_part_indices.len();
    let n = 6 * k;
    let m = equation_count;
    let mut lambda = options.initial_damping;
    let mut iterations = 0usize;

    for iter in 0..options.max_iterations {
        let all_aligned = alignments.iter().all(|a| a.dot > 0.99);
        if res_inf <= options.residual_tol && all_aligned {
            iterations = iter;
            break;
        }
        iterations = iter + 1;

        if res_inf <= 1e-2
            && let Some(bad) = alignments.iter().find(|a| a.dot < 0.0).copied()
            && kicks_used < max_kicks
            && apply_orthogonal_kick(assembly, &mut poses, &id_to_idx, &bad, None)?
        {
            kicks_used += 1;
            let (nr, na, _) = eval_all_with_alignments(assembly, &poses, &id_to_idx)?;
            r_vec = nr;
            alignments = na;
            (res_inf, res_l2) = residual_norms(&r_vec);
            lambda = options.initial_damping;
            continue;
        }

        let j_mat = compute_jacobian(
            assembly,
            &poses,
            &id_to_idx,
            &moving_part_indices,
            &part_to_mates,
            &mate_offsets,
            m,
        )?;

        let mut accepted = false;
        for _lm_try in 0..16 {
            let delta = match solve_augmented_qr(&j_mat, m, n, &r_vec, lambda) {
                Ok(d) => d,
                Err(_) => {
                    lambda *= 10.0;
                    continue;
                }
            };

            let mut trial_poses = poses.clone();
            let mut valid_step = true;
            for (var_idx, &p_idx) in moving_part_indices.iter().enumerate() {
                let mut twist = [0.0_f64; 6];
                twist.copy_from_slice(&delta[6 * var_idx..6 * var_idx + 6]);
                if let Ok(step_se3) = Se3::exp(twist) {
                    let mut updated = trial_poses[p_idx].compose(&step_se3);
                    if let Ok(ortho) = orthonormalize_mat3(&updated.rotation) {
                        updated.rotation = ortho;
                        trial_poses[p_idx] = updated;
                    } else {
                        valid_step = false;
                        break;
                    }
                } else {
                    valid_step = false;
                    break;
                }
            }
            if !valid_step {
                lambda *= 5.0;
                continue;
            }

            let (trial_r, trial_align, _) =
                eval_all_with_alignments(assembly, &trial_poses, &id_to_idx)?;
            let (trial_inf, trial_l2) = residual_norms(&trial_r);

            let flipped_neg = alignments
                .iter()
                .zip(trial_align.iter())
                .any(|(old_a, new_a)| {
                    (old_a.dot > 0.5 && new_a.dot < -0.5)
                        || (res_inf < 1e-2 && old_a.dot >= 0.0 && new_a.dot < 0.0)
                });

            if !flipped_neg && (trial_l2 < res_l2 || trial_inf < res_inf) {
                poses = trial_poses;
                r_vec = trial_r;
                alignments = trial_align;
                res_inf = trial_inf;
                res_l2 = trial_l2;
                lambda = (lambda * 0.3).max(1e-14);
                accepted = true;
                break;
            } else {
                lambda = (lambda * 5.0).min(1e12);
            }
        }

        if !accepted {
            if let Some(bad) = alignments.iter().find(|a| a.dot < 0.0).copied()
                && kicks_used < max_kicks
                && apply_orthogonal_kick(assembly, &mut poses, &id_to_idx, &bad, None)?
            {
                kicks_used += 1;
                let (nr, na, _) = eval_all_with_alignments(assembly, &poses, &id_to_idx)?;
                r_vec = nr;
                alignments = na;
                (res_inf, res_l2) = residual_norms(&r_vec);
                lambda = options.initial_damping;
                continue;
            }
            if let Some(worst) = alignments
                .iter()
                .min_by(|a, b| a.dot.total_cmp(&b.dot))
                .copied()
                && worst.dot <= 0.99
                && kicks_used < max_kicks
                && apply_orthogonal_kick(assembly, &mut poses, &id_to_idx, &worst, None)?
            {
                kicks_used += 1;
                let (nr, na, _) = eval_all_with_alignments(assembly, &poses, &id_to_idx)?;
                r_vec = nr;
                alignments = na;
                (res_inf, res_l2) = residual_norms(&r_vec);
                lambda = options.initial_damping;
                continue;
            }
            break;
        }
    }

    let all_aligned = alignments.iter().all(|a| a.dot > 0.99);
    if res_inf > options.residual_tol {
        return Err(AsmError::Unsolvable {
            residual_inf: res_inf,
            iterations,
            detail: format!(
                "solver failed to reach residual_tol={:.3e} (residual_inf={res_inf:.3e})",
                options.residual_tol
            ),
        });
    }
    if !all_aligned {
        let min_dot = alignments
            .iter()
            .map(|a| a.dot)
            .fold(f64::INFINITY, f64::min);
        return Err(AsmError::Unsolvable {
            residual_inf: res_inf,
            iterations,
            detail: format!(
                "anti-180-degree alignment check failed (min alignment dot = {min_dot:.6} <= 0.99)"
            ),
        });
    }

    let j_final = compute_jacobian(
        assembly,
        &poses,
        &id_to_idx,
        &moving_part_indices,
        &part_to_mates,
        &mate_offsets,
        m,
    )?;
    let rank = compute_row_rank_qr(&j_final, m, n, options.rank_tol);
    if rank < m {
        return Err(AsmError::OverConstrained {
            detail: format!(
                "Jacobian row rank {rank} < equation_count {m} (redundant or linearly dependent mates)"
            ),
        });
    }

    Ok((poses, res_inf, res_l2, iterations))
}

fn solve_single_part_with_spin_escape(
    sub: &Assembly,
    moving_sub_idx: usize,
    options: &SolverOptions,
) -> Result<Se3, AsmError> {
    if let Ok((poses, _, _, _)) = run_lm_core(sub, options) {
        return Ok(poses[moving_sub_idx]);
    }
    // Try deterministic 90/180/270-degree spin seeds around local/world axes to escape double-root folds
    let axes = [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]];
    let base = sub.parts[moving_sub_idx].initial_pose;
    for &axis in &axes {
        for step in 1..=3 {
            let mut trial = sub.clone();
            let rot = Se3::from_axis_angle(axis, (step as f64) * FRAC_PI_2, [0.0, 0.0, 0.0])?;
            trial.parts[moving_sub_idx].initial_pose = base.compose(&rot);
            if let Ok((poses, _, _, _)) = run_lm_core(&trial, options) {
                return Ok(poses[moving_sub_idx]);
            }
        }
    }
    Err(AsmError::Unsolvable {
        residual_inf: f64::INFINITY,
        iterations: options.max_iterations,
        detail: "progressive warm-start single-part solve failed".to_string(),
    })
}

fn progressive_warm_start_component(
    sub: &Assembly,
    options: &SolverOptions,
) -> Result<Assembly, AsmError> {
    let n_parts = sub.parts.len();
    let mut id_to_idx = BTreeMap::new();
    for (idx, p) in sub.parts.iter().enumerate() {
        id_to_idx.insert(p.id, idx);
    }
    let mut part_to_mates = vec![Vec::new(); n_parts];
    for (m_idx, mate) in sub.mates.iter().enumerate() {
        part_to_mates[id_to_idx[&mate.part_a]].push(m_idx);
        part_to_mates[id_to_idx[&mate.part_b]].push(m_idx);
    }

    let mut settled = vec![false; n_parts];
    let mut poses: Vec<Se3> = sub.parts.iter().map(|p| p.initial_pose).collect();
    let mut queue = VecDeque::new();
    for (idx, p) in sub.parts.iter().enumerate() {
        if p.grounded {
            settled[idx] = true;
            queue.push_back(idx);
        }
    }

    let mut order = Vec::new();
    let mut queued = settled.clone();
    while let Some(u) = queue.pop_front() {
        for &m_idx in &part_to_mates[u] {
            let mate = &sub.mates[m_idx];
            let ia = id_to_idx[&mate.part_a];
            let ib = id_to_idx[&mate.part_b];
            let v = if ia == u { ib } else { ia };
            if !queued[v] {
                queued[v] = true;
                order.push(v);
                queue.push_back(v);
            }
        }
    }

    for &target in &order {
        let mut active_mates = Vec::new();
        let mut neighbor_indices = BTreeSet::new();
        let mut eq_sum = 0usize;
        for &m_idx in &part_to_mates[target] {
            let mate = &sub.mates[m_idx];
            let ia = id_to_idx[&mate.part_a];
            let ib = id_to_idx[&mate.part_b];
            let other = if ia == target { ib } else { ia };
            if settled[other] {
                active_mates.push(mate.clone());
                neighbor_indices.insert(other);
                eq_sum += mate.kind.equation_count();
            }
        }
        if eq_sum > 0 && eq_sum <= 6 {
            let mut local_asm = Assembly::new();
            for &n_idx in &neighbor_indices {
                let mut np = sub.parts[n_idx].clone();
                np.grounded = true;
                np.initial_pose = poses[n_idx];
                local_asm.add_part(np)?;
            }
            let moving_local_idx = local_asm.parts.len();
            let mut tp = sub.parts[target].clone();
            tp.grounded = false;
            tp.initial_pose = poses[target];
            local_asm.add_part(tp)?;
            for m in active_mates {
                local_asm.add_mate(m)?;
            }
            if let Ok(solved_pose) =
                solve_single_part_with_spin_escape(&local_asm, moving_local_idx, options)
            {
                poses[target] = solved_pose;
            }
        }
        settled[target] = true;
    }

    let mut warmed = sub.clone();
    for (idx, part) in warmed.parts.iter_mut().enumerate() {
        part.initial_pose = poses[idx];
    }
    Ok(warmed)
}

pub fn solve_assembly(
    assembly: &Assembly,
    options: &SolverOptions,
) -> Result<SolvedAssembly, AsmError> {
    options.validate()?;
    let equation_count = validate_assembly_structure(assembly)?;

    let mut id_to_idx: BTreeMap<PartId, usize> = BTreeMap::new();
    let mut moving_part_indices = Vec::new();
    let mut poses: Vec<Se3> = Vec::with_capacity(assembly.parts.len());

    for (idx, part) in assembly.parts.iter().enumerate() {
        id_to_idx.insert(part.id, idx);
        let mut p = part.initial_pose;
        p.rotation = orthonormalize_mat3(&p.rotation)?;
        poses.push(p);
        if !part.grounded {
            moving_part_indices.push(idx);
        }
    }

    let moving_dof_count = 6 * moving_part_indices.len();
    if equation_count > moving_dof_count {
        return Err(AsmError::OverConstrained {
            detail: format!(
                "total mate equations ({equation_count}) exceeds moving DOFs ({moving_dof_count})"
            ),
        });
    }

    if equation_count == 0 {
        let mut pose_map = BTreeMap::new();
        for (idx, part) in assembly.parts.iter().enumerate() {
            poses[idx].validate()?;
            pose_map.insert(part.id, poses[idx]);
        }
        return Ok(SolvedAssembly {
            parts: assembly.parts.clone(),
            poses: pose_map,
            residual_inf: 0.0,
            residual_l2: 0.0,
            iterations: 0,
            equation_count,
            moving_dof_count,
        });
    }

    // Decompose moving parts into decoupled sub-components (grounded parts are fixed anchors)
    let n_parts = assembly.parts.len();
    let mut moving_adj: Vec<Vec<usize>> = vec![Vec::new(); n_parts];
    for mate in &assembly.mates {
        let ia = id_to_idx[&mate.part_a];
        let ib = id_to_idx[&mate.part_b];
        if !assembly.parts[ia].grounded && !assembly.parts[ib].grounded {
            moving_adj[ia].push(ib);
            moving_adj[ib].push(ia);
        }
    }

    let mut visited_moving = vec![false; n_parts];
    let mut max_iterations_used = 0usize;

    for &start_m in &moving_part_indices {
        if visited_moving[start_m] {
            continue;
        }
        let mut comp_moving = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited_moving[start_m] = true;
        queue.push_back(start_m);
        while let Some(u) = queue.pop_front() {
            comp_moving.insert(u);
            for &v in &moving_adj[u] {
                if !visited_moving[v] {
                    visited_moving[v] = true;
                    queue.push_back(v);
                }
            }
        }

        let mut comp_mates = Vec::new();
        let mut comp_grounded = BTreeSet::new();
        for mate in &assembly.mates {
            let ia = id_to_idx[&mate.part_a];
            let ib = id_to_idx[&mate.part_b];
            if comp_moving.contains(&ia) || comp_moving.contains(&ib) {
                comp_mates.push(mate.clone());
                if assembly.parts[ia].grounded {
                    comp_grounded.insert(ia);
                }
                if assembly.parts[ib].grounded {
                    comp_grounded.insert(ib);
                }
            }
        }

        let mut sub_asm = Assembly::new();
        for &g_idx in &comp_grounded {
            let mut gp = assembly.parts[g_idx].clone();
            gp.initial_pose = poses[g_idx];
            sub_asm.add_part(gp)?;
        }
        let mut sub_moving_global = Vec::new();
        for &m_idx in &comp_moving {
            let mut mp = assembly.parts[m_idx].clone();
            mp.initial_pose = poses[m_idx];
            sub_asm.add_part(mp)?;
            sub_moving_global.push((sub_asm.parts.len() - 1, m_idx));
        }
        for mate in comp_mates {
            sub_asm.add_mate(mate)?;
        }

        let (sub_poses, sub_iters) = match run_lm_core(&sub_asm, options) {
            Ok((sp, _, _, iters)) => (sp, iters),
            Err(first_err) => {
                // Progressive BFS warm-start + spin escape fallback for coupled 180-deg chains
                let warmed = progressive_warm_start_component(&sub_asm, options)?;
                match run_lm_core(&warmed, options) {
                    Ok((sp, _, _, iters)) => (sp, iters),
                    Err(_) => return Err(first_err),
                }
            }
        };

        max_iterations_used = max_iterations_used.max(sub_iters);
        for (sub_i, global_i) in sub_moving_global {
            poses[global_i] = sub_poses[sub_i];
        }
    }

    // Global verification of residuals, alignment, Jacobian row rank, and SO(3) orthogonality
    let mut part_to_mates: Vec<Vec<usize>> = vec![Vec::new(); n_parts];
    for (m_idx, mate) in assembly.mates.iter().enumerate() {
        part_to_mates[id_to_idx[&mate.part_a]].push(m_idx);
        part_to_mates[id_to_idx[&mate.part_b]].push(m_idx);
    }
    let (r_vec, alignments, mate_offsets) = eval_all_with_alignments(assembly, &poses, &id_to_idx)?;
    let (res_inf, res_l2) = residual_norms(&r_vec);
    let all_aligned = alignments.iter().all(|a| a.dot > 0.99);

    if res_inf > options.residual_tol {
        return Err(AsmError::Unsolvable {
            residual_inf: res_inf,
            iterations: max_iterations_used,
            detail: format!(
                "solver failed to reach residual_tol={:.3e} (residual_inf={res_inf:.3e})",
                options.residual_tol
            ),
        });
    }
    if !all_aligned {
        let min_dot = alignments
            .iter()
            .map(|a| a.dot)
            .fold(f64::INFINITY, f64::min);
        return Err(AsmError::Unsolvable {
            residual_inf: res_inf,
            iterations: max_iterations_used,
            detail: format!(
                "anti-180-degree alignment check failed (min alignment dot = {min_dot:.6} <= 0.99)"
            ),
        });
    }

    let n = moving_dof_count;
    let m = equation_count;
    let j_final = compute_jacobian(
        assembly,
        &poses,
        &id_to_idx,
        &moving_part_indices,
        &part_to_mates,
        &mate_offsets,
        m,
    )?;
    let rank = compute_row_rank_qr(&j_final, m, n, options.rank_tol);
    if rank < m {
        return Err(AsmError::OverConstrained {
            detail: format!(
                "Jacobian row rank {rank} < equation_count {m} (redundant or linearly dependent mates)"
            ),
        });
    }

    let mut pose_map = BTreeMap::new();
    for (idx, part) in assembly.parts.iter().enumerate() {
        let mut p = poses[idx];
        p.rotation = orthonormalize_mat3(&p.rotation)?;
        let rt = crate::math::mat3_transpose(&p.rotation);
        let rtr = crate::math::mat3_mul(&rt, &p.rotation);
        let mut ortho_err = 0.0_f64;
        for (r_i, row) in rtr.iter().enumerate() {
            for (c_i, &val) in row.iter().enumerate() {
                let target = if r_i == c_i { 1.0 } else { 0.0 };
                ortho_err = ortho_err.max((val - target).abs());
            }
        }
        if ortho_err >= 1e-12 {
            return Err(AsmError::DegenerateGeometry {
                detail: format!(
                    "output pose for PartId({}) orthogonality error {ortho_err:.3e} >= 1e-12",
                    part.id.0
                ),
            });
        }
        p.validate()?;
        pose_map.insert(part.id, p);
    }

    Ok(SolvedAssembly {
        parts: assembly.parts.clone(),
        poses: pose_map,
        residual_inf: res_inf,
        residual_l2: res_l2,
        iterations: max_iterations_used,
        equation_count,
        moving_dof_count,
    })
}
