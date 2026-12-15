//! Domain-agnostic pure-Rust CPU FP32 NeDO forward pass and `minimize_energy` driver.

use crate::NumericsError;

use super::graph::MeshGraphCsr;
use super::weights::{
    NEDO_WIDTH, NedoWeights, OFF_B1, OFF_B2, OFF_B3, OFF_B4, OFF_BD1, OFF_BD2, OFF_BP, OFF_BS1,
    OFF_BS2, OFF_N1_B, OFF_N1_G, OFF_N2_B, OFF_N2_G, OFF_OUT_B, OFF_OUT_G, OFF_W1, OFF_W2, OFF_W3,
    OFF_W4, OFF_WD1, OFF_WD2, OFF_WP, OFF_WS1, OFF_WS2,
};

pub const MIN_LOG_SCALE: f32 = -20.0;
const LN_EPS: f32 = 1.0e-5;
const TINY_F32: f32 = f32::MIN_POSITIVE; // 1.1754944e-38

/// Policy for handling non-finite (`NaN`/`Inf`) input gradients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradSanitizePolicy {
    /// Reject any non-finite gradient component with `NumericsError::InvalidInput`.
    RejectNonFinite,
    /// Clamp/zero non-finite gradient components and report `sanitized_nonfinite`.
    ZeroNonFinite,
}

/// Configuration for `NedoCpuOptimizer` (and shared defaults for GPU kernels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NedoConfig {
    pub initial_scale: f32,
    pub max_log_scale: f32,
    pub reflection_equivariance: bool,
    pub grad_policy: GradSanitizePolicy,
}

impl Default for NedoConfig {
    fn default() -> Self {
        Self {
            initial_scale: 1.0e-4,
            max_log_scale: 8.0,
            reflection_equivariance: false,
            grad_policy: GradSanitizePolicy::RejectNonFinite,
        }
    }
}

/// Optimization history carried across NeDO iterations (`khis = 1`).
#[derive(Debug, Clone, PartialEq)]
pub struct NedoHistory {
    pub last_grad: Vec<[f32; 3]>,
    pub last_update: Vec<[f32; 3]>,
    pub log_scale: [f32; 3],
}

impl NedoHistory {
    #[must_use]
    pub fn new(n_verts: usize, initial_scale: f32) -> Self {
        let ls = initial_scale.max(1.0e-9).ln();
        Self {
            last_grad: vec![[0.0; 3]; n_verts],
            last_update: vec![[0.0; 3]; n_verts],
            log_scale: [ls; 3],
        }
    }

    pub fn reset(&mut self, initial_scale: f32) {
        let ls = initial_scale.max(1.0e-9).ln();
        self.last_grad.fill([0.0; 3]);
        self.last_update.fill([0.0; 3]);
        self.log_scale = [ls; 3];
    }
}

/// Output of one NeDO optimizer step.
#[derive(Debug, Clone, PartialEq)]
pub struct NedoStepResult {
    pub directions: Vec<[f32; 3]>,
    pub updates: Vec<[f32; 3]>,
    pub log_scale: [f32; 3],
    pub grad_rms: f32,
    pub sanitized_nonfinite: usize,
}

/// Report returned by `NedoCpuOptimizer::minimize_energy`.
#[derive(Debug, Clone, PartialEq)]
pub struct NedoMinimizeReport {
    pub iterations: usize,
    pub initial_energy: f32,
    pub final_energy: f32,
    pub initial_grad_rms: f32,
    pub final_grad_rms: f32,
    pub converged: bool,
    pub final_log_scale: [f32; 3],
}

/// Configuration for `propose -> verify -> fallback` minimization (`minimize_energy_verified`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NedoVerifyFallbackConfig {
    /// Non-monotone Grippo-Lampariello window `m` (`1` = strict monotone decrease; `4` = allow transient ripples bounded by max of last 4 energies).
    pub monotone_window: usize,
    /// Armijo sufficient-decrease slope parameter `c1` (default `1e-4`).
    pub armijo_c1: f32,
    /// Maximum Armijo line-search halvings in classical fallback (default `28`).
    pub fallback_max_backtracks: usize,
    /// Optional consecutive-rejection threshold after which NeDO proposals are bypassed in favor of classical PR-NCG (`0` = always keep trying NeDO).
    pub fallback_lockout_after: usize,
}

impl Default for NedoVerifyFallbackConfig {
    fn default() -> Self {
        Self {
            monotone_window: 1,
            armijo_c1: 1.0e-4,
            fallback_max_backtracks: 28,
            fallback_lockout_after: 3,
        }
    }
}

/// Report returned by `NedoCpuOptimizer::minimize_energy_verified`.
#[derive(Debug, Clone, PartialEq)]
pub struct NedoVerifiedReport {
    pub iterations: usize,
    pub proposer_steps: usize,
    pub fallback_steps: usize,
    pub rejected_proposals: usize,
    pub energy_increase_steps: usize,
    pub initial_energy: f32,
    pub final_energy: f32,
    pub initial_grad_rms: f32,
    pub final_grad_rms: f32,
    pub converged: bool,
    pub final_log_scale: [f32; 3],
}

