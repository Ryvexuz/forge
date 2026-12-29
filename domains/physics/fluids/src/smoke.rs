use crate::config::{FluidsConfig, validate_physical_f64};
use crate::harness::{
    FluidsError, GridChannel, GridFrame, validate_bounded_slice, validate_finite_slice,
};
use crate::pressure::{CellKind, MacGrid, PressureSolveStats, PressureSolver, PressureWorkspace};

#[derive(Debug, Clone, Default)]
struct SmokeWorkspace {
    cand_grid: Option<MacGrid>,
    cand_rho: Vec<f64>,
    cand_temp: Vec<f64>,
    rho_hat: Vec<f64>,
    temp_hat: Vec<f64>,
    back_pos: Vec<[f64; 3]>,
    fwd_pos: Vec<[f64; 3]>,
}

#[derive(Debug, Clone)]
pub struct SmokeSim {
    pub grid: MacGrid,
    pub density: Vec<f64>,
    pub temperature: Vec<f64>,
    pub ambient_temperature: f64,
    pub buoyancy_alpha: f64,
    pub buoyancy_beta: f64,
    pub buoyancy_enabled: bool,
    pub time: f64,
    pub last_projection: Option<PressureSolveStats>,
    pressure_ws: PressureWorkspace,
    ws: SmokeWorkspace,
}

