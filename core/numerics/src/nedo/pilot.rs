//! Non-physics geometric pilot: weighted surface fairing + edge-preserving regularization
//! on irregular meshes with pinned boundaries, comparing NeDO vs plain GD and Nonlinear CG.

use crate::NumericsError;

use super::cpu::{compute_free_rms, NedoConfig, NedoCpuOptimizer};
use super::graph::MeshGraphCsr;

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
                let y = env * (0.14 + 0.06 * (5.0 * std::f32::consts::PI * u).sin() * (4.0 * std::f32::consts::PI * v).cos());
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
        let beta = if den > 1e-30 { (num / den).max(0.0) as f32 } else { 0.0 };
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