#[inline]
fn soft_clip(v: f32) -> f32 {
    10.0 * (v * 0.1).clamp(-20.0, 20.0).tanh()
}

#[inline]
fn silu(x: f32) -> f32 {
    x / (1.0 + (-x.clamp(-80.0, 80.0)).exp())
}

#[inline]
fn erf_f32(x: f32) -> f32 {
    let s = if x >= 0.0 { 1.0 } else { -1.0 };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let poly = ((((1.061_405_4 * t - 1.453_152_1) * t + 1.421_413_8) * t - 0.284_496_72) * t
        + 0.254_829_6)
        * t;
    s * (1.0 - poly * (-ax * ax).exp())
}

#[inline]
fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + erf_f32(x * std::f32::consts::FRAC_1_SQRT_2))
}

fn layer_norm_96(x: &[f32; NEDO_WIDTH], gamma: &[f32], beta: &[f32], out: &mut [f32; NEDO_WIDTH]) {
    let inv_w = 1.0 / (NEDO_WIDTH as f32);
    let mut sum = 0.0_f32;
    for &v in x {
        sum += v;
    }
    let mean = sum * inv_w;
    let mut var = 0.0_f32;
    for &v in x {
        let d = v - mean;
        var += d * d;
    }
    let inv_std = 1.0 / (var * inv_w + LN_EPS).sqrt();
    for j in 0..NEDO_WIDTH {
        out[j] = (x[j] - mean) * inv_std * gamma[j] + beta[j];
    }
}

/// Optional post-step projection/truncation callback `(positions, prev_positions)`.
pub type PostStepProject<'a> = &'a mut dyn FnMut(&mut [[f32; 3]], &[[f32; 3]]);

/// Pure-Rust FP32 reference implementation of the `2026-12-05` NeDO learned optimizer (`khis=1`).
#[derive(Debug, Clone)]
pub struct NedoCpuOptimizer {
    pub weights: NedoWeights,
    pub config: NedoConfig,
}

impl NedoCpuOptimizer {
    pub fn new(weights: NedoWeights, config: NedoConfig) -> Self {
        Self { weights, config }
    }

    pub fn with_embedded_weights(config: NedoConfig) -> Result<Self, NumericsError> {
        Ok(Self {
            weights: NedoWeights::embedded_2026_12_05()?,
            config,
        })
    }