impl SmokeSim {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dims: [usize; 3],
        spacing: f64,
        open_top: bool,
        ambient_temperature: f64,
        buoyancy_alpha: f64,
        buoyancy_beta: f64,
        buoyancy_enabled: bool,
        config: &FluidsConfig,
    ) -> Result<Self, FluidsError> {
        let grid = MacGrid::new(dims, spacing, open_top, config)?;
        validate_physical_f64(
            "ambient_temperature",
            ambient_temperature,
            1.0,
            config.temperature_max,
        )?;
        validate_physical_f64("buoyancy_alpha", buoyancy_alpha, 0.0, 100.0)?;
        validate_physical_f64("buoyancy_beta", buoyancy_beta, 0.0, 100.0)?;

        let n = dims[0] * dims[1] * dims[2];
        Ok(Self {
            grid,
            density: vec![0.0; n],
            temperature: vec![ambient_temperature; n],
            ambient_temperature,
            buoyancy_alpha,
            buoyancy_beta,
            buoyancy_enabled,
            time: 0.0,
            last_projection: None,
            pressure_ws: PressureWorkspace::default(),
            ws: SmokeWorkspace::default(),
        })
    }

    pub fn inject_sphere_source(
        &mut self,
        center: [f64; 3],
        radius: f64,
        d_density: f64,
        target_temp: f64,
        config: &FluidsConfig,
    ) -> Result<(), FluidsError> {
        validate_finite_slice("source_center", &center)?;
        validate_physical_f64("source_radius", radius, 1e-6, 100.0)?;
        validate_physical_f64("d_density", d_density, 0.0, config.density_max)?;
        config.validate_temperature(target_temp, self.ambient_temperature)?;

        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let h = self.grid.spacing;
        let r2 = radius * radius;

        let mut cand_rho = self.density.clone();
        let mut cand_temp = self.temperature.clone();
        for k in 0..nz {
            let z = (k as f64 + 0.5) * h;
            for j in 0..ny {
                let y = (j as f64 + 0.5) * h;
                for i in 0..nx {
                    let x = (i as f64 + 0.5) * h;
                    let dx = x - center[0];
                    let dy = y - center[1];
                    let dz = z - center[2];
                    if dx * dx + dy * dy + dz * dz <= r2 {
                        let c = self.grid.cell_idx(i, j, k);
                        cand_rho[c] += d_density;
                        cand_temp[c] = cand_temp[c].max(target_temp);
                    }
                }
            }
        }
        validate_bounded_slice("smoke.density", &cand_rho, 0.0, config.density_max)?;
        validate_bounded_slice(
            "smoke.temperature",
            &cand_temp,
            self.ambient_temperature,
            config.temperature_max,
        )?;
        self.density = cand_rho;
        self.temperature = cand_temp;
        Ok(())
    }

    pub fn density_centroid_y(&self) -> f64 {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let h = self.grid.spacing;
        let mut mass = 0.0;
        let mut moment_y = 0.0;
        for k in 0..nz {
            for j in 0..ny {
                let y = (j as f64 + 0.5) * h;
                for i in 0..nx {
                    let rho = self.density[i + nx * (j + ny * k)];
                    mass += rho;
                    moment_y += rho * y;
                }
            }
        }
        if mass > 0.0 { moment_y / mass } else { 0.0 }
    }

    pub fn total_density(&self) -> f64 {
        let dv = self.grid.spacing.powi(3);
        self.density.iter().map(|&r| r * dv).sum()
    }

    pub fn top_outflow_flux(&self) -> f64 {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let area = self.grid.spacing * self.grid.spacing;
        let mut flux = 0.0;
        for k in 0..nz {
            for i in 0..nx {
                let v_top = self.grid.v[self.grid.v_idx(i, ny, k)];
                if v_top > 0.0 {
                    flux += v_top * area;
                }
            }
        }
        flux
    }

    pub fn sample_scalar_at(&self, field: &[f64], pos: [f64; 3]) -> f64 {
        sample_cell_trilinear(
            field,
            self.grid.nx,
            self.grid.ny,
            self.grid.nz,
            self.grid.spacing,
            pos,
        )
    }

    pub fn to_density_frame(&self, config: &FluidsConfig) -> Result<GridFrame, FluidsError> {
        GridFrame::new(
            [self.grid.nx, self.grid.ny, self.grid.nz],
            self.grid.spacing,
            self.time,
            GridChannel::Density,
            self.density.clone(),
            config,
        )
    }

    pub fn to_temperature_frame(&self, config: &FluidsConfig) -> Result<GridFrame, FluidsError> {
        GridFrame::new(
            [self.grid.nx, self.grid.ny, self.grid.nz],
            self.grid.spacing,
            self.time,
            GridChannel::Temperature,
            self.temperature.clone(),
            config,
        )
    }

    pub fn step_scalar_advection_only(
        &mut self,
        dt: f64,
        config: &FluidsConfig,
    ) -> Result<(), FluidsError> {
        config.validate_dt(dt)?;
        self.grid.validate_layout_and_finiteness()?;
        let cand_rho = advect_cell_scalar_maccormack(&self.grid, &self.density, dt);
        validate_bounded_slice("smoke.density", &cand_rho, 0.0, config.density_max)?;
        let next_time = self.time + dt;
        if !next_time.is_finite() {
            return Err(FluidsError::non_finite("smoke.time non-finite"));
        }
        self.density = cand_rho;
        self.time = next_time;
        Ok(())
    }

    pub fn step(&mut self, dt: f64, config: &FluidsConfig) -> Result<PressureSolveStats, FluidsError> {
        config.validate_dt(dt)?;
        self.grid.validate_layout_and_finiteness()?;
        validate_bounded_slice("smoke.density", &self.density, 0.0, config.density_max)?;
        validate_bounded_slice(
            "smoke.temperature",
            &self.temperature,
            self.ambient_temperature,
            config.temperature_max,
        )?;

        // 1. Advect scalar fields (clamped MacCormack, sharing one RK2 back/fwd trace)
        //    and MAC velocity (RK2 semi-Lagrangian) into reusable workspace buffers.
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let nz = self.grid.nz;
        let n = nx * ny * nz;
        let mut ws = std::mem::take(&mut self.ws);
        ws.cand_rho.resize(n, 0.0);
        ws.cand_temp.resize(n, 0.0);
        ws.rho_hat.resize(n, 0.0);
        ws.temp_hat.resize(n, 0.0);
        ws.back_pos.resize(n, [0.0; 3]);
        ws.fwd_pos.resize(n, [0.0; 3]);
        let mut cand_grid = match ws.cand_grid.take() {
            Some(mut g)
                if g.nx == nx
                    && g.ny == ny
                    && g.nz == nz
                    && g.u.len() == self.grid.u.len()
                    && g.v.len() == self.grid.v.len()
                    && g.w.len() == self.grid.w.len()
                    && g.p.len() == self.grid.p.len() =>
            {
                g.spacing = self.grid.spacing;
                g.open_top = self.grid.open_top;
                g.cells.copy_from_slice(&self.grid.cells);
                g.u.copy_from_slice(&self.grid.u);
                g.v.copy_from_slice(&self.grid.v);
                g.w.copy_from_slice(&self.grid.w);
                g.p.copy_from_slice(&self.grid.p);
                g
            }
            _ => self.grid.clone(),
        };

        let workers = config.max_workers.max(1);
        advect_two_scalars_maccormack(
            &self.grid,
            &self.density,
            &self.temperature,
            dt,
            workers,
            &mut ws.back_pos,
            &mut ws.fwd_pos,
            &mut ws.rho_hat,
            &mut ws.temp_hat,
            &mut ws.cand_rho,
            &mut ws.cand_temp,
        );
        advect_mac_velocity(&self.grid, &mut cand_grid, dt, workers);

        // 2. Apply thermal + density buoyancy to vertical velocity faces
        if self.buoyancy_enabled {
            for k in 0..nz {
                for j in 1..ny {
                    for i in 0..nx {
                        let cb = i + nx * ((j - 1) + ny * k);
                        let ct = i + nx * (j + ny * k);
                        if cand_grid.cells[cb] != CellKind::Solid
                            && cand_grid.cells[ct] != CellKind::Solid
                        {
                            let rho_avg = 0.5 * (ws.cand_rho[cb] + ws.cand_rho[ct]);
                            let t_avg = 0.5 * (ws.cand_temp[cb] + ws.cand_temp[ct]);
                            let fy = self.buoyancy_alpha * rho_avg
                                + self.buoyancy_beta * (t_avg - self.ambient_temperature);
                            let idx = cand_grid.v_idx(i, j, k);
                            cand_grid.v[idx] += dt * fy;
                        }
                    }
                }
            }
        }

        // 3. Enforce solid wall velocities and project via PressureSolver (rho_air = 1.0)
        let proj_res = PressureSolver::project_with_workspace(
            &mut cand_grid,
            dt,
            1.0,
            config,
            &mut self.pressure_ws,
        );
        let stats = match proj_res {
            Ok(s) => s,
            Err(e) => {
                ws.cand_grid = Some(cand_grid);
                self.ws = ws;
                return Err(e);
            }
        };

        // 4. Validate all candidate fields before atomic commit
        let validation = (|| -> Result<f64, FluidsError> {
            validate_bounded_slice("smoke.density", &ws.cand_rho, 0.0, config.density_max)?;
            validate_bounded_slice(
                "smoke.temperature",
                &ws.cand_temp,
                self.ambient_temperature,
                config.temperature_max,
            )?;
            validate_bounded_slice(
                "smoke.u",
                &cand_grid.u,
                -config.velocity_abs_max,
                config.velocity_abs_max,
            )?;
            validate_bounded_slice(
                "smoke.v",
                &cand_grid.v,
                -config.velocity_abs_max,
                config.velocity_abs_max,
            )?;
            validate_bounded_slice(
                "smoke.w",
                &cand_grid.w,
                -config.velocity_abs_max,
                config.velocity_abs_max,
            )?;
            let next_time = self.time + dt;
            if !next_time.is_finite() {
                return Err(FluidsError::non_finite("smoke.time became non-finite"));
            }
            Ok(next_time)
        })();
        let next_time = match validation {
            Ok(t) => t,
            Err(e) => {
                ws.cand_grid = Some(cand_grid);
                self.ws = ws;
                return Err(e);
            }
        };

        let old_grid = std::mem::replace(&mut self.grid, cand_grid);
        ws.cand_grid = Some(old_grid);
        std::mem::swap(&mut self.density, &mut ws.cand_rho);
        std::mem::swap(&mut self.temperature, &mut ws.cand_temp);
        self.ws = ws;
        self.time = next_time;
        self.last_projection = Some(stats);
        Ok(stats)
    }
}

