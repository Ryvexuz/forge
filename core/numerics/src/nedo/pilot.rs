//! Non-physics geometric pilot: weighted surface fairing + edge-preserving regularization
//! on irregular meshes with pinned boundaries, plus Greg's E0/E1 synthetic SPD quadratic suite
//! comparing NeDO against strong classical comparators (L-BFGS, PR-NCG, Jacobi-PCG, IC(0)-PCG,
//! Chebyshev-GS, and `faer` sparse Cholesky).

use std::time::Instant;

use crate::NumericsError;
use crate::dense::DVector;
use crate::sparse::{CsrMatrix, SparseCholeskyFactor};

use super::cpu::{
    NedoConfig, NedoCpuOptimizer, NedoHistory, NedoVerifyFallbackConfig, compute_free_rms,
};
use super::graph::MeshGraphCsr;

/// Approximate multiply-accumulate operations per vertex per NeDO forward pass (`102,531` MACs/vert).
pub const NEDO_MACS_PER_VERT_ITER: usize = 102_531;

/// Irregular surface mesh fairing problem (pure geometry: Dirichlet + inhomogeneous stretch barrier).
#[derive(Debug, Clone)]
pub struct MeshFairingProblem {
    pub positions: Vec<[f32; 3]>,
    pub pinned: Vec<bool>,
    pub edges: Vec<[u32; 2]>,
    pub edge_weights: Vec<f32>,
    pub rest_lengths: Vec<f32>,
    pub biharmonic_weight: f32,
    pub graph: MeshGraphCsr,
}

/// Result comparing NeDO, fixed-step Gradient Descent, and Polak-Ribiere Nonlinear CG.
#[derive(Debug, Clone)]
pub struct FairingComparison {
    pub initial_energy: f32,
    pub initial_grad_rms: f32,
    pub nedo_energy: f32,
    pub nedo_grad_rms: f32,
    pub gd_energy: f32,
    pub gd_grad_rms: f32,
    pub cg_energy: f32,
    pub cg_grad_rms: f32,
}

impl MeshFairingProblem {
    /// Constructs a jittered/irregular surface patch `[0..lx] x [0..lz]` with pinned boundary
    /// and a high-frequency interior geometric perturbation, optionally with `stiff_ratio:1`
    /// alternating edge stiffness (simulating irregular anisotropic CAD/surface tessellations).
    pub fn perturbed_patch(
        nx: usize,
        ny: usize,
        lx: f32,
        lz: f32,
        stiff_ratio: f32,
    ) -> Result<Self, NumericsError> {
        let n = nx * ny;
        let mut positions = Vec::with_capacity(n);
        let mut pinned = vec![false; n];
        for j in 0..ny {
            let v = j as f32 / (ny - 1).max(1) as f32;
            for i in 0..nx {
                let u = i as f32 / (nx - 1).max(1) as f32;
                let boundary = i == 0 || j == 0 || i + 1 == nx || j + 1 == ny;
                pinned[j * nx + i] = boundary;
                // Irregular interior coordinate jitter + multi-frequency out-of-plane geometric bump
                let jitter_x = if boundary {
                    0.0
                } else {
                    0.18 * (lx / (nx - 1) as f32) * ((i as f32 * 1.7 + j as f32 * 2.3).sin())
                };
                let jitter_z = if boundary {
                    0.0
                } else {
                    0.18 * (lz / (ny - 1) as f32) * ((i as f32 * 2.1 - j as f32 * 1.3).cos())
                };
                let env = (std::f32::consts::PI * u).sin() * (std::f32::consts::PI * v).sin();
                let y = env
                    * (0.14
                        + 0.06
                            * (5.0 * std::f32::consts::PI * u).sin()
                            * (4.0 * std::f32::consts::PI * v).cos());
                positions.push([u * lx + jitter_x, y, v * lz + jitter_z]);
            }
        }

        let mut edges = Vec::new();
        let mut edge_weights = Vec::new();
        let mut rest_lengths = Vec::new();
        for j in 0..ny {
            for i in 0..nx {
                let a = (j * nx + i) as u32;
                if i + 1 < nx {
                    let b = a + 1;
                    edges.push([a, b]);
                    let w = if (i + j) % 2 == 0 { stiff_ratio } else { 1.0 };
                    edge_weights.push(w);
                    rest_lengths.push(lx / (nx - 1) as f32);
                }
                if j + 1 < ny {
                    let c = a + nx as u32;
                    edges.push([a, c]);
                    let w = if (i + j) % 2 == 1 { stiff_ratio } else { 1.0 };
                    edge_weights.push(w);
                    rest_lengths.push(lz / (ny - 1) as f32);
                }
                if i + 1 < nx && j + 1 < ny {
                    let d = a + nx as u32 + 1;
                    edges.push([a, d]);
                    edge_weights.push(0.5 * (1.0 + stiff_ratio) * 0.5);
                    let dx = lx / (nx - 1) as f32;
                    let dz = lz / (ny - 1) as f32;
                    rest_lengths.push((dx * dx + dz * dz).sqrt());
                }
            }
        }

        let graph = MeshGraphCsr::from_edges(n, &edges)?;
        Ok(Self {
            positions,
            pinned,
            edges,
            edge_weights,
            rest_lengths,
            biharmonic_weight: 0.25,
            graph,
        })
    }

    /// Evaluates weighted Dirichlet + mild quadratic length-preservation geometric fairing energy
    /// and its analytical nodal gradient.
    pub fn eval_energy_grad(&self, pos: &[[f32; 3]], grad: &mut [[f32; 3]]) -> f32 {
        grad.fill([0.0; 3]);
        let mut energy = 0.0_f64;

        for (ei, &[ia, ib]) in self.edges.iter().enumerate() {
            let a = ia as usize;
            let b = ib as usize;
            let w = self.edge_weights[ei] as f64;
            let l0 = self.rest_lengths[ei] as f64;
            let dx = pos[a][0] as f64 - pos[b][0] as f64;
            let dy = pos[a][1] as f64 - pos[b][1] as f64;
            let dz = pos[a][2] as f64 - pos[b][2] as f64;
            let d2 = dx * dx + dy * dy + dz * dz;
            let d = d2.sqrt().max(1.0e-8);

            // Membrane Dirichlet term: 0.5 * w * ||x_a - x_b||^2
            energy += 0.5 * w * d2;
            // Mild geometric stretch term to couple non-flat 3D lengths: 0.5 * bw * w * (d - l0)^2
            let bw = self.biharmonic_weight as f64 * w;
            let diff = d - l0;
            energy += 0.5 * bw * diff * diff;

            let coeff = w + bw * diff / d;
            let gx = (coeff * dx) as f32;
            let gy = (coeff * dy) as f32;
            let gz = (coeff * dz) as f32;

            if !self.pinned[a] {
                grad[a][0] += gx;
                grad[a][1] += gy;
                grad[a][2] += gz;
            }
            if !self.pinned[b] {
                grad[b][0] -= gx;
                grad[b][1] -= gy;
                grad[b][2] -= gz;
            }
        }
        energy as f32
    }
}

