//! Opt-in matrix-free nonlinear hyperelastic 3D tetrahedral solver powered by `numerics::nedo`.
//!
//! Complements `DirectFactor` (`faer` sparse Cholesky for linear statics) by solving
//! large-strain finite-deformation hyperelasticity (`StableNeoHookean`, `StVenantKirchhoff`)
//! without building or refactorizing sparse tangent stiffness matrices.

use std::time::Instant;

use numerics::nedo::{
    MeshGraphCsr, NedoConfig, NedoCpuOptimizer, NedoHistory, NedoMinimizeReport, NedoWeights,
};

use crate::mesh::{tet_det6, TetMesh, Vec3};
use crate::solver::SolverError;

/// Finite-strain hyperelastic constitutive model for 3D tetrahedra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HyperelasticModel {
    /// Smith et al. (2018) Stable Neo-Hookean (`J`-safe for compression & 100% inversion recovery).
    StableNeoHookean,
    /// Saint Venant-Kirchhoff (`E = 0.5 (F^T F - I)`, nonlinear Green-Lagrange strain).
    StVenantKirchhoff,
}

/// Configuration for `solve_tet3d_nonlinear_nedo`.
#[derive(Debug, Clone, PartialEq)]
pub struct NonlinearFemConfig {
    pub model: HyperelasticModel,
    pub max_iters: usize,
    pub grad_tol: f32,
    pub nedo: NedoConfig,
}

impl Default for NonlinearFemConfig {
    fn default() -> Self {
        Self {
            model: HyperelasticModel::StableNeoHookean,
            max_iters: 250,
            grad_tol: 1.0e-4,
            nedo: NedoConfig {
                initial_scale: 1.0e-3,
                max_log_scale: -1.5,
                reflection_equivariance: false,
                ..Default::default()
            },
        }
    }
}

impl NonlinearFemConfig {
    /// Derives a geometry-scaled `NonlinearFemConfig` from average edge length of `mesh`.
    #[must_use]
    pub fn for_mesh(mesh: &TetMesh, model: HyperelasticModel) -> Self {
        let mut edge_sum = 0.0_f64;
        let mut edge_cnt = 0usize;
        for &t in &mesh.tets {
            edge_sum += (mesh.nodes[t[1]] - mesh.nodes[t[0]]).length();
            edge_sum += (mesh.nodes[t[2]] - mesh.nodes[t[0]]).length();
            edge_sum += (mesh.nodes[t[3]] - mesh.nodes[t[0]]).length();
            edge_cnt += 3;
        }
        let h = if edge_cnt > 0 {
            (edge_sum / edge_cnt as f64).max(1.0e-4)
        } else {
            0.1
        };
        Self {
            model,
            max_iters: 300,
            grad_tol: 1.0e-4,
            nedo: NedoConfig {
                initial_scale: (h * 0.02) as f32,
                max_log_scale: (h * 0.35).ln() as f32,
                reflection_equivariance: false,
                ..Default::default()
            },
        }
    }
}

/// Result returned by `solve_tet3d_nonlinear_nedo`.
#[derive(Debug, Clone)]
pub struct NonlinearFemResult {
    /// Nodal displacements `[ux0, uy0, uz0, ...]` of length `3 * N` (matching `solve_tet3d_elasticity`).
    pub displacements: Vec<f64>,
    /// Final deformed nodal positions of length `N`.
    pub deformed_nodes: Vec<Vec3>,
    pub report: NedoMinimizeReport,
    pub min_tet_jacobian: f64,
    pub elapsed_secs: f64,
}

#[derive(Clone, Copy)]
struct TetRest {
    nodes: [usize; 4],
    vol: f64,
    /// Columns of `D_m^{-1}` (`3x3`, stored row-major `inv_dm[r][c]`).
    inv_dm: [[f64; 3]; 3],
}

#[inline]
fn invert_3x3(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = m[1][2] * m[2][0] - m[1][0] * m[2][2];
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() || det.abs() <= 1.0e-24 {
        return None;
    }
    let inv = 1.0 / det;
    let c10 = m[0][2] * m[2][1] - m[0][1] * m[2][2];
    let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    let c12 = m[0][1] * m[2][0] - m[0][0] * m[2][1];
    let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    let c21 = m[0][2] * m[1][0] - m[0][0] * m[1][2];
    let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];
    Some([
        [c00 * inv, c10 * inv, c20 * inv],
        [c01 * inv, c11 * inv, c21 * inv],
        [c02 * inv, c12 * inv, c22 * inv],
    ])
}