#[inline]
fn cell_center_velocity(grid: &MacGrid, i: usize, j: usize, k: usize) -> [f64; 3] {
    let nx = grid.nx;
    let ny = grid.ny;
    let u0 = i + (nx + 1) * (j + ny * k);
    let v0 = i + nx * (j + (ny + 1) * k);
    let w0 = i + nx * (j + ny * k);
    [
        0.5 * (grid.u[u0] + grid.u[u0 + 1]),
        0.5 * (grid.v[v0] + grid.v[v0 + nx]),
        0.5 * (grid.w[w0] + grid.w[w0 + nx * ny]),
    ]
}

#[inline]
fn trace_rk2_with_v1(grid: &MacGrid, p: [f64; 3], v1: [f64; 3], dt: f64, inv_h: f64) -> [f64; 3] {
    let lx = (grid.nx as f64) * grid.spacing;
    let ly = (grid.ny as f64) * grid.spacing;
    let lz = (grid.nz as f64) * grid.spacing;
    let mid = [
        (p[0] + 0.5 * dt * v1[0]).clamp(0.0, lx),
        (p[1] + 0.5 * dt * v1[1]).clamp(0.0, ly),
        (p[2] + 0.5 * dt * v1[2]).clamp(0.0, lz),
    ];
    let v2 = [
        sample_u_inv(grid, inv_h, mid),
        sample_v_inv(grid, inv_h, mid),
        sample_w_inv(grid, inv_h, mid),
    ];
    [
        (p[0] + dt * v2[0]).clamp(0.0, lx),
        (p[1] + dt * v2[1]).clamp(0.0, ly),
        (p[2] + dt * v2[2]).clamp(0.0, lz),
    ]
}