/// Runs NeDO, plain Gradient Descent, and Polak-Ribiere Nonlinear CG on the same `iters` budget.
pub fn compare_fairing_solvers(
    problem: &MeshFairingProblem,
    iters: usize,
    nedo_cfg: NedoConfig,
) -> Result<FairingComparison, NumericsError> {
    let n = problem.positions.len();
    let mut grad0 = vec![[0.0_f32; 3]; n];
    let initial_energy = problem.eval_energy_grad(&problem.positions, &mut grad0);
    let initial_grad_rms = compute_free_rms(&grad0, &problem.pinned);

    // 1. NeDO
    let nedo = NedoCpuOptimizer::with_embedded_weights(nedo_cfg)?;
    let mut pos_nedo = problem.positions.clone();
    let nedo_rep = nedo.minimize_energy(
        &problem.graph,
        &mut pos_nedo,
        &problem.pinned,
        iters,
        0.0,
        |p, g| problem.eval_energy_grad(p, g),
        None,
    )?;

    // 2. Plain Gradient Descent with Armijo backtracking line search
    let mut pos_gd = problem.positions.clone();
    let mut grad_gd = vec![[0.0_f32; 3]; n];
    let mut e_gd = problem.eval_energy_grad(&pos_gd, &mut grad_gd);
    let mut trial = vec![[0.0_f32; 3]; n];
    let mut dummy_g = vec![[0.0_f32; 3]; n];
    for _ in 0..iters {
        let mut g2 = 0.0_f64;
        for (i, g) in grad_gd.iter().enumerate() {
            if !problem.pinned[i] {
                g2 += (g[0] as f64).powi(2) + (g[1] as f64).powi(2) + (g[2] as f64).powi(2);
            }
        }
        if g2 <= 1e-24 {
            break;
        }
        let mut alpha = 1.0_f32 / problem.edge_weights.iter().copied().fold(1.0_f32, f32::max);
        for _ in 0..16 {
            for i in 0..n {
                if problem.pinned[i] {
                    trial[i] = pos_gd[i];
                } else {
                    trial[i] = [
                        pos_gd[i][0] - alpha * grad_gd[i][0],
                        pos_gd[i][1] - alpha * grad_gd[i][1],
                        pos_gd[i][2] - alpha * grad_gd[i][2],
                    ];
                }
            }
            let e_try = problem.eval_energy_grad(&trial, &mut dummy_g);
            if e_try <= e_gd - 1e-4 * alpha * (g2 as f32) {
                pos_gd.copy_from_slice(&trial);
                break;
            }
            alpha *= 0.5;
        }
        e_gd = problem.eval_energy_grad(&pos_gd, &mut grad_gd);
    }
    let gd_grad_rms = compute_free_rms(&grad_gd, &problem.pinned);

    // 3. Polak-Ribiere Nonlinear CG with Armijo line search
    let mut pos_cg = problem.positions.clone();
    let mut grad_cg = vec![[0.0_f32; 3]; n];
    let mut e_cg = problem.eval_energy_grad(&pos_cg, &mut grad_cg);
    let mut dir_cg: Vec<[f32; 3]> = grad_cg.iter().map(|g| [-g[0], -g[1], -g[2]]).collect();
    let mut prev_grad_cg = grad_cg.clone();
    for _ in 0..iters {
        let mut slope = 0.0_f64;
        for i in 0..n {
            if !problem.pinned[i] {
                slope += (grad_cg[i][0] as f64) * (dir_cg[i][0] as f64)
                    + (grad_cg[i][1] as f64) * (dir_cg[i][1] as f64)
                    + (grad_cg[i][2] as f64) * (dir_cg[i][2] as f64);
            }
        }
        if slope >= 0.0 {
            for i in 0..n {
                dir_cg[i] = [-grad_cg[i][0], -grad_cg[i][1], -grad_cg[i][2]];
            }
            slope = -grad_cg
                .iter()
                .enumerate()
                .filter(|(i, _)| !problem.pinned[*i])
                .map(|(_, g)| (g[0] as f64).powi(2) + (g[1] as f64).powi(2) + (g[2] as f64).powi(2))
                .sum::<f64>();
        }
        if slope.abs() <= 1e-24 {
            break;
        }
        let mut alpha = 1.0_f32 / problem.edge_weights.iter().copied().fold(1.0_f32, f32::max);
        for _ in 0..20 {
            for i in 0..n {
                if problem.pinned[i] {
                    trial[i] = pos_cg[i];
                } else {
                    trial[i] = [
                        pos_cg[i][0] + alpha * dir_cg[i][0],
                        pos_cg[i][1] + alpha * dir_cg[i][1],
                        pos_cg[i][2] + alpha * dir_cg[i][2],
                    ];
                }
            }
            let e_try = problem.eval_energy_grad(&trial, &mut dummy_g);
            if e_try <= e_cg + 1e-4 * alpha * (slope as f32) {
                pos_cg.copy_from_slice(&trial);
                break;
            }
            alpha *= 0.5;
        }
        prev_grad_cg.copy_from_slice(&grad_cg);
        e_cg = problem.eval_energy_grad(&pos_cg, &mut grad_cg);

        let mut num = 0.0_f64;
        let mut den = 0.0_f64;
        for i in 0..n {
            if !problem.pinned[i] {
                for c in 0..3 {
                    let g_new = grad_cg[i][c] as f64;
                    let g_old = prev_grad_cg[i][c] as f64;
                    num += g_new * (g_new - g_old);
                    den += g_old * g_old;
                }
            }
        }
        let beta = if den > 1e-30 {
            (num / den).max(0.0) as f32
        } else {
            0.0
        };
        for i in 0..n {
            if !problem.pinned[i] {
                for c in 0..3 {
                    dir_cg[i][c] = -grad_cg[i][c] + beta * dir_cg[i][c];
                }
            }
        }
    }
    let cg_grad_rms = compute_free_rms(&grad_cg, &problem.pinned);

    Ok(FairingComparison {
        initial_energy,
        initial_grad_rms,
        nedo_energy: nedo_rep.final_energy,
        nedo_grad_rms: nedo_rep.final_grad_rms,
        gd_energy: e_gd,
        gd_grad_rms,
        cg_energy: e_cg,
        cg_grad_rms,
    })
}

/// Summary metrics for one solver run on fairing or quadratic benchmarks.
#[derive(Debug, Clone)]
pub struct SolverSummary {
    pub name: String,
    pub iterations: usize,
    pub wall_ms: f64,
    pub initial_energy: f64,
    pub final_energy: f64,
    pub final_grad_rms: f64,
    pub energy_ratio_10: f64,
    pub energy_ratio_30: f64,
    pub energy_ratio_100: f64,
    pub energy_increase_steps: usize,
    pub fallback_steps: usize,
    pub approx_macs_per_vert_iter: usize,
}

/// Strong-comparator fairing comparison across NeDO, Verify/Fallback NeDO, L-BFGS, PR-NCG,
/// Hessian Jacobi-PCG, Chebyshev-GS, `faer` Gauss-Newton Cholesky, and GD.
#[derive(Debug, Clone)]
pub struct FairingStrongComparison {
    pub n_verts: usize,
    pub n_edges: usize,
    pub stiff_ratio: f32,
    pub initial_energy: f64,
    pub initial_grad_rms: f64,
    pub solvers: Vec<SolverSummary>,
}

/// Quadratic SPD benchmark case reproducing Greg's E0/E1 audit workloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuadraticBenchmarkCase {
    TriGrid30x30K100Scale1e3,
    TriGrid30x30K100Scale1,
    TriGrid30x30K1000Scale1e3,
    TriGrid30x30Hetero1To1e3,
    HeavyTailedRandomGraphNonMesh,
    TriGrid30x30AxisX,
    TriGrid30x30AxisY,
}

impl QuadraticBenchmarkCase {
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::TriGrid30x30K100Scale1e3 => "tri_grid_30x30_k100_scale_1e-3",
            Self::TriGrid30x30K100Scale1 => "tri_grid_30x30_k100_scale_1.0",
            Self::TriGrid30x30K1000Scale1e3 => "tri_grid_30x30_k1000_scale_1e-3",
            Self::TriGrid30x30Hetero1To1e3 => "tri_grid_30x30_hetero_1_1e3",
            Self::HeavyTailedRandomGraphNonMesh => "heavy_tailed_random_graph_nonmesh",
            Self::TriGrid30x30AxisX => "tri_grid_30x30_axis_x",
            Self::TriGrid30x30AxisY => "tri_grid_30x30_axis_y",
        }
    }

    #[must_use]
    pub fn all() -> &'static [Self] {
        &[
            Self::TriGrid30x30K100Scale1e3,
            Self::TriGrid30x30K100Scale1,
            Self::TriGrid30x30K1000Scale1e3,
            Self::TriGrid30x30Hetero1To1e3,
            Self::HeavyTailedRandomGraphNonMesh,
            Self::TriGrid30x30AxisX,
            Self::TriGrid30x30AxisY,
        ]
    }
}

/// Full comparative report for one synthetic SPD quadratic case.
#[derive(Debug, Clone)]
pub struct QuadraticBenchmarkReport {
    pub case_id: String,
    pub n_verts: usize,
    pub n_edges: usize,
    pub approx_macs_per_vert_matvec: usize,
    pub initial_energy: f64,
    pub solvers: Vec<SolverSummary>,
}

fn eval_fairing_f64(problem: &MeshFairingProblem, pos: &[f64], grad: &mut [f64]) -> f64 {
    grad.fill(0.0);
    let mut energy = 0.0_f64;
    for (ei, &[ia, ib]) in problem.edges.iter().enumerate() {
        let a = ia as usize;
        let b = ib as usize;
        let w = problem.edge_weights[ei] as f64;
        let l0 = problem.rest_lengths[ei] as f64;
        let dx = pos[a * 3] - pos[b * 3];
        let dy = pos[a * 3 + 1] - pos[b * 3 + 1];
        let dz = pos[a * 3 + 2] - pos[b * 3 + 2];
        let d2 = dx * dx + dy * dy + dz * dz;
        let d = d2.sqrt().max(1.0e-8);
        energy += 0.5 * w * d2;
        let bw = (problem.biharmonic_weight as f64) * w;
        let diff = d - l0;
        energy += 0.5 * bw * diff * diff;
        let coeff = w + bw * diff / d;
        let gx = coeff * dx;
        let gy = coeff * dy;
        let gz = coeff * dz;
        if !problem.pinned[a] {
            grad[a * 3] += gx;
            grad[a * 3 + 1] += gy;
            grad[a * 3 + 2] += gz;
        }
        if !problem.pinned[b] {
            grad[b * 3] -= gx;
            grad[b * 3 + 1] -= gy;
            grad[b * 3 + 2] -= gz;
        }
    }
    energy
}

fn free_rms_f64(grad: &[f64], pinned: &[bool]) -> f64 {
    let mut sum_sq = 0.0_f64;
    let mut n_free = 0usize;
    for (i, &pin) in pinned.iter().enumerate() {
        if !pin {
            n_free += 1;
            let gx = grad[i * 3];
            let gy = grad[i * 3 + 1];
            let gz = grad[i * 3 + 2];
            sum_sq += gx * gx + gy * gy + gz * gz;
        }
    }
    if n_free == 0 {
        return 0.0;
    }
    (sum_sq / (n_free * 3) as f64).sqrt()
}