    /// Executes one pure NeDO step (`khis=1`, 9-channel normalized features -> 1-ring MeanGraphBlock -> dir + scale).
    ///
    /// Updates `history.last_grad`, `history.last_update`, and `history.log_scale`. If an external
    /// projection/truncation (e.g. DAT) modifies the applied displacement `dx_actual`, update
    /// `history.last_update` with `dx_actual` afterwards.
    pub fn step(
        &self,
        graph: &MeshGraphCsr,
        gradient: &[[f32; 3]],
        pinned: &[bool],
        history: &mut NedoHistory,
    ) -> Result<NedoStepResult, NumericsError> {
        let n = graph.n_verts;
        if gradient.len() != n
            || pinned.len() != n
            || history.last_grad.len() != n
            || history.last_update.len() != n
        {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{n} vertices"),
                got: format!(
                    "grad={}, pinned={}, h_grad={}, h_upd={}",
                    gradient.len(),
                    pinned.len(),
                    history.last_grad.len(),
                    history.last_update.len()
                ),
            });
        }
        if !self.config.initial_scale.is_finite() || self.config.initial_scale <= 0.0 {
            return Err(NumericsError::InvalidInput(
                "initial_scale must be finite and > 0",
            ));
        }

        let mut raw_grad = vec![[0.0_f32; 3]; n];
        let mut sanitized_nonfinite = 0usize;
        let mut peak = 0.0_f32;
        let mut n_free = 0usize;

        for i in 0..n {
            if pinned[i] {
                continue;
            }
            n_free += 1;
            let mut g = gradient[i];
            for comp in &mut g {
                if !comp.is_finite() {
                    match self.config.grad_policy {
                        GradSanitizePolicy::RejectNonFinite => {
                            return Err(NumericsError::InvalidInput(
                                "non-finite gradient in NeDO step",
                            ));
                        }
                        GradSanitizePolicy::ZeroNonFinite => {
                            *comp = 0.0;
                            sanitized_nonfinite += 1;
                        }
                    }
                } else {
                    *comp = comp.clamp(-1.0e18, 1.0e18);
                }
                peak = peak.max(comp.abs());
            }
            raw_grad[i] = g;
        }

        let normalize = rms_normalizer(peak);
        let mut sum_sq = 0.0_f32;
        for (i, g) in raw_grad.iter().enumerate() {
            if !pinned[i] {
                let [sx, sy, sz] = g.map(normalize);
                sum_sq += sx * sx + sy * sy + sz * sz;
            }
        }
        let denom = ((n_free * 3).max(1)) as f32;
        let grad_rms = (peak * (sum_sq / denom).max(TINY_F32).sqrt()).max(TINY_F32);
        let update_scale = [
            history.log_scale[0].exp().max(TINY_F32),
            history.log_scale[1].exp().max(TINY_F32),
            history.log_scale[2].exp().max(TINY_F32),
        ];

        let mut directions = vec![[0.0_f32; 3]; n];
        let mut ctrl_acc = [0.0_f32; 3];
        let octants = if self.config.reflection_equivariance {
            8usize
        } else {
            1usize
        };

        for oct in 0..octants {
            let sgn = if self.config.reflection_equivariance {
                [
                    if (oct & 1) != 0 { -1.0 } else { 1.0 },
                    if (oct & 2) != 0 { -1.0 } else { 1.0 },
                    if (oct & 4) != 0 { -1.0 } else { 1.0 },
                ]
            } else {
                [1.0, 1.0, 1.0]
            };

            let (oct_dirs, oct_ctrl) = self.forward_pass(
                graph,
                &raw_grad,
                pinned,
                history,
                grad_rms,
                update_scale,
                sgn,
            );

            if self.config.reflection_equivariance {
                for i in 0..n {
                    for c in 0..3 {
                        directions[i][c] += 0.125 * sgn[c] * oct_dirs[i][c];
                    }
                }
                let iso = (oct_ctrl[0] + oct_ctrl[1] + oct_ctrl[2]) * (1.0 / 3.0) * 0.125;
                ctrl_acc[0] += iso;
                ctrl_acc[1] += iso;
                ctrl_acc[2] += iso;
            } else {
                directions = oct_dirs;
                ctrl_acc = oct_ctrl;
            }
        }

        let new_log_scale = [
            (history.log_scale[0] + ctrl_acc[0]).clamp(MIN_LOG_SCALE, self.config.max_log_scale),
            (history.log_scale[1] + ctrl_acc[1]).clamp(MIN_LOG_SCALE, self.config.max_log_scale),
            (history.log_scale[2] + ctrl_acc[2]).clamp(MIN_LOG_SCALE, self.config.max_log_scale),
        ];
        let exp_scale = [
            new_log_scale[0].exp(),
            new_log_scale[1].exp(),
            new_log_scale[2].exp(),
        ];

        let mut updates = vec![[0.0_f32; 3]; n];
        for i in 0..n {
            if !pinned[i] {
                updates[i] = [
                    exp_scale[0] * directions[i][0],
                    exp_scale[1] * directions[i][1],
                    exp_scale[2] * directions[i][2],
                ];
            }
        }

        history.last_grad = raw_grad;
        history.last_update = updates.clone();
        history.log_scale = new_log_scale;

        Ok(NedoStepResult {
            directions,
            updates,
            log_scale: new_log_scale,
            grad_rms,
            sanitized_nonfinite,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn forward_pass(
        &self,
        graph: &MeshGraphCsr,
        raw_grad: &[[f32; 3]],
        pinned: &[bool],
        history: &NedoHistory,
        grad_rms: f32,
        update_scale: [f32; 3],
        sgn: [f32; 3],
    ) -> (Vec<[f32; 3]>, [f32; 3]) {
        let n = graph.n_verts;
        let w = &self.weights.matrices_f32;
        let v = &self.weights.vecs_f32;

        let mut h0 = vec![[0.0_f32; NEDO_WIDTH]; n];
        let mut norm1_out = vec![[0.0_f32; NEDO_WIDTH]; n];

        let b1 = &v[OFF_B1..OFF_B1 + NEDO_WIDTH];
        let b2 = &v[OFF_B2..OFF_B2 + NEDO_WIDTH];
        let n1_g = &v[OFF_N1_G..OFF_N1_G + NEDO_WIDTH];
        let n1_b = &v[OFF_N1_B..OFF_N1_B + NEDO_WIDTH];

        let mut z = [0.0_f32; NEDO_WIDTH];
        for i in 0..n {
            let feat = if pinned[i] {
                [0.0_f32; 9]
            } else {
                let rg = raw_grad[i];
                let lg = history.last_grad[i];
                let lu = history.last_update[i];
                [
                    soft_clip(rg[0] * sgn[0] / grad_rms),
                    soft_clip(rg[1] * sgn[1] / grad_rms),
                    soft_clip(rg[2] * sgn[2] / grad_rms),
                    soft_clip(lg[0] * sgn[0] / grad_rms),
                    soft_clip(lg[1] * sgn[1] / grad_rms),
                    soft_clip(lg[2] * sgn[2] / grad_rms),
                    soft_clip(lu[0] * sgn[0] / update_scale[0]),
                    soft_clip(lu[1] * sgn[1] / update_scale[1]),
                    soft_clip(lu[2] * sgn[2] / update_scale[2]),
                ]
            };

            z.copy_from_slice(b1);
            for (k, &fk) in feat.iter().enumerate() {
                let w_row = &w[OFF_W1 + k * NEDO_WIDTH..OFF_W1 + (k + 1) * NEDO_WIDTH];
                for j in 0..NEDO_WIDTH {
                    z[j] += fk * w_row[j];
                }
            }
            for item in &mut z {
                *item = silu(*item);
            }

            let h = &mut h0[i];
            h.copy_from_slice(b2);
            for (k, &zk) in z.iter().enumerate() {
                let w_row = &w[OFF_W2 + k * NEDO_WIDTH..OFF_W2 + (k + 1) * NEDO_WIDTH];
                for j in 0..NEDO_WIDTH {
                    h[j] += zk * w_row[j];
                }
            }
            layer_norm_96(h, n1_g, n1_b, &mut norm1_out[i]);
        }

        let bp = &v[OFF_BP..OFF_BP + NEDO_WIDTH];
        let n2_g = &v[OFF_N2_G..OFF_N2_G + NEDO_WIDTH];
        let n2_b = &v[OFF_N2_B..OFF_N2_B + NEDO_WIDTH];
        let b3 = &v[OFF_B3..OFF_B3 + 4 * NEDO_WIDTH];
        let b4 = &v[OFF_B4..OFF_B4 + NEDO_WIDTH];
        let out_g = &v[OFF_OUT_G..OFF_OUT_G + NEDO_WIDTH];
        let out_b = &v[OFF_OUT_B..OFF_OUT_B + NEDO_WIDTH];
        let bd1 = &v[OFF_BD1..OFF_BD1 + NEDO_WIDTH];
        let bd2 = &v[OFF_BD2..OFF_BD2 + 3];

        let mut pooled = [0.0_f32; NEDO_WIDTH];
        let mut directions = vec![[0.0_f32; 3]; n];

        let mut mean_nbr = [0.0_f32; NEDO_WIDTH];
        let mut h1 = [0.0_f32; NEDO_WIDTH];
        let mut n2 = [0.0_f32; NEDO_WIDTH];
        let mut mid = [0.0_f32; 4 * NEDO_WIDTH];
        let mut h2 = [0.0_f32; NEDO_WIDTH];
        let mut out = [0.0_f32; NEDO_WIDTH];
        let mut dh = [0.0_f32; NEDO_WIDTH];

        for i in 0..n {
            mean_nbr.fill(0.0);
            let nbrs = graph.row(i);
            let inv_deg = 1.0 / (nbrs.len().max(1) as f32);
            for &nb in nbrs {
                let vn = &norm1_out[nb as usize];
                for j in 0..NEDO_WIDTH {
                    mean_nbr[j] += vn[j];
                }
            }
            for item in &mut mean_nbr {
                *item *= inv_deg;
            }

            for j in 0..NEDO_WIDTH {
                h1[j] = h0[i][j] + bp[j];
            }
            for (k, &mk) in mean_nbr.iter().enumerate() {
                let w_row = &w[OFF_WP + k * NEDO_WIDTH..OFF_WP + (k + 1) * NEDO_WIDTH];
                for j in 0..NEDO_WIDTH {
                    h1[j] += mk * w_row[j];
                }
            }

            layer_norm_96(&h1, n2_g, n2_b, &mut n2);

            mid.copy_from_slice(b3);
            for (k, &nk) in n2.iter().enumerate() {
                let w_row = &w[OFF_W3 + k * (4 * NEDO_WIDTH)..OFF_W3 + (k + 1) * (4 * NEDO_WIDTH)];
                for j in 0..(4 * NEDO_WIDTH) {
                    mid[j] += nk * w_row[j];
                }
            }
            for item in &mut mid {
                *item = gelu(*item);
            }

            for j in 0..NEDO_WIDTH {
                h2[j] = h1[j] + b4[j];
            }
            for (k, &mk) in mid.iter().enumerate() {
                let w_row = &w[OFF_W4 + k * NEDO_WIDTH..OFF_W4 + (k + 1) * NEDO_WIDTH];
                for j in 0..NEDO_WIDTH {
                    h2[j] += mk * w_row[j];
                }
            }

            layer_norm_96(&h2, out_g, out_b, &mut out);
            for j in 0..NEDO_WIDTH {
                pooled[j] += out[j];
            }

            dh.copy_from_slice(bd1);
            for (k, &ok) in out.iter().enumerate() {
                let w_row = &w[OFF_WD1 + k * NEDO_WIDTH..OFF_WD1 + (k + 1) * NEDO_WIDTH];
                for j in 0..NEDO_WIDTH {
                    dh[j] += ok * w_row[j];
                }
            }
            for item in &mut dh {
                *item = silu(*item);
            }

            let mut d_out = [bd2[0], bd2[1], bd2[2]];
            for (k, &dk) in dh.iter().enumerate() {
                let base = OFF_WD2 + k * 16;
                d_out[0] += dk * w[base];
                d_out[1] += dk * w[base + 1];
                d_out[2] += dk * w[base + 2];
            }
            directions[i] = [
                d_out[0].clamp(-20.0, 20.0).tanh(),
                d_out[1].clamp(-20.0, 20.0).tanh(),
                d_out[2].clamp(-20.0, 20.0).tanh(),
            ];
        }

        let inv_n = 1.0 / (n.max(1) as f32);
        for item in &mut pooled {
            *item *= inv_n;
        }

        let bs1 = &v[OFF_BS1..OFF_BS1 + NEDO_WIDTH];
        let bs2 = &v[OFF_BS2..OFF_BS2 + 3];
        let mut sh = [0.0_f32; NEDO_WIDTH];
        sh.copy_from_slice(bs1);
        for (k, &pk) in pooled.iter().enumerate() {
            let w_row = &w[OFF_WS1 + k * NEDO_WIDTH..OFF_WS1 + (k + 1) * NEDO_WIDTH];
            for j in 0..NEDO_WIDTH {
                sh[j] += pk * w_row[j];
            }
        }
        for item in &mut sh {
            *item = silu(*item);
        }

        let mut s_out = [bs2[0], bs2[1], bs2[2]];
        for (k, &sk) in sh.iter().enumerate() {
            let base = OFF_WS2 + k * 16;
            s_out[0] += sk * w[base];
            s_out[1] += sk * w[base + 1];
            s_out[2] += sk * w[base + 2];
        }
        let ctrl = [
            2.0 * (s_out[0] * 0.5).clamp(-20.0, 20.0).tanh() - 1.0,
            2.0 * (s_out[1] * 0.5).clamp(-20.0, 20.0).tanh() - 1.0,
            2.0 * (s_out[2] * 0.5).clamp(-20.0, 20.0).tanh() - 1.0,
        ];

        (directions, ctrl)
    }

    /// Minimizes any smooth-to-C^1 nodal objective `E(X)` given a gradient+energy evaluator and
    /// an optional projection/truncation callback `(positions, prev_positions)`.
    // Public API mirrors `minimize_energy_verified` and existing callers; bundling parameters
    // would break downstream signatures.
    #[allow(clippy::too_many_arguments)]
    pub fn minimize_energy<F>(
        &self,
        graph: &MeshGraphCsr,
        positions: &mut [[f32; 3]],
        pinned: &[bool],
        max_iters: usize,
        grad_tol: f32,
        mut eval_energy_grad: F,
        mut post_step_project: Option<PostStepProject<'_>>,
    ) -> Result<NedoMinimizeReport, NumericsError>
    where
        F: FnMut(&[[f32; 3]], &mut [[f32; 3]]) -> f32,
    {
        let n = graph.n_verts;
        if positions.len() != n || pinned.len() != n {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{n} vertices"),
                got: format!("pos={}, pinned={}", positions.len(), pinned.len()),
            });
        }
        let mut grad = vec![[0.0_f32; 3]; n];
        let mut history = NedoHistory::new(n, self.config.initial_scale);

        let initial_energy = eval_energy_grad(positions, &mut grad);
        if !initial_energy.is_finite() {
            return Err(NumericsError::InvalidInput("non-finite initial energy"));
        }
        let mut cur_energy = initial_energy;
        let initial_grad_rms = try_compute_free_rms(&grad, pinned)?;
        let mut cur_grad_rms = initial_grad_rms;
        if cur_grad_rms <= grad_tol {
            return Ok(NedoMinimizeReport {
                iterations: 0,
                initial_energy,
                final_energy: cur_energy,
                initial_grad_rms,
                final_grad_rms: cur_grad_rms,
                converged: true,
                final_log_scale: history.log_scale,
            });
        }

        let mut prev_pos = vec![[0.0_f32; 3]; n];
        let mut iters_done = 0usize;
        let mut converged = false;

        for iter in 0..max_iters {
            let res = self.step(graph, &grad, pinned, &mut history)?;
            prev_pos.copy_from_slice(positions);
            for i in 0..n {
                if !pinned[i] {
                    positions[i][0] += res.updates[i][0];
                    positions[i][1] += res.updates[i][1];
                    positions[i][2] += res.updates[i][2];
                }
            }
            if let Some(proj) = post_step_project.as_deref_mut() {
                proj(positions, &prev_pos);
                for i in 0..n {
                    if pinned[i] {
                        positions[i] = prev_pos[i];
                        history.last_update[i] = [0.0; 3];
                    } else {
                        history.last_update[i] = [
                            positions[i][0] - prev_pos[i][0],
                            positions[i][1] - prev_pos[i][1],
                            positions[i][2] - prev_pos[i][2],
                        ];
                    }
                }
            }

            cur_energy = eval_energy_grad(positions, &mut grad);
            if !cur_energy.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "non-finite energy during minimization",
                ));
            }
            cur_grad_rms = try_compute_free_rms(&grad, pinned)?;
            iters_done = iter + 1;
            if cur_grad_rms <= grad_tol {
                converged = true;
                break;
            }
        }

        Ok(NedoMinimizeReport {
            iterations: iters_done,
            initial_energy,
            final_energy: cur_energy,
            initial_grad_rms,
            final_grad_rms: cur_grad_rms,
            converged,
            final_log_scale: history.log_scale,
        })
    }

    /// Minimizes `E(X)` with an explicit `propose -> verify -> fallback` boundary.
    ///
    /// Each iteration proposes a NeDO step, optionally applies `post_step_project`, and verifies
    /// non-monotone Armijo sufficient decrease against the last `vf_cfg.monotone_window` energies.
    /// If the proposal fails verification (e.g., off-domain graph divergence or late stagnation),
    /// the proposal is rejected and a verified classical Polak-Ribiere NCG + Armijo backtracking
    /// fallback step executes instead.
    #[allow(clippy::too_many_arguments)]
    pub fn minimize_energy_verified<F>(
        &self,
        graph: &MeshGraphCsr,
        positions: &mut [[f32; 3]],
        pinned: &[bool],
        max_iters: usize,
        grad_tol: f32,
        vf_cfg: NedoVerifyFallbackConfig,
        mut eval_energy_grad: F,
        mut post_step_project: Option<PostStepProject<'_>>,
    ) -> Result<NedoVerifiedReport, NumericsError>
    where
        F: FnMut(&[[f32; 3]], &mut [[f32; 3]]) -> f32,
    {
        let n = graph.n_verts;
        if positions.len() != n || pinned.len() != n {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{n} vertices"),
                got: format!("pos={}, pinned={}", positions.len(), pinned.len()),
            });
        }
        let mut grad = vec![[0.0_f32; 3]; n];
        let mut history = NedoHistory::new(n, self.config.initial_scale);

        let initial_energy = eval_energy_grad(positions, &mut grad);
        if !initial_energy.is_finite() {
            return Err(NumericsError::InvalidInput("non-finite initial energy"));
        }
        let mut cur_energy = initial_energy;
        let initial_grad_rms = try_compute_free_rms(&grad, pinned)?;
        let mut cur_grad_rms = initial_grad_rms;
        if cur_grad_rms <= grad_tol {
            return Ok(NedoVerifiedReport {
                iterations: 0,
                proposer_steps: 0,
                fallback_steps: 0,
                rejected_proposals: 0,
                energy_increase_steps: 0,
                initial_energy,
                final_energy: cur_energy,
                initial_grad_rms,
                final_grad_rms: cur_grad_rms,
                converged: true,
                final_log_scale: history.log_scale,
            });
        }

        let win_len = vf_cfg.monotone_window.max(1);
        let mut recent_energies = vec![cur_energy];
        let mut cand_pos = vec![[0.0_f32; 3]; n];
        let mut cand_grad = vec![[0.0_f32; 3]; n];
        let mut fb_dir = vec![[0.0_f32; 3]; n];
        let mut prev_fb_grad = vec![[0.0_f32; 3]; n];
        let mut has_fb_dir = false;
        let mut fb_alpha_hint = 1.0_f32;

        let mut iters_done = 0usize;
        let mut proposer_steps = 0usize;
        let mut fallback_steps = 0usize;
        let mut rejected_proposals = 0usize;
        let mut energy_increase_steps = 0usize;
        let mut consecutive_rejections = 0usize;
        let mut locked_out = false;
        let mut converged = false;

        for iter in 0..max_iters {
            let e_ref = recent_energies
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);

            let mut accepted_nedo = false;
            let saved_history = history.clone();

            if !locked_out {
                let res = self.step(graph, &grad, pinned, &mut history)?;
                cand_pos.copy_from_slice(positions);
                for i in 0..n {
                    if !pinned[i] {
                        cand_pos[i][0] += res.updates[i][0];
                        cand_pos[i][1] += res.updates[i][1];
                        cand_pos[i][2] += res.updates[i][2];
                    }
                }
                if let Some(proj) = post_step_project.as_deref_mut() {
                    proj(&mut cand_pos, positions);
                    for i in 0..n {
                        if pinned[i] {
                            cand_pos[i] = positions[i];
                            history.last_update[i] = [0.0; 3];
                        } else {
                            history.last_update[i] = [
                                cand_pos[i][0] - positions[i][0],
                                cand_pos[i][1] - positions[i][1],
                                cand_pos[i][2] - positions[i][2],
                            ];
                        }
                    }
                }

                let e_cand = eval_energy_grad(&cand_pos, &mut cand_grad);
                if e_cand.is_finite() && try_compute_free_rms(&cand_grad, pinned).is_ok() {
                    let mut g_dot_dx = 0.0_f64;
                    for i in 0..n {
                        if !pinned[i] {
                            let dx0 = (cand_pos[i][0] - positions[i][0]) as f64;
                            let dx1 = (cand_pos[i][1] - positions[i][1]) as f64;
                            let dx2 = (cand_pos[i][2] - positions[i][2]) as f64;
                            g_dot_dx += (grad[i][0] as f64) * dx0
                                + (grad[i][1] as f64) * dx1
                                + (grad[i][2] as f64) * dx2;
                        }
                    }
                    let sufficient = if g_dot_dx < 0.0 {
                        (e_cand as f64) <= (e_ref as f64) + (vf_cfg.armijo_c1 as f64) * g_dot_dx
                    } else if win_len > 1 {
                        e_cand < e_ref
                    } else {
                        false
                    };
                    if sufficient {
                        if e_cand > cur_energy {
                            energy_increase_steps += 1;
                        }
                        positions.copy_from_slice(&cand_pos);
                        grad.copy_from_slice(&cand_grad);
                        cur_energy = e_cand;
                        accepted_nedo = true;
                        proposer_steps += 1;
                        consecutive_rejections = 0;
                        has_fb_dir = false;
                    }
                }
            }

            if !accepted_nedo {
                if !locked_out {
                    rejected_proposals += 1;
                    consecutive_rejections += 1;
                    if vf_cfg.fallback_lockout_after > 0
                        && consecutive_rejections >= vf_cfg.fallback_lockout_after
                    {
                        locked_out = true;
                    }
                }
                history = saved_history;
                for ls in &mut history.log_scale {
                    *ls = (*ls - 1.0).max(MIN_LOG_SCALE);
                }

                // Classical Polak-Ribiere NCG / Steepest Descent fallback with Armijo backtracking.
                if !has_fb_dir {
                    for i in 0..n {
                        fb_dir[i] = if pinned[i] {
                            [0.0; 3]
                        } else {
                            [-grad[i][0], -grad[i][1], -grad[i][2]]
                        };
                    }
                } else {
                    let mut num = 0.0_f64;
                    let mut den = 0.0_f64;
                    for i in 0..n {
                        if !pinned[i] {
                            for c in 0..3 {
                                let gn = grad[i][c] as f64;
                                let go = prev_fb_grad[i][c] as f64;
                                num += gn * (gn - go);
                                den += go * go;
                            }
                        }
                    }
                    let beta = if den > 1.0e-30 {
                        (num / den).max(0.0) as f32
                    } else {
                        0.0
                    };
                    for i in 0..n {
                        if pinned[i] {
                            fb_dir[i] = [0.0; 3];
                        } else {
                            fb_dir[i] = [
                                -grad[i][0] + beta * fb_dir[i][0],
                                -grad[i][1] + beta * fb_dir[i][1],
                                -grad[i][2] + beta * fb_dir[i][2],
                            ];
                        }
                    }
                }

                let mut slope = 0.0_f64;
                let mut g_sq = 0.0_f64;
                for i in 0..n {
                    if !pinned[i] {
                        slope += (grad[i][0] as f64) * (fb_dir[i][0] as f64)
                            + (grad[i][1] as f64) * (fb_dir[i][1] as f64)
                            + (grad[i][2] as f64) * (fb_dir[i][2] as f64);
                        g_sq += (grad[i][0] as f64).powi(2)
                            + (grad[i][1] as f64).powi(2)
                            + (grad[i][2] as f64).powi(2);
                    }
                }
                if slope >= 0.0 {
                    for i in 0..n {
                        fb_dir[i] = if pinned[i] {
                            [0.0; 3]
                        } else {
                            [-grad[i][0], -grad[i][1], -grad[i][2]]
                        };
                    }
                    slope = -g_sq;
                }

                // Choose scale-aware starting step if fb_alpha_hint is cold
                let g_norm = g_sq.sqrt().max(1.0e-30);
                let mut alpha = fb_alpha_hint.max((1.0e-3 / g_norm) as f32);
                // First expand gently if initial alpha is too tiny
                for _ in 0..8 {
                    for i in 0..n {
                        if pinned[i] {
                            cand_pos[i] = positions[i];
                        } else {
                            cand_pos[i] = [
                                positions[i][0] + alpha * fb_dir[i][0],
                                positions[i][1] + alpha * fb_dir[i][1],
                                positions[i][2] + alpha * fb_dir[i][2],
                            ];
                        }
                    }
                    let e2 = eval_energy_grad(&cand_pos, &mut cand_grad);
                    if e2.is_finite()
                        && try_compute_free_rms(&cand_grad, pinned).is_ok()
                        && (e2 as f64) < (cur_energy as f64) + 0.5 * (alpha as f64) * slope
                    {
                        alpha *= 2.0;
                    } else {
                        break;
                    }
                }

                let mut fb_ok = false;
                for _bt in 0..vf_cfg.fallback_max_backtracks {
                    for i in 0..n {
                        if pinned[i] {
                            cand_pos[i] = positions[i];
                        } else {
                            cand_pos[i] = [
                                positions[i][0] + alpha * fb_dir[i][0],
                                positions[i][1] + alpha * fb_dir[i][1],
                                positions[i][2] + alpha * fb_dir[i][2],
                            ];
                        }
                    }
                    if let Some(proj) = post_step_project.as_deref_mut() {
                        proj(&mut cand_pos, positions);
                        for i in 0..n {
                            if pinned[i] {
                                cand_pos[i] = positions[i];
                            }
                        }
                    }
                    let e_fb = eval_energy_grad(&cand_pos, &mut cand_grad);
                    if e_fb.is_finite()
                        && try_compute_free_rms(&cand_grad, pinned).is_ok()
                        && (e_fb as f64)
                            <= (cur_energy as f64)
                                + (vf_cfg.armijo_c1 as f64) * (alpha as f64) * slope
                    {
                        prev_fb_grad.copy_from_slice(&grad);
                        history.last_grad.copy_from_slice(&grad);
                        for i in 0..n {
                            history.last_update[i] = if pinned[i] {
                                [0.0; 3]
                            } else {
                                [
                                    cand_pos[i][0] - positions[i][0],
                                    cand_pos[i][1] - positions[i][1],
                                    cand_pos[i][2] - positions[i][2],
                                ]
                            };
                        }
                        positions.copy_from_slice(&cand_pos);
                        grad.copy_from_slice(&cand_grad);
                        cur_energy = e_fb;
                        fb_alpha_hint = (alpha * 1.5).clamp(1.0e-12, 1.0e4);
                        has_fb_dir = true;
                        fb_ok = true;
                        fallback_steps += 1;
                        break;
                    }
                    alpha *= 0.5;
                }
                if !fb_ok {
                    // Precision floor reached without further decrease; terminate cleanly.
                    iters_done = iter + 1;
                    break;
                }
            }

            if recent_energies.len() >= win_len {
                recent_energies.remove(0);
            }
            recent_energies.push(cur_energy);
            cur_grad_rms = try_compute_free_rms(&grad, pinned)?;
            iters_done = iter + 1;
            if cur_grad_rms <= grad_tol {
                converged = true;
                break;
            }
        }

        Ok(NedoVerifiedReport {
            iterations: iters_done,
            proposer_steps,
            fallback_steps,
            rejected_proposals,
            energy_increase_steps,
            initial_energy,
            final_energy: cur_energy,
            initial_grad_rms,
            final_grad_rms: cur_grad_rms,
            converged,
            final_log_scale: history.log_scale,
        })
    }
}

