//! Opt-in NeDO computational backend for `soft-body` (`NedoSoftBodyBackend`).
//!
//! Preserves `SoftBodyConfig::default()` and `SoftBodyConfig::pure_xpbd_profile()`
//! untouched while offering an opt-in CPU (`numerics::nedo::NedoCpuOptimizer`) and
//! GPU (`gpu::GpuNedoKernel` + colored WGSL physics/DAT kernels) solver for coupled
//! cloth membrane + dihedral hinge + Stable Neo-Hookean tetrahedral elasticity +
//! scalar isotropic diagonal Hessian safeguard + DAT planar clamping.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use gpu::bytemuck::cast_slice;
use gpu::wgpu::util::DeviceExt;
use gpu::{
    dispatch_2d, wgpu, GpuContext, GpuNedoKernel, NedoComputeTier, NedoGpuContext,
    shared_context_with, GpuContextOptions,
};
use numerics::nedo::{
    compute_free_rms, greedy_graph_coloring, MeshGraphCsr, NedoConfig, NedoCpuOptimizer,
    NedoHistory, NedoWeights,
};

use crate::config::SoftBodyError;

const NEDO_SOFT_BODY_WGSL: &str = include_str!("../shaders/nedo_soft_body.wgsl");

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClothMatParams {
    pub k_warp: f32,
    pub k_weft: f32,
    pub k_shear: f32,
    pub thickness: f32,
}