fn dot_f64(a: &[f64], b: &[f64]) -> f64 {
    let mut s = 0.0_f64;
    for (x, y) in a.iter().zip(b.iter()) {
        s += x * y;
    }
    s
}

/// Properly configured Polak-Ribiere+ Nonlinear CG with Barzilai-Borwein initial step + Armijo backtracking.
fn run_pr_ncg_f64<F>(
    x0: &[f64],
    pinned: &[bool],
    iters: usize,
    grad_tol: f64,
    mut eval: F,
) -> (Vec<f64>, usize, f64, f64, f64, f64, f64, f64)
where
    F: FnMut(&[f64], &mut [f64]) -> f64,
{
    let dim = x0.len();
    let mut x = x0.to_vec();
    let mut g = vec![0.0_f64; dim];
    let mut g_prev = vec![0.0_f64; dim];
    let mut d = vec![0.0_f64; dim];
    let mut x_try = vec![0.0_f64; dim];
    let mut g_try = vec![0.0_f64; dim];

    let e0 = eval(&x, &mut g);
    let mut e = e0;
    let mut e10 = e0;
    let mut e30 = e0;
    let mut e100 = e0;

    for i in 0..dim {
        d[i] = -g[i];
    }

    // Initial step guess via finite-difference directional curvature along -g
    let g_norm = dot_f64(&g, &g).sqrt();
    let mut alpha_init = 1.0_f64;
    if g_norm > 1.0e-20 {
        let eps = 1.0e-5 / g_norm;
        for i in 0..dim {
            x_try[i] = x[i] + eps * d[i];
        }
        let _ = eval(&x_try, &mut g_try);
        let mut d_hd = 0.0_f64;
        for i in 0..dim {
            d_hd += d[i] * (g_try[i] - g[i]) / eps;
        }
        if d_hd > 1.0e-20 && d_hd.is_finite() {
            alpha_init = (g_norm * g_norm / d_hd).clamp(1.0e-10, 1.0e4);
        }
    }

    let mut done = 0usize;
    for k in 0..iters {
        if free_rms_f64(&g, pinned) <= grad_tol {
            break;
        }
        let mut slope = dot_f64(&g, &d);
        if slope >= 0.0 {
            for i in 0..dim {
                d[i] = -g[i];
            }
            slope = -dot_f64(&g, &g);
        }
        if slope.abs() <= 1.0e-30 {
            break;
        }

        // Exact quadratic trial step along d via 1 directional gradient difference
        let d_norm = dot_f64(&d, &d).sqrt();
        let mut alpha = alpha_init;
        if d_norm > 1.0e-20 {
            let eps = 1.0e-5 / d_norm;
            for i in 0..dim {
                x_try[i] = x[i] + eps * d[i];
            }
            let _ = eval(&x_try, &mut g_try);
            let mut d_hd = 0.0_f64;
            for i in 0..dim {
                d_hd += d[i] * (g_try[i] - g[i]) / eps;
            }
            if d_hd > 1.0e-20 && d_hd.is_finite() {
                alpha = (-slope / d_hd).clamp(1.0e-10, 1.0e6);
            }
        }

        let mut accepted = false;
        for _ in 0..24 {
            for i in 0..dim {
                x_try[i] = x[i] + alpha * d[i];
            }
            let e_try = eval(&x_try, &mut g_try);
            if e_try.is_finite() && e_try <= e + 1.0e-4 * alpha * slope {
                g_prev.copy_from_slice(&g);
                x.copy_from_slice(&x_try);
                g.copy_from_slice(&g_try);
                e = e_try;
                alpha_init = alpha;
                accepted = true;
                break;
            }
            alpha *= 0.5;
        }
        if !accepted {
            break;
        }

        done = k + 1;
        if done == 10 {
            e10 = e;
        } else if done == 30 {
            e30 = e;
        } else if done == 100 {
            e100 = e;
        }

        // Polak-Ribiere+ beta
        let mut num = 0.0_f64;
        let mut den = 0.0_f64;
        for i in 0..dim {
            let dy = g[i] - g_prev[i];
            num += g[i] * dy;
            den += g_prev[i] * g_prev[i];
        }
        let beta = if (k + 1) % 50 == 0 || den <= 1.0e-30 {
            0.0
        } else {
            (num / den).max(0.0)
        };
        for i in 0..dim {
            d[i] = -g[i] + beta * d[i];
        }
    }
    if done < 10 {
        e10 = e;
    }
    if done < 30 {
        e30 = e;
    }
    if done < 100 {
        e100 = e;
    }
    let g_rms = free_rms_f64(&g, pinned);
    (
        x,
        done,
        e0,
        e,
        g_rms,
        e10 / e0.max(1e-30),
        e30 / e0.max(1e-30),
        e100 / e0.max(1e-30),
    )
}

/// Strong L-BFGS (`m = 10`) two-loop recursion with `gamma = (s^T y)/(y^T y)` scaling and Armijo backtracking.
fn run_lbfgs_f64<F>(
    x0: &[f64],
    pinned: &[bool],
    m: usize,
    iters: usize,
    grad_tol: f64,
    mut eval: F,
) -> (Vec<f64>, usize, f64, f64, f64, f64, f64, f64)
where
    F: FnMut(&[f64], &mut [f64]) -> f64,
{
    let dim = x0.len();
    let mut x = x0.to_vec();
    let mut g = vec![0.0_f64; dim];
    let mut x_try = vec![0.0_f64; dim];
    let mut g_try = vec![0.0_f64; dim];
    let mut q = vec![0.0_f64; dim];
    let mut r = vec![0.0_f64; dim];

    let e0 = eval(&x, &mut g);
    let mut e = e0;
    let mut e10 = e0;
    let mut e30 = e0;
    let mut e100 = e0;

    let mut s_hist: Vec<Vec<f64>> = Vec::with_capacity(m);
    let mut y_hist: Vec<Vec<f64>> = Vec::with_capacity(m);
    let mut rho_hist: Vec<f64> = Vec::with_capacity(m);

    // Initial inverse-curvature scale for iteration 0
    let g_norm = dot_f64(&g, &g).sqrt();
    let mut init_gamma = 1.0_f64;
    if g_norm > 1.0e-20 {
        let eps = 1.0e-5 / g_norm;
        for i in 0..dim {
            x_try[i] = x[i] - eps * g[i];
        }
        let _ = eval(&x_try, &mut g_try);
        let mut g_hg = 0.0_f64;
        for i in 0..dim {
            g_hg += (-g[i]) * (g_try[i] - g[i]) / eps;
        }
        if g_hg > 1.0e-20 && g_hg.is_finite() {
            init_gamma = (g_norm * g_norm / g_hg).clamp(1.0e-10, 1.0e4);
        }
    }

    let mut done = 0usize;
    for k in 0..iters {
        if free_rms_f64(&g, pinned) <= grad_tol {
            break;
        }
        q.copy_from_slice(&g);
        let h_len = s_hist.len();
        let mut alpha_buf = vec![0.0_f64; h_len];
        for idx in (0..h_len).rev() {
            let a = rho_hist[idx] * dot_f64(&s_hist[idx], &q);
            alpha_buf[idx] = a;
            for i in 0..dim {
                q[i] -= a * y_hist[idx][i];
            }
        }
        let gamma = if let (Some(sl), Some(yl)) = (s_hist.last(), y_hist.last()) {
            let yy = dot_f64(yl, yl);
            if yy > 1.0e-30 {
                (dot_f64(sl, yl) / yy).clamp(1.0e-12, 1.0e6)
            } else {
                init_gamma
            }
        } else {
            init_gamma
        };
        for i in 0..dim {
            r[i] = gamma * q[i];
        }
        for idx in 0..h_len {
            let b = rho_hist[idx] * dot_f64(&y_hist[idx], &r);
            let diff = alpha_buf[idx] - b;
            for i in 0..dim {
                r[i] += s_hist[idx][i] * diff;
            }
        }
        for v in &mut r {
            *v = -*v;
        }

        let mut slope = dot_f64(&g, &r);
        if slope >= 0.0 {
            for i in 0..dim {
                r[i] = -init_gamma * g[i];
            }
            slope = dot_f64(&g, &r);
            s_hist.clear();
            y_hist.clear();
            rho_hist.clear();
        }
        if slope.abs() <= 1.0e-30 {
            break;
        }

        let mut step = 1.0_f64;
        let mut accepted = false;
        for _ in 0..24 {
            for i in 0..dim {
                x_try[i] = x[i] + step * r[i];
            }
            let e_try = eval(&x_try, &mut g_try);
            if e_try.is_finite() && e_try <= e + 1.0e-4 * step * slope {
                let s_vec: Vec<f64> = (0..dim).map(|i| x_try[i] - x[i]).collect();
                let y_vec: Vec<f64> = (0..dim).map(|i| g_try[i] - g[i]).collect();
                let sy = dot_f64(&s_vec, &y_vec);
                if sy > 1.0e-30 * dot_f64(&s_vec, &s_vec).sqrt() * dot_f64(&y_vec, &y_vec).sqrt() {
                    if s_hist.len() == m {
                        s_hist.remove(0);
                        y_hist.remove(0);
                        rho_hist.remove(0);
                    }
                    rho_hist.push(1.0 / sy);
                    s_hist.push(s_vec);
                    y_hist.push(y_vec);
                }
                x.copy_from_slice(&x_try);
                g.copy_from_slice(&g_try);
                e = e_try;
                accepted = true;
                break;
            }
            step *= 0.5;
        }
        if !accepted {
            break;
        }
        done = k + 1;
        if done == 10 {
            e10 = e;
        } else if done == 30 {
            e30 = e;
        } else if done == 100 {
            e100 = e;
        }
    }
    if done < 10 {
        e10 = e;
    }
    if done < 30 {
        e30 = e;
    }
    if done < 100 {
        e100 = e;
    }
    let g_rms = free_rms_f64(&g, pinned);
    (
        x,
        done,
        e0,
        e,
        g_rms,
        e10 / e0.max(1e-30),
        e30 / e0.max(1e-30),
        e100 / e0.max(1e-30),
    )
}