#[allow(clippy::too_many_arguments)]
fn advect_two_scalars_maccormack(
    grid: &MacGrid,
    rho: &[f64],
    temp: &[f64],
    dt: f64,
    workers: usize,
    back_pos: &mut [[f64; 3]],
    fwd_pos: &mut [[f64; 3]],
    rho_hat: &mut [f64],
    temp_hat: &mut [f64],
    rho_out: &mut [f64],
    temp_out: &mut [f64],
) {
    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    let h = grid.spacing;
    let inv_h = 1.0 / h;
    let stride_k = nx * ny;
    let use_pool = workers > 1 && nz >= 4 && stride_k * nz >= 2048;

    let pass1_slice = |k_start: usize,
                       k_end: usize,
                       back_sl: &mut [[f64; 3]],
                       fwd_sl: &mut [[f64; 3]],
                       rh_sl: &mut [f64],
                       th_sl: &mut [f64]| {
        for k in k_start..k_end {
            let z = (k as f64 + 0.5) * h;
            let k_local = (k - k_start) * stride_k;
            for j in 0..ny {
                let y = (j as f64 + 0.5) * h;
                let row = k_local + j * nx;
                for i in 0..nx {
                    let x = (i as f64 + 0.5) * h;
                    let p = [x, y, z];
                    let v1 = cell_center_velocity(grid, i, j, k);
                    let back = trace_rk2_with_v1(grid, p, v1, -dt, inv_h);
                    let fwd = trace_rk2_with_v1(grid, p, v1, dt, inv_h);
                    let local_idx = row + i;
                    back_sl[local_idx] = back;
                    fwd_sl[local_idx] = fwd;
                    let (r_val, t_val) =
                        sample_two_cells_trilinear(rho, temp, nx, ny, nz, h, inv_h, back);
                    rh_sl[local_idx] = r_val;
                    th_sl[local_idx] = t_val;
                }
            }
        }
    };

    if use_pool {
        let pool = threads::Pool::shared();
        let n_chunks = workers.min(nz);
        let k_chunk = nz.div_ceil(n_chunks);
        let slice_elems = k_chunk * stride_k;
        let tasks: Vec<_> = back_pos
            .chunks_mut(slice_elems)
            .zip(fwd_pos.chunks_mut(slice_elems))
            .zip(rho_hat.chunks_mut(slice_elems))
            .zip(temp_hat.chunks_mut(slice_elems))
            .enumerate()
            .map(|(ci, (((b, f), rh), th))| {
                std::sync::Mutex::new((ci * k_chunk, ((ci + 1) * k_chunk).min(nz), b, f, rh, th))
            })
            .collect();
        let _ = pool.parallel_for(tasks.len(), |ti| {
            let mut g = tasks[ti].lock().unwrap();
            let (ks, ke, b, f, rh, th) = &mut *g;
            pass1_slice(*ks, *ke, b, f, rh, th);
        });
    } else {
        pass1_slice(0, nz, back_pos, fwd_pos, rho_hat, temp_hat);
    }

    let pass2_slice = |k_start: usize,
                       k_end: usize,
                       ro_sl: &mut [f64],
                       to_sl: &mut [f64]| {
        let base = k_start * stride_k;
        let count = (k_end - k_start) * stride_k;
        for local in 0..count {
            let idx = base + local;
            let back = back_pos[idx];
            let fwd = fwd_pos[idx];
            let (rho_rev, temp_rev) =
                sample_two_cells_trilinear(rho_hat, temp_hat, nx, ny, nz, h, inv_h, fwd);
            let mc_rho = rho_hat[idx] + 0.5 * (rho[idx] - rho_rev);
            let mc_temp = temp_hat[idx] + 0.5 * (temp[idx] - temp_rev);
            let ((r_min, r_max), (t_min, t_max)) =
                sample_two_stencil_minmax(rho, temp, nx, ny, nz, h, inv_h, back);
            ro_sl[local] = mc_rho.clamp(r_min, r_max);
            to_sl[local] = mc_temp.clamp(t_min, t_max);
        }
    };

    if use_pool {
        let pool = threads::Pool::shared();
        let n_chunks = workers.min(nz);
        let k_chunk = nz.div_ceil(n_chunks);
        let slice_elems = k_chunk * stride_k;
        let tasks: Vec<_> = rho_out
            .chunks_mut(slice_elems)
            .zip(temp_out.chunks_mut(slice_elems))
            .enumerate()
            .map(|(ci, (ro, to))| {
                std::sync::Mutex::new((ci * k_chunk, ((ci + 1) * k_chunk).min(nz), ro, to))
            })
            .collect();
        let _ = pool.parallel_for(tasks.len(), |ti| {
            let mut g = tasks[ti].lock().unwrap();
            let (ks, ke, ro, to) = &mut *g;
            pass2_slice(*ks, *ke, ro, to);
        });
    } else {
        pass2_slice(0, nz, rho_out, temp_out);
    }
}