#[inline]
fn mul_3x3(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut c = [[0.0_f64; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            c[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    c
}

#[inline]
fn mul_3x3_t(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut c = [[0.0_f64; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            c[i][j] = a[i][0] * b[j][0] + a[i][1] * b[j][1] + a[i][2] * b[j][2];
        }
    }
    c
}

/// Solves finite-strain hyperelasticity on `mesh` using `numerics::nedo::NedoCpuOptimizer`.
///
/// - `dirichlet_nodes`: `(node_index, prescribed_displacement)` full-node BCs (`pinned[node] = true`).
/// - `initial_positions`: optional custom starting coordinates (e.g., `5x` pre-stretched or
///   `100%` inverted initial state); if `None`, starts from `mesh.nodes` with Dirichlet BCs applied.
pub fn solve_tet3d_nonlinear_nedo(
    mesh: &TetMesh,
    youngs: f64,
    poisson: f64,
    dirichlet_nodes: &[(usize, Vec3)],
    nodal_forces: &[(usize, Vec3)],
    initial_positions: Option<&[Vec3]>,
    cfg: &NonlinearFemConfig,
) -> Result<NonlinearFemResult, SolverError> {
    if !youngs.is_finite()
        || youngs <= 0.0
        || !poisson.is_finite()
        || !(-0.9..0.499).contains(&poisson)
        || !cfg.grad_tol.is_finite()
        || cfg.grad_tol <= 0.0
    {
        return Err(SolverError::InvalidInput("invalid E, nu, or grad_tol"));
    }
    let n = mesh.nodes.len();
    if n == 0 || mesh.tets.is_empty() {
        return Err(SolverError::InvalidInput("empty tet mesh"));
    }
    if let Some(init) = initial_positions {
        if init.len() != n {
            return Err(SolverError::InvalidInput("initial_positions length mismatch"));
        }
        if init.iter().any(|p| !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite()) {
            return Err(SolverError::InvalidInput("initial_positions contains non-finite coordinate"));
        }
    }

    let lam = youngs * poisson / ((1.0 + poisson) * (1.0 - 2.0 * poisson));
    let mu = youngs / (2.0 * (1.0 + poisson));
    let alpha_nh = 1.0 + mu / lam.max(1.0e-12);
    let psi_offset = 0.5 * mu * mu / lam.max(1.0e-12);

    let mut tet_rests = Vec::with_capacity(mesh.tets.len());
    for &t in &mesh.tets {
        let det6 = tet_det6(&mesh.nodes, t);
        if !det6.is_finite() || det6 <= 1.0e-18 {
            return Err(SolverError::InvalidInput("degenerate or inverted rest tetrahedron"));
        }
        let p0 = mesh.nodes[t[0]];
        let e1 = mesh.nodes[t[1]] - p0;
        let e2 = mesh.nodes[t[2]] - p0;
        let e3 = mesh.nodes[t[3]] - p0;
        let dm = [
            [e1.x, e2.x, e3.x],
            [e1.y, e2.y, e3.y],
            [e1.z, e2.z, e3.z],
        ];
        let inv_dm = invert_3x3(dm)
            .ok_or(SolverError::InvalidInput("singular rest shape matrix Dm"))?;
        tet_rests.push(TetRest {
            nodes: t,
            vol: det6 / 6.0,
            inv_dm,
        });
    }

    let mut pinned = vec![false; n];
    let mut positions: Vec<[f32; 3]> = match initial_positions {
        Some(init) => init
            .iter()
            .map(|p| [p.x as f32, p.y as f32, p.z as f32])
            .collect(),
        None => mesh
            .nodes
            .iter()
            .map(|p| [p.x as f32, p.y as f32, p.z as f32])
            .collect(),
    };
    for &(vi, u_bc) in dirichlet_nodes {
        if vi >= n || !u_bc.x.is_finite() || !u_bc.y.is_finite() || !u_bc.z.is_finite() {
            return Err(SolverError::InvalidInput("invalid Dirichlet node BC"));
        }
        pinned[vi] = true;
        let p = mesh.nodes[vi] + u_bc;
        positions[vi] = [p.x as f32, p.y as f32, p.z as f32];
    }

    let mut ext_forces = vec![Vec3::ZERO; n];
    for &(vi, f) in nodal_forces {
        if vi >= n || !f.x.is_finite() || !f.y.is_finite() || !f.z.is_finite() {
            return Err(SolverError::InvalidInput("invalid nodal force"));
        }
        ext_forces[vi] = ext_forces[vi] + f;
    }

    let tets_u32: Vec<[u32; 4]> = mesh
        .tets
        .iter()
        .map(|t| [t[0] as u32, t[1] as u32, t[2] as u32, t[3] as u32])
        .collect();
    let graph = MeshGraphCsr::from_elements(n, &[], &tets_u32, &[])
        .map_err(|_| SolverError::InvalidInput("failed to build FEM CSR graph"))?;
    let weights = NedoWeights::embedded_2026_12_05()
        .map_err(|_| SolverError::InvalidInput("failed to load embedded NeDO weights"))?;
    let opt = NedoCpuOptimizer::new(weights, cfg.nedo);

    let eval_scale = 1.0_f64 / youngs.max(1.0);
    let eval_energy_grad = |pos: &[[f32; 3]], grad: &mut [[f32; 3]]| -> f32 {
        grad.fill([0.0; 3]);
        let mut total_energy = 0.0_f64;
        for tr in &tet_rests {
            let [i0, i1, i2, i3] = tr.nodes;
            let x0 = [pos[i0][0] as f64, pos[i0][1] as f64, pos[i0][2] as f64];
            let x1 = [pos[i1][0] as f64, pos[i1][1] as f64, pos[i1][2] as f64];
            let x2 = [pos[i2][0] as f64, pos[i2][1] as f64, pos[i2][2] as f64];
            let x3 = [pos[i3][0] as f64, pos[i3][1] as f64, pos[i3][2] as f64];
            let ds = [
                [x1[0] - x0[0], x2[0] - x0[0], x3[0] - x0[0]],
                [x1[1] - x0[1], x2[1] - x0[1], x3[1] - x0[1]],
                [x1[2] - x0[2], x2[2] - x0[2], x3[2] - x0[2]],
            ];
            let f = mul_3x3(ds, tr.inv_dm);
            let (psi, p_mat) = match cfg.model {
                HyperelasticModel::StableNeoHookean => {
                    let mut ic = 0.0_f64;
                    for row in &f {
                        for &val in row {
                            ic += val * val;
                        }
                    }
                    let c00 = f[1][1] * f[2][2] - f[2][1] * f[1][2];
                    let c10 = f[2][1] * f[0][2] - f[0][1] * f[2][2];
                    let c20 = f[0][1] * f[1][2] - f[1][1] * f[0][2];
                    let c01 = f[1][2] * f[2][0] - f[2][2] * f[1][0];
                    let c11 = f[2][2] * f[0][0] - f[0][2] * f[2][0];
                    let c21 = f[0][2] * f[1][0] - f[1][2] * f[0][0];
                    let c02 = f[1][0] * f[2][1] - f[2][0] * f[1][1];
                    let c12 = f[2][0] * f[0][1] - f[0][0] * f[2][1];
                    let c22 = f[0][0] * f[1][1] - f[1][0] * f[0][1];
                    let j = f[0][0] * c00 + f[1][0] * c10 + f[2][0] * c20;
                    let cof = [[c00, c01, c02], [c10, c11, c12], [c20, c21, c22]];
                    let ja = j - alpha_nh;
                    let psi = (0.5 * mu * (ic - 3.0) + 0.5 * lam * ja * ja - psi_offset).max(0.0);
                    let scale_j = lam * ja;
                    let p = [
                        [
                            mu * f[0][0] + scale_j * cof[0][0],
                            mu * f[0][1] + scale_j * cof[0][1],
                            mu * f[0][2] + scale_j * cof[0][2],
                        ],
                        [
                            mu * f[1][0] + scale_j * cof[1][0],
                            mu * f[1][1] + scale_j * cof[1][1],
                            mu * f[1][2] + scale_j * cof[1][2],
                        ],
                        [
                            mu * f[2][0] + scale_j * cof[2][0],
                            mu * f[2][1] + scale_j * cof[2][1],
                            mu * f[2][2] + scale_j * cof[2][2],
                        ],
                    ];
                    (psi, p)
                }
                HyperelasticModel::StVenantKirchhoff => {
                    let ft_f = [
                        [
                            f[0][0] * f[0][0] + f[1][0] * f[1][0] + f[2][0] * f[2][0],
                            f[0][0] * f[0][1] + f[1][0] * f[1][1] + f[2][0] * f[2][1],
                            f[0][0] * f[0][2] + f[1][0] * f[1][2] + f[2][0] * f[2][2],
                        ],
                        [
                            f[0][1] * f[0][0] + f[1][1] * f[1][0] + f[2][1] * f[2][0],
                            f[0][1] * f[0][1] + f[1][1] * f[1][1] + f[2][1] * f[2][1],
                            f[0][1] * f[0][2] + f[1][1] * f[1][2] + f[2][1] * f[2][2],
                        ],
                        [
                            f[0][2] * f[0][0] + f[1][2] * f[1][0] + f[2][2] * f[2][0],
                            f[0][2] * f[0][1] + f[1][2] * f[1][1] + f[2][2] * f[2][1],
                            f[0][2] * f[0][2] + f[1][2] * f[1][2] + f[2][2] * f[2][2],
                        ],
                    ];
                    let mut eg = [[0.0_f64; 3]; 3];
                    let mut ee_sq = 0.0_f64;
                    for r in 0..3 {
                        for c in 0..3 {
                            let diag = if r == c { 1.0 } else { 0.0 };
                            let val = 0.5 * (ft_f[r][c] - diag);
                            eg[r][c] = val;
                            ee_sq += val * val;
                        }
                    }
                    let tr = eg[0][0] + eg[1][1] + eg[2][2];
                    let psi = mu * ee_sq + 0.5 * lam * tr * tr;
                    let mut s_mat = [[0.0_f64; 3]; 3];
                    for r in 0..3 {
                        for c in 0..3 {
                            let diag = if r == c { lam * tr } else { 0.0 };
                            s_mat[r][c] = 2.0 * mu * eg[r][c] + diag;
                        }
                    }
                    (psi, mul_3x3(f, s_mat))
                }
            };
            total_energy += tr.vol * psi * eval_scale;
            let h = mul_3x3_t(p_mat, tr.inv_dm);
            let w = tr.vol * eval_scale;
            for axis in 0..3 {
                let g1 = (w * h[axis][0]) as f32;
                let g2 = (w * h[axis][1]) as f32;
                let g3 = (w * h[axis][2]) as f32;
                grad[i1][axis] += g1;
                grad[i2][axis] += g2;
                grad[i3][axis] += g3;
                grad[i0][axis] -= g1 + g2 + g3;
            }
        }
        for i in 0..n {
            let fx = ext_forces[i];
            if fx.x != 0.0 || fx.y != 0.0 || fx.z != 0.0 {
                let rest = mesh.nodes[i];
                let dx = pos[i][0] as f64 - rest.x;
                let dy = pos[i][1] as f64 - rest.y;
                let dz = pos[i][2] as f64 - rest.z;
                total_energy -= (fx.x * dx + fx.y * dy + fx.z * dz) * eval_scale;
                grad[i][0] -= (fx.x * eval_scale) as f32;
                grad[i][1] -= (fx.y * eval_scale) as f32;
                grad[i][2] -= (fx.z * eval_scale) as f32;
            }
        }
        total_energy as f32
    };

    let t0 = Instant::now();
    let mut grad = vec![[0.0_f32; 3]; n];
    let mut trial = positions.clone();
    let mut trial_grad = vec![[0.0_f32; 3]; n];
    let mut history = NedoHistory::new(n, cfg.nedo.initial_scale);
    let initial_energy = eval_energy_grad(&positions, &mut grad);
    if !initial_energy.is_finite() {
        return Err(SolverError::InvalidInput("non-finite initial energy in nonlinear FEM"));
    }
    let initial_grad_rms = numerics::nedo::cpu::try_compute_free_rms(&grad, &pinned)
        .map_err(|_| SolverError::InvalidInput("non-finite initial gradient in nonlinear FEM"))?;
    let mut cur_energy = initial_energy;
    let mut cur_grad_rms = initial_grad_rms;
    let mut iters_done = 0usize;
    let target_grad_rms = (cfg.grad_tol * initial_grad_rms).max(1.0e-12);
    let mut converged = initial_grad_rms <= 1.0e-12;

    if !converged {
        for iter in 0..cfg.max_iters {
            let res = opt
                .step(&graph, &grad, &pinned, &mut history)
                .map_err(|_| SolverError::InvalidInput("NeDO nonlinear step failed"))?;

            let mut alpha = 1.0_f32;
            let mut accepted = false;
            for _bt in 0..10 {
                for i in 0..n {
                    if pinned[i] {
                        trial[i] = positions[i];
                    } else {
                        trial[i] = [
                            positions[i][0] + alpha * res.updates[i][0],
                            positions[i][1] + alpha * res.updates[i][1],
                            positions[i][2] + alpha * res.updates[i][2],
                        ];
                    }
                }
                let e_try = eval_energy_grad(&trial, &mut trial_grad);
                if e_try.is_finite()
                    && e_try < cur_energy
                    && numerics::nedo::cpu::try_compute_free_rms(&trial_grad, &pinned).is_ok()
                {
                    positions.copy_from_slice(&trial);
                    grad.copy_from_slice(&trial_grad);
                    if alpha < 1.0 {
                        for i in 0..n {
                            history.last_update[i] = [
                                res.updates[i][0] * alpha,
                                res.updates[i][1] * alpha,
                                res.updates[i][2] * alpha,
                            ];
                        }
                    }
                    cur_energy = e_try;
                    accepted = true;
                    break;
                }
                alpha *= 0.5;
            }
            if !accepted {
                // Safeguard fallback: tiny steepest-descent step if NeDO direction ascended.
                let mut g_sq = 0.0_f64;
                for i in 0..n {
                    if !pinned[i] {
                        g_sq += (grad[i][0] * grad[i][0]
                            + grad[i][1] * grad[i][1]
                            + grad[i][2] * grad[i][2]) as f64;
                    }
                }
                let gn = g_sq.sqrt().max(1.0e-12) as f32;
                let mut sd_step = history.log_scale[0].exp().max(1.0e-3) / gn;
                for _bt in 0..16 {
                    for i in 0..n {
                        if pinned[i] {
                            trial[i] = positions[i];
                        } else {
                            trial[i] = [
                                positions[i][0] - sd_step * grad[i][0],
                                positions[i][1] - sd_step * grad[i][1],
                                positions[i][2] - sd_step * grad[i][2],
                            ];
                        }
                    }
                    let e_try = eval_energy_grad(&trial, &mut trial_grad);
                    if e_try.is_finite()
                        && e_try < cur_energy
                        && numerics::nedo::cpu::try_compute_free_rms(&trial_grad, &pinned).is_ok()
                    {
                        for i in 0..n {
                            history.last_update[i] = [
                                trial[i][0] - positions[i][0],
                                trial[i][1] - positions[i][1],
                                trial[i][2] - positions[i][2],
                            ];
                        }
                        positions.copy_from_slice(&trial);
                        grad.copy_from_slice(&trial_grad);
                        cur_energy = e_try;
                        break;
                    }
                    sd_step *= 0.5;
                }
            }

            if !cur_energy.is_finite() {
                return Err(SolverError::InvalidInput("non-finite energy in nonlinear FEM"));
            }
            cur_grad_rms = numerics::nedo::cpu::try_compute_free_rms(&grad, &pinned)
                .map_err(|_| SolverError::InvalidInput("non-finite gradient in nonlinear FEM"))?;
            iters_done = iter + 1;
            if cur_grad_rms <= target_grad_rms {
                converged = true;
                break;
            }
        }
    }

    let report = NedoMinimizeReport {
        iterations: iters_done,
        initial_energy,
        final_energy: cur_energy,
        initial_grad_rms,
        final_grad_rms: cur_grad_rms,
        converged,
        final_log_scale: history.log_scale,
    };
    let elapsed_secs = t0.elapsed().as_secs_f64();

    let deformed_nodes: Vec<Vec3> = positions
        .iter()
        .map(|p| Vec3::new(p[0] as f64, p[1] as f64, p[2] as f64))
        .collect();
    let mut displacements = Vec::with_capacity(n * 3);
    for (p, &rest) in deformed_nodes.iter().zip(&mesh.nodes) {
        let u = *p - rest;
        displacements.push(u.x);
        displacements.push(u.y);
        displacements.push(u.z);
    }

    let mut min_j = f64::INFINITY;
    for tr in &tet_rests {
        let det6_cur = tet_det6(&deformed_nodes, tr.nodes);
        let j = (det6_cur / 6.0) / tr.vol;
        min_j = min_j.min(j);
    }

    Ok(NonlinearFemResult {
        displacements,
        deformed_nodes,
        report,
        min_tet_jacobian: min_j,
        elapsed_secs,
    })
}