impl Default for ClothMatParams {
    fn default() -> Self {
        Self {
            k_warp: 2.0e3,
            k_weft: 2.0e3,
            k_shear: 6.0e2,
            thickness: 0.002,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TetMatParams {
    pub mu: f32,
    pub lambda: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DihedralHinge {
    pub v: [u32; 4],
    pub rest_angle: f32,
    pub k_bend: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphereCollider {
    pub center: [f32; 3],
    pub radius: f32,
}

/// Domain-level coupled soft-body + cloth + tetrahedral problem for `NedoSoftBodyBackend`.
#[derive(Debug, Clone)]
pub struct NedoSoftBodyProblem {
    pub rest_pos: Vec<[f32; 3]>,
    pub inv_mass: Vec<f32>,
    pub pin_targets: Vec<[f32; 3]>,
    pub pin_stiffness: Vec<f32>,
    pub tris: Vec<[u32; 3]>,
    pub tri_mat: Vec<ClothMatParams>,
    pub hinges: Vec<DihedralHinge>,
    pub tets: Vec<[u32; 4]>,
    pub tet_mat: Vec<TetMatParams>,
    pub spheres: Vec<SphereCollider>,
}

impl NedoSoftBodyProblem {
    #[must_use]
    pub fn n_verts(&self) -> usize {
        self.rest_pos.len()
    }

    /// Scales all elastic membrane/hinge/tet stiffnesses (`1:1` vs `100:1` conditioning tests).
    pub fn scale_stiffness(&mut self, factor: f32) {
        for m in &mut self.tri_mat {
            m.k_warp *= factor;
            m.k_weft *= factor;
            m.k_shear *= factor;
        }
        for h in &mut self.hinges {
            h.k_bend *= factor;
        }
        for t in &mut self.tet_mat {
            t.mu *= factor;
            t.lambda *= factor;
        }
        for k in &mut self.pin_stiffness {
            *k *= factor;
        }
    }

    /// Builds an `(nx x ny)` planar cloth grid in XZ (`y = height_y`) with optional pinned top row.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn cloth_grid(
        nx: usize,
        ny: usize,
        width: f32,
        depth: f32,
        height_y: f32,
        total_mass: f32,
        mat: ClothMatParams,
        k_bend: f32,
        pin_top_row: bool,
    ) -> Self {
        let nx = nx.max(2);
        let ny = ny.max(2);
        let n = nx * ny;
        let v_mass = (total_mass / n as f32).max(1.0e-5);
        let inv_m = 1.0 / v_mass;

        let mut rest_pos = Vec::with_capacity(n);
        let mut inv_mass = vec![inv_m; n];
        for j in 0..ny {
            let v = j as f32 / (ny - 1) as f32;
            for i in 0..nx {
                let u = i as f32 / (nx - 1) as f32;
                rest_pos.push([(u - 0.5) * width, height_y, (v - 0.5) * depth]);
            }
        }
        if pin_top_row {
            inv_mass[..nx].fill(0.0);
        }

        let mut tris = Vec::with_capacity((nx - 1) * (ny - 1) * 2);
        for j in 0..(ny - 1) {
            for i in 0..(nx - 1) {
                let a = (j * nx + i) as u32;
                let b = (j * nx + i + 1) as u32;
                let c = ((j + 1) * nx + i) as u32;
                let d = ((j + 1) * nx + i + 1) as u32;
                tris.push([a, b, d]);
                tris.push([a, d, c]);
            }
        }
        let tri_mat = vec![mat; tris.len()];
        let hinges = build_hinges_from_tris(&rest_pos, &tris, k_bend);

        Self {
            pin_targets: rest_pos.clone(),
            pin_stiffness: vec![0.0; n],
            rest_pos,
            inv_mass,
            tris,
            tri_mat,
            hinges,
            tets: Vec::new(),
            tet_mat: Vec::new(),
            spheres: Vec::new(),
        }
    }

    /// Unseen-topology annular ring cloth mesh pinned along the inner circle.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn cloth_annulus(
        n_theta: usize,
        n_r: usize,
        r_inner: f32,
        r_outer: f32,
        height_y: f32,
        total_mass: f32,
        mat: ClothMatParams,
        k_bend: f32,
    ) -> Self {
        let nt = n_theta.max(8);
        let nr = n_r.max(2);
        let n = nt * nr;
        let inv_m = (n as f32) / total_mass.max(1.0e-5);
        let mut rest_pos = Vec::with_capacity(n);
        let mut inv_mass = vec![inv_m; n];
        for jr in 0..nr {
            let t = jr as f32 / (nr - 1) as f32;
            let r = r_inner + t * (r_outer - r_inner);
            for it in 0..nt {
                let ang = std::f32::consts::TAU * (it as f32 / nt as f32);
                rest_pos.push([r * ang.cos(), height_y, r * ang.sin()]);
                if jr == 0 {
                    inv_mass[jr * nt + it] = 0.0;
                }
            }
        }
        let mut tris = Vec::with_capacity(nt * (nr - 1) * 2);
        for jr in 0..(nr - 1) {
            for it in 0..nt {
                let it_next = (it + 1) % nt;
                let a = (jr * nt + it) as u32;
                let b = (jr * nt + it_next) as u32;
                let c = ((jr + 1) * nt + it) as u32;
                let d = ((jr + 1) * nt + it_next) as u32;
                tris.push([a, b, d]);
                tris.push([a, d, c]);
            }
        }
        let tri_mat = vec![mat; tris.len()];
        let hinges = build_hinges_from_tris(&rest_pos, &tris, k_bend);
        Self {
            pin_targets: rest_pos.clone(),
            pin_stiffness: vec![0.0; n],
            rest_pos,
            inv_mass,
            tris,
            tri_mat,
            hinges,
            tets: Vec::new(),
            tet_mat: Vec::new(),
            spheres: Vec::new(),
        }
    }

    /// Unseen-topology cylindrical sleeve cloth mesh pinned at its upper rim.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn cloth_cylinder(
        n_theta: usize,
        n_z: usize,
        radius: f32,
        height: f32,
        base_y: f32,
        total_mass: f32,
        mat: ClothMatParams,
        k_bend: f32,
    ) -> Self {
        let nt = n_theta.max(8);
        let nz = n_z.max(2);
        let n = nt * nz;
        let inv_m = (n as f32) / total_mass.max(1.0e-5);
        let mut rest_pos = Vec::with_capacity(n);
        let mut inv_mass = vec![inv_m; n];
        for jz in 0..nz {
            let y = base_y + height * (1.0 - jz as f32 / (nz - 1) as f32);
            for it in 0..nt {
                let ang = std::f32::consts::TAU * (it as f32 / nt as f32);
                rest_pos.push([radius * ang.cos(), y, radius * ang.sin()]);
            }
            if jz == 0 {
                inv_mass[..nt].fill(0.0);
            }
        }
        let mut tris = Vec::with_capacity(nt * (nz - 1) * 2);
        for jz in 0..(nz - 1) {
            for it in 0..nt {
                let it_next = (it + 1) % nt;
                let a = (jz * nt + it) as u32;
                let b = (jz * nt + it_next) as u32;
                let c = ((jz + 1) * nt + it) as u32;
                let d = ((jz + 1) * nt + it_next) as u32;
                tris.push([a, b, d]);
                tris.push([a, d, c]);
            }
        }
        let tri_mat = vec![mat; tris.len()];
        let hinges = build_hinges_from_tris(&rest_pos, &tris, k_bend);
        Self {
            pin_targets: rest_pos.clone(),
            pin_stiffness: vec![0.0; n],
            rest_pos,
            inv_mass,
            tris,
            tri_mat,
            hinges,
            tets: Vec::new(),
            tet_mat: Vec::new(),
            spheres: Vec::new(),
        }
    }

    /// Conformal 5-tet-per-hex box volume pinned at `i == 0` (`x = 0`).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn tet_box(
        nx: usize,
        ny: usize,
        nz: usize,
        lx: f32,
        ly: f32,
        lz: f32,
        base_y: f32,
        total_mass: f32,
        youngs: f32,
        poisson: f32,
        pin_min_x: bool,
    ) -> Self {
        let nx = nx.max(1);
        let ny = ny.max(1);
        let nz = nz.max(1);
        let n = (nx + 1) * (ny + 1) * (nz + 1);
        let inv_m = (n as f32) / total_mass.max(1.0e-5);
        let mut rest_pos = Vec::with_capacity(n);
        let mut inv_mass = vec![inv_m; n];
        for k in 0..=nz {
            let z = lz * (k as f32 / nz as f32 - 0.5);
            for j in 0..=ny {
                let y = base_y + ly * (j as f32 / ny as f32);
                for i in 0..=nx {
                    let x = lx * (i as f32 / nx as f32);
                    let idx = (k * (ny + 1) + j) * (nx + 1) + i;
                    rest_pos.push([x, y, z]);
                    if pin_min_x && i == 0 {
                        inv_mass[idx] = 0.0;
                    }
                }
            }
        }
        let idx = |i: usize, j: usize, k: usize| ((k * (ny + 1) + j) * (nx + 1) + i) as u32;
        let mut tets = Vec::with_capacity(nx * ny * nz * 5);
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let c000 = idx(i, j, k);
                    let c100 = idx(i + 1, j, k);
                    let c110 = idx(i + 1, j + 1, k);
                    let c010 = idx(i, j + 1, k);
                    let c001 = idx(i, j, k + 1);
                    let c101 = idx(i + 1, j, k + 1);
                    let c111 = idx(i + 1, j + 1, k + 1);
                    let c011 = idx(i, j + 1, k + 1);
                    let raw_5 = if (i + j + k).is_multiple_of(2) {
                        [
                            [c000, c100, c110, c101],
                            [c000, c110, c010, c011],
                            [c000, c001, c101, c011],
                            [c111, c110, c101, c011],
                            [c000, c110, c101, c011],
                        ]
                    } else {
                        [
                            [c100, c110, c010, c111],
                            [c000, c100, c010, c001],
                            [c100, c101, c111, c001],
                            [c010, c111, c011, c001],
                            [c100, c010, c111, c001],
                        ]
                    };
                    for mut t in raw_5 {
                        if tet_det6_f32(&rest_pos, t) < 0.0 {
                            t.swap(2, 3);
                        }
                        tets.push(t);
                    }
                }
            }
        }
        let mu = youngs / (2.0 * (1.0 + poisson));
        let lambda = youngs * poisson / ((1.0 + poisson) * (1.0 - 2.0 * poisson));
        let tet_mat = vec![TetMatParams { mu, lambda }; tets.len()];
        Self {
            pin_targets: rest_pos.clone(),
            pin_stiffness: vec![0.0; n],
            rest_pos,
            inv_mass,
            tris: Vec::new(),
            tri_mat: Vec::new(),
            hinges: Vec::new(),
            tets,
            tet_mat,
            spheres: Vec::new(),
        }
    }

    pub fn build_graph_csr(&self) -> Result<MeshGraphCsr, SoftBodyError> {
        let mut extra = Vec::with_capacity(self.hinges.len() * 2);
        for h in &self.hinges {
            extra.push([h.v[2], h.v[3]]);
            extra.push([h.v[0], h.v[1]]);
        }
        MeshGraphCsr::from_elements(self.rest_pos.len(), &self.tris, &self.tets, &extra)
            .map_err(|_| SoftBodyError::InvalidConfig("invalid mesh topology for NeDO graph"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NedoSoftBodyConfig {
    pub dt: f32,
    pub substeps: usize,
    pub iters_per_substep: usize,
    pub gravity: [f32; 3],
    pub damping: f32,
    pub ground_y: Option<f32>,
    pub contact_stiffness: f32,
    pub friction: f32,
    pub use_block_newton_safeguard: bool,
    pub dat_planar_clamp: bool,
    pub max_step_fallback: f32,
    pub nedo: NedoConfig,
}

impl Default for NedoSoftBodyConfig {
    fn default() -> Self {
        Self {
            dt: 1.0 / 60.0,
            substeps: 2,
            iters_per_substep: 15,
            gravity: [0.0, -9.81, 0.0],
            damping: 0.995,
            ground_y: Some(0.0),
            contact_stiffness: 2.0e4,
            friction: 0.85,
            use_block_newton_safeguard: true,
            dat_planar_clamp: true,
            max_step_fallback: 0.05,
            nedo: NedoConfig {
                initial_scale: 1.0e-3,
                max_log_scale: -2.0,
                reflection_equivariance: false,
                ..Default::default()
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NedoExecMode {
    Cpu,
    Gpu(NedoComputeTier),
}

#[derive(Debug, Clone)]
pub struct NedoSoftBodyReport {
    pub substeps_run: usize,
    pub initial_energy: f64,
    pub final_energy: f64,
    pub initial_grad_rms: f32,
    pub final_grad_rms: f32,
    pub max_penetration: f32,
    pub min_tet_jacobian: f32,
    pub elapsed_secs: f64,
    pub tier_label: String,
    pub is_software_fallback: bool,
    pub backend_label: String,
}

#[derive(Clone, Copy)]
struct TriRest {
    v: [usize; 3],
    area: f32,
    dm_inv: [f32; 4], // a00, a01, a10, a11
    mat: ClothMatParams,
}

#[derive(Clone, Copy)]
struct TetRest {
    v: [usize; 4],
    vol0: f32,
    inv_dm: [[f32; 3]; 3],
    mat: TetMatParams,
}

struct GpuSbPipeline {
    ctx: Arc<NedoGpuContext>,
    kernel: GpuNedoKernel,
    state_buf: wgpu::Buffer,
    _geom_buf: wgpu::Buffer,
    _batch_buf: wgpu::Buffer,
    _bgl: wgpu::BindGroupLayout,
    _pl_layout: wgpu::PipelineLayout,
    _base_ubuf: wgpu::Buffer,
    base_bg: wgpu::BindGroup,
    pl_predict: wgpu::ComputePipeline,
    pl_begin_iter: wgpu::ComputePipeline,
    pl_tri: wgpu::ComputePipeline,
    pl_tet: wgpu::ComputePipeline,
    pl_hinge: wgpu::ComputePipeline,
    pl_apply: wgpu::ComputePipeline,
    pl_finish: wgpu::ComputePipeline,
    tri_batches: Vec<(u32, wgpu::Buffer, wgpu::BindGroup)>,
    tet_batches: Vec<(u32, wgpu::Buffer, wgpu::BindGroup)>,
    hinge_batches: Vec<(u32, wgpu::Buffer, wgpu::BindGroup)>,
}

/// Opt-in CPU/GPU soft-body solver backed by `numerics::nedo` and `gpu::nedo_compute`.
pub struct NedoSoftBodyBackend {
    problem: NedoSoftBodyProblem,
    config: NedoSoftBodyConfig,
    graph: MeshGraphCsr,
    pos: Vec<[f32; 3]>,
    vel: Vec<[f32; 3]>,
    pinned: Vec<bool>,
    tri_rest: Vec<TriRest>,
    tet_rest: Vec<TetRest>,
    cpu_opt: NedoCpuOptimizer,
    cpu_hist: NedoHistory,
    gpu: Option<GpuSbPipeline>,
}

impl NedoSoftBodyBackend {
    pub fn new(
        problem: NedoSoftBodyProblem,
        config: NedoSoftBodyConfig,
        mode: NedoExecMode,
    ) -> Result<Self, SoftBodyError> {
        Self::new_internal(problem, config, mode, None)
    }

    /// Creates a [`NedoSoftBodyBackend`] sharing an explicit [`gpu::GpuContext`].
    pub fn new_with_context(
        problem: NedoSoftBodyProblem,
        config: NedoSoftBodyConfig,
        tier: NedoComputeTier,
        gpu_context: Arc<GpuContext>,
    ) -> Result<Self, SoftBodyError> {
        Self::new_internal(problem, config, NedoExecMode::Gpu(tier), Some(gpu_context))
    }

    fn new_internal(
        problem: NedoSoftBodyProblem,
        config: NedoSoftBodyConfig,
        mode: NedoExecMode,
        gpu_context: Option<Arc<GpuContext>>,
    ) -> Result<Self, SoftBodyError> {
        let n = problem.n_verts();
        if n == 0 || !config.dt.is_finite() || config.dt <= 0.0 || config.substeps == 0 {
            return Err(SoftBodyError::InvalidConfig("invalid problem or time step"));
        }
        if problem.inv_mass.len() != n
            || problem.pin_targets.len() != n
            || problem.pin_stiffness.len() != n
            || problem.tris.len() != problem.tri_mat.len()
            || problem.tets.len() != problem.tet_mat.len()
        {
            return Err(SoftBodyError::InvalidConfig("buffer length mismatch in NedoSoftBodyProblem"));
        }

        let graph = problem.build_graph_csr()?;
        let weights = NedoWeights::embedded_2026_12_05()
            .map_err(|_| SoftBodyError::InvalidConfig("failed to load embedded NeDO weights"))?;
        let cpu_opt = NedoCpuOptimizer::new(weights.clone(), config.nedo);
        let cpu_hist = NedoHistory::new(n, config.nedo.initial_scale);

        let mut tri_rest = Vec::with_capacity(problem.tris.len());
        for (&t, &mat) in problem.tris.iter().zip(&problem.tri_mat) {
            tri_rest.push(build_tri_rest(&problem.rest_pos, t, mat)?);
        }
        let mut tet_rest = Vec::with_capacity(problem.tets.len());
        for (&t, &mat) in problem.tets.iter().zip(&problem.tet_mat) {
            tet_rest.push(build_tet_rest(&problem.rest_pos, t, mat)?);
        }

        let pinned: Vec<bool> = problem.inv_mass.iter().map(|&im| im <= 0.0).collect();
        let pos = problem.rest_pos.clone();
        let vel = vec![[0.0_f32; 3]; n];

        let gpu = match mode {
            NedoExecMode::Cpu => None,
            NedoExecMode::Gpu(tier) => Some(init_gpu_pipeline(
                tier,
                gpu_context,
                &problem,
                &tri_rest,
                &tet_rest,
                &graph,
                &weights,
                &config,
            )?),
        };

        Ok(Self {
            problem,
            config,
            graph,
            pos,
            vel,
            pinned,
            tri_rest,
            tet_rest,
            cpu_opt,
            cpu_hist,
            gpu,
        })
    }

    #[must_use]
    pub fn tier_label(&self) -> String {
        match &self.gpu {
            Some(g) => {
                if g.ctx.is_software_fallback() {
                    format!(
                        "gpu:{}:{}:software-emulation",
                        g.ctx.adapter_info.backend,
                        g.ctx.tier.as_str()
                    )
                } else {
                    format!("gpu:{}:{}", g.ctx.adapter_info.backend, g.ctx.tier.as_str())
                }
            }
            None => "cpu:fp32".to_string(),
        }
    }

    #[must_use]
    pub fn is_software_fallback(&self) -> bool {
        self.gpu.as_ref().is_some_and(|g| g.ctx.is_software_fallback())
    }

    #[must_use]
    pub fn backend_label(&self) -> String {
        self.gpu
            .as_ref()
            .map(|g| format!("{}:{}", g.ctx.backend_label(), g.ctx.tier.as_str()))
            .unwrap_or_else(|| "cpu:fp32".to_string())
    }

    #[must_use]
    pub fn positions(&self) -> &[[f32; 3]] {
        &self.pos
    }

    #[must_use]
    pub fn velocities(&self) -> &[[f32; 3]] {
        &self.vel
    }

    pub fn set_positions(&mut self, positions: &[[f32; 3]]) -> Result<(), SoftBodyError> {
        if positions.len() != self.pos.len() {
            return Err(SoftBodyError::InvalidConfig("positions length mismatch"));
        }
        self.pos.copy_from_slice(positions);
        if let Some(g) = &self.gpu {
            let n = self.pos.len();
            let mut p4 = Vec::with_capacity(n);
            for i in 0..n {
                p4.push([
                    self.pos[i][0],
                    self.pos[i][1],
                    self.pos[i][2],
                    self.problem.inv_mass[i],
                ]);
            }
            g.ctx.queue.write_buffer(&g.state_buf, 0, cast_slice(&p4));
        }
        Ok(())
    }

    pub fn set_velocities(&mut self, vels: &[[f32; 3]]) -> Result<(), SoftBodyError> {
        if vels.len() != self.vel.len() {
            return Err(SoftBodyError::InvalidConfig("velocities length mismatch"));
        }
        self.vel.copy_from_slice(vels);
        if let Some(g) = &self.gpu {
            let n = self.vel.len();
            let v4: Vec<[f32; 4]> = self.vel.iter().map(|v| [v[0], v[1], v[2], 0.0]).collect();
            g.ctx.queue.write_buffer(
                &g.state_buf,
                (3 * n * 16) as u64,
                cast_slice(&v4),
            );
        }
        Ok(())
    }

    /// Evaluates total implicit-Euler potential energy, nodal gradient, and diagonal Hessian bound.
    pub fn eval_energy_grad_hess(
        &self,
        pos: &[[f32; 3]],
        x_pred: &[[f32; 3]],
        inv_dt2: f32,
        grad: &mut [[f32; 3]],
        hess: &mut [f32],
    ) -> f64 {
        let n = pos.len();
        grad.fill([0.0; 3]);
        hess.fill(0.0);
        let mut energy = 0.0_f64;

        for i in 0..n {
            let inv_m = self.problem.inv_mass[i];
            if inv_m <= 0.0 {
                hess[i] = 1.0;
                continue;
            }
            let coeff = (1.0 / inv_m) * inv_dt2;
            let dx = pos[i][0] - x_pred[i][0];
            let dy = pos[i][1] - x_pred[i][1];
            let dz = pos[i][2] - x_pred[i][2];
            energy += 0.5 * coeff as f64 * (dx * dx + dy * dy + dz * dz) as f64;
            grad[i][0] += coeff * dx;
            grad[i][1] += coeff * dy;
            grad[i][2] += coeff * dz;
            hess[i] += coeff;

            let pk = self.problem.pin_stiffness[i];
            if pk > 0.0 {
                let pt = self.problem.pin_targets[i];
                let px = pos[i][0] - pt[0];
                let py = pos[i][1] - pt[1];
                let pz = pos[i][2] - pt[2];
                energy += 0.5 * pk as f64 * (px * px + py * py + pz * pz) as f64;
                grad[i][0] += pk * px;
                grad[i][1] += pk * py;
                grad[i][2] += pk * pz;
                hess[i] += pk;
            }

            if let Some(gy) = self.config.ground_y
                && pos[i][1] < gy
            {
                let pen = gy - pos[i][1];
                let ck = self.config.contact_stiffness;
                energy += 0.5 * ck as f64 * (pen * pen) as f64;
                grad[i][1] -= ck * pen;
                hess[i] += ck;
            }

            let ck = self.config.contact_stiffness;
            for sp in &self.problem.spheres {
                let diff = [
                    pos[i][0] - sp.center[0],
                    pos[i][1] - sp.center[1],
                    pos[i][2] - sp.center[2],
                ];
                let d2 = diff[0] * diff[0] + diff[1] * diff[1] + diff[2] * diff[2];
                let d = d2.sqrt();
                if d < sp.radius {
                    let nrm = if d > 1.0e-7 {
                        [diff[0] / d, diff[1] / d, diff[2] / d]
                    } else {
                        [0.0, 1.0, 0.0]
                    };
                    let pen = sp.radius - d;
                    energy += 0.5 * ck as f64 * (pen * pen) as f64;
                    grad[i][0] -= ck * pen * nrm[0];
                    grad[i][1] -= ck * pen * nrm[1];
                    grad[i][2] -= ck * pen * nrm[2];
                    hess[i] += ck;
                }
            }
        }

        for tr in &self.tri_rest {
            let [i0, i1, i2] = tr.v;
            let e1 = sub3(pos[i1], pos[i0]);
            let e2 = sub3(pos[i2], pos[i0]);
            let [a00, a01, a10, a11] = tr.dm_inv;
            let f0 = add3(scale3(e1, a00), scale3(e2, a10));
            let f1 = add3(scale3(e1, a01), scale3(e2, a11));
            let e_uu = (0.5 * (dot3(f0, f0) - 1.0)).max(0.0);
            let e_vv = (0.5 * (dot3(f1, f1) - 1.0)).max(0.0);
            let e_uv = dot3(f0, f1);
            let wa = tr.area * tr.mat.thickness;
            energy += wa as f64
                * (0.5 * tr.mat.k_warp * e_uu * e_uu
                    + 0.5 * tr.mat.k_weft * e_vv * e_vv
                    + 0.5 * tr.mat.k_shear * e_uv * e_uv) as f64;
            let s0 = add3(scale3(f0, tr.mat.k_warp * e_uu), scale3(f1, tr.mat.k_shear * e_uv));
            let s1 = add3(scale3(f1, tr.mat.k_weft * e_vv), scale3(f0, tr.mat.k_shear * e_uv));
            let g1 = scale3(add3(scale3(s0, a00), scale3(s1, a01)), wa);
            let g2 = scale3(add3(scale3(s0, a10), scale3(s1, a11)), wa);
            let g0 = neg3(add3(g1, g2));
            let f_sq = dot3(f0, f0) + dot3(f1, f1);
            let k_iso = tr.mat.k_warp.max(tr.mat.k_weft).max(tr.mat.k_shear)
                * (1.0 + 3.0 * (e_uu + e_vv) + f_sq).max(1.0);
            let h1 = wa * k_iso * (a00 * a00 + a01 * a01);
            let h2 = wa * k_iso * (a10 * a10 + a11 * a11);
            let h0 = h1 + h2;
            if !self.pinned[i0] {
                grad[i0] = add3(grad[i0], g0);
                hess[i0] += h0;
            }
            if !self.pinned[i1] {
                grad[i1] = add3(grad[i1], g1);
                hess[i1] += h1;
            }
            if !self.pinned[i2] {
                grad[i2] = add3(grad[i2], g2);
                hess[i2] += h2;
            }
        }

        for h in &self.problem.hinges {
            let (v0, v1, v2, v3) = (h.v[0] as usize, h.v[1] as usize, h.v[2] as usize, h.v[3] as usize);
            let p0 = pos[v0];
            let p1 = pos[v1];
            let p2 = pos[v2];
            let p3 = pos[v3];
            let e_vec = sub3(p1, p0);
            let elen = norm3(e_vec);
            if elen <= 1.0e-7 {
                continue;
            }
            let e_hat = scale3(e_vec, 1.0 / elen);
            let n1_raw = cross3(e_vec, sub3(p2, p0));
            let n2_raw = cross3(sub3(p3, p0), e_vec);
            let a1 = norm3(n1_raw);
            let a2 = norm3(n2_raw);
            if a1 <= 1.0e-8 || a2 <= 1.0e-8 {
                continue;
            }
            let n1 = scale3(n1_raw, 1.0 / a1);
            let n2 = scale3(n2_raw, 1.0 / a2);
            let cos_t = dot3(n1, n2).clamp(-1.0, 1.0);
            let sin_t = dot3(e_hat, cross3(n1, n2));
            let theta = sin_t.atan2(cos_t);
            let mut d_theta = theta - h.rest_angle;
            if d_theta > std::f32::consts::PI {
                d_theta -= std::f32::consts::TAU;
            }
            if d_theta < -std::f32::consts::PI {
                d_theta += std::f32::consts::TAU;
            }
            energy += 0.5 * (h.k_bend * elen * d_theta * d_theta) as f64;
            let coeff = h.k_bend * d_theta * elen;
            let inv_a1 = 1.0 / a1;
            let inv_a2 = 1.0 / a2;
            let g2 = scale3(n1, -coeff * (elen * inv_a1));
            let g3 = scale3(n2, -coeff * (elen * inv_a2));
            let u2 = dot3(sub3(p2, p0), e_hat) / elen;
            let u3 = dot3(sub3(p3, p0), e_hat) / elen;
            let g0 = neg3(add3(scale3(g2, 1.0 - u2), scale3(g3, 1.0 - u3)));
            let g1 = neg3(add3(scale3(g2, u2), scale3(g3, u3)));
            let hb = h.k_bend * (elen * elen) * (inv_a1 + inv_a2);
            for (vi, gi) in [(v0, g0), (v1, g1), (v2, g2), (v3, g3)] {
                if !self.pinned[vi] {
                    grad[vi] = add3(grad[vi], gi);
                    hess[vi] += hb;
                }
            }
        }

        for tet in &self.tet_rest {
            let [i0, i1, i2, i3] = tet.v;
            let d1 = sub3(pos[i1], pos[i0]);
            let d2 = sub3(pos[i2], pos[i0]);
            let d3 = sub3(pos[i3], pos[i0]);
            let r = tet.inv_dm;
            let fc0 = add3(add3(scale3(d1, r[0][0]), scale3(d2, r[1][0])), scale3(d3, r[2][0]));
            let fc1 = add3(add3(scale3(d1, r[0][1]), scale3(d2, r[1][1])), scale3(d3, r[2][1]));
            let fc2 = add3(add3(scale3(d1, r[0][2]), scale3(d2, r[1][2])), scale3(d3, r[2][2]));
            let ic = dot3(fc0, fc0) + dot3(fc1, fc1) + dot3(fc2, fc2);
            let cof0 = cross3(fc1, fc2);
            let cof1 = cross3(fc2, fc0);
            let cof2 = cross3(fc0, fc1);
            let j = dot3(fc0, cof0);
            let mu = tet.mat.mu;
            let lam = tet.mat.lambda;
            let alpha_nh = 1.0 + mu / lam.max(1.0e-9);
            let psi_off = 0.5 * mu * mu / lam.max(1.0e-9);
            let ja = j - alpha_nh;
            let psi = (0.5 * mu * (ic - 3.0) + 0.5 * lam * ja * ja - psi_off).max(0.0);
            energy += tet.vol0 as f64 * psi as f64;
            let sj = lam * ja;
            let pc0 = add3(scale3(fc0, mu), scale3(cof0, sj));
            let pc1 = add3(scale3(fc1, mu), scale3(cof1, sj));
            let pc2 = add3(scale3(fc2, mu), scale3(cof2, sj));
            let g1 = scale3(
                add3(add3(scale3(pc0, r[0][0]), scale3(pc1, r[0][1])), scale3(pc2, r[0][2])),
                tet.vol0,
            );
            let g2 = scale3(
                add3(add3(scale3(pc0, r[1][0]), scale3(pc1, r[1][1])), scale3(pc2, r[1][2])),
                tet.vol0,
            );
            let g3 = scale3(
                add3(add3(scale3(pc0, r[2][0]), scale3(pc1, r[2][1])), scale3(pc2, r[2][2])),
                tet.vol0,
            );
            let g0 = neg3(add3(add3(g1, g2), g3));
            let kt = tet.vol0 * (mu + lam * (ic + (j - alpha_nh).abs() * ic.max(1.0).sqrt()).max(1.0));
            let h1 = kt * (r[0][0] * r[0][0] + r[0][1] * r[0][1] + r[0][2] * r[0][2]);
            let h2 = kt * (r[1][0] * r[1][0] + r[1][1] * r[1][1] + r[1][2] * r[1][2]);
            let h3 = kt * (r[2][0] * r[2][0] + r[2][1] * r[2][1] + r[2][2] * r[2][2]);
            let h0 = h1 + h2 + h3;
            for (vi, gi, hi) in [(i0, g0, h0), (i1, g1, h1), (i2, g2, h2), (i3, g3, h3)] {
                if !self.pinned[vi] {
                    grad[vi] = add3(grad[vi], gi);
                    hess[vi] += hi;
                }
            }
        }

        energy
    }

    /// Advances one full frame (`config.substeps` substeps of `config.dt`).
    pub fn step_frame(&mut self) -> Result<NedoSoftBodyReport, SoftBodyError> {
        let n = self.pos.len();
        let dt_sub = self.config.dt / self.config.substeps as f32;
        let inv_dt2 = 1.0 / (dt_sub * dt_sub);
        let mut grad = vec![[0.0_f32; 3]; n];
        let mut hess = vec![0.0_f32; n];
        let mut x_pred = self.pos.clone();

        let t0 = Instant::now();
        if let Some(gpu) = &self.gpu {
            let mut enc = gpu.ctx.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                let (vnx, vny) = dispatch_2d((n as u32).div_ceil(64));
                for _sub in 0..self.config.substeps {
                    pass.set_bind_group(0, &gpu.base_bg, &[]);
                    pass.set_pipeline(&gpu.pl_predict);
                    pass.dispatch_workgroups(vnx, vny, 1);

                    for _it in 0..self.config.iters_per_substep {
                        pass.set_bind_group(0, &gpu.base_bg, &[]);
                        pass.set_pipeline(&gpu.pl_begin_iter);
                        pass.dispatch_workgroups(vnx, vny, 1);

                        for &(cnt, ref _ubuf, ref bg) in &gpu.tri_batches {
                            let (bx, by) = dispatch_2d(cnt.div_ceil(64));
                            pass.set_bind_group(0, bg, &[]);
                            pass.set_pipeline(&gpu.pl_tri);
                            pass.dispatch_workgroups(bx, by, 1);
                        }
                        for &(cnt, ref _ubuf, ref bg) in &gpu.tet_batches {
                            let (bx, by) = dispatch_2d(cnt.div_ceil(64));
                            pass.set_bind_group(0, bg, &[]);
                            pass.set_pipeline(&gpu.pl_tet);
                            pass.dispatch_workgroups(bx, by, 1);
                        }
                        for &(cnt, ref _ubuf, ref bg) in &gpu.hinge_batches {
                            let (bx, by) = dispatch_2d(cnt.div_ceil(64));
                            pass.set_bind_group(0, bg, &[]);
                            pass.set_pipeline(&gpu.pl_hinge);
                            pass.dispatch_workgroups(bx, by, 1);
                        }

                        gpu.kernel.encode_network_pass(&mut pass);

                        pass.set_bind_group(0, &gpu.base_bg, &[]);
                        pass.set_pipeline(&gpu.pl_apply);
                        pass.dispatch_workgroups(vnx, vny, 1);
                    }

                    pass.set_bind_group(0, &gpu.base_bg, &[]);
                    pass.set_pipeline(&gpu.pl_finish);
                    pass.dispatch_workgroups(vnx, vny, 1);
                }
            }
            gpu::submit(&gpu.ctx.queue, Some(enc.finish()));
            gpu.ctx.sync();
            let elapsed_secs = t0.elapsed().as_secs_f64();

            let state_read: Vec<[f32; 4]> = gpu
                .ctx
                .read_pod(&gpu.state_buf)
                .map_err(|e| SoftBodyError::Io(format!("GPU state readback failed: {e}")))?;
            for i in 0..n {
                self.pos[i] = [state_read[i][0], state_read[i][1], state_read[i][2]];
                x_pred[i] = [state_read[n + i][0], state_read[n + i][1], state_read[n + i][2]];
                self.vel[i] = [
                    state_read[3 * n + i][0],
                    state_read[3 * n + i][1],
                    state_read[3 * n + i][2],
                ];
                if !self.pos[i][0].is_finite()
                    || !self.pos[i][1].is_finite()
                    || !self.pos[i][2].is_finite()
                {
                    return Err(SoftBodyError::NonFiniteState("GPU NeDO soft-body produced non-finite coordinates"));
                }
            }

            let initial_energy =
                self.eval_energy_grad_hess(&x_pred, &x_pred, inv_dt2, &mut grad, &mut hess);
            let initial_grad_rms = compute_free_rms(&grad, &self.pinned);
            let final_energy =
                self.eval_energy_grad_hess(&self.pos, &x_pred, inv_dt2, &mut grad, &mut hess);
            let final_grad_rms = compute_free_rms(&grad, &self.pinned);
            let (max_penetration, min_tet_jacobian) = self.measure_geometry_bounds();
            return Ok(NedoSoftBodyReport {
                substeps_run: self.config.substeps,
                initial_energy,
                final_energy,
                initial_grad_rms,
                final_grad_rms,
                max_penetration,
                min_tet_jacobian,
                elapsed_secs,
                tier_label: self.tier_label(),
                is_software_fallback: self.is_software_fallback(),
                backend_label: self.backend_label(),
            });
        }

        // Pure CPU path using `NedoCpuOptimizer`.
        let mut x_prev = vec![[0.0_f32; 3]; n];
        let mut initial_energy = 0.0_f64;
        let mut initial_grad_rms = 0.0_f32;
        for sub in 0..self.config.substeps {
            x_prev.copy_from_slice(&self.pos);
            for i in 0..n {
                if !self.pinned[i] {
                    x_pred[i] = [
                        self.pos[i][0]
                            + self.vel[i][0] * dt_sub
                            + self.config.gravity[0] * dt_sub * dt_sub,
                        self.pos[i][1]
                            + self.vel[i][1] * dt_sub
                            + self.config.gravity[1] * dt_sub * dt_sub,
                        self.pos[i][2]
                            + self.vel[i][2] * dt_sub
                            + self.config.gravity[2] * dt_sub * dt_sub,
                    ];
                    self.pos[i] = x_pred[i];
                } else if self.problem.pin_stiffness[i] > 0.0 {
                    x_pred[i] = self.problem.pin_targets[i];
                    self.pos[i] = x_pred[i];
                } else {
                    x_pred[i] = self.pos[i];
                }
            }
            if sub + 1 == self.config.substeps {
                initial_energy =
                    self.eval_energy_grad_hess(&x_pred, &x_pred, inv_dt2, &mut grad, &mut hess);
                initial_grad_rms = compute_free_rms(&grad, &self.pinned);
            }
            self.cpu_hist.last_grad.fill([0.0; 3]);
            self.cpu_hist.last_update.fill([0.0; 3]);

            for _it in 0..self.config.iters_per_substep {
                let _e = self.eval_energy_grad_hess(&self.pos, &x_pred, inv_dt2, &mut grad, &mut hess);
                let step = self
                    .cpu_opt
                    .step(&self.graph, &grad, &self.pinned, &mut self.cpu_hist)
                    .map_err(|_| SoftBodyError::NonFiniteState("CPU NeDO step failed"))?;

                for i in 0..n {
                    if self.pinned[i] {
                        continue;
                    }
                    let mut upd = step.updates[i];
                    let g = grad[i];
                    // Scalar isotropic diagonal Hessian bound (`hess[i]` = trace-derived isotropic stiffness)
                    if self.config.use_block_newton_safeguard {
                        let h_ii = hess[i].max(1.0e-6);
                        let dx_newt = [-g[0] / h_ii, -g[1] / h_ii, -g[2] / h_ii];
                        let newt_norm = norm3(dx_newt);
                        let trust = newt_norm.min(self.config.max_step_fallback);
                        let upd_norm = norm3(upd);
                        if upd_norm > trust && upd_norm > 1.0e-9 {
                            upd = scale3(upd, trust / upd_norm);
                        }
                        if dot3(upd, g) > 0.0 {
                            let cap = 0.5_f32.min(self.config.max_step_fallback / newt_norm.max(1.0e-9));
                            upd = scale3(dx_newt, cap);
                        }
                    }
                    let x_old = self.pos[i];
                    let mut x_new = add3(x_old, upd);
                    if self.config.dat_planar_clamp {
                        if let Some(gy) = self.config.ground_y
                            && x_new[1] < gy
                        {
                            x_new[1] = gy;
                        }
                        for sp in &self.problem.spheres {
                            let diff = sub3(x_new, sp.center);
                            let d = norm3(diff);
                            if d < sp.radius {
                                let nrm = if d > 1.0e-7 {
                                    scale3(diff, 1.0 / d)
                                } else {
                                    [0.0, 1.0, 0.0]
                                };
                                x_new = add3(sp.center, scale3(nrm, sp.radius));
                            }
                        }
                    }
                    self.pos[i] = x_new;
                    self.cpu_hist.last_update[i] = sub3(x_new, x_old);
                }
            }

            for i in 0..n {
                if self.pinned[i] {
                    self.vel[i] = [0.0; 3];
                    continue;
                }
                let mut v = scale3(sub3(self.pos[i], x_prev[i]), self.config.damping / dt_sub);
                if self.config.dat_planar_clamp
                    && let Some(gy) = self.config.ground_y
                    && self.pos[i][1] <= gy + 1.0e-5
                {
                    self.pos[i][1] = gy;
                    if v[1] < 0.0 {
                        v[1] = 0.0;
                    }
                    v[0] *= self.config.friction;
                    v[2] *= self.config.friction;
                }
                self.vel[i] = v;
            }
        }
        let elapsed_secs = t0.elapsed().as_secs_f64();

        let final_energy =
            self.eval_energy_grad_hess(&self.pos, &x_pred, inv_dt2, &mut grad, &mut hess);
        let final_grad_rms = compute_free_rms(&grad, &self.pinned);
        let (max_penetration, min_tet_jacobian) = self.measure_geometry_bounds();
        Ok(NedoSoftBodyReport {
            substeps_run: self.config.substeps,
            initial_energy,
            final_energy,
            initial_grad_rms,
            final_grad_rms,
            max_penetration,
            min_tet_jacobian,
            elapsed_secs,
            tier_label: self.tier_label(),
            is_software_fallback: false,
            backend_label: self.backend_label(),
        })
    }

    fn measure_geometry_bounds(&self) -> (f32, f32) {
        let mut max_pen = 0.0_f32;
        for &p in &self.pos {
            if let Some(gy) = self.config.ground_y {
                max_pen = max_pen.max((gy - p[1]).max(0.0));
            }
            for sp in &self.problem.spheres {
                let d = norm3(sub3(p, sp.center));
                max_pen = max_pen.max((sp.radius - d).max(0.0));
            }
        }
        let mut min_j = if self.tet_rest.is_empty() { 1.0 } else { f32::INFINITY };
        for tet in &self.tet_rest {
            let det6 = tet_det6_f32(&self.pos, [tet.v[0] as u32, tet.v[1] as u32, tet.v[2] as u32, tet.v[3] as u32]);
            let j = (det6 / 6.0) / tet.vol0.max(1.0e-12);
            min_j = min_j.min(j);
        }
        (max_pen, min_j)
    }
}

fn build_hinges_from_tris(
    rest_pos: &[[f32; 3]],
    tris: &[[u32; 3]],
    k_bend: f32,
) -> Vec<DihedralHinge> {
    let mut edge_opp: BTreeMap<(u32, u32), u32> = BTreeMap::new();
    let mut unique: Vec<(u32, u32)> = Vec::new();
    for &[a, b, c] in tris {
        for (u, v, opp) in [(a, b, c), (b, c, a), (c, a, b)] {
            edge_opp.insert((u, v), opp);
            if u < v {
                unique.push((u, v));
            }
        }
    }
    unique.sort_unstable();
    unique.dedup();

    let mut hinges = Vec::new();
    for (u, v) in unique {
        if let (Some(&v2), Some(&v3)) = (edge_opp.get(&(u, v)), edge_opp.get(&(v, u)))
            && v2 != v3
        {
            let e = sub3(rest_pos[v as usize], rest_pos[u as usize]);
            let elen = norm3(e);
            if elen <= 1.0e-7 {
                continue;
            }
            let e_hat = scale3(e, 1.0 / elen);
            let n1_raw = cross3(e, sub3(rest_pos[v2 as usize], rest_pos[u as usize]));
            let n2_raw = cross3(sub3(rest_pos[v3 as usize], rest_pos[u as usize]), e);
            let a1 = norm3(n1_raw);
            let a2 = norm3(n2_raw);
            if a1 <= 1.0e-8 || a2 <= 1.0e-8 {
                continue;
            }
            let n1 = scale3(n1_raw, 1.0 / a1);
            let n2 = scale3(n2_raw, 1.0 / a2);
            let ang = dot3(e_hat, cross3(n1, n2)).atan2(dot3(n1, n2).clamp(-1.0, 1.0));
            hinges.push(DihedralHinge {
                v: [u, v, v2, v3],
                rest_angle: ang,
                k_bend,
            });
        }
    }
    hinges
}

fn build_tri_rest(
    rest_pos: &[[f32; 3]],
    t: [u32; 3],
    mat: ClothMatParams,
) -> Result<TriRest, SoftBodyError> {
    let [i0, i1, i2] = [t[0] as usize, t[1] as usize, t[2] as usize];
    let e1 = sub3(rest_pos[i1], rest_pos[i0]);
    let e2 = sub3(rest_pos[i2], rest_pos[i0]);
    let l1 = norm3(e1);
    let n_raw = cross3(e1, e2);
    let area2 = norm3(n_raw);
    if l1 <= 1.0e-8 || area2 <= 1.0e-12 {
        return Err(SoftBodyError::InvalidConfig("degenerate cloth triangle"));
    }
    let u_hat = scale3(e1, 1.0 / l1);
    let n_hat = scale3(n_raw, 1.0 / area2);
    let v_hat = cross3(n_hat, u_hat);
    let dm00 = dot3(e1, u_hat);
    let dm01 = dot3(e2, u_hat);
    let dm10 = dot3(e1, v_hat);
    let dm11 = dot3(e2, v_hat);
    let det = dm00 * dm11 - dm01 * dm10;
    if det.abs() <= 1.0e-12 {
        return Err(SoftBodyError::InvalidConfig("singular 2D rest metric"));
    }
    let inv = 1.0 / det;
    Ok(TriRest {
        v: [i0, i1, i2],
        area: 0.5 * det.abs(),
        dm_inv: [dm11 * inv, -dm01 * inv, -dm10 * inv, dm00 * inv],
        mat,
    })
}

fn build_tet_rest(
    rest_pos: &[[f32; 3]],
    t: [u32; 4],
    mat: TetMatParams,
) -> Result<TetRest, SoftBodyError> {
    let [i0, i1, i2, i3] = [t[0] as usize, t[1] as usize, t[2] as usize, t[3] as usize];
    let e1 = sub3(rest_pos[i1], rest_pos[i0]);
    let e2 = sub3(rest_pos[i2], rest_pos[i0]);
    let e3 = sub3(rest_pos[i3], rest_pos[i0]);
    let dm = [
        [e1[0], e2[0], e3[0]],
        [e1[1], e2[1], e3[1]],
        [e1[2], e2[2], e3[2]],
    ];
    let c00 = dm[1][1] * dm[2][2] - dm[1][2] * dm[2][1];
    let c01 = dm[1][2] * dm[2][0] - dm[1][0] * dm[2][2];
    let c02 = dm[1][0] * dm[2][1] - dm[1][1] * dm[2][0];
    let det6 = dm[0][0] * c00 + dm[0][1] * c01 + dm[0][2] * c02;
    if !det6.is_finite() || det6 <= 1.0e-14 {
        return Err(SoftBodyError::InvalidConfig("degenerate or inverted rest tetrahedron"));
    }
    let inv = 1.0 / det6;
    let c10 = dm[0][2] * dm[2][1] - dm[0][1] * dm[2][2];
    let c11 = dm[0][0] * dm[2][2] - dm[0][2] * dm[2][0];
    let c12 = dm[0][1] * dm[2][0] - dm[0][0] * dm[2][1];
    let c20 = dm[0][1] * dm[1][2] - dm[0][2] * dm[1][1];
    let c21 = dm[0][2] * dm[1][0] - dm[0][0] * dm[1][2];
    let c22 = dm[0][0] * dm[1][1] - dm[0][1] * dm[1][0];
    Ok(TetRest {
        v: [i0, i1, i2, i3],
        vol0: det6 / 6.0,
        inv_dm: [
            [c00 * inv, c10 * inv, c20 * inv],
            [c01 * inv, c11 * inv, c21 * inv],
            [c02 * inv, c12 * inv, c22 * inv],
        ],
        mat,
    })
}

#[allow(clippy::too_many_arguments)]
fn init_gpu_pipeline(
    tier: NedoComputeTier,
    gpu_context: Option<Arc<GpuContext>>,
    problem: &NedoSoftBodyProblem,
    tri_rest: &[TriRest],
    tet_rest: &[TetRest],
    graph: &MeshGraphCsr,
    weights: &NedoWeights,
    config: &NedoSoftBodyConfig,
) -> Result<GpuSbPipeline, SoftBodyError> {
    let ctx = match gpu_context {
        Some(existing) => Arc::new(
            NedoGpuContext::with_context(existing, tier)
                .map_err(|e| SoftBodyError::Io(format!("GPU init failed: {e}")))?,
        ),
        None => {
            let shared = shared_context_with(GpuContextOptions {
                preferred_backend: None,
                required_features: wgpu::Features::empty(),
                require_hardware: tier == NedoComputeTier::F16Subgroup,
            })
            .map_err(|e| SoftBodyError::Io(format!("GPU init failed: {e}")))?;
            Arc::new(
                NedoGpuContext::with_context(shared, tier)
                    .map_err(|e| SoftBodyError::Io(format!("GPU init failed: {e}")))?,
            )
        }
    };
    let kernel = GpuNedoKernel::new(ctx.clone(), graph, weights, config.nedo)
        .map_err(|e| SoftBodyError::Io(format!("GpuNedoKernel init failed: {e}")))?;

    let n = problem.n_verts();
    let dev = &ctx.device;

    let mut state_init = vec![[0.0_f32; 4]; 6 * n];
    for i in 0..n {
        let p = problem.rest_pos[i];
        let im = problem.inv_mass[i];
        state_init[i] = [p[0], p[1], p[2], im];
        state_init[n + i] = [p[0], p[1], p[2], if im > 0.0 { 1.0 } else { 0.0 }];
        state_init[2 * n + i] = [p[0], p[1], p[2], 0.0];
        state_init[4 * n + i] = [1.0, 0.0, 0.0, 0.0];
        let pt = problem.pin_targets[i];
        state_init[5 * n + i] = [pt[0], pt[1], pt[2], problem.pin_stiffness[i]];
    }
    let state_buf = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sb-state"),
        contents: cast_slice(&state_init),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
    });

    // Pack `geom_elem` (`vec4<f32>` array): tris (3 each), tets (4 each), hinges (2 each), spheres (1 each).
    let mut geom: Vec<[f32; 4]> = Vec::new();
    let tri_off = geom.len() as u32;
    for tr in tri_rest {
        geom.push([
            f32::from_bits(tr.v[0] as u32),
            f32::from_bits(tr.v[1] as u32),
            f32::from_bits(tr.v[2] as u32),
            tr.area,
        ]);
        geom.push(tr.dm_inv);
        geom.push([tr.mat.k_warp, tr.mat.k_weft, tr.mat.k_shear, tr.mat.thickness]);
    }
    let tet_off = geom.len() as u32;
    for tet in tet_rest {
        geom.push([
            f32::from_bits(tet.v[0] as u32),
            f32::from_bits(tet.v[1] as u32),
            f32::from_bits(tet.v[2] as u32),
            f32::from_bits(tet.v[3] as u32),
        ]);
        geom.push([tet.inv_dm[0][0], tet.inv_dm[0][1], tet.inv_dm[0][2], tet.vol0]);
        geom.push([tet.inv_dm[1][0], tet.inv_dm[1][1], tet.inv_dm[1][2], tet.mat.mu]);
        geom.push([tet.inv_dm[2][0], tet.inv_dm[2][1], tet.inv_dm[2][2], tet.mat.lambda]);
    }
    let hinge_off = geom.len() as u32;
    for h in &problem.hinges {
        geom.push([
            f32::from_bits(h.v[0]),
            f32::from_bits(h.v[1]),
            f32::from_bits(h.v[2]),
            f32::from_bits(h.v[3]),
        ]);
        geom.push([h.rest_angle, h.k_bend, 0.0, 0.0]);
    }
    let sphere_off = geom.len() as u32;
    for sp in &problem.spheres {
        geom.push([sp.center[0], sp.center[1], sp.center[2], sp.radius]);
    }
    if geom.is_empty() {
        geom.push([0.0; 4]);
    }
    let geom_buf = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sb-geom"),
        contents: cast_slice(&geom),
        usage: wgpu::BufferUsages::STORAGE,
    });

    // Graph-colored element batches for zero-race accumulation without float atomics.
    let mut batch_indices: Vec<u32> = Vec::new();
    let tri_ranges = color_elements(n, problem.tris.iter().map(|t| t.as_slice()), &mut batch_indices)?;
    let tet_ranges = color_elements(n, problem.tets.iter().map(|t| t.as_slice()), &mut batch_indices)?;
    let hinge_ranges = color_elements(n, problem.hinges.iter().map(|h| h.v.as_slice()), &mut batch_indices)?;
    if batch_indices.is_empty() {
        batch_indices.push(0);
    }
    let batch_buf = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("sb-batches"),
        contents: cast_slice(&batch_indices),
        usage: wgpu::BufferUsages::STORAGE,
    });

    let dt_sub = config.dt / config.substeps as f32;
    let inv_dt2 = 1.0 / (dt_sub * dt_sub);
    let mut flags = 0u32;
    if config.ground_y.is_some() {
        flags |= 1;
    }
    if config.use_block_newton_safeguard {
        flags |= 2;
    }
    if config.dat_planar_clamp {
        flags |= 4;
    }
    let mk_uniform_words = |batch_off: u32, batch_cnt: u32| -> [u32; 20] {
        [
            n as u32,
            batch_off,
            batch_cnt,
            flags,
            dt_sub.to_bits(),
            inv_dt2.to_bits(),
            config.ground_y.unwrap_or(0.0).to_bits(),
            config.contact_stiffness.to_bits(),
            config.gravity[0].to_bits(),
            config.gravity[1].to_bits(),
            config.gravity[2].to_bits(),
            config.damping.to_bits(),
            config.nedo.max_log_scale.to_bits(),
            tri_off,
            tet_off,
            hinge_off,
            sphere_off,
            problem.spheres.len() as u32,
            config.friction.to_bits(),
            config.max_step_fallback.to_bits(),
        ]
    };

    let scope = dev.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("nedo_soft_body.wgsl"),
        source: wgpu::ShaderSource::Wgsl(NEDO_SOFT_BODY_WGSL.into()),
    });

    let u_ent = |b: u32| wgpu::BindGroupLayoutEntry {
        binding: b,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };
    let rw_ent = |b: u32| wgpu::BindGroupLayoutEntry {
        binding: b,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };
    let ro_ent = |b: u32| wgpu::BindGroupLayoutEntry {
        binding: b,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };

    let bgl = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("bgl-nedo-sb"),
        entries: &[u_ent(0), rw_ent(1), rw_ent(2), ro_ent(3), ro_ent(4), ro_ent(5)],
    });
    let pl_layout = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("pl-nedo-sb"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });

    let mk_bg = |label: &str, u_words: [u32; 20]| -> (wgpu::Buffer, wgpu::BindGroup) {
        let ubuf = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: cast_slice(&u_words),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: state_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: kernel.vecs_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: kernel.meta_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: geom_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: batch_buf.as_entire_binding() },
            ],
        });
        (ubuf, bg)
    };

    let (base_ubuf, base_bg) = mk_bg("sb-base", mk_uniform_words(0, 0));
    let mut tri_batches = Vec::with_capacity(tri_ranges.len());
    for (off, cnt) in tri_ranges {
        let (ub, bg) = mk_bg("sb-tri-batch", mk_uniform_words(off, cnt));
        tri_batches.push((cnt, ub, bg));
    }
    let mut tet_batches = Vec::with_capacity(tet_ranges.len());
    for (off, cnt) in tet_ranges {
        let (ub, bg) = mk_bg("sb-tet-batch", mk_uniform_words(off, cnt));
        tet_batches.push((cnt, ub, bg));
    }
    let mut hinge_batches = Vec::with_capacity(hinge_ranges.len());
    for (off, cnt) in hinge_ranges {
        let (ub, bg) = mk_bg("sb-hinge-batch", mk_uniform_words(off, cnt));
        hinge_batches.push((cnt, ub, bg));
    }

    let mk_pl = |entry: &str| {
        dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(&pl_layout),
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        })
    };
    let pl_predict = mk_pl("sb_predict_substep");
    let pl_begin_iter = mk_pl("sb_begin_iter");
    let pl_tri = mk_pl("sb_tri_batch");
    let pl_tet = mk_pl("sb_tet_batch");
    let pl_hinge = mk_pl("sb_hinge_batch");
    let pl_apply = mk_pl("sb_apply_safeguarded_step");
    let pl_finish = mk_pl("sb_finish_substep");

    if let Some(err) = gpu::pollster::block_on(scope.pop()) {
        return Err(SoftBodyError::Io(format!("nedo_soft_body.wgsl validation failed: {err}")));
    }

    Ok(GpuSbPipeline {
        ctx,
        kernel,
        state_buf,
        _geom_buf: geom_buf,
        _batch_buf: batch_buf,
        _bgl: bgl,
        _pl_layout: pl_layout,
        _base_ubuf: base_ubuf,
        base_bg,
        pl_predict,
        pl_begin_iter,
        pl_tri,
        pl_tet,
        pl_hinge,
        pl_apply,
        pl_finish,
        tri_batches,
        tet_batches,
        hinge_batches,
    })
}