pub fn advect_cell_scalar_maccormack(grid: &MacGrid, field: &[f64], dt: f64) -> Vec<f64> {
    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    let h = grid.spacing;
    let inv_h = 1.0 / h;
    let n = nx * ny * nz;
    let mut phi_hat = vec![0.0f64; n];
    let mut back_pos = vec![[0.0f64; 3]; n];
    let mut fwd_pos = vec![[0.0f64; 3]; n];

    // Forward Semi-Lagrangian (RK2 midpoint backtrace, caching back/fwd for Pass 2)
    for k in 0..nz {
        let z = (k as f64 + 0.5) * h;
        for j in 0..ny {
            let y = (j as f64 + 0.5) * h;
            for i in 0..nx {
                let x = (i as f64 + 0.5) * h;
                let p = [x, y, z];
                let v1 = cell_center_velocity(grid, i, j, k);
                let back = trace_rk2_with_v1(grid, p, v1, -dt, inv_h);
                let fwd = trace_rk2_with_v1(grid, p, v1, dt, inv_h);
                let idx = i + nx * (j + ny * k);
                back_pos[idx] = back;
                fwd_pos[idx] = fwd;
                phi_hat[idx] = sample_staggered_inv(
                    field,
                    nx,
                    ny,
                    nz,
                    0.5 * h,
                    0.5 * h,
                    0.5 * h,
                    inv_h,
                    back,
                );
            }
        }
    }

    // Backward Semi-Lagrangian + Min/Max Stencil Clamping
    let mut out = vec![0.0f64; n];
    for idx in 0..n {
        let back = back_pos[idx];
        let fwd = fwd_pos[idx];
        let phi_rev = sample_staggered_inv(
            &phi_hat,
            nx,
            ny,
            nz,
            0.5 * h,
            0.5 * h,
            0.5 * h,
            inv_h,
            fwd,
        );
        let mc = phi_hat[idx] + 0.5 * (field[idx] - phi_rev);
        let (s_min, s_max) = sample_stencil_minmax_inv(field, nx, ny, nz, h, inv_h, back);
        out[idx] = mc.clamp(s_min, s_max);
    }
    out
}