/// Computes `fairing` Hessian-vector product `H(pos) * v` and block-diagonal inverse `(H_ii)^{-1}`
/// for strong Jacobi-PCG and Gauss-Newton / Chebyshev-GS comparators.
fn fairing_assemble_hessian_csr(
    problem: &MeshFairingProblem,
    pos: &[f64],
) -> (CsrMatrix, Vec<f64>) {
    let n = problem.positions.len();
    let dim = n * 3;
    let mut triplets: Vec<(usize, usize, f64)> = Vec::with_capacity(problem.edges.len() * 18 + dim);
    let mut rhs = vec![0.0_f64; dim];
    let mut grad = vec![0.0_f64; dim];
    let _ = eval_fairing_f64(problem, pos, &mut grad);
    for i in 0..dim {
        rhs[i] = -grad[i];
    }

    for (ei, &[ia, ib]) in problem.edges.iter().enumerate() {
        let a = ia as usize;
        let b = ib as usize;
        let w = problem.edge_weights[ei] as f64;
        let l0 = problem.rest_lengths[ei] as f64;
        let dx = pos[a * 3] - pos[b * 3];
        let dy = pos[a * 3 + 1] - pos[b * 3 + 1];
        let dz = pos[a * 3 + 2] - pos[b * 3 + 2];
        let d2 = dx * dx + dy * dy + dz * dz;
        let d = d2.sqrt().max(1.0e-8);
        let bw = (problem.biharmonic_weight as f64) * w;
        let diff = d - l0;
        let k_iso = (w + bw * diff / d).max(1.0e-8);
        // SPD Gauss-Newton + clamped tangent term along edge direction
        let dir = [dx / d, dy / d, dz / d];
        let k_axial = bw * (l0 / d).min(1.0);
        let mut block = [[0.0_f64; 3]; 3];
        // Mirror the axial outer product before summing contributions from
        // different edges. Cancellation can magnify independent roundoff.
        for r in 0..3 {
            for c in 0..=r {
                let diag = if r == c { k_iso } else { 0.0 };
                block[r][c] =
                    (diag + k_axial * dir[r] * dir[c]).max(if r == c { 1.0e-8 } else { -1.0e9 });
                block[c][r] = block[r][c];
            }
        }
        let pin_a = problem.pinned[a];
        let pin_b = problem.pinned[b];
        for (r, row) in block.iter().enumerate() {
            for (c, &v) in row.iter().enumerate() {
                if !pin_a {
                    triplets.push((a * 3 + r, a * 3 + c, v));
                }
                if !pin_b {
                    triplets.push((b * 3 + r, b * 3 + c, v));
                }
                if !pin_a && !pin_b {
                    triplets.push((a * 3 + r, b * 3 + c, -v));
                    triplets.push((b * 3 + r, a * 3 + c, -v));
                }
            }
        }
    }
    for (i, &pin) in problem.pinned.iter().enumerate() {
        if pin {
            for c in 0..3 {
                triplets.push((i * 3 + c, i * 3 + c, 1.0));
                rhs[i * 3 + c] = 0.0;
            }
        }
    }
    let mat = CsrMatrix::from_triplets(dim, dim, &triplets).expect("valid fairing CSR triplets");
    (mat, rhs)
}