/// Colors elements (where two elements conflict if they share any vertex) so each color batch
/// can accumulate forces/gradients into shared vertex arrays in parallel without data races.
fn color_elements<'a, I>(
    n_verts: usize,
    elems: I,
    out_indices: &mut Vec<u32>,
) -> Result<Vec<(u32, u32)>, SoftBodyError>
where
    I: Iterator<Item = &'a [u32]>,
{
    let list: Vec<&'a [u32]> = elems.collect();
    let m = list.len();
    if m == 0 {
        return Ok(Vec::new());
    }
    let mut vert_to_elems: Vec<Vec<u32>> = vec![Vec::new(); n_verts];
    for (ei, &vs) in list.iter().enumerate() {
        for &v in vs {
            let vi = v as usize;
            if vi >= n_verts {
                return Err(SoftBodyError::InvalidConfig("element vertex index out of bounds"));
            }
            vert_to_elems[vi].push(ei as u32);
        }
    }
    let cliques: Vec<&[u32]> = vert_to_elems
        .iter()
        .filter(|v| v.len() > 1)
        .map(|v| v.as_slice())
        .collect();
    let coloring = greedy_graph_coloring(m, cliques.iter().copied())
        .map_err(|_| SoftBodyError::InvalidConfig("element graph coloring failed"))?;

    let mut ranges = Vec::with_capacity(coloring.num_colors);
    for c in 0..coloring.num_colors {
        let s = coloring.color_offsets[c] as usize;
        let e = coloring.color_offsets[c + 1] as usize;
        if s < e {
            let off = out_indices.len() as u32;
            let slice = &coloring.color_verts[s..e];
            out_indices.extend_from_slice(slice);
            ranges.push((off, slice.len() as u32));
        }
    }
    Ok(ranges)
}

#[inline]
fn tet_det6_f32(pos: &[[f32; 3]], t: [u32; 4]) -> f32 {
    let e1 = sub3(pos[t[1] as usize], pos[t[0] as usize]);
    let e2 = sub3(pos[t[2] as usize], pos[t[0] as usize]);
    let e3 = sub3(pos[t[3] as usize], pos[t[0] as usize]);
    dot3(e1, cross3(e2, e3))
}

#[inline]
fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn neg3(a: [f32; 3]) -> [f32; 3] {
    [-a[0], -a[1], -a[2]]
}

#[inline]
fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn norm3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
