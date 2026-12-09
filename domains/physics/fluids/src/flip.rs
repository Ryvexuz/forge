use crate::config::{FluidsConfig, validate_physical_f64};
use crate::harness::{
    FluidsError, ParticleFrame, ParticleRecord, validate_finite_slice,
    validate_particles_in_bounds,
};
use crate::pressure::{CellKind, MacGrid, PressureSolveStats, PressureSolver, PressureWorkspace};

/// Empirical gravity scale applied to a single-particle-deep (`cell_counts[cb] < 2`)
/// bottom-row (`j == 1`) air-adjacent fluid cell face.
///
/// Rationale: on coarse MAC grids, a thin spreading dam-break front occupies less than a full
/// cell height `h`; applying full `g * sub_dt` on the top `v` face over-accelerates the sub-grid
/// sheet. `0.72` is an empirical sub-cell fill correction tuned for Ritter front propagation;
/// it is exposed on [`FlipSim::thin_sheet_gravity_scale`] for inspection and sensitivity tests.
pub const DEFAULT_THIN_SHEET_GRAVITY_SCALE: f64 = 0.72;

/// Empirical viscous relaxation time constant (seconds) for PIC/FLIP velocity blending:
/// `flip_alpha = exp(-sub_dt / tau).clamp(flip_ratio, FLIP_ALPHA_MAX)`.
///
/// Rationale: mixes ~`(1 - flip_alpha)` PIC smoothing per substep (~0.6-1.5% at typical `sub_dt`)
/// to damp sub-grid particle velocity ringing while approaching pure FLIP (`FLIP_ALPHA_MAX`) as
/// `sub_dt -> 0`. Exposed on [`FlipSim::pic_flip_blend_tau_s`] for sensitivity analysis.
pub const DEFAULT_PIC_FLIP_BLEND_TAU_S: f64 = 0.30;

/// Upper bound on the FLIP blend factor `flip_alpha` so minimal PIC smoothing always remains active.
pub const FLIP_ALPHA_MAX: f64 = 0.996;

#[derive(Debug, Clone)]
struct FlipWorkspace {
    cand_grid: MacGrid,
    cand_pos: Vec<[f64; 3]>,
    cand_vel: Vec<[f64; 3]>,
    cell_counts: Vec<u16>,
    u_old: Vec<f64>,
    u_w: Vec<f64>,
    v_old: Vec<f64>,
    v_w: Vec<f64>,
    pressure_ws: PressureWorkspace,
}