/// Runs strong-comparator benchmarks on `MeshFairingProblem`:
/// Pure NeDO, NeDO Verify/Fallback, L-BFGS (`m=10`), Strong PR-NCG, Jacobi-PCG (Newton),
/// Chebyshev-GS (Newton), `faer` Sparse Cholesky (Gauss-Newton), and GD + Armijo.
pub fn compare_fairing_solvers_strong(
    problem: &MeshFairingProblem,
    iters: usize,
    nedo_cfg: NedoConfig,
) -> Result<FairingStrongComparison, NumericsError> {
    let n = problem.positions.len();
    let dim = n * 3;
    let x0_f64: Vec<f64> = problem
        .positions
        .iter()
        .flat_map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
        .collect();
    let mut grad0 = vec![0.0_f64; dim];
    let e0 = eval_fairing_f64(problem, &x0_f64, &mut grad0);
    let g0_rms = free_rms_f64(&grad0, &problem.pinned);
    let avg_deg = (problem.graph.neighbors.len() as f64 / n.max(1) as f64).round() as usize;
    let matvec_macs = avg_deg * 3;

    let mut solvers = Vec::new();
    let nedo = NedoCpuOptimizer::with_embedded_weights(nedo_cfg)?;

    // 1. Pure NeDO (unverified fixed/tol loop)
    {
        let mut pos = problem.positions.clone();
        let mut grad = vec![[0.0_f32; 3]; n];
        let mut hist = NedoHistory::new(n, nedo_cfg.initial_scale);
        let t0 = Instant::now();
        let mut e = problem.eval_energy_grad(&pos, &mut grad) as f64;
        let mut e10 = e0;
        let mut e30 = e0;
        let mut e100 = e0;
        let mut inc_steps = 0usize;
        let mut done = 0usize;
        for k in 0..iters {
            let res = nedo.step(&problem.graph, &grad, &problem.pinned, &mut hist)?;
            for i in 0..n {
                if !problem.pinned[i] {
                    pos[i][0] += res.updates[i][0];
                    pos[i][1] += res.updates[i][1];
                    pos[i][2] += res.updates[i][2];
                }
            }
            let e_new = problem.eval_energy_grad(&pos, &mut grad) as f64;
            if e_new > e {
                inc_steps += 1;
            }
            e = e_new;
            done = k + 1;
            if done == 10 {
                e10 = e;
            } else if done == 30 {
                e30 = e;
            } else if done == 100 {
                e100 = e;
            }
        }
        let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
        if done < 10 {
            e10 = e;
        }
        if done < 30 {
            e30 = e;
        }
        if done < 100 {
            e100 = e;
        }
        solvers.push(SolverSummary {
            name: "NeDO (pure 2026-12-05)".to_string(),
            iterations: done,
            wall_ms,
            initial_energy: e0,
            final_energy: e,
            final_grad_rms: compute_free_rms(&grad, &problem.pinned) as f64,
            energy_ratio_10: e10 / e0.max(1e-30),
            energy_ratio_30: e30 / e0.max(1e-30),
            energy_ratio_100: e100 / e0.max(1e-30),
            energy_increase_steps: inc_steps,
            fallback_steps: 0,
            approx_macs_per_vert_iter: NEDO_MACS_PER_VERT_ITER,
        });
    }

    // 2. NeDO + Verify-then-Fallback
    {
        let mut pos = problem.positions.clone();
        let t0 = Instant::now();
        let rep = nedo.minimize_energy_verified(
            &problem.graph,
            &mut pos,
            &problem.pinned,
            iters,
            1.0e-7,
            NedoVerifyFallbackConfig::default(),
            |p, g| problem.eval_energy_grad(p, g),
            None,
        )?;
        let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
        solvers.push(SolverSummary {
            name: "NeDO + Verify/Fallback".to_string(),
            iterations: rep.iterations,
            wall_ms,
            initial_energy: e0,
            final_energy: rep.final_energy as f64,
            final_grad_rms: rep.final_grad_rms as f64,
            energy_ratio_10: f64::NAN,
            energy_ratio_30: f64::NAN,
            energy_ratio_100: rep.final_energy as f64 / e0.max(1e-30),
            energy_increase_steps: rep.energy_increase_steps,
            fallback_steps: rep.fallback_steps,
            approx_macs_per_vert_iter: NEDO_MACS_PER_VERT_ITER,
        });
    }

    // 3. L-BFGS (m = 10)
    {
        let t0 = Instant::now();
        let (_, done, _, e_fin, g_rms, r10, r30, r100) =
            run_lbfgs_f64(&x0_f64, &problem.pinned, 10, iters, 1.0e-7, |x, g| {
                eval_fairing_f64(problem, x, g)
            });
        let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
        solvers.push(SolverSummary {
            name: "L-BFGS (m=10)".to_string(),
            iterations: done,
            wall_ms,
            initial_energy: e0,
            final_energy: e_fin,
            final_grad_rms: g_rms,
            energy_ratio_10: r10,
            energy_ratio_30: r30,
            energy_ratio_100: r100,
            energy_increase_steps: 0,
            fallback_steps: 0,
            approx_macs_per_vert_iter: matvec_macs + 60,
        });
    }

    // 4. Strong Polak-Ribiere+ NCG
    {
        let t0 = Instant::now();
        let (_, done, _, e_fin, g_rms, r10, r30, r100) =
            run_pr_ncg_f64(&x0_f64, &problem.pinned, iters, 1.0e-7, |x, g| {
                eval_fairing_f64(problem, x, g)
            });
        let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
        solvers.push(SolverSummary {
            name: "PR-NCG (strong)".to_string(),
            iterations: done,
            wall_ms,
            initial_energy: e0,
            final_energy: e_fin,
            final_grad_rms: g_rms,
            energy_ratio_10: r10,
            energy_ratio_30: r30,
            energy_ratio_100: r100,
            energy_increase_steps: 0,
            fallback_steps: 0,
            approx_macs_per_vert_iter: matvec_macs * 2 + 15,
        });
    }

    // 5. Gauss-Newton + faer Sparse Cholesky (5 outer Newton steps)
    {
        let mut x = x0_f64.clone();
        let mut g = vec![0.0_f64; dim];
        let mut x_try = vec![0.0_f64; dim];
        let mut g_try = vec![0.0_f64; dim];
        let t0 = Instant::now();
        let mut e = eval_fairing_f64(problem, &x, &mut g);
        let mut newton_steps = 0usize;
        for _ in 0..8 {
            if free_rms_f64(&g, &problem.pinned) <= 1.0e-7 {
                break;
            }
            let (h_mat, rhs) = fairing_assemble_hessian_csr(problem, &x);
            let sol = h_mat.cholesky_solve_faer(&DVector::from_vec(rhs))?;
            let slope = dot_f64(&g, &sol.data);
            let mut alpha = 1.0_f64;
            let mut ok = false;
            for _ in 0..16 {
                for i in 0..dim {
                    x_try[i] = x[i] + alpha * sol.data[i];
                }
                let e_try = eval_fairing_f64(problem, &x_try, &mut g_try);
                if e_try.is_finite()
                    && (slope >= 0.0 && e_try <= e || e_try <= e + 1.0e-4 * alpha * slope)
                {
                    x.copy_from_slice(&x_try);
                    g.copy_from_slice(&g_try);
                    e = e_try;
                    ok = true;
                    break;
                }
                alpha *= 0.5;
            }
            newton_steps += 1;
            if !ok {
                break;
            }
        }
        let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
        let g_rms = free_rms_f64(&g, &problem.pinned);
        solvers.push(SolverSummary {
            name: "Newton + faer LLT".to_string(),
            iterations: newton_steps,
            wall_ms,
            initial_energy: e0,
            final_energy: e,
            final_grad_rms: g_rms,
            energy_ratio_10: e / e0.max(1e-30),
            energy_ratio_30: e / e0.max(1e-30),
            energy_ratio_100: e / e0.max(1e-30),
            energy_increase_steps: 0,
            fallback_steps: 0,
            approx_macs_per_vert_iter: matvec_macs,
        });
    }

    // 6. Gauss-Newton + Jacobi-PCG (3 outer Newton steps, inner PCG budget = iters)
    {
        let mut x = x0_f64.clone();
        let mut g = vec![0.0_f64; dim];
        let mut x_try = vec![0.0_f64; dim];
        let mut g_try = vec![0.0_f64; dim];
        let t0 = Instant::now();
        let mut e = eval_fairing_f64(problem, &x, &mut g);
        let mut total_pcg_iters = 0usize;
        for _ in 0..4 {
            if free_rms_f64(&g, &problem.pinned) <= 1.0e-7 || total_pcg_iters >= iters {
                break;
            }
            let (h_mat, rhs) = fairing_assemble_hessian_csr(problem, &x);
            let rem = (iters - total_pcg_iters).max(1);
            let (dx, used) = h_mat
                .cg_solve(&DVector::from_vec(rhs), 1.0e-8, rem)
                .unwrap_or_else(|_| (DVector::zeros(dim), rem));
            total_pcg_iters += used;
            let mut alpha = 1.0_f64;
            for _ in 0..16 {
                for i in 0..dim {
                    x_try[i] = x[i] + alpha * dx.data[i];
                }
                let e_try = eval_fairing_f64(problem, &x_try, &mut g_try);
                if e_try.is_finite() && e_try <= e {
                    x.copy_from_slice(&x_try);
                    g.copy_from_slice(&g_try);
                    e = e_try;
                    break;
                }
                alpha *= 0.5;
            }
        }
        let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
        let g_rms = free_rms_f64(&g, &problem.pinned);
        solvers.push(SolverSummary {
            name: "Gauss-Newton + Jacobi-PCG".to_string(),
            iterations: total_pcg_iters,
            wall_ms,
            initial_energy: e0,
            final_energy: e,
            final_grad_rms: g_rms,
            energy_ratio_10: f64::NAN,
            energy_ratio_30: f64::NAN,
            energy_ratio_100: e / e0.max(1e-30),
            energy_increase_steps: 0,
            fallback_steps: 0,
            approx_macs_per_vert_iter: matvec_macs + 15,
        });
    }

    // 7. Gauss-Newton + Chebyshev-GS
    {
        let mut x = x0_f64.clone();
        let mut g = vec![0.0_f64; dim];
        let mut x_try = vec![0.0_f64; dim];
        let mut g_try = vec![0.0_f64; dim];
        let t0 = Instant::now();
        let mut e = eval_fairing_f64(problem, &x, &mut g);
        let mut total_gs_iters = 0usize;
        for _ in 0..4 {
            if free_rms_f64(&g, &problem.pinned) <= 1.0e-7 || total_gs_iters >= iters {
                break;
            }
            let (h_mat, rhs) = fairing_assemble_hessian_csr(problem, &x);
            let rem = (iters - total_gs_iters).max(1);
            let (dx, used) = solve_chebyshev_gs_csr(&h_mat, &rhs, 1.0e-8, rem, 0.94);
            total_gs_iters += used;
            let mut alpha = 1.0_f64;
            for _ in 0..16 {
                for i in 0..dim {
                    x_try[i] = x[i] + alpha * dx[i];
                }
                let e_try = eval_fairing_f64(problem, &x_try, &mut g_try);
                if e_try.is_finite() && e_try <= e {
                    x.copy_from_slice(&x_try);
                    g.copy_from_slice(&g_try);
                    e = e_try;
                    break;
                }
                alpha *= 0.5;
            }
        }
        let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
        let g_rms = free_rms_f64(&g, &problem.pinned);
        solvers.push(SolverSummary {
            name: "Gauss-Newton + Chebyshev-GS".to_string(),
            iterations: total_gs_iters,
            wall_ms,
            initial_energy: e0,
            final_energy: e,
            final_grad_rms: g_rms,
            energy_ratio_10: f64::NAN,
            energy_ratio_30: f64::NAN,
            energy_ratio_100: e / e0.max(1e-30),
            energy_increase_steps: 0,
            fallback_steps: 0,
            approx_macs_per_vert_iter: matvec_macs + 6,
        });
    }

    Ok(FairingStrongComparison {
        n_verts: n,
        n_edges: problem.edges.len(),
        stiff_ratio: problem.stiff_ratio_est(),
        initial_energy: e0,
        initial_grad_rms: g0_rms,
        solvers,
    })
}

impl MeshFairingProblem {
    fn stiff_ratio_est(&self) -> f32 {
        let mut min_w = f32::INFINITY;
        let mut max_w = 0.0_f32;
        for &w in &self.edge_weights {
            if w > 0.0 {
                min_w = min_w.min(w);
                max_w = max_w.max(w);
            }
        }
        if min_w.is_finite() && min_w > 0.0 {
            max_w / min_w
        } else {
            1.0
        }
    }
}

/// Incomplete Cholesky zero-fill (`IC(0)`) lower-triangular CSR factor for SPD matrices.
struct Ic0Factor {
    n: usize,
    row_ptr: Vec<usize>,
    col_idx: Vec<usize>,
    vals: Vec<f64>,
    diag: Vec<f64>,
}