// For subnormal peaks the reciprocal can overflow even when every ratio is
// in [-1, 1]. Preserve the normal path's single reciprocal and rounding.
fn rms_normalizer(peak: f32) -> impl Fn(f32) -> f32 + Copy {
    let inv_peak = 1.0 / peak.max(TINY_F32);
    move |x| {
        if peak.is_subnormal() {
            x / peak
        } else {
            x * inv_peak
        }
    }
}

/// Computes overflow-safe free-vertex gradient RMS matching PyTorch/WGSL NeDO normalization,
/// failing closed on dimension mismatch or any non-finite (`NaN`/`±Inf`) unpinned gradient entry.
pub fn try_compute_free_rms(grad: &[[f32; 3]], pinned: &[bool]) -> Result<f32, NumericsError> {
    if grad.len() != pinned.len() {
        return Err(NumericsError::DimensionMismatch {
            expected: format!("{} gradient entries", pinned.len()),
            got: format!("{}", grad.len()),
        });
    }
    let mut peak = 0.0_f32;
    let mut n_free = 0usize;
    for (i, g) in grad.iter().enumerate() {
        if !pinned[i] {
            if !g[0].is_finite() || !g[1].is_finite() || !g[2].is_finite() {
                return Err(NumericsError::InvalidInput(
                    "non-finite gradient entry in compute_free_rms",
                ));
            }
            n_free += 1;
            peak = peak.max(g[0].abs()).max(g[1].abs()).max(g[2].abs());
        }
    }
    if peak == 0.0 || n_free == 0 {
        return Ok(0.0);
    }
    let normalize = rms_normalizer(peak);
    let mut sum_sq = 0.0_f32;
    for (i, g) in grad.iter().enumerate() {
        if !pinned[i] {
            let [sx, sy, sz] = g.map(normalize);
            sum_sq += sx * sx + sy * sy + sz * sz;
        }
    }
    let rms = peak * (sum_sq / (n_free * 3) as f32).sqrt();
    if !rms.is_finite() {
        return Err(NumericsError::InvalidInput(
            "non-finite gradient RMS in compute_free_rms",
        ));
    }
    Ok(rms)
}

/// Computes overflow-safe free-vertex gradient RMS matching PyTorch/WGSL NeDO normalization.
///
/// Returns `f32::NAN` (never `0.0` via IEEE `0.0.max(NaN)`) if any unpinned gradient entry is
/// non-finite or lengths mismatch.
#[must_use]
pub fn compute_free_rms(grad: &[[f32; 3]], pinned: &[bool]) -> f32 {
    try_compute_free_rms(grad, pinned).unwrap_or(f32::NAN)
}
