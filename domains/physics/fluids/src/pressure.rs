use std::collections::VecDeque;

use crate::config::FluidsConfig;
use crate::harness::{FluidsError, validate_finite_slice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellKind {
    Solid,
    Fluid,
    Air,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MacGrid {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub spacing: f64,
    pub open_top: bool,
    pub cells: Vec<CellKind>,
    pub u: Vec<f64>,
    pub v: Vec<f64>,
    pub w: Vec<f64>,
    pub p: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PressureSolveStats {
    pub iterations: usize,
    pub abs_residual: f64,
    pub rel_residual: f64,
    pub dt_div_rms: f64,
    pub fluid_cells: usize,
}

impl MacGrid {
    pub fn new(
        dims: [usize; 3],
        spacing: f64,
        open_top: bool,
        config: &FluidsConfig,
    ) -> Result<Self, FluidsError> {
        let [nx, ny, nz] = dims;
        let n_cells = config.validate_grid_dims(nx, ny, nz)?;
        config.validate_spacing(spacing)?;

        let u_len = (nx + 1)
            .checked_mul(ny)
            .and_then(|x| x.checked_mul(nz))
            .ok_or_else(|| FluidsError::resource_limit("u face count overflow"))?;
        let v_len = nx
            .checked_mul(ny + 1)
            .and_then(|x| x.checked_mul(nz))
            .ok_or_else(|| FluidsError::resource_limit("v face count overflow"))?;
        let w_len = nx
            .checked_mul(ny)
            .and_then(|x| x.checked_mul(nz + 1))
            .ok_or_else(|| FluidsError::resource_limit("w face count overflow"))?;

        Ok(Self {
            nx,
            ny,
            nz,
            spacing,
            open_top,
            cells: vec![CellKind::Fluid; n_cells],
            u: vec![0.0; u_len],
            v: vec![0.0; v_len],
            w: vec![0.0; w_len],
            p: vec![0.0; n_cells],
        })
    }

    #[inline]
    pub fn cell_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + self.nx * (j + self.ny * k)
    }

    #[inline]
    pub fn u_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + (self.nx + 1) * (j + self.ny * k)
    }

    #[inline]
    pub fn v_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + self.nx * (j + (self.ny + 1) * k)
    }

    #[inline]
    pub fn w_idx(&self, i: usize, j: usize, k: usize) -> usize {
        i + self.nx * (j + self.ny * k)
    }

    pub fn validate_layout_and_finiteness(&self) -> Result<(), FluidsError> {
        let expected_cells = self
            .nx
            .checked_mul(self.ny)
            .and_then(|x| x.checked_mul(self.nz))
            .ok_or_else(|| FluidsError::resource_limit("cell count overflow"))?;
        if self.cells.len() != expected_cells || self.p.len() != expected_cells {
            return Err(FluidsError::incomplete_artifact(
                "MacGrid cell/pressure buffer size mismatch",
            ));
        }
        if self.u.len() != (self.nx + 1) * self.ny * self.nz
            || self.v.len() != self.nx * (self.ny + 1) * self.nz
            || self.w.len() != self.nx * self.ny * (self.nz + 1)
        {
            return Err(FluidsError::incomplete_artifact(
                "MacGrid face velocity buffer size mismatch",
            ));
        }
        if !self.spacing.is_finite() || self.spacing <= 0.0 {
            return Err(FluidsError::out_of_band(
                "spacing",
                format!("invalid MacGrid spacing {}", self.spacing),
            ));
        }
        validate_finite_slice("mac.u", &self.u)?;
        validate_finite_slice("mac.v", &self.v)?;
        validate_finite_slice("mac.w", &self.w)?;
        validate_finite_slice("mac.p", &self.p)?;
        Ok(())
    }

    pub fn dt_divergence_rms(&self, dt: f64) -> Result<f64, FluidsError> {
        if !dt.is_finite() || dt <= 0.0 {
            return Err(FluidsError::out_of_band(
                "dt",
                format!("dt={dt} must be finite and > 0"),
            ));
        }
        self.validate_layout_and_finiteness()?;
        compute_dt_div_rms(
            self.nx,
            self.ny,
            self.nz,
            self.spacing,
            dt,
            &self.cells,
            &self.u,
            &self.v,
            &self.w,
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct PressureWorkspace {
    cand_u: Vec<f64>,
    cand_v: Vec<f64>,
    cand_w: Vec<f64>,
    cand_p: Vec<f64>,
    diag: Vec<f64>,
    rhs: Vec<f64>,
    visited: Vec<bool>,
    pinned: Vec<bool>,
    /// 1-based active DOF index (`0` = inactive/boundary/pinned sentinel).
    active_id: Vec<u32>,
    phi: Vec<f64>,
    fluid_list: Vec<usize>,
    prev_fluid_list: Vec<usize>,
    active_cells: Vec<usize>,
    queue: VecDeque<usize>,
    comp: Vec<usize>,
    a_diag: Vec<f64>,
    a_inv_diag: Vec<f64>,
    /// Lower neighbors `[-x, -y, -z]` (1-based indices into sentinel-padded vectors; `0` = absent).
    a_nbs_lo: Vec<[u32; 3]>,
    /// Upper neighbors `[+x, +y, +z]` (1-based indices into sentinel-padded vectors; `0` = absent).
    a_nbs_hi: Vec<[u32; 3]>,
    r: Vec<f64>,
    /// Sentinel-padded (`len = m + 1`, index `0` always `0.0`).
    z: Vec<f64>,
    /// Sentinel-padded (`len = m + 1`, index `0` always `0.0`).
    d: Vec<f64>,
    q: Vec<f64>,
    /// Sentinel-padded (`len = m + 1`, index `0` always `0.0`).
    phi_act: Vec<f64>,
}

pub struct PressureSolver;

impl PressureSolver {
    pub fn project(
        grid: &mut MacGrid,
        dt: f64,
        rho: f64,
        config: &FluidsConfig,
    ) -> Result<PressureSolveStats, FluidsError> {
        let mut ws = PressureWorkspace::default();
        Self::project_with_workspace(grid, dt, rho, config, &mut ws)
    }

    pub fn project_with_workspace(
        grid: &mut MacGrid,
        dt: f64,
        rho: f64,
        config: &FluidsConfig,
        ws: &mut PressureWorkspace,
    ) -> Result<PressureSolveStats, FluidsError> {
        config.validate_dt(dt)?;
        config.validate_density(rho)?;
        config.validate_grid_dims(grid.nx, grid.ny, grid.nz)?;
        config.validate_spacing(grid.spacing)?;
        grid.validate_layout_and_finiteness()?;

        let nx = grid.nx;
        let ny = grid.ny;
        let nz = grid.nz;
        let h = grid.spacing;
        let inv_h = 1.0 / h;
        let stride_k = nx * ny;
        let n_cells = nx * ny * nz;

        ws.cand_u.resize(grid.u.len(), 0.0);
        ws.cand_u.copy_from_slice(&grid.u);
        ws.cand_v.resize(grid.v.len(), 0.0);
        ws.cand_v.copy_from_slice(&grid.v);
        ws.cand_w.resize(grid.w.len(), 0.0);
        ws.cand_w.copy_from_slice(&grid.w);
        ws.cand_p.resize(n_cells, 0.0);
        ws.cand_p.fill(0.0);

        if ws.diag.len() != n_cells {
            ws.diag.resize(n_cells, 0.0);
            ws.rhs.resize(n_cells, 0.0);
            ws.visited.resize(n_cells, false);
            ws.pinned.resize(n_cells, false);
            ws.active_id.resize(n_cells, 0);
            ws.phi.resize(n_cells, 0.0);
            ws.visited.fill(false);
            ws.pinned.fill(false);
            ws.active_id.fill(0);
            ws.phi.fill(0.0);
        } else {
            for &c in &ws.prev_fluid_list {
                ws.visited[c] = false;
                ws.pinned[c] = false;
                ws.active_id[c] = 0;
                ws.phi[c] = 0.0;
            }
        }
        ws.prev_fluid_list.clear();

        ws.fluid_list.clear();
        let mut has_solids = false;
        let cells = &grid.cells;
        for (c, &kind) in cells.iter().enumerate() {
            if kind == CellKind::Fluid {
                ws.fluid_list.push(c);
                ws.prev_fluid_list.push(c);
            } else if kind == CellKind::Solid {
                has_solids = true;
            }
        }
        let fluid_cells = ws.fluid_list.len();
        if fluid_cells == 0 {
            return Err(FluidsError::out_of_band(
                "fluid_cells",
                "pressure projection requires at least 1 fluid cell",
            ));
        }

        enforce_solid_wall_velocities(
            nx,
            ny,
            nz,
            grid.open_top,
            has_solids,
            cells,
            &mut ws.cand_u,
            &mut ws.cand_v,
            &mut ws.cand_w,
        );

        let u_slice = &ws.cand_u;
        let v_slice = &ws.cand_v;
        let w_slice = &ws.cand_w;

        for &c in &ws.fluid_list {
            let i = c % nx;
            let j = (c / nx) % ny;
            let k = c / stride_k;
            ws.visited[c] = false;
            ws.pinned[c] = false;
            ws.active_id[c] = 0;
            ws.phi[c] = 0.0;

            let mut d = 0.0;
            if i > 0 && cells[c - 1] != CellKind::Solid {
                d += 1.0;
            }
            if i + 1 < nx && cells[c + 1] != CellKind::Solid {
                d += 1.0;
            }
            if j > 0 && cells[c - nx] != CellKind::Solid {
                d += 1.0;
            }
            if j + 1 < ny {
                if cells[c + nx] != CellKind::Solid {
                    d += 1.0;
                }
            } else if grid.open_top {
                d += 1.0;
            }
            if k > 0 && cells[c - stride_k] != CellKind::Solid {
                d += 1.0;
            }
            if k + 1 < nz && cells[c + stride_k] != CellKind::Solid {
                d += 1.0;
            }
            ws.diag[c] = d;

            let u_idx = i + (nx + 1) * (j + ny * k);
            let v_idx = i + nx * (j + (ny + 1) * k);
            let w_idx = c;
            let div_times_h = (u_slice[u_idx + 1] - u_slice[u_idx])
                + (v_slice[v_idx + nx] - v_slice[v_idx])
                + (w_slice[w_idx + stride_k] - w_slice[w_idx]);
            ws.rhs[c] = -h * div_times_h;
        }

        // Connected-component gauge fixing for pure-Neumann fluid regions
        ws.queue.clear();
        for idx_f in 0..fluid_cells {
            let start = ws.fluid_list[idx_f];
            if ws.visited[start] {
                continue;
            }
            ws.comp.clear();
            ws.visited[start] = true;
            ws.queue.push_back(start);
            let mut has_dirichlet = false;

            while let Some(c) = ws.queue.pop_front() {
                ws.comp.push(c);
                let i = c % nx;
                let j = (c / nx) % ny;
                let k = c / stride_k;

                if j + 1 == ny && grid.open_top {
                    has_dirichlet = true;
                }

                if i > 0 {
                    let nb = c - 1;
                    match cells[nb] {
                        CellKind::Air => has_dirichlet = true,
                        CellKind::Fluid if !ws.visited[nb] => {
                            ws.visited[nb] = true;
                            ws.queue.push_back(nb);
                        }
                        _ => {}
                    }
                }
                if i + 1 < nx {
                    let nb = c + 1;
                    match cells[nb] {
                        CellKind::Air => has_dirichlet = true,
                        CellKind::Fluid if !ws.visited[nb] => {
                            ws.visited[nb] = true;
                            ws.queue.push_back(nb);
                        }
                        _ => {}
                    }
                }
                if j > 0 {
                    let nb = c - nx;
                    match cells[nb] {
                        CellKind::Air => has_dirichlet = true,
                        CellKind::Fluid if !ws.visited[nb] => {
                            ws.visited[nb] = true;
                            ws.queue.push_back(nb);
                        }
                        _ => {}
                    }
                }
                if j + 1 < ny {
                    let nb = c + nx;
                    match cells[nb] {
                        CellKind::Air => has_dirichlet = true,
                        CellKind::Fluid if !ws.visited[nb] => {
                            ws.visited[nb] = true;
                            ws.queue.push_back(nb);
                        }
                        _ => {}
                    }
                }
                if k > 0 {
                    let nb = c - stride_k;
                    match cells[nb] {
                        CellKind::Air => has_dirichlet = true,
                        CellKind::Fluid if !ws.visited[nb] => {
                            ws.visited[nb] = true;
                            ws.queue.push_back(nb);
                        }
                        _ => {}
                    }
                }
                if k + 1 < nz {
                    let nb = c + stride_k;
                    match cells[nb] {
                        CellKind::Air => has_dirichlet = true,
                        CellKind::Fluid if !ws.visited[nb] => {
                            ws.visited[nb] = true;
                            ws.queue.push_back(nb);
                        }
                        _ => {}
                    }
                }
            }

            if !has_dirichlet {
                let mut sum_rhs = 0.0;
                for &c in &ws.comp {
                    sum_rhs += ws.rhs[c];
                }
                let mean = sum_rhs / (ws.comp.len() as f64);
                for &c in &ws.comp {
                    ws.rhs[c] -= mean;
                }
                let anchor = ws.comp[0];
                ws.pinned[anchor] = true;
                ws.rhs[anchor] = 0.0;
            }
        }

        let mut rhs_sq = 0.0;
        ws.active_cells.clear();
        for &c in &ws.fluid_list {
            if !ws.pinned[c] && ws.diag[c] > 0.0 {
                let idx1 = (ws.active_cells.len() + 1) as u32;
                ws.active_id[c] = idx1;
                ws.active_cells.push(c);
                let rc = ws.rhs[c];
                rhs_sq += rc * rc;
            }
        }
        let rhs_norm = rhs_sq.sqrt();
        if !rhs_norm.is_finite() {
            return Err(FluidsError::non_finite("pressure RHS norm is non-finite"));
        }

        let iterations: usize;
        let abs_residual: f64;
        let rel_residual: f64;

        if rhs_norm == 0.0 || ws.active_cells.is_empty() {
            iterations = 0;
            abs_residual = 0.0;
            rel_residual = 0.0;
        } else {
            let m = ws.active_cells.len();
            ws.a_diag.clear();
            ws.a_inv_diag.clear();
            ws.a_nbs_lo.clear();
            ws.a_nbs_hi.clear();
            ws.r.clear();
            ws.z.resize(m + 1, 0.0);
            ws.d.resize(m + 1, 0.0);
            ws.q.resize(m, 0.0);
            ws.phi_act.resize(m + 1, 0.0);
            ws.z[0] = 0.0;
            ws.d[0] = 0.0;
            ws.phi_act[0] = 0.0;
            let inv_scale = dt / rho;
            let mut has_warm = false;
            for (idx, &c) in ws.active_cells.iter().enumerate() {
                let i = c % nx;
                let j = (c / nx) % ny;
                let k = c / stride_k;
                let lo = [
                    if i > 0 { ws.active_id[c - 1] } else { 0 },
                    if j > 0 { ws.active_id[c - nx] } else { 0 },
                    if k > 0 { ws.active_id[c - stride_k] } else { 0 },
                ];
                let hi = [
                    if i + 1 < nx { ws.active_id[c + 1] } else { 0 },
                    if j + 1 < ny { ws.active_id[c + nx] } else { 0 },
                    if k + 1 < nz { ws.active_id[c + stride_k] } else { 0 },
                ];
                let dc = ws.diag[c];
                ws.a_diag.push(dc);
                ws.a_inv_diag.push(1.0 / dc);
                ws.a_nbs_lo.push(lo);
                ws.a_nbs_hi.push(hi);
                ws.r.push(ws.rhs[c]);
                let p_warm = grid.p[c] * inv_scale;
                if p_warm != 0.0 {
                    has_warm = true;
                }
                ws.phi_act[idx + 1] = p_warm;
            }
            let mut pre_solved = false;
            let mut init_abs = rhs_norm;
            let mut init_rel = 1.0;
            if has_warm {
                let mut r0_sq = 0.0;
                let phi_s = &ws.phi_act;
                for idx in 0..m {
                    let lo = ws.a_nbs_lo[idx];
                    let hi = ws.a_nbs_hi[idx];
                    let ax = ws.a_diag[idx] * phi_s[idx + 1]
                        - phi_s[lo[0] as usize]
                        - phi_s[hi[0] as usize]
                        - phi_s[lo[1] as usize]
                        - phi_s[hi[1] as usize]
                        - phi_s[lo[2] as usize]
                        - phi_s[hi[2] as usize];
                    let ri = ws.rhs[ws.active_cells[idx]] - ax;
                    ws.r[idx] = ri;
                    r0_sq += ri * ri;
                }
                let r0_norm = r0_sq.sqrt();
                if r0_norm.is_finite() {
                    init_abs = r0_norm;
                    init_rel = r0_norm / rhs_norm;
                    if init_rel <= config.residual_tol {
                        pre_solved = true;
                    }
                } else {
                    ws.phi_act.fill(0.0);
                    for (idx, &c) in ws.active_cells.iter().enumerate() {
                        ws.r[idx] = ws.rhs[c];
                    }
                }
            }

            if pre_solved {
                for (idx, &c) in ws.active_cells.iter().enumerate() {
                    ws.phi[c] = ws.phi_act[idx + 1];
                }
                iterations = 0;
                abs_residual = init_abs;
                rel_residual = init_rel;
            } else {
                let mut rz = apply_ssor_precond(
                    nz == 1,
                    m,
                    &ws.a_inv_diag,
                    &ws.a_nbs_lo,
                    &ws.a_nbs_hi,
                    &ws.r,
                    &mut ws.z,
                );
                ws.d[..=m].copy_from_slice(&ws.z[..=m]);

                let mut solved = false;
                let mut iters_done = 0usize;
                let mut final_abs = init_abs;
                let mut final_rel = init_rel;

                for iter in 1..=config.max_iterations {
                    iters_done = iter;
                    let mut dq = 0.0;
                    let d_slice = &ws.d[..=m];
                    let a_diag = &ws.a_diag[..m];
                    let nbs_lo = &ws.a_nbs_lo[..m];
                    let nbs_hi = &ws.a_nbs_hi[..m];
                    let q_slice = &mut ws.q[..m];
                    if nz == 1 {
                        for idx in 0..m {
                            let di = d_slice[idx + 1];
                            let lo = nbs_lo[idx];
                            let hi = nbs_hi[idx];
                            let sum = a_diag[idx] * di
                                - d_slice[lo[0] as usize]
                                - d_slice[hi[0] as usize]
                                - d_slice[lo[1] as usize]
                                - d_slice[hi[1] as usize];
                            q_slice[idx] = sum;
                            dq += di * sum;
                        }
                    } else {
                        for idx in 0..m {
                            let di = d_slice[idx + 1];
                            let lo = nbs_lo[idx];
                            let hi = nbs_hi[idx];
                            let sum = a_diag[idx] * di
                                - d_slice[lo[0] as usize]
                                - d_slice[hi[0] as usize]
                                - d_slice[lo[1] as usize]
                                - d_slice[hi[1] as usize]
                                - d_slice[lo[2] as usize]
                                - d_slice[hi[2] as usize];
                            q_slice[idx] = sum;
                            dq += di * sum;
                        }
                    }
                    if !dq.is_finite() {
                        return Err(FluidsError::non_finite("PCG d^T A d became non-finite"));
                    }
                    if dq <= 0.0 {
                        break;
                    }
                    let alpha = rz / dq;
                    if !alpha.is_finite() {
                        return Err(FluidsError::non_finite("PCG alpha became non-finite"));
                    }

                    let mut r_sq = 0.0;
                    for idx in 0..m {
                        ws.phi_act[idx + 1] += alpha * ws.d[idx + 1];
                        let ri = ws.r[idx] - alpha * ws.q[idx];
                        ws.r[idx] = ri;
                        r_sq += ri * ri;
                    }
                    let r_norm = r_sq.sqrt();
                    if !r_norm.is_finite() {
                        return Err(FluidsError::non_finite("PCG residual norm became non-finite"));
                    }
                    final_abs = r_norm;
                    final_rel = r_norm / rhs_norm;
                    if final_rel <= config.residual_tol {
                        solved = true;
                        break;
                    }

                    let rz_new = apply_ssor_precond(
                        nz == 1,
                        m,
                        &ws.a_inv_diag,
                        &ws.a_nbs_lo,
                        &ws.a_nbs_hi,
                        &ws.r,
                        &mut ws.z,
                    );
                    if !rz_new.is_finite() || rz == 0.0 {
                        break;
                    }
                    let beta = rz_new / rz;
                    if !beta.is_finite() {
                        return Err(FluidsError::non_finite("PCG beta became non-finite"));
                    }
                    for idx in 1..=m {
                        ws.d[idx] = ws.z[idx] + beta * ws.d[idx];
                    }
                    rz = rz_new;
                }

                if !solved {
                    return Err(FluidsError::non_convergence(format!(
                        "PCG failed to reach residual_tol={:.2e} within {} iterations (rel_residual={:.6e})",
                        config.residual_tol, iters_done, final_rel
                    )));
                }
                for (idx, &c) in ws.active_cells.iter().enumerate() {
                    ws.phi[c] = ws.phi_act[idx + 1];
                }
                iterations = iters_done;
                abs_residual = final_abs;
                rel_residual = final_rel;
            }
        }

        // Apply pressure gradient strictly to faces touching fluid cells
        for &c in &ws.fluid_list {
            let i = c % nx;
            let j = (c / nx) % ny;
            let k = c / stride_k;
            let pc = ws.phi[c];

            if i > 0 {
                let kl = cells[c - 1];
                if kl != CellKind::Solid {
                    let p_l = if kl == CellKind::Fluid { ws.phi[c - 1] } else { 0.0 };
                    let idx = i + (nx + 1) * (j + ny * k);
                    ws.cand_u[idx] -= (pc - p_l) * inv_h;
                }
            }
            if i + 1 < nx && cells[c + 1] == CellKind::Air {
                let idx = (i + 1) + (nx + 1) * (j + ny * k);
                ws.cand_u[idx] -= (0.0 - pc) * inv_h;
            }

            if j > 0 {
                let kb = cells[c - nx];
                if kb != CellKind::Solid {
                    let p_b = if kb == CellKind::Fluid { ws.phi[c - nx] } else { 0.0 };
                    let idx = i + nx * (j + (ny + 1) * k);
                    ws.cand_v[idx] -= (pc - p_b) * inv_h;
                }
            }
            if j + 1 < ny {
                if cells[c + nx] == CellKind::Air {
                    let idx = i + nx * ((j + 1) + (ny + 1) * k);
                    ws.cand_v[idx] -= (0.0 - pc) * inv_h;
                }
            } else if grid.open_top {
                let idx = i + nx * (ny + (ny + 1) * k);
                ws.cand_v[idx] -= (0.0 - pc) * inv_h;
            }

            if k > 0 {
                let kf = cells[c - stride_k];
                if kf != CellKind::Solid {
                    let p_f = if kf == CellKind::Fluid {
                        ws.phi[c - stride_k]
                    } else {
                        0.0
                    };
                    let idx = c;
                    ws.cand_w[idx] -= (pc - p_f) * inv_h;
                }
            }
            if k + 1 < nz && cells[c + stride_k] == CellKind::Air {
                let idx = c + stride_k;
                ws.cand_w[idx] -= (0.0 - pc) * inv_h;
            }
        }

        let scale = rho / dt;
        for &c in &ws.fluid_list {
            ws.cand_p[c] = ws.phi[c] * scale;
        }

        validate_finite_slice("cand_u", &ws.cand_u)?;
        validate_finite_slice("cand_v", &ws.cand_v)?;
        validate_finite_slice("cand_w", &ws.cand_w)?;
        validate_finite_slice("cand_p", &ws.cand_p)?;

        let dt_div_rms = compute_dt_div_rms_active(
            nx,
            ny,
            inv_h,
            dt,
            &ws.fluid_list,
            &ws.cand_u,
            &ws.cand_v,
            &ws.cand_w,
        )?;
        if dt_div_rms > config.divergence_tol {
            return Err(FluidsError::non_convergence(format!(
                "post-projection dt*rms(div u)={dt_div_rms:.6e} exceeds divergence_tol={:.2e}",
                config.divergence_tol
            )));
        }

        // Atomic commit after full validation (reusing existing grid buffer allocations)
        grid.u.copy_from_slice(&ws.cand_u);
        grid.v.copy_from_slice(&ws.cand_v);
        grid.w.copy_from_slice(&ws.cand_w);
        grid.p.copy_from_slice(&ws.cand_p);

        Ok(PressureSolveStats {
            iterations,
            abs_residual,
            rel_residual,
            dt_div_rms,
            fluid_cells,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn enforce_solid_wall_velocities(
    nx: usize,
    ny: usize,
    nz: usize,
    open_top: bool,
    has_solids: bool,
    cells: &[CellKind],
    u: &mut [f64],
    v: &mut [f64],
    w: &mut [f64],
) {
    for k in 0..nz {
        for j in 0..ny {
            u[(nx + 1) * (j + ny * k)] = 0.0;
            u[nx + (nx + 1) * (j + ny * k)] = 0.0;
            if has_solids {
                for i in 1..nx {
                    let c_l = (i - 1) + nx * (j + ny * k);
                    let c_r = i + nx * (j + ny * k);
                    if cells[c_l] == CellKind::Solid || cells[c_r] == CellKind::Solid {
                        u[i + (nx + 1) * (j + ny * k)] = 0.0;
                    }
                }
            }
        }
    }
    for k in 0..nz {
        for i in 0..nx {
            v[i + nx * ((ny + 1) * k)] = 0.0;
            let top_cell = i + nx * ((ny - 1) + ny * k);
            if !open_top || cells[top_cell] == CellKind::Solid {
                v[i + nx * (ny + (ny + 1) * k)] = 0.0;
            }
            if has_solids {
                for j in 1..ny {
                    let c_b = i + nx * ((j - 1) + ny * k);
                    let c_t = i + nx * (j + ny * k);
                    if cells[c_b] == CellKind::Solid || cells[c_t] == CellKind::Solid {
                        v[i + nx * (j + (ny + 1) * k)] = 0.0;
                    }
                }
            }
        }
    }
    for j in 0..ny {
        for i in 0..nx {
            w[i + nx * j] = 0.0;
            w[i + nx * (j + ny * nz)] = 0.0;
            if has_solids {
                for k in 1..nz {
                    let c_f = i + nx * (j + ny * (k - 1));
                    let c_b = i + nx * (j + ny * k);
                    if cells[c_f] == CellKind::Solid || cells[c_b] == CellKind::Solid {
                        w[i + nx * (j + ny * k)] = 0.0;
                    }
                }
            }
        }
    }
}

#[inline]
fn apply_ssor_precond(
    is_2d: bool,
    m: usize,
    inv_diag: &[f64],
    nbs_lo: &[[u32; 3]],
    nbs_hi: &[[u32; 3]],
    r: &[f64],
    z: &mut [f64],
) -> f64 {
    debug_assert_eq!(z[0], 0.0);
    let mut rz = 0.0;
    if is_2d {
        for idx in 0..m {
            let lo = nbs_lo[idx];
            z[idx + 1] = (r[idx] + z[lo[0] as usize] + z[lo[1] as usize]) * inv_diag[idx];
        }
        for idx in (0..m).rev() {
            let hi = nbs_hi[idx];
            let zi = z[idx + 1] + (z[hi[0] as usize] + z[hi[1] as usize]) * inv_diag[idx];
            z[idx + 1] = zi;
            rz += r[idx] * zi;
        }
    } else {
        for idx in 0..m {
            let lo = nbs_lo[idx];
            z[idx + 1] = (r[idx]
                + z[lo[0] as usize]
                + z[lo[1] as usize]
                + z[lo[2] as usize])
                * inv_diag[idx];
        }
        for idx in (0..m).rev() {
            let hi = nbs_hi[idx];
            let zi = z[idx + 1]
                + (z[hi[0] as usize] + z[hi[1] as usize] + z[hi[2] as usize]) * inv_diag[idx];
            z[idx + 1] = zi;
            rz += r[idx] * zi;
        }
    }
    rz
}

#[allow(clippy::too_many_arguments)]
fn compute_dt_div_rms_active(
    nx: usize,
    ny: usize,
    inv_h: f64,
    dt: f64,
    fluid_list: &[usize],
    u: &[f64],
    v: &[f64],
    w: &[f64],
) -> Result<f64, FluidsError> {
    if fluid_list.is_empty() {
        return Err(FluidsError::out_of_band(
            "fluid_cells",
            "cannot compute divergence RMS with zero fluid cells",
        ));
    }
    let stride_k = nx * ny;
    let mut sum_sq = 0.0;
    for &c in fluid_list {
        let i = c % nx;
        let j = (c / nx) % ny;
        let k = c / stride_k;
        let u_idx = i + (nx + 1) * (j + ny * k);
        let v_idx = i + nx * (j + (ny + 1) * k);
        let w_idx = c;
        let div = ((u[u_idx + 1] - u[u_idx])
            + (v[v_idx + nx] - v[v_idx])
            + (w[w_idx + stride_k] - w[w_idx]))
            * inv_h;
        sum_sq += div * div;
    }
    let rms = (sum_sq / (fluid_list.len() as f64)).sqrt();
    let val = dt * rms;
    if !val.is_finite() {
        return Err(FluidsError::non_finite("dt * rms(div u) is non-finite"));
    }
    Ok(val)
}

#[allow(clippy::too_many_arguments)]
fn compute_dt_div_rms(
    nx: usize,
    ny: usize,
    _nz: usize,
    h: f64,
    dt: f64,
    cells: &[CellKind],
    u: &[f64],
    v: &[f64],
    w: &[f64],
) -> Result<f64, FluidsError> {
    let inv_h = 1.0 / h;
    let stride_k = nx * ny;
    let mut sum_sq = 0.0;
    let mut count = 0usize;
    for (c, &kind) in cells.iter().enumerate() {
        if kind != CellKind::Fluid {
            continue;
        }
        let i = c % nx;
        let j = (c / nx) % ny;
        let k = c / stride_k;
        let u_idx = i + (nx + 1) * (j + ny * k);
        let v_idx = i + nx * (j + (ny + 1) * k);
        let div = ((u[u_idx + 1] - u[u_idx])
            + (v[v_idx + nx] - v[v_idx])
            + (w[c + stride_k] - w[c]))
            * inv_h;
        sum_sq += div * div;
        count += 1;
    }
    if count == 0 {
        return Err(FluidsError::out_of_band(
            "fluid_cells",
            "cannot compute divergence RMS with zero fluid cells",
        ));
    }
    let rms = (sum_sq / (count as f64)).sqrt();
    let val = dt * rms;
    if !val.is_finite() {
        return Err(FluidsError::non_finite("dt * rms(div u) is non-finite"));
    }
    Ok(val)
}