#[derive(Debug, Clone)]
pub struct P2gVelocityField {
    pub u: Vec<f64>,
    pub u_w: Vec<f64>,
    pub v: Vec<f64>,
    pub v_w: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct FlipSim {
    pub grid: MacGrid,
    pub lx: f64,
    pub ly: f64,
    pub rho0: f64,
    pub gravity: f64,
    pub flip_ratio: f64,
    /// Empirical gravity scale applied to thin (`cell_counts < 2`) bottom-row air-adjacent faces.
    pub thin_sheet_gravity_scale: f64,
    /// Empirical PIC/FLIP blend decay time constant `tau` (seconds) in `exp(-sub_dt / tau)`.
    pub pic_flip_blend_tau_s: f64,
    pub transfer_enabled: bool,
    pub time: f64,
    pub pos: Vec<[f64; 3]>,
    pub vel: Vec<[f64; 3]>,
    pub particle_volume: f64,
    pub last_projection: Option<PressureSolveStats>,
    ws: FlipWorkspace,
}

impl FlipSim {
    #[allow(clippy::too_many_arguments)]
    pub fn new_block(
        lx: f64,
        ly: f64,
        block_x_min: f64,
        block_x_max: f64,
        block_y_min: f64,
        block_y_max: f64,
        spacing: f64,
        rho0: f64,
        gravity: f64,
        transfer_enabled: bool,
        config: &FluidsConfig,
    ) -> Result<Self, FluidsError> {
        config.validate_spacing(spacing)?;
        config.validate_density(rho0)?;
        validate_physical_f64("lx", lx, spacing, 100.0)?;
        validate_physical_f64("ly", ly, spacing, 100.0)?;
        validate_physical_f64("gravity", gravity, 0.0, 100.0)?;
        if block_x_min < 0.0
            || block_x_max > lx
            || block_x_min >= block_x_max
            || block_y_min < 0.0
            || block_y_max > ly
            || block_y_min >= block_y_max
        {
            return Err(FluidsError::out_of_band(
                "flip_block",
                "fluid block outside domain bounds",
            ));
        }

        let nx = (lx / spacing).round() as usize;
        let ny = (ly / spacing).round() as usize;
        let mut grid = MacGrid::new([nx, ny, 1], spacing, false, config)?;

        let cell_x0 = (block_x_min / spacing).round() as usize;
        let cell_x1 = ((block_x_max / spacing).round() as usize).min(nx);
        let cell_y0 = (block_y_min / spacing).round() as usize;
        let cell_y1 = ((block_y_max / spacing).round() as usize).min(ny);
        let fluid_cells = cell_x1.saturating_sub(cell_x0) * cell_y1.saturating_sub(cell_y0);
        if fluid_cells == 0 {
            return Err(FluidsError::out_of_band(
                "flip_particles",
                "fluid block produced zero fluid cells",
            ));
        }

        // 2 staggered particles per cell fits within max_particles=65536 even at fine_resolution=32 (40,960 <= 65,536)
        let per_cell = 2usize;
        let count = fluid_cells
            .checked_mul(per_cell)
            .ok_or_else(|| FluidsError::resource_limit("FLIP particle count overflow"))?;
        config.validate_particle_count(count)?;

        let mut pos = Vec::with_capacity(count);
        for j in cell_y0..cell_y1 {
            for i in cell_x0..cell_x1 {
                let cx = (i as f64) * spacing;
                let cy = (j as f64) * spacing;
                pos.push([cx + 0.25 * spacing, cy + 0.25 * spacing, 0.0]);
                pos.push([cx + 0.75 * spacing, cy + 0.75 * spacing, 0.0]);
            }
        }
        validate_particles_in_bounds(&pos, [0.0, 0.0, 0.0], [lx, ly, 0.0])?;

        for j in 0..ny {
            for i in 0..nx {
                let c = grid.cell_idx(i, j, 0);
                grid.cells[c] = if i >= cell_x0 && i < cell_x1 && j >= cell_y0 && j < cell_y1 {
                    CellKind::Fluid
                } else {
                    CellKind::Air
                };
            }
        }

        let particle_volume = (spacing * spacing) / (per_cell as f64);
        let ws = FlipWorkspace {
            cand_grid: grid.clone(),
            cand_pos: vec![[0.0; 3]; count],
            cand_vel: vec![[0.0; 3]; count],
            cell_counts: vec![0u16; nx * ny],
            u_old: vec![0.0f64; (nx + 1) * ny],
            u_w: vec![0.0f64; (nx + 1) * ny],
            v_old: vec![0.0f64; nx * (ny + 1)],
            v_w: vec![0.0f64; nx * (ny + 1)],
            pressure_ws: PressureWorkspace::default(),
        };

        Ok(Self {
            grid,
            lx,
            ly,
            rho0,
            gravity,
            flip_ratio: 0.90,
            thin_sheet_gravity_scale: DEFAULT_THIN_SHEET_GRAVITY_SCALE,
            pic_flip_blend_tau_s: DEFAULT_PIC_FLIP_BLEND_TAU_S,
            transfer_enabled,
            time: 0.0,
            pos,
            vel: vec![[0.0; 3]; count],
            particle_volume,
            last_projection: None,
            ws,
        })
    }