fn advect_mac_velocity(src: &MacGrid, dst: &mut MacGrid, dt: f64, workers: usize) {
    let nx = src.nx;
    let ny = src.ny;
    let nz = src.nz;
    let h = src.spacing;
    let inv_h = 1.0 / h;
    let use_pool = workers > 1 && nz >= 4 && nx * ny * nz >= 2048;

    let u_plane = (nx + 1) * ny;
    let v_plane = nx * (ny + 1);
    let w_plane = nx * ny;

    let advect_u_slice = |k_start: usize, k_end: usize, u_dst: &mut [f64]| {
        for k in k_start..k_end {
            let z = (k as f64 + 0.5) * h;
            let k_local = (k - k_start) * u_plane;
            for j in 0..ny {
                let y = (j as f64 + 0.5) * h;
                let row = k_local + j * (nx + 1);
                for i in 1..nx {
                    let x = (i as f64) * h;
                    let back = trace_rk2_inv(src, [x, y, z], -dt, inv_h);
                    u_dst[row + i] = sample_u_inv(src, inv_h, back);
                }
            }
        }
    };
    let advect_v_slice = |k_start: usize, k_end: usize, v_dst: &mut [f64]| {
        for k in k_start..k_end {
            let z = (k as f64 + 0.5) * h;
            let k_local = (k - k_start) * v_plane;
            for j in 1..ny {
                let y = (j as f64) * h;
                let row = k_local + j * nx;
                for i in 0..nx {
                    let x = (i as f64 + 0.5) * h;
                    let back = trace_rk2_inv(src, [x, y, z], -dt, inv_h);
                    v_dst[row + i] = sample_v_inv(src, inv_h, back);
                }
            }
            if src.open_top {
                let y = (ny as f64) * h;
                let row = k_local + ny * nx;
                for i in 0..nx {
                    let x = (i as f64 + 0.5) * h;
                    let back = trace_rk2_inv(src, [x, y, z], -dt, inv_h);
                    v_dst[row + i] = sample_v_inv(src, inv_h, back);
                }
            }
        }
    };
    let advect_w_slice = |k_start: usize, k_end: usize, w_dst: &mut [f64]| {
        for k in k_start..k_end {
            if k == 0 {
                continue;
            }
            let z = (k as f64) * h;
            let k_local = (k - k_start) * w_plane;
            for j in 0..ny {
                let y = (j as f64 + 0.5) * h;
                let row = k_local + j * nx;
                for i in 0..nx {
                    let x = (i as f64 + 0.5) * h;
                    let back = trace_rk2_inv(src, [x, y, z], -dt, inv_h);
                    w_dst[row + i] = sample_w_inv(src, inv_h, back);
                }
            }
        }
    };

    if use_pool {
        let pool = threads::Pool::shared();
        let n_chunks = workers.min(nz);
        let k_chunk = nz.div_ceil(n_chunks);
        let u_tasks: Vec<_> = dst
            .u
            .chunks_mut(k_chunk * u_plane)
            .zip(dst.v.chunks_mut(k_chunk * v_plane))
            .enumerate()
            .map(|(ci, (us, vs))| {
                std::sync::Mutex::new((ci * k_chunk, ((ci + 1) * k_chunk).min(nz), us, vs))
            })
            .collect();
        let _ = pool.parallel_for(u_tasks.len(), |ti| {
            let mut g = u_tasks[ti].lock().unwrap();
            let (ks, ke, us, vs) = &mut *g;
            advect_u_slice(*ks, *ke, us);
            advect_v_slice(*ks, *ke, vs);
        });
        let w_tasks: Vec<_> = dst.w[..nz * w_plane]
            .chunks_mut(k_chunk * w_plane)
            .enumerate()
            .map(|(ci, ws)| {
                std::sync::Mutex::new((ci * k_chunk, ((ci + 1) * k_chunk).min(nz), ws))
            })
            .collect();
        let _ = pool.parallel_for(w_tasks.len(), |ti| {
            let mut g = w_tasks[ti].lock().unwrap();
            let (ks, ke, ws) = &mut *g;
            advect_w_slice(*ks, *ke, ws);
        });
    } else {
        advect_u_slice(0, nz, &mut dst.u);
        advect_v_slice(0, nz, &mut dst.v);
        advect_w_slice(0, nz, &mut dst.w[..nz * w_plane]);
    }
}

#[inline]
fn trace_rk2_inv(grid: &MacGrid, p: [f64; 3], dt: f64, inv_h: f64) -> [f64; 3] {
    let v1 = [
        sample_u_inv(grid, inv_h, p),
        sample_v_inv(grid, inv_h, p),
        sample_w_inv(grid, inv_h, p),
    ];
    trace_rk2_with_v1(grid, p, v1, dt, inv_h)
}

