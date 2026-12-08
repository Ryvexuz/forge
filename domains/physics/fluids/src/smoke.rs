use crate::config::{FluidsConfig, validate_physical_f64};
use crate::harness::{
    FluidsError, GridChannel, GridFrame, validate_bounded_slice, validate_finite_slice,
};
use crate::pressure::{CellKind, MacGrid, PressureSolveStats, PressureSolver, PressureWorkspace};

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

        // 1. Advect scalar fields (clamped MacCormack) & MAC velocity (RK2 semi-Lagrangian) on candidates
        let cand_rho = advect_cell_scalar_maccormack(&self.grid, &self.density, dt);
        let cand_temp = advect_cell_scalar_maccormack(&self.grid, &self.temperature, dt);
        let mut cand_grid = self.grid.clone();
        advect_mac_velocity(&self.grid, &mut cand_grid, dt);

        // 2. Apply thermal + density buoyancy to vertical velocity faces
        if self.buoyancy_enabled {
            let nx = cand_grid.nx;
            let ny = cand_grid.ny;
            let nz = cand_grid.nz;
            for k in 0..nz {
                for j in 1..ny {
                    for i in 0..nx {
                        let cb = i + nx * ((j - 1) + ny * k);
                        let ct = i + nx * (j + ny * k);
                        if cand_grid.cells[cb] != CellKind::Solid
                            && cand_grid.cells[ct] != CellKind::Solid
                        {
                            let rho_avg = 0.5 * (cand_rho[cb] + cand_rho[ct]);
                            let t_avg = 0.5 * (cand_temp[cb] + cand_temp[ct]);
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
        let stats = PressureSolver::project_with_workspace(
            &mut cand_grid,
            dt,
            1.0,
            config,
            &mut self.pressure_ws,
        )?;

        // 4. Validate all candidate fields before atomic commit
        validate_bounded_slice("smoke.density", &cand_rho, 0.0, config.density_max)?;
        validate_bounded_slice(
            "smoke.temperature",
            &cand_temp,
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

        self.grid = cand_grid;
        self.density = cand_rho;
        self.temperature = cand_temp;
        self.time = next_time;
        self.last_projection = Some(stats);
        Ok(stats)
    }
}

pub fn advect_cell_scalar_maccormack(grid: &MacGrid, field: &[f64], dt: f64) -> Vec<f64> {
    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    let h = grid.spacing;
    let n = nx * ny * nz;
    let mut phi_hat = vec![0.0f64; n];

    // Forward Semi-Lagrangian (RK2 midpoint backtrace)
    for k in 0..nz {
        let z = (k as f64 + 0.5) * h;
        for j in 0..ny {
            let y = (j as f64 + 0.5) * h;
            for i in 0..nx {
                let x = (i as f64 + 0.5) * h;
                let back = trace_rk2(grid, [x, y, z], -dt);
                phi_hat[i + nx * (j + ny * k)] = sample_cell_trilinear(field, nx, ny, nz, h, back);
            }
        }
    }

    // Backward Semi-Lagrangian + Min/Max Stencil Clamping
    let mut out = vec![0.0f64; n];
    for k in 0..nz {
        let z = (k as f64 + 0.5) * h;
        for j in 0..ny {
            let y = (j as f64 + 0.5) * h;
            for i in 0..nx {
                let x = (i as f64 + 0.5) * h;
                let idx = i + nx * (j + ny * k);
                let back = trace_rk2(grid, [x, y, z], -dt);
                let fwd = trace_rk2(grid, [x, y, z], dt);
                let phi_rev = sample_cell_trilinear(&phi_hat, nx, ny, nz, h, fwd);
                let mc = phi_hat[idx] + 0.5 * (field[idx] - phi_rev);
                let (s_min, s_max) = sample_stencil_minmax(field, nx, ny, nz, h, back);
                out[idx] = mc.clamp(s_min, s_max);
            }
        }
    }
    out
}

fn advect_mac_velocity(src: &MacGrid, dst: &mut MacGrid, dt: f64) {
    let nx = src.nx;
    let ny = src.ny;
    let nz = src.nz;
    let h = src.spacing;

    for k in 0..nz {
        let z = (k as f64 + 0.5) * h;
        for j in 0..ny {
            let y = (j as f64 + 0.5) * h;
            for i in 1..nx {
                let x = (i as f64) * h;
                let back = trace_rk2(src, [x, y, z], -dt);
                dst.u[src.u_idx(i, j, k)] = sample_u(src, back);
            }
        }
    }
    for k in 0..nz {
        let z = (k as f64 + 0.5) * h;
        for j in 1..ny {
            let y = (j as f64) * h;
            for i in 0..nx {
                let x = (i as f64 + 0.5) * h;
                let back = trace_rk2(src, [x, y, z], -dt);
                dst.v[src.v_idx(i, j, k)] = sample_v(src, back);
            }
        }
    }
    if src.open_top {
        for k in 0..nz {
            for i in 0..nx {
                let x = (i as f64 + 0.5) * h;
                let y = (ny as f64) * h;
                let z = (k as f64 + 0.5) * h;
                let back = trace_rk2(src, [x, y, z], -dt);
                dst.v[src.v_idx(i, ny, k)] = sample_v(src, back);
            }
        }
    }
    for k in 1..nz {
        let z = (k as f64) * h;
        for j in 0..ny {
            let y = (j as f64 + 0.5) * h;
            for i in 0..nx {
                let x = (i as f64 + 0.5) * h;
                let back = trace_rk2(src, [x, y, z], -dt);
                dst.w[src.w_idx(i, j, k)] = sample_w(src, back);
            }
        }
    }
}

#[inline]
fn trace_rk2(grid: &MacGrid, p: [f64; 3], dt: f64) -> [f64; 3] {
    let lx = (grid.nx as f64) * grid.spacing;
    let ly = (grid.ny as f64) * grid.spacing;
    let lz = (grid.nz as f64) * grid.spacing;
    let v1 = [sample_u(grid, p), sample_v(grid, p), sample_w(grid, p)];
    let mid = [
        (p[0] + 0.5 * dt * v1[0]).clamp(0.0, lx),
        (p[1] + 0.5 * dt * v1[1]).clamp(0.0, ly),
        (p[2] + 0.5 * dt * v1[2]).clamp(0.0, lz),
    ];
    let v2 = [sample_u(grid, mid), sample_v(grid, mid), sample_w(grid, mid)];
    [
        (p[0] + dt * v2[0]).clamp(0.0, lx),
        (p[1] + dt * v2[1]).clamp(0.0, ly),
        (p[2] + dt * v2[2]).clamp(0.0, lz),
    ]
}

#[inline]
fn sample_u(grid: &MacGrid, p: [f64; 3]) -> f64 {
    sample_staggered(
        &grid.u,
        grid.nx + 1,
        grid.ny,
        grid.nz,
        0.0,
        0.5 * grid.spacing,
        0.5 * grid.spacing,
        grid.spacing,
        p,
    )
}

#[inline]
fn sample_v(grid: &MacGrid, p: [f64; 3]) -> f64 {
    sample_staggered(
        &grid.v,
        grid.nx,
        grid.ny + 1,
        grid.nz,
        0.5 * grid.spacing,
        0.0,
        0.5 * grid.spacing,
        grid.spacing,
        p,
    )
}

#[inline]
fn sample_w(grid: &MacGrid, p: [f64; 3]) -> f64 {
    sample_staggered(
        &grid.w,
        grid.nx,
        grid.ny,
        grid.nz + 1,
        0.5 * grid.spacing,
        0.5 * grid.spacing,
        0.0,
        grid.spacing,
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
    sample_staggered(field, nx, ny, nz, 0.5 * h, 0.5 * h, 0.5 * h, h, p)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_staggered(
    field: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    ox: f64,
    oy: f64,
    oz: f64,
    h: f64,
    p: [f64; 3],
) -> f64 {
    let gx = ((p[0] - ox) / h).clamp(0.0, (nx - 1) as f64);
    let gy = ((p[1] - oy) / h).clamp(0.0, (ny - 1) as f64);
    let gz = ((p[2] - oz) / h).clamp(0.0, (nz - 1) as f64);

    let i0 = (gx.floor() as usize).min(nx - 1);
    let j0 = (gy.floor() as usize).min(ny - 1);
    let k0 = (gz.floor() as usize).min(nz - 1);
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let k1 = (k0 + 1).min(nz - 1);

    let tx = gx - (i0 as f64);
    let ty = gy - (j0 as f64);
    let tz = gz - (k0 as f64);

    let idx = |i: usize, j: usize, k: usize| i + nx * (j + ny * k);
    let c000 = field[idx(i0, j0, k0)];
    let c100 = field[idx(i1, j0, k0)];
    let c010 = field[idx(i0, j1, k0)];
    let c110 = field[idx(i1, j1, k0)];
    let c001 = field[idx(i0, j0, k1)];
    let c101 = field[idx(i1, j0, k1)];
    let c011 = field[idx(i0, j1, k1)];
    let c111 = field[idx(i1, j1, k1)];

    let c00 = c000 * (1.0 - tx) + c100 * tx;
    let c10 = c010 * (1.0 - tx) + c110 * tx;
    let c01 = c001 * (1.0 - tx) + c101 * tx;
    let c11 = c011 * (1.0 - tx) + c111 * tx;

    let c0 = c00 * (1.0 - ty) + c10 * ty;
    let c1 = c01 * (1.0 - ty) + c11 * ty;

    c0 * (1.0 - tz) + c1 * tz
}

#[inline]
fn sample_stencil_minmax(
    field: &[f64],
    nx: usize,
    ny: usize,
    nz: usize,
    h: f64,
    p: [f64; 3],
) -> (f64, f64) {
    let gx = ((p[0] - 0.5 * h) / h).clamp(0.0, (nx - 1) as f64);
    let gy = ((p[1] - 0.5 * h) / h).clamp(0.0, (ny - 1) as f64);
    let gz = ((p[2] - 0.5 * h) / h).clamp(0.0, (nz - 1) as f64);

    let i0 = (gx.floor() as usize).min(nx - 1);
    let j0 = (gy.floor() as usize).min(ny - 1);
    let k0 = (gz.floor() as usize).min(nz - 1);
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let k1 = (k0 + 1).min(nz - 1);

    let mut mn = f64::INFINITY;
    let mut mx = f64::NEG_INFINITY;
    for k in [k0, k1] {
        for j in [j0, j1] {
            for i in [i0, i1] {
                let v = field[i + nx * (j + ny * k)];
                mn = mn.min(v);
                mx = mx.max(v);
            }
        }
    }
    (mn, mx)
}