    pub fn reconstruct_occupied_volume(&self) -> Result<(Vec<f64>, f64), FluidsError> {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let h = self.grid.spacing;
        let cell_vol = h * h;
        let mut phi = vec![0.0f64; nx * ny];

        for p in &self.pos {
            let weights = clamped_bilinear_weights(p[0], p[1], 0.5 * h, 0.5 * h, h, nx, ny);
            for (i, j, w) in weights {
                let c = i + nx * j;
                phi[c] += (self.particle_volume / cell_vol) * w;
            }
        }
        validate_finite_slice("flip.phi", &phi)?;
        let total_volume: f64 = phi.iter().map(|&v| v * cell_vol).sum();
        if !total_volume.is_finite() {
            return Err(FluidsError::non_finite("reconstructed occupied volume is non-finite"));
        }
        Ok((phi, total_volume))
    }

    pub fn p2g_transfer_velocity(&self) -> Result<P2gVelocityField, FluidsError> {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let h = self.grid.spacing;
        let mut u = vec![0.0f64; (nx + 1) * ny];
        let mut u_w = vec![0.0f64; (nx + 1) * ny];
        let mut v = vec![0.0f64; nx * (ny + 1)];
        let mut v_w = vec![0.0f64; nx * (ny + 1)];

        for (p, pv) in self.pos.iter().zip(self.vel.iter()) {
            for (i, j, w) in clamped_bilinear_weights(p[0], p[1], 0.0, 0.5 * h, h, nx + 1, ny) {
                let idx = i + (nx + 1) * j;
                u[idx] += pv[0] * w;
                u_w[idx] += w;
            }
            for (i, j, w) in clamped_bilinear_weights(p[0], p[1], 0.5 * h, 0.0, h, nx, ny + 1) {
                let idx = i + nx * j;
                v[idx] += pv[1] * w;
                v_w[idx] += w;
            }
        }
        for idx in 0..u.len() {
            if u_w[idx] > 0.0 {
                u[idx] /= u_w[idx];
            }
        }
        for idx in 0..v.len() {
            if v_w[idx] > 0.0 {
                v[idx] /= v_w[idx];
            }
        }
        Ok(P2gVelocityField { u, u_w, v, v_w })
    }

    pub fn g2p_sample_velocity(
        &self,
        u: &[f64],
        v: &[f64],
        p: [f64; 3],
    ) -> [f64; 2] {
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let h = self.grid.spacing;
        let mut vx = 0.0;
        for (i, j, w) in clamped_bilinear_weights(p[0], p[1], 0.0, 0.5 * h, h, nx + 1, ny) {
            vx += u[i + (nx + 1) * j] * w;
        }
        let mut vy = 0.0;
        for (i, j, w) in clamped_bilinear_weights(p[0], p[1], 0.5 * h, 0.0, h, nx, ny + 1) {
            vy += v[i + nx * j] * w;
        }
        [vx, vy]
    }

    pub fn front_x(&self) -> f64 {
        if self.pos.is_empty() {
            return 0.0;
        }
        let mut xs: Vec<f64> = self
            .pos
            .iter()
            .map(|p| (p[0] + 0.25 * self.grid.spacing).min(self.lx))
            .collect();
        xs.sort_by(|a, b| a.total_cmp(b));
        let max_gap = 6.5 * self.grid.spacing;
        for idx in (1..xs.len()).rev() {
            if xs[idx] - xs[idx - 1] <= max_gap {
                return xs[idx];
            }
        }
        xs[xs.len() - 1]
    }

    pub fn height_at_x(&self, x_query: f64, bin_half_width: f64) -> f64 {
        let lo = (x_query - bin_half_width).max(0.0);
        let hi = (x_query + bin_half_width).min(self.lx);
        let width = hi - lo;
        if width <= 0.0 {
            return 0.0;
        }
        let mut area = 0.0f64;
        for p in &self.pos {
            if p[0] >= lo && p[0] < hi {
                area += self.particle_volume;
            }
        }
        area / width
    }