#[inline]
fn sample_u_inv(grid: &MacGrid, inv_h: f64, p: [f64; 3]) -> f64 {
    let half_h = 0.5 * grid.spacing;
    sample_staggered_inv(
        &grid.u,
        grid.nx + 1,
        grid.ny,
        grid.nz,
        0.0,
        half_h,
        half_h,
        inv_h,
        p,
    )
}

#[inline]
fn sample_v_inv(grid: &MacGrid, inv_h: f64, p: [f64; 3]) -> f64 {
    let half_h = 0.5 * grid.spacing;
    sample_staggered_inv(
        &grid.v,
        grid.nx,
        grid.ny + 1,
        grid.nz,
        half_h,
        0.0,
        half_h,
        inv_h,
        p,
    )
}

#[inline]
fn sample_w_inv(grid: &MacGrid, inv_h: f64, p: [f64; 3]) -> f64 {
    let half_h = 0.5 * grid.spacing;
    sample_staggered_inv(
        &grid.w,
        grid.nx,
        grid.ny,
        grid.nz + 1,
        half_h,
        half_h,
        0.0,
        inv_h,
        p,
    )
}

#[inline]
pub fn sample_cell_trilinear(
    field: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    h: f64,
    p: [f64; 3],
) -> f64 {
    let half_h = 0.5 * h;
    sample_staggered_inv(field, nx, ny, nz, half_h, half_h, half_h, 1.0 / h, p)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_staggered_inv(
    field: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    ox: f64,
    oy: f64,
    oz: f64,
    inv_h: f64,
    p: [f64; 3],
) -> f64 {
    let gx = ((p[0] - ox) * inv_h).clamp(0.0, (nx - 1) as f64);
    let gy = ((p[1] - oy) * inv_h).clamp(0.0, (ny - 1) as f64);
    let gz = ((p[2] - oz) * inv_h).clamp(0.0, (nz - 1) as f64);

    let i0 = (gx.floor() as usize).min(nx - 1);
    let j0 = (gy.floor() as usize).min(ny - 1);
    let k0 = (gz.floor() as usize).min(nz - 1);
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let k1 = (k0 + 1).min(nz - 1);

    let tx = gx - (i0 as f64);
    let ty = gy - (j0 as f64);
    let tz = gz - (k0 as f64);
    let omx = 1.0 - tx;
    let omy = 1.0 - ty;

    let stride_k = nx * ny;
    let base00 = j0 * nx + k0 * stride_k;
    let base10 = j1 * nx + k0 * stride_k;
    let base01 = j0 * nx + k1 * stride_k;
    let base11 = j1 * nx + k1 * stride_k;

    let c00 = field[base00 + i0] * omx + field[base00 + i1] * tx;
    let c10 = field[base10 + i0] * omx + field[base10 + i1] * tx;
    let c01 = field[base01 + i0] * omx + field[base01 + i1] * tx;
    let c11 = field[base11 + i0] * omx + field[base11 + i1] * tx;

    let c0 = c00 * omy + c10 * ty;
    let c1 = c01 * omy + c11 * ty;

    c0 * (1.0 - tz) + c1 * tz
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_two_cells_trilinear(
    f1: &[f64],
    f2: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    h: f64,
    inv_h: f64,
    p: [f64; 3],
) -> (f64, f64) {
    let half_h = 0.5 * h;
    let gx = ((p[0] - half_h) * inv_h).clamp(0.0, (nx - 1) as f64);
    let gy = ((p[1] - half_h) * inv_h).clamp(0.0, (ny - 1) as f64);
    let gz = ((p[2] - half_h) * inv_h).clamp(0.0, (nz - 1) as f64);

    let i0 = (gx.floor() as usize).min(nx - 1);
    let j0 = (gy.floor() as usize).min(ny - 1);
    let k0 = (gz.floor() as usize).min(nz - 1);
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let k1 = (k0 + 1).min(nz - 1);

    let tx = gx - (i0 as f64);
    let ty = gy - (j0 as f64);
    let tz = gz - (k0 as f64);
    let omx = 1.0 - tx;
    let omy = 1.0 - ty;
    let omz = 1.0 - tz;

    let stride_k = nx * ny;
    let base00 = j0 * nx + k0 * stride_k;
    let base10 = j1 * nx + k0 * stride_k;
    let base01 = j0 * nx + k1 * stride_k;
    let base11 = j1 * nx + k1 * stride_k;

    let idx000 = base00 + i0;
    let idx100 = base00 + i1;
    let idx010 = base10 + i0;
    let idx110 = base10 + i1;
    let idx001 = base01 + i0;
    let idx101 = base01 + i1;
    let idx011 = base11 + i0;
    let idx111 = base11 + i1;

    let v1 = {
        let c00 = f1[idx000] * omx + f1[idx100] * tx;
        let c10 = f1[idx010] * omx + f1[idx110] * tx;
        let c01 = f1[idx001] * omx + f1[idx101] * tx;
        let c11 = f1[idx011] * omx + f1[idx111] * tx;
        (c00 * omy + c10 * ty) * omz + (c01 * omy + c11 * ty) * tz
    };
    let v2 = {
        let c00 = f2[idx000] * omx + f2[idx100] * tx;
        let c10 = f2[idx010] * omx + f2[idx110] * tx;
        let c01 = f2[idx001] * omx + f2[idx101] * tx;
        let c11 = f2[idx011] * omx + f2[idx111] * tx;
        (c00 * omy + c10 * ty) * omz + (c01 * omy + c11 * ty) * tz
    };
    (v1, v2)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_two_stencil_minmax(
    f1: &[f64],
    f2: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    h: f64,
    inv_h: f64,
    p: [f64; 3],
) -> ((f64, f64), (f64, f64)) {
    let half_h = 0.5 * h;
    let gx = ((p[0] - half_h) * inv_h).clamp(0.0, (nx - 1) as f64);
    let gy = ((p[1] - half_h) * inv_h).clamp(0.0, (ny - 1) as f64);
    let gz = ((p[2] - half_h) * inv_h).clamp(0.0, (nz - 1) as f64);

    let i0 = (gx.floor() as usize).min(nx - 1);
    let j0 = (gy.floor() as usize).min(ny - 1);
    let k0 = (gz.floor() as usize).min(nz - 1);
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let k1 = (k0 + 1).min(nz - 1);

    let stride_k = nx * ny;
    let base00 = j0 * nx + k0 * stride_k;
    let base10 = j1 * nx + k0 * stride_k;
    let base01 = j0 * nx + k1 * stride_k;
    let base11 = j1 * nx + k1 * stride_k;
    let idxs = [
        base00 + i0,
        base00 + i1,
        base10 + i0,
        base10 + i1,
        base01 + i0,
        base01 + i1,
        base11 + i0,
        base11 + i1,
    ];
    let mut mn1 = f64::INFINITY;
    let mut mx1 = f64::NEG_INFINITY;
    let mut mn2 = f64::INFINITY;
    let mut mx2 = f64::NEG_INFINITY;
    for idx in idxs {
        let v1 = f1[idx];
        mn1 = mn1.min(v1);
        mx1 = mx1.max(v1);
        let v2 = f2[idx];
        mn2 = mn2.min(v2);
        mx2 = mx2.max(v2);
    }
    ((mn1, mx1), (mn2, mx2))
}

#[inline]
fn sample_stencil_minmax_inv(
    field: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    h: f64,
    inv_h: f64,
    p: [f64; 3],
) -> (f64, f64) {
    let half_h = 0.5 * h;
    let gx = ((p[0] - half_h) * inv_h).clamp(0.0, (nx - 1) as f64);
    let gy = ((p[1] - half_h) * inv_h).clamp(0.0, (ny - 1) as f64);
    let gz = ((p[2] - half_h) * inv_h).clamp(0.0, (nz - 1) as f64);

    let i0 = (gx.floor() as usize).min(nx - 1);
    let j0 = (gy.floor() as usize).min(ny - 1);
    let k0 = (gz.floor() as usize).min(nz - 1);
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let k1 = (k0 + 1).min(nz - 1);

    let stride_k = nx * ny;
    let base00 = j0 * nx + k0 * stride_k;
    let base10 = j1 * nx + k0 * stride_k;
    let base01 = j0 * nx + k1 * stride_k;
    let base11 = j1 * nx + k1 * stride_k;
    let mut mn = f64::INFINITY;
    let mut mx = f64::NEG_INFINITY;
    for idx in [
        base00 + i0,
        base00 + i1,
        base10 + i0,
        base10 + i1,
        base01 + i0,
        base01 + i1,
        base11 + i0,
        base11 + i1,
    ] {
        let v = field[idx];
        mn = mn.min(v);
        mx = mx.max(v);
    }
    (mn, mx)
}