impl Ic0Factor {
    fn factorize(mat: &CsrMatrix) -> Option<Self> {
        let n = mat.rows;
        if mat.cols != n {
            return None;
        }
        // Extract lower-triangular part (strictly lower in CSR + diagonal in `diag`).
        let mut row_ptr = Vec::with_capacity(n + 1);
        let mut col_idx = Vec::new();
        let mut vals = Vec::new();
        let mut diag = vec![0.0_f64; n];
        row_ptr.push(0);
        for i in 0..n {
            for idx in mat.row_ptr[i]..mat.row_ptr[i + 1] {
                let j = mat.col_idx[idx];
                let v = mat.values[idx];
                if j < i {
                    col_idx.push(j);
                    vals.push(v);
                } else if j == i {
                    diag[i] = v;
                }
            }
            row_ptr.push(col_idx.len());
        }

        // Shift diagonal minimally if needed to keep IC(0) positive definite on ill-conditioned graphs.
        let mut shift = 0.0_f64;
        for attempt in 0..8 {
            let mut l_vals = vals.clone();
            let mut l_diag: Vec<f64> = diag.iter().map(|&d| d + shift).collect();
            let mut ok = true;
            let mut col_to_pos = vec![usize::MAX; n];

            for i in 0..n {
                for p in row_ptr[i]..row_ptr[i + 1] {
                    col_to_pos[col_idx[p]] = p;
                }
                let mut sum_sq = 0.0_f64;
                for p in row_ptr[i]..row_ptr[i + 1] {
                    let j = col_idx[p];
                    let mut dot = l_vals[p];
                    for q in row_ptr[j]..row_ptr[j + 1] {
                        let k = col_idx[q];
                        let pos_ik = col_to_pos[k];
                        if pos_ik != usize::MAX {
                            dot -= l_vals[pos_ik] * l_vals[q];
                        }
                    }
                    let lv = dot / l_diag[j];
                    l_vals[p] = lv;
                    sum_sq += lv * lv;
                }
                for p in row_ptr[i]..row_ptr[i + 1] {
                    col_to_pos[col_idx[p]] = usize::MAX;
                }
                let rem = l_diag[i] - sum_sq;
                if rem <= 1.0e-14 || !rem.is_finite() {
                    ok = false;
                    break;
                }
                l_diag[i] = rem.sqrt();
            }

            if ok {
                // Build CSC/transpose indices implicitly by solving L y = r then L^T z = y using CSR
                return Some(Self {
                    n,
                    row_ptr,
                    col_idx,
                    vals: l_vals,
                    diag: l_diag,
                });
            }
            let max_d = diag.iter().copied().fold(1.0_f64, f64::max);
            shift = if attempt == 0 {
                1.0e-4 * max_d
            } else {
                shift * 10.0
            };
        }
        None
    }

    fn solve(&self, r: &[f64], z: &mut [f64]) {
        // Forward: L y = r
        for i in 0..self.n {
            let mut sum = r[i];
            for p in self.row_ptr[i]..self.row_ptr[i + 1] {
                sum -= self.vals[p] * z[self.col_idx[p]];
            }
            z[i] = sum / self.diag[i];
        }
        // Backward: L^T z = y (reverse row sweep scattering strictly-lower entries)
        for i in (0..self.n).rev() {
            z[i] /= self.diag[i];
            let zi = z[i];
            for p in self.row_ptr[i]..self.row_ptr[i + 1] {
                z[self.col_idx[p]] -= self.vals[p] * zi;
            }
        }
    }
}

fn csr_matvec_slice(mat: &CsrMatrix, x: &[f64], y: &mut [f64]) {
    for r in 0..mat.rows {
        let mut s = 0.0_f64;
        for idx in mat.row_ptr[r]..mat.row_ptr[r + 1] {
            s += mat.values[idx] * x[mat.col_idx[idx]];
        }
        y[r] = s;
    }
}

fn solve_chebyshev_gs_csr(
    mat: &CsrMatrix,
    rhs: &[f64],
    rel_tol: f64,
    max_iter: usize,
    rho: f64,
) -> (Vec<f64>, usize) {
    let n = mat.rows;
    let mut x = vec![0.0_f64; n];
    let mut x_prev = vec![0.0_f64; n];
    let mut r = vec![0.0_f64; n];
    let mut diag = vec![1.0_f64; n];
    for i in 0..n {
        for idx in mat.row_ptr[i]..mat.row_ptr[i + 1] {
            if mat.col_idx[idx] == i && mat.values[idx].abs() > 1.0e-15 {
                diag[i] = mat.values[idx];
                break;
            }
        }
    }
    let rhs_norm = dot_f64(rhs, rhs).sqrt().max(1.0e-30);
    let mut omega = 1.0_f64;
    let rho2 = rho * rho;
    let mut done = 0usize;

    for k in 0..max_iter {
        let x_old_iter = x.clone();
        // Forward GS sweep
        for i in 0..n {
            let mut sum = rhs[i];
            for idx in mat.row_ptr[i]..mat.row_ptr[i + 1] {
                let j = mat.col_idx[idx];
                if j != i {
                    sum -= mat.values[idx] * x[j];
                }
            }
            x[i] = sum / diag[i];
        }
        // Backward GS sweep (Symmetric GS keeps operator SPD so Chebyshev acceleration is valid)
        for i in (0..n).rev() {
            let mut sum = rhs[i];
            for idx in mat.row_ptr[i]..mat.row_ptr[i + 1] {
                let j = mat.col_idx[idx];
                if j != i {
                    sum -= mat.values[idx] * x[j];
                }
            }
            x[i] = sum / diag[i];
        }
        omega = if k == 0 {
            1.0 / (1.0 - 0.5 * rho2)
        } else {
            1.0 / (1.0 - 0.25 * rho2 * omega)
        };
        if k > 0 {
            for i in 0..n {
                x[i] = omega * (x[i] - x_prev[i]) + x_prev[i];
            }
        }
        x_prev = x_old_iter;
        done = k + 1;
        csr_matvec_slice(mat, &x, &mut r);
        let mut res2 = 0.0_f64;
        for i in 0..n {
            let d = rhs[i] - r[i];
            res2 += d * d;
        }
        if res2.sqrt() / rhs_norm <= rel_tol {
            break;
        }
    }
    (x, done)
}

fn solve_spd_quadratic_cg_family(
    mat: &CsrMatrix,
    x0: &[f64],
    x_star: &[f64],
    precond: &str,
    iters: usize,
) -> (usize, f64, f64, f64, f64, f64, f64, f64) {
    let n = mat.rows;
    let mut b = vec![0.0_f64; n];
    csr_matvec_slice(mat, x_star, &mut b);

    let mut x = x0.to_vec();
    let mut ax = vec![0.0_f64; n];
    csr_matvec_slice(mat, &x, &mut ax);
    let mut r = vec![0.0_f64; n];
    for i in 0..n {
        r[i] = b[i] - ax[i];
    }

    let mut diff: Vec<f64> = (0..n).map(|i| x[i] - x_star[i]).collect();
    let mut a_diff = vec![0.0_f64; n];
    csr_matvec_slice(mat, &diff, &mut a_diff);
    let e0 = 0.5 * dot_f64(&diff, &a_diff);

    let inv_diag: Vec<f64> = (0..n)
        .map(|i| {
            let mut d = 1.0_f64;
            for idx in mat.row_ptr[i]..mat.row_ptr[i + 1] {
                if mat.col_idx[idx] == i && mat.values[idx].abs() > 1.0e-15 {
                    d = mat.values[idx];
                    break;
                }
            }
            1.0 / d
        })
        .collect();
    let ic0 = if precond == "ic0" {
        Ic0Factor::factorize(mat)
    } else {
        None
    };

    let mut z = vec![0.0_f64; n];
    match precond {
        "jacobi" => {
            for i in 0..n {
                z[i] = r[i] * inv_diag[i];
            }
        }
        "ic0" => {
            if let Some(ref f) = ic0 {
                f.solve(&r, &mut z);
            } else {
                for i in 0..n {
                    z[i] = r[i] * inv_diag[i];
                }
            }
        }
        _ => z.copy_from_slice(&r),
    }

    let mut p = z.clone();
    let mut rz_old = dot_f64(&r, &z);
    let mut ap = vec![0.0_f64; n];
    let mut e = e0;
    let mut e10 = e0;
    let mut e30 = e0;
    let mut e100 = e0;
    let mut done = 0usize;

    for k in 0..iters {
        if rz_old <= 1.0e-60 {
            break;
        }
        csr_matvec_slice(mat, &p, &mut ap);
        let p_ap = dot_f64(&p, &ap);
        if p_ap <= 1.0e-60 || !p_ap.is_finite() {
            break;
        }
        let alpha = rz_old / p_ap;
        for i in 0..n {
            x[i] += alpha * p[i];
            r[i] -= alpha * ap[i];
            diff[i] = x[i] - x_star[i];
        }
        csr_matvec_slice(mat, &diff, &mut a_diff);
        e = 0.5 * dot_f64(&diff, &a_diff);
        done = k + 1;
        if done == 10 {
            e10 = e;
        } else if done == 30 {
            e30 = e;
        } else if done == 100 {
            e100 = e;
        }

        match precond {
            "jacobi" => {
                for i in 0..n {
                    z[i] = r[i] * inv_diag[i];
                }
            }
            "ic0" => {
                if let Some(ref f) = ic0 {
                    f.solve(&r, &mut z);
                } else {
                    for i in 0..n {
                        z[i] = r[i] * inv_diag[i];
                    }
                }
            }
            _ => z.copy_from_slice(&r),
        }
        let rz_new = dot_f64(&r, &z);
        let beta = rz_new / rz_old;
        for i in 0..n {
            p[i] = z[i] + beta * p[i];
        }
        rz_old = rz_new;
    }

    if done < 10 {
        e10 = e;
    }
    if done < 30 {
        e30 = e;
    }
    if done < 100 {
        e100 = e;
    }
    // The recursive residual can drift away from the represented iterate.
    // a_diff is the freshly evaluated gradient used for the reported energy.
    let g_rms = (dot_f64(&a_diff, &a_diff) / n as f64).sqrt();
    (
        done,
        e0,
        e,
        g_rms,
        e10 / e0.max(1e-60),
        e30 / e0.max(1e-60),
        e100 / e0.max(1e-60),
        0.0,
    )
}