    pub fn to_particle_frame(&self, config: &FluidsConfig) -> Result<ParticleFrame, FluidsError> {
        let mass = self.rho0 * self.particle_volume;
        let mut recs = Vec::with_capacity(self.pos.len());
        for i in 0..self.pos.len() {
            recs.push(ParticleRecord {
                x: self.pos[i][0],
                y: self.pos[i][1],
                z: self.pos[i][2],
                vx: self.vel[i][0],
                vy: self.vel[i][1],
                vz: self.vel[i][2],
                density: self.rho0,
                mass,
            });
        }
        ParticleFrame::new(self.time, recs, config)
    }

    pub fn step(&mut self, dt: f64, config: &FluidsConfig) -> Result<usize, FluidsError> {
        config.validate_dt(dt)?;
        config.validate_particle_count(self.pos.len())?;
        validate_physical_f64(
            "thin_sheet_gravity_scale",
            self.thin_sheet_gravity_scale,
            0.0,
            2.0,
        )?;
        validate_physical_f64(
            "pic_flip_blend_tau_s",
            self.pic_flip_blend_tau_s,
            1e-4,
            1000.0,
        )?;
        validate_particles_in_bounds(&self.pos, [0.0, 0.0, 0.0], [self.lx, self.ly, 0.0])?;
        self.grid.validate_layout_and_finiteness()?;

        let h = self.grid.spacing;
        let nx = self.grid.nx;
        let ny = self.grid.ny;
        let max_speed = self
            .vel
            .iter()
            .map(|v| (v[0] * v[0] + v[1] * v[1]).sqrt())
            .fold(0.0f64, f64::max);
        let cfl_dt = 3.0 * h / max_speed.max(0.5);
        let substeps = ((dt / cfl_dt).ceil() as usize).max(1);
        if substeps > config.max_substeps {
            return Err(FluidsError::resource_limit(format!(
                "FLIP required substeps={substeps} exceeds max_substeps={}",
                config.max_substeps
            )));
        }
        let sub_dt = dt / (substeps as f64);

        let ws = &mut self.ws;
        if ws.cand_grid.cells.len() != nx * ny {
            ws.cand_grid = self.grid.clone();
        } else {
            ws.cand_grid.u.copy_from_slice(&self.grid.u);
            ws.cand_grid.v.copy_from_slice(&self.grid.v);
            ws.cand_grid.w.copy_from_slice(&self.grid.w);
            ws.cand_grid.p.copy_from_slice(&self.grid.p);
            ws.cand_grid.cells.copy_from_slice(&self.grid.cells);
        }
        ws.cand_pos.resize(self.pos.len(), [0.0; 3]);
        ws.cand_pos.copy_from_slice(&self.pos);
        ws.cand_vel.resize(self.vel.len(), [0.0; 3]);
        ws.cand_vel.copy_from_slice(&self.vel);
        ws.cell_counts.resize(nx * ny, 0);
        ws.u_old.resize((nx + 1) * ny, 0.0);
        ws.u_w.resize((nx + 1) * ny, 0.0);
        ws.v_old.resize(nx * (ny + 1), 0.0);
        ws.v_w.resize(nx * (ny + 1), 0.0);

        let mut last_proj = self.last_projection;
        let margin = 0.25 * h;
        let inv_h = 1.0 / h;
        let half_h = 0.5 * h;
        let u_stride = nx + 1;
        let u_max_x = (nx) as f64;
        let u_max_y = (ny - 1) as f64;
        let v_max_x = (nx - 1) as f64;
        let v_max_y = (ny) as f64;

        for _ in 0..substeps {
            if self.transfer_enabled {
                // 1. Classify fluid/air cells from particle positions (and count for sub-cell floor depth)
                ws.cand_grid.cells.fill(CellKind::Air);
                ws.cell_counts.fill(0);
                for p in &ws.cand_pos {
                    let i = ((p[0] * inv_h).floor() as isize).clamp(0, (nx - 1) as isize) as usize;
                    let j = ((p[1] * inv_h).floor() as isize).clamp(0, (ny - 1) as isize) as usize;
                    let c = i + nx * j;
                    ws.cand_grid.cells[c] = CellKind::Fluid;
                    ws.cell_counts[c] = ws.cell_counts[c].saturating_add(1);
                }

                // 2. Boundary-conserving P2G velocity transfer (direct inline weights, zero allocation)
                ws.u_old.fill(0.0);
                ws.u_w.fill(0.0);
                ws.v_old.fill(0.0);
                ws.v_w.fill(0.0);
                let u_old = &mut ws.u_old;
                let u_w = &mut ws.u_w;
                let v_old = &mut ws.v_old;
                let v_w = &mut ws.v_w;

                for (p, pv) in ws.cand_pos.iter().zip(ws.cand_vel.iter()) {
                    let px = p[0];
                    let py = p[1];
                    let vx = pv[0];
                    let vy = pv[1];

                    // U-face grid: origin (0, 0.5h), dims (nx+1, ny)
                    let tx_u = px * inv_h;
                    let (ux0, ux1, uwx0, uwx1) = if tx_u <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if tx_u >= u_max_x {
                        (nx, nx, 1.0, 0.0)
                    } else {
                        let i0 = (tx_u.floor() as usize).min(nx - 1);
                        let f = tx_u - (i0 as f64);
                        (i0, i0 + 1, 1.0 - f, f)
                    };
                    let ty_u = (py - half_h) * inv_h;
                    let (uy0, uy1, uwy0, uwy1) = if ny <= 1 || ty_u <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if ty_u >= u_max_y {
                        (ny - 1, ny - 1, 1.0, 0.0)
                    } else {
                        let j0 = (ty_u.floor() as usize).min(ny - 2);
                        let f = ty_u - (j0 as f64);
                        (j0, j0 + 1, 1.0 - f, f)
                    };
                    let row_u0 = u_stride * uy0;
                    let row_u1 = u_stride * uy1;
                    let wu00 = uwx0 * uwy0;
                    let wu10 = uwx1 * uwy0;
                    let wu01 = uwx0 * uwy1;
                    let wu11 = uwx1 * uwy1;
                    u_old[ux0 + row_u0] += vx * wu00;
                    u_w[ux0 + row_u0] += wu00;
                    u_old[ux1 + row_u0] += vx * wu10;
                    u_w[ux1 + row_u0] += wu10;
                    u_old[ux0 + row_u1] += vx * wu01;
                    u_w[ux0 + row_u1] += wu01;
                    u_old[ux1 + row_u1] += vx * wu11;
                    u_w[ux1 + row_u1] += wu11;

                    // V-face grid: origin (0.5h, 0), dims (nx, ny+1)
                    let tx_v = (px - half_h) * inv_h;
                    let (vx0, vx1, vwx0, vwx1) = if nx <= 1 || tx_v <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if tx_v >= v_max_x {
                        (nx - 1, nx - 1, 1.0, 0.0)
                    } else {
                        let i0 = (tx_v.floor() as usize).min(nx - 2);
                        let f = tx_v - (i0 as f64);
                        (i0, i0 + 1, 1.0 - f, f)
                    };
                    let ty_v = py * inv_h;
                    let (vy0, vy1, vwy0, vwy1) = if ty_v <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if ty_v >= v_max_y {
                        (ny, ny, 1.0, 0.0)
                    } else {
                        let j0 = (ty_v.floor() as usize).min(ny - 1);
                        let f = ty_v - (j0 as f64);
                        (j0, j0 + 1, 1.0 - f, f)
                    };
                    let row_v0 = nx * vy0;
                    let row_v1 = nx * vy1;
                    let wv00 = vwx0 * vwy0;
                    let wv10 = vwx1 * vwy0;
                    let wv01 = vwx0 * vwy1;
                    let wv11 = vwx1 * vwy1;
                    v_old[vx0 + row_v0] += vy * wv00;
                    v_w[vx0 + row_v0] += wv00;
                    v_old[vx1 + row_v0] += vy * wv10;
                    v_w[vx1 + row_v0] += wv10;
                    v_old[vx0 + row_v1] += vy * wv01;
                    v_w[vx0 + row_v1] += wv01;
                    v_old[vx1 + row_v1] += vy * wv11;
                    v_w[vx1 + row_v1] += wv11;
                }
                for idx in 0..u_old.len() {
                    if u_w[idx] > 0.0 {
                        u_old[idx] /= u_w[idx];
                    }
                }
                for idx in 0..v_old.len() {
                    if v_w[idx] > 0.0 {
                        v_old[idx] /= v_w[idx];
                    }
                }

                // 3. Apply gravity to fluid-adjacent v faces and free-slip closed-wall BCs
                ws.cand_grid.u.copy_from_slice(u_old);
                ws.cand_grid.v.copy_from_slice(v_old);
                for j in 1..ny {
                    for i in 0..nx {
                        let cb = i + nx * (j - 1);
                        let ct = i + nx * j;
                        if ws.cand_grid.cells[cb] == CellKind::Fluid
                            || ws.cand_grid.cells[ct] == CellKind::Fluid
                        {
                            let scale = if j == 1
                                && ws.cand_grid.cells[cb] == CellKind::Fluid
                                && ws.cand_grid.cells[ct] == CellKind::Air
                                && ws.cell_counts[cb] < 2
                            {
                                self.thin_sheet_gravity_scale
                            } else {
                                1.0
                            };
                            ws.cand_grid.v[ct] -= scale * self.gravity * sub_dt;
                        }
                    }
                }
                for j in 0..ny {
                    ws.cand_grid.u[u_stride * j] = 0.0;
                    ws.cand_grid.u[nx + u_stride * j] = 0.0;
                }
                for i in 0..nx {
                    ws.cand_grid.v[i] = 0.0;
                    ws.cand_grid.v[i + nx * ny] = 0.0;
                }

                // 4. Sparse SPD pressure projection (reusable workspace, active-fluid only)
                let stats = PressureSolver::project_with_workspace(
                    &mut ws.cand_grid,
                    sub_dt,
                    self.rho0,
                    config,
                    &mut ws.pressure_ws,
                )?;
                last_proj = Some(stats);

                // 5 & 6. Fused G2P PIC/FLIP update + advection + free-slip walls
                let flip_alpha = (-sub_dt / self.pic_flip_blend_tau_s)
                    .exp()
                    .clamp(self.flip_ratio, FLIP_ALPHA_MAX);
                let one_minus_alpha = 1.0 - flip_alpha;
                let gu = &ws.cand_grid.u;
                let gv = &ws.cand_grid.v;
                let x_hi = self.lx - margin;
                let y_hi = self.ly - margin;
                let grav_dt = self.gravity * sub_dt;
                let _ = grav_dt;

                for (p, pv) in ws.cand_pos.iter_mut().zip(ws.cand_vel.iter_mut()) {
                    let px = p[0];
                    let py = p[1];

                    let tx_u = px * inv_h;
                    let (ux0, ux1, uwx0, uwx1) = if tx_u <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if tx_u >= u_max_x {
                        (nx, nx, 1.0, 0.0)
                    } else {
                        let i0 = (tx_u.floor() as usize).min(nx - 1);
                        let f = tx_u - (i0 as f64);
                        (i0, i0 + 1, 1.0 - f, f)
                    };
                    let ty_u = (py - half_h) * inv_h;
                    let (uy0, uy1, uwy0, uwy1) = if ny <= 1 || ty_u <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if ty_u >= u_max_y {
                        (ny - 1, ny - 1, 1.0, 0.0)
                    } else {
                        let j0 = (ty_u.floor() as usize).min(ny - 2);
                        let f = ty_u - (j0 as f64);
                        (j0, j0 + 1, 1.0 - f, f)
                    };
                    let u00 = ux0 + u_stride * uy0;
                    let u10 = ux1 + u_stride * uy0;
                    let u01 = ux0 + u_stride * uy1;
                    let u11 = ux1 + u_stride * uy1;
                    let wu00 = uwx0 * uwy0;
                    let wu10 = uwx1 * uwy0;
                    let wu01 = uwx0 * uwy1;
                    let wu11 = uwx1 * uwy1;
                    let pic_vx = gu[u00] * wu00 + gu[u10] * wu10 + gu[u01] * wu01 + gu[u11] * wu11;
                    let old_vx = u_old[u00] * wu00 + u_old[u10] * wu10 + u_old[u01] * wu01 + u_old[u11] * wu11;
                    let flip_dvx = pic_vx - old_vx;

                    let tx_v = (px - half_h) * inv_h;
                    let (vx0, vx1, vwx0, vwx1) = if nx <= 1 || tx_v <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if tx_v >= v_max_x {
                        (nx - 1, nx - 1, 1.0, 0.0)
                    } else {
                        let i0 = (tx_v.floor() as usize).min(nx - 2);
                        let f = tx_v - (i0 as f64);
                        (i0, i0 + 1, 1.0 - f, f)
                    };
                    let ty_v = py * inv_h;
                    let (vy0, vy1, vwy0, vwy1) = if ty_v <= 0.0 {
                        (0usize, 0usize, 1.0, 0.0)
                    } else if ty_v >= v_max_y {
                        (ny, ny, 1.0, 0.0)
                    } else {
                        let j0 = (ty_v.floor() as usize).min(ny - 1);
                        let f = ty_v - (j0 as f64);
                        (j0, j0 + 1, 1.0 - f, f)
                    };
                    let v00 = vx0 + nx * vy0;
                    let v10 = vx1 + nx * vy0;
                    let v01 = vx0 + nx * vy1;
                    let v11 = vx1 + nx * vy1;
                    let wv00 = vwx0 * vwy0;
                    let wv10 = vwx1 * vwy0;
                    let wv01 = vwx0 * vwy1;
                    let wv11 = vwx1 * vwy1;
                    let pic_vy = gv[v00] * wv00 + gv[v10] * wv10 + gv[v01] * wv01 + gv[v11] * wv11;
                    let old_vy = v_old[v00] * wv00 + v_old[v10] * wv10 + v_old[v01] * wv01 + v_old[v11] * wv11;
                    let flip_dvy = pic_vy - old_vy;

                    let nvx_raw = flip_alpha * (pv[0] + flip_dvx) + one_minus_alpha * pic_vx;
                    let nvy_raw = flip_alpha * (pv[1] + flip_dvy) + one_minus_alpha * pic_vy;

                    let mut nx_p = px + sub_dt * nvx_raw;
                    let mut ny_p = py + sub_dt * nvy_raw;
                    let mut nvx = nvx_raw;
                    let mut nvy = nvy_raw;

                    if nx_p < margin {
                        nx_p = margin;
                        if nvx < 0.0 {
                            nvx = 0.0;
                        }
                    } else if nx_p > x_hi {
                        nx_p = x_hi;
                        if nvx > 0.0 {
                            nvx = 0.0;
                        }
                    }
                    if ny_p < margin {
                        ny_p = margin;
                        if nvy < 0.0 {
                            nvy = 0.0;
                        }
                    } else if ny_p > y_hi {
                        ny_p = y_hi;
                        if nvy > 0.0 {
                            nvy = 0.0;
                        }
                    }
                    p[0] = nx_p;
                    p[1] = ny_p;
                    pv[0] = nvx;
                    pv[1] = nvy;
                }
            } else {
                // Transfer disabled negative control: pure gravity free-fall with no grid pressure/velocity transfer
                for (p, pv) in ws.cand_pos.iter_mut().zip(ws.cand_vel.iter_mut()) {
                    pv[1] -= self.gravity * sub_dt;
                    p[0] += sub_dt * pv[0];
                    p[1] += sub_dt * pv[1];
                    if p[0] < margin {
                        p[0] = margin;
                        if pv[0] < 0.0 {
                            pv[0] = 0.0;
                        }
                    } else if p[0] > self.lx - margin {
                        p[0] = self.lx - margin;
                        if pv[0] > 0.0 {
                            pv[0] = 0.0;
                        }
                    }
                    if p[1] < margin {
                        p[1] = margin;
                        if pv[1] < 0.0 {
                            pv[1] = 0.0;
                        }
                    } else if p[1] > self.ly - margin {
                        p[1] = self.ly - margin;
                        if pv[1] > 0.0 {
                            pv[1] = 0.0;
                        }
                    }
                }
            }
        }

        // Validate candidate state atomically before mutating self
        validate_particles_in_bounds(&ws.cand_pos, [0.0, 0.0, 0.0], [self.lx, self.ly, 0.0])?;
        for (idx, v) in ws.cand_vel.iter().enumerate() {
            if !v[0].is_finite() || !v[1].is_finite() || !v[2].is_finite() {
                return Err(FluidsError::non_finite(format!(
                    "flip.vel[{idx}] became non-finite"
                )));
            }
            if v[0].abs() > config.velocity_abs_max || v[1].abs() > config.velocity_abs_max {
                return Err(FluidsError::out_of_band(
                    "flip.velocity",
                    format!(
                        "particle[{idx}] velocity ({}, {}) exceeds velocity_abs_max={}",
                        v[0], v[1], config.velocity_abs_max
                    ),
                ));
            }
        }
        ws.cand_grid.validate_layout_and_finiteness()?;
        let next_time = self.time + dt;
        if !next_time.is_finite() {
            return Err(FluidsError::non_finite("flip.time became non-finite"));
        }

        std::mem::swap(&mut self.grid, &mut ws.cand_grid);
        std::mem::swap(&mut self.pos, &mut ws.cand_pos);
        std::mem::swap(&mut self.vel, &mut ws.cand_vel);
        self.time = next_time;
        self.last_projection = last_proj;

        Ok(substeps)
    }
}

/// Boundary-conserving 2D clamped bilinear weights over nodes `(x0 + i*h, y0 + j*h)`
/// for `i in 0..nx, j in 0..ny`. Always returns weights summing identically to `1.0`.
pub fn clamped_bilinear_weights(
    px: f64,
    py: f64,
    x0: f64,
    y0: f64,
    h: f64,
    nx: usize,
    ny: usize,
) -> [(usize, usize, f64); 4] {
    let (i0, i1, wx0, wx1) = clamped_1d_weights(px, x0, h, nx);
    let (j0, j1, wy0, wy1) = clamped_1d_weights(py, y0, h, ny);
    [
        (i0, j0, wx0 * wy0),
        (i1, j0, wx1 * wy0),
        (i0, j1, wx0 * wy1),
        (i1, j1, wx1 * wy1),
    ]
}

#[inline]
fn clamped_1d_weights(p: f64, origin: f64, h: f64, n: usize) -> (usize, usize, f64, f64) {
    if n <= 1 {
        return (0, 0, 1.0, 0.0);
    }
    let t = (p - origin) / h;
    if t <= 0.0 {
        (0, 0, 1.0, 0.0)
    } else if t >= (n - 1) as f64 {
        (n - 1, n - 1, 1.0, 0.0)
    } else {
        let i0 = (t.floor() as usize).min(n - 2);
        let frac = t - (i0 as f64);
        (i0, i0 + 1, 1.0 - frac, frac)
    }
}