fn splitmix64(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    ((z >> 11) as f64) / ((1u64 << 53) as f64)
}

struct QuadraticCase {
    graph: MeshGraphCsr,
    mat: CsrMatrix,
    x0: Vec<[f64; 3]>,
    x_star: Vec<[f64; 3]>,
    matvec_macs: usize,
}

fn build_quadratic_case(case: QuadraticBenchmarkCase) -> Result<QuadraticCase, NumericsError> {
    let mut rng = 0x517c_c1b7_2722_0a95_u64;
    let (n, edges_w): (usize, Vec<(u32, u32, f64)>) = match case {
        QuadraticBenchmarkCase::HeavyTailedRandomGraphNonMesh => {
            let n = 900usize;
            let mut ew = Vec::new();
            // Spanning backbone + power-law / heavy-tailed random non-mesh shortcuts
            for i in 0..(n - 1) {
                let u1 = splitmix64(&mut rng);
                let w = 10.0_f64.powf(3.0 * u1);
                ew.push((i as u32, (i + 1) as u32, w));
            }
            for _ in 0..3200 {
                // Skewed hub vertex selection (heavy-tailed degree distribution)
                let u_a = splitmix64(&mut rng).powi(3);
                let u_b = splitmix64(&mut rng);
                let a = ((u_a * n as f64) as usize).min(n - 1);
                let b = ((u_b * n as f64) as usize).min(n - 1);
                if a != b {
                    let w = 10.0_f64.powf(3.5 * splitmix64(&mut rng));
                    ew.push((a as u32, b as u32, w));
                }
            }
            (n, ew)
        }
        _ => {
            let nx = 30usize;
            let ny = 30usize;
            let n = nx * ny;
            let k_scale = match case {
                QuadraticBenchmarkCase::TriGrid30x30K1000Scale1e3 => 1000.0_f64,
                QuadraticBenchmarkCase::TriGrid30x30Hetero1To1e3 => 1.0_f64,
                _ => 100.0_f64,
            };
            let mut ew = Vec::new();
            for j in 0..ny {
                for i in 0..nx {
                    let a = (j * nx + i) as u32;
                    let mut add_e = |b: u32| {
                        let w = if case == QuadraticBenchmarkCase::TriGrid30x30Hetero1To1e3 {
                            10.0_f64.powf(3.0 * splitmix64(&mut rng))
                        } else {
                            k_scale
                        };
                        ew.push((a, b, w));
                    };
                    if i + 1 < nx {
                        add_e(a + 1);
                    }
                    if j + 1 < ny {
                        add_e(a + nx as u32);
                    }
                    if i + 1 < nx && j + 1 < ny {
                        add_e(a + nx as u32 + 1);
                    }
                }
            }
            (n, ew)
        }
    };

    let raw_edges: Vec<[u32; 2]> = edges_w.iter().map(|&(a, b, _)| [a, b]).collect();
    let graph = MeshGraphCsr::from_edges(n, &raw_edges)?;

    // Build scalar SPD matrix A_s = I + L_w (applied identically to x, y, z -> 3*n block-diagonal SPD)
    let mut triplets: Vec<(usize, usize, f64)> = Vec::with_capacity(edges_w.len() * 12 + n * 3);
    let mut diag_s = vec![1.0_f64; n];
    for &(a_u, b_u, w) in &edges_w {
        let a = a_u as usize;
        let b = b_u as usize;
        diag_s[a] += w;
        diag_s[b] += w;
        for c in 0..3 {
            triplets.push((a * 3 + c, b * 3 + c, -w));
            triplets.push((b * 3 + c, a * 3 + c, -w));
        }
    }
    for (i, &d) in diag_s.iter().enumerate() {
        for c in 0..3 {
            triplets.push((i * 3 + c, i * 3 + c, d));
        }
    }
    let mat = CsrMatrix::from_triplets(n * 3, n * 3, &triplets)?;

    // Generate deterministic starting error delta_0 scaled to target norm
    let err_scale = match case {
        QuadraticBenchmarkCase::TriGrid30x30K100Scale1 => 1.0_f64,
        _ => 1.0e-3_f64,
    };
    let mut x_star = vec![[0.0_f64; 3]; n];
    let mut delta = vec![[0.0_f64; 3]; n];
    let mut sum_sq = 0.0_f64;
    for i in 0..n {
        for c in 0..3 {
            x_star[i][c] = 0.05 * (splitmix64(&mut rng) - 0.5);
            let v = match case {
                QuadraticBenchmarkCase::TriGrid30x30AxisX => {
                    if c == 0 {
                        splitmix64(&mut rng) - 0.5
                    } else {
                        0.0
                    }
                }
                QuadraticBenchmarkCase::TriGrid30x30AxisY => {
                    if c == 1 {
                        splitmix64(&mut rng) - 0.5
                    } else {
                        0.0
                    }
                }
                _ => splitmix64(&mut rng) - 0.5,
            };
            delta[i][c] = v;
            sum_sq += v * v;
        }
    }
    let cur_norm = sum_sq.sqrt().max(1.0e-30);
    let mut x0 = vec![[0.0_f64; 3]; n];
    for i in 0..n {
        for c in 0..3 {
            x0[i][c] = x_star[i][c] + delta[i][c] * (err_scale / cur_norm);
        }
    }
    let avg_deg = (graph.neighbors.len() as f64 / n as f64).round() as usize;
    Ok(QuadraticCase {
        graph,
        mat,
        x0,
        x_star,
        matvec_macs: avg_deg * 3,
    })
}

/// Independently reproduces Greg's E0/E1 synthetic SPD quadratic probes against strong comparators
/// (CG, Jacobi-PCG, IC(0)-PCG, L-BFGS m=10, PR-NCG, Chebyshev-GS, `faer` LLT, and Verify/Fallback NeDO).
pub fn run_greg_e0_quadratic_suite(
    nedo_cfg: NedoConfig,
    iters: usize,
) -> Result<Vec<QuadraticBenchmarkReport>, NumericsError> {
    let nedo = NedoCpuOptimizer::with_embedded_weights(nedo_cfg)?;
    let mut reports = Vec::new();

    for &case in QuadraticBenchmarkCase::all() {
        let QuadraticCase {
            graph,
            mat,
            x0: x0_v3,
            x_star: x_star_v3,
            matvec_macs,
        } = build_quadratic_case(case)?;
        let n = graph.n_verts;
        let dim = n * 3;
        let pinned = vec![false; n];
        let x0: Vec<f64> = x0_v3.iter().flat_map(|p| *p).collect();
        let x_star: Vec<f64> = x_star_v3.iter().flat_map(|p| *p).collect();
        let mut b = vec![0.0_f64; dim];
        csr_matvec_slice(&mat, &x_star, &mut b);

        let eval_quad = |pos: &[f64], grad: &mut [f64]| -> f64 {
            let mut diff = vec![0.0_f64; dim];
            for i in 0..dim {
                diff[i] = pos[i] - x_star[i];
            }
            csr_matvec_slice(&mat, &diff, grad);
            0.5 * dot_f64(&diff, grad)
        };
        let eval_quad_f32 = |pos: &[[f32; 3]], grad: &mut [[f32; 3]]| -> f32 {
            let mut diff = vec![0.0_f64; dim];
            for i in 0..n {
                diff[i * 3] = pos[i][0] as f64 - x_star[i * 3];
                diff[i * 3 + 1] = pos[i][1] as f64 - x_star[i * 3 + 1];
                diff[i * 3 + 2] = pos[i][2] as f64 - x_star[i * 3 + 2];
            }
            let mut g64 = vec![0.0_f64; dim];
            csr_matvec_slice(&mat, &diff, &mut g64);
            for i in 0..n {
                grad[i] = [
                    g64[i * 3] as f32,
                    g64[i * 3 + 1] as f32,
                    g64[i * 3 + 2] as f32,
                ];
            }
            (0.5 * dot_f64(&diff, &g64)) as f32
        };

        let mut g_tmp = vec![0.0_f64; dim];
        let e0 = eval_quad(&x0, &mut g_tmp);
        let mut solvers = Vec::new();

        // 1. Pure NeDO (Greg E0 probe)
        {
            let mut pos: Vec<[f32; 3]> = x0_v3
                .iter()
                .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
                .collect();
            let mut grad = vec![[0.0_f32; 3]; n];
            let mut hist = NedoHistory::new(n, nedo_cfg.initial_scale);
            let t0 = Instant::now();
            let mut e = eval_quad_f32(&pos, &mut grad) as f64;
            let e0_f = e;
            let mut e10 = e;
            let mut e30 = e;
            let mut e100 = e;
            let mut inc_steps = 0usize;
            for k in 0..iters {
                let res = nedo.step(&graph, &grad, &pinned, &mut hist)?;
                for i in 0..n {
                    pos[i][0] += res.updates[i][0];
                    pos[i][1] += res.updates[i][1];
                    pos[i][2] += res.updates[i][2];
                }
                let e_new = eval_quad_f32(&pos, &mut grad) as f64;
                if e_new > e {
                    inc_steps += 1;
                }
                e = e_new;
                if k + 1 == 10 {
                    e10 = e;
                }
                if k + 1 == 30 {
                    e30 = e;
                }
                if k + 1 == 100 {
                    e100 = e;
                }
            }
            let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            solvers.push(SolverSummary {
                name: "NeDO (pure 2026-12-05)".to_string(),
                iterations: iters,
                wall_ms,
                initial_energy: e0_f,
                final_energy: e,
                final_grad_rms: compute_free_rms(&grad, &pinned) as f64,
                energy_ratio_10: e10 / e0_f.max(1e-30),
                energy_ratio_30: e30 / e0_f.max(1e-30),
                energy_ratio_100: e100 / e0_f.max(1e-30),
                energy_increase_steps: inc_steps,
                fallback_steps: 0,
                approx_macs_per_vert_iter: NEDO_MACS_PER_VERT_ITER,
            });
        }

        // 2. NeDO + Verify-then-Fallback
        {
            let mut pos: Vec<[f32; 3]> = x0_v3
                .iter()
                .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
                .collect();
            let t0 = Instant::now();
            let rep = nedo.minimize_energy_verified(
                &graph,
                &mut pos,
                &pinned,
                iters,
                1.0e-8,
                NedoVerifyFallbackConfig::default(),
                eval_quad_f32,
                None,
            )?;
            let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            solvers.push(SolverSummary {
                name: "NeDO + Verify/Fallback".to_string(),
                iterations: rep.iterations,
                wall_ms,
                initial_energy: rep.initial_energy as f64,
                final_energy: rep.final_energy as f64,
                final_grad_rms: rep.final_grad_rms as f64,
                energy_ratio_10: f64::NAN,
                energy_ratio_30: f64::NAN,
                energy_ratio_100: rep.final_energy as f64 / (rep.initial_energy as f64).max(1e-30),
                energy_increase_steps: rep.energy_increase_steps,
                fallback_steps: rep.fallback_steps,
                approx_macs_per_vert_iter: NEDO_MACS_PER_VERT_ITER,
            });
        }

        // 3. Greg E1 Arm A: 15 iters NeDO warm-start -> Jacobi-PCG
        {
            let mut warm_attempts = 0;
            let mut pos: Vec<[f32; 3]> = x0_v3
                .iter()
                .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
                .collect();
            let mut grad = vec![[0.0_f32; 3]; n];
            let mut hist = NedoHistory::new(n, nedo_cfg.initial_scale);
            let t0 = Instant::now();
            let mut e_cur = eval_quad_f32(&pos, &mut grad) as f64;
            let mut fallback_early = 0usize;
            for _ in 0..15.min(iters) {
                // A rejected proposal costs one attempt. Hand all remaining
                // iterations to Jacobi-PCG as soon as warm-up ends.
                warm_attempts += 1;
                let res = nedo.step(&graph, &grad, &pinned, &mut hist)?;
                let mut cand = pos.clone();
                for i in 0..n {
                    cand[i][0] += res.updates[i][0];
                    cand[i][1] += res.updates[i][1];
                    cand[i][2] += res.updates[i][2];
                }
                let mut cand_g = vec![[0.0_f32; 3]; n];
                let e_cand = eval_quad_f32(&cand, &mut cand_g) as f64;
                if e_cand <= e_cur {
                    pos = cand;
                    grad = cand_g;
                    e_cur = e_cand;
                } else {
                    fallback_early += 1;
                    break;
                }
            }
            let x_warm: Vec<f64> = pos
                .iter()
                .flat_map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
                .collect();
            let (pcg_done, _, e_fin, g_rms, _, _, _, _) = solve_spd_quadratic_cg_family(
                &mat,
                &x_warm,
                &x_star,
                "jacobi",
                iters - warm_attempts,
            );
            let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            solvers.push(SolverSummary {
                name: "ArmA: NeDO(<=15) -> Jacobi-PCG".to_string(),
                iterations: warm_attempts + pcg_done,
                wall_ms,
                initial_energy: e0,
                final_energy: e_fin,
                final_grad_rms: g_rms,
                energy_ratio_10: f64::NAN,
                energy_ratio_30: f64::NAN,
                energy_ratio_100: e_fin / e0.max(1e-60),
                energy_increase_steps: 0,
                fallback_steps: fallback_early,
                approx_macs_per_vert_iter: matvec_macs,
            });
        }

        // 4. CG, 5. Jacobi-PCG, 6. IC(0)-PCG
        for &(label, precond, extra_macs) in &[
            ("CG", "none", 6usize),
            ("Jacobi-PCG", "jacobi", 9usize),
            ("IC(0)-PCG", "ic0", 24usize),
        ] {
            let t0 = Instant::now();
            let (done, _, e_fin, g_rms, r10, r30, r100, _) =
                solve_spd_quadratic_cg_family(&mat, &x0, &x_star, precond, iters);
            let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            solvers.push(SolverSummary {
                name: label.to_string(),
                iterations: done,
                wall_ms,
                initial_energy: e0,
                final_energy: e_fin,
                final_grad_rms: g_rms,
                energy_ratio_10: r10,
                energy_ratio_30: r30,
                energy_ratio_100: r100,
                energy_increase_steps: 0,
                fallback_steps: 0,
                approx_macs_per_vert_iter: matvec_macs + extra_macs,
            });
        }

        // 7. L-BFGS (m = 10)
        {
            let t0 = Instant::now();
            let (_, done, _, e_fin, g_rms, r10, r30, r100) =
                run_lbfgs_f64(&x0, &pinned, 10, iters, 1.0e-12, eval_quad);
            let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            solvers.push(SolverSummary {
                name: "L-BFGS (m=10)".to_string(),
                iterations: done,
                wall_ms,
                initial_energy: e0,
                final_energy: e_fin,
                final_grad_rms: g_rms,
                energy_ratio_10: r10,
                energy_ratio_30: r30,
                energy_ratio_100: r100,
                energy_increase_steps: 0,
                fallback_steps: 0,
                approx_macs_per_vert_iter: matvec_macs + 60,
            });
        }

        // 8. Chebyshev-GS
        {
            let t0 = Instant::now();
            let (x_gs, done) = solve_chebyshev_gs_csr(&mat, &b, 1.0e-10, iters, 0.94);
            let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            let mut g_gs = vec![0.0_f64; dim];
            let e_fin = eval_quad(&x_gs, &mut g_gs);
            solvers.push(SolverSummary {
                name: "Chebyshev-GS".to_string(),
                iterations: done,
                wall_ms,
                initial_energy: e0,
                final_energy: e_fin,
                final_grad_rms: free_rms_f64(&g_gs, &pinned),
                energy_ratio_10: f64::NAN,
                energy_ratio_30: f64::NAN,
                energy_ratio_100: e_fin / e0.max(1e-60),
                energy_increase_steps: 0,
                fallback_steps: 0,
                approx_macs_per_vert_iter: matvec_macs + 6,
            });
        }

        // 9. faer Sparse Cholesky Direct
        {
            let t0 = Instant::now();
            let factor = SparseCholeskyFactor::factorize(&mat)?;
            let sol = factor.solve(&DVector::from_vec(b.clone()))?;
            let wall_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            let mut g_f = vec![0.0_f64; dim];
            let e_fin = eval_quad(&sol.data, &mut g_f);
            solvers.push(SolverSummary {
                name: "faer Sparse LLT".to_string(),
                iterations: 1,
                wall_ms,
                initial_energy: e0,
                final_energy: e_fin,
                final_grad_rms: free_rms_f64(&g_f, &pinned),
                energy_ratio_10: e_fin / e0.max(1e-60),
                energy_ratio_30: e_fin / e0.max(1e-60),
                energy_ratio_100: e_fin / e0.max(1e-60),
                energy_increase_steps: 0,
                fallback_steps: 0,
                approx_macs_per_vert_iter: matvec_macs,
            });
        }

        reports.push(QuadraticBenchmarkReport {
            case_id: case.id().to_string(),
            n_verts: n,
            n_edges: graph.neighbors.len().saturating_sub(n) / 2,
            approx_macs_per_vert_matvec: matvec_macs,
            initial_energy: e0,
            solvers,
        });
    }
    Ok(reports)
}

#[cfg(test)]
mod quadratic_tests {
    use super::*;

    #[test]
    fn residual_is_recomputed_at_the_represented_position() {
        // Subtracting 1 from 1e16 rounds back to 1e16. CG's recursive
        // residual reaches zero, but the actual step ends at 0, not 1.
        let mat = CsrMatrix::from_triplets(1, 1, &[(0, 0, 1.)]).unwrap();
        let (steps, _, energy, rms, ..) =
            solve_spd_quadratic_cg_family(&mat, &[1e16], &[1.], "none", 1);
        assert_eq!(steps, 1);
        assert_eq!(energy, 0.5);
        assert_eq!(rms, 1.);
    }
}
