use std::f64::consts::PI;
use std::sync::{Barrier, Mutex, RwLock};

use crate::config::{FluidsConfig, validate_physical_f64};
use crate::harness::{
    FluidsError, ParticleFrame, ParticleRecord, validate_finite_slice,
    validate_particles_in_bounds,
};

// 2D Wendland C2 support ratio H / dx = 2.4 (exact discrete divergence lattice norm = 0.96378)
const WENDLAND_LATTICE_NORM: f64 = 0.963_78;
const SUPPORT_RATIO: f64 = 2.4;

/// Hot particle state (56 bytes — fits in a single 64-byte cache line).
#[derive(Debug, Clone, Copy, Default)]
struct FastParticle {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    rho: f64,
    inv_rho: f64,
    p_over_r2: f64,
}

#[derive(Debug, Clone, Default)]
struct SubstepBuffers {
    particles: Vec<FastParticle>,
    particles_sorted: Vec<FastParticle>,
    cell_coords: Vec<(u32, u32)>,
    cell_coords_sorted: Vec<(u32, u32)>,
    cell_counts: Vec<usize>,
    cell_starts: Vec<usize>,
    cell_offsets: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
struct SphWorkspace {
    bufs: SubstepBuffers,
    rhs_buf: Vec<[f64; 3]>,
    verlets: Vec<WorkerVerlet>,
    cand_pos: Vec<[f64; 3]>,
    cand_vel: Vec<[f64; 3]>,
    cand_rho: Vec<f64>,
    cand_p: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct SphSim {
    pub lx: f64,
    pub ly: f64,
    pub spacing: f64,
    pub smoothing_radius: f64,
    pub rho0: f64,
    pub sound_speed: f64,
    pub gravity: f64,
    pub viscosity_alpha: f64,
    pub pressure_enabled: bool,
    pub time: f64,
    pub pos: Vec<[f64; 3]>,
    pub vel: Vec<[f64; 3]>,
    pub rho: Vec<f64>,
    pub pressure: Vec<f64>,
    pub mass: Vec<f64>,
    ws: SphWorkspace,
}

struct StepConstants {
    n: usize,
    lx: f64,
    ly: f64,
    half_dx: f64,
    h_supp: f64,
    h2: f64,
    inv_h: f64,
    grid_nx: usize,
    grid_ny: usize,
    num_cells: usize,
    rho0: f64,
    eos_b: f64,
    dw_inv_h: f64,
    delta_sph: f64,
    eps_r2: f64,
    c_s: f64,
    visc_alpha: f64,
    gravity: f64,
    mass_const: f64,
    pressure_enabled: bool,
}

impl SphSim {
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
        sound_speed: f64,
        pressure_enabled: bool,
        config: &FluidsConfig,
    ) -> Result<Self, FluidsError> {
        config.validate_spacing(spacing)?;
        config.validate_density(rho0)?;
        validate_physical_f64("lx", lx, spacing, 100.0)?;
        validate_physical_f64("ly", ly, spacing, 100.0)?;
        validate_physical_f64("gravity", gravity, 0.0, 100.0)?;
        validate_physical_f64("sound_speed", sound_speed, 0.1, config.velocity_abs_max)?;
        if block_x_min < 0.0
            || block_x_max > lx
            || block_x_min >= block_x_max
            || block_y_min < 0.0
            || block_y_max > ly
            || block_y_min >= block_y_max
        {
            return Err(FluidsError::out_of_band(
                "sph_block",
                "fluid block outside domain bounds",
            ));
        }

        let nx = ((block_x_max - block_x_min) / spacing).round() as usize;
        let ny = ((block_y_max - block_y_min) / spacing).round() as usize;
        let count = nx
            .checked_mul(ny)
            .ok_or_else(|| FluidsError::resource_limit("SPH particle count overflow"))?;
        if count == 0 {
            return Err(FluidsError::out_of_band(
                "sph_particles",
                "fluid block produced zero particles",
            ));
        }
        config.validate_particle_count(count)?;

        let grid_nx = ((lx / (SUPPORT_RATIO * spacing)).ceil() as usize).max(1);
        let grid_ny = ((ly / (SUPPORT_RATIO * spacing)).ceil() as usize).max(1);
        let num_cells = grid_nx
            .checked_mul(grid_ny)
            .ok_or_else(|| FluidsError::resource_limit("SPH spatial hash cell count overflow"))?;
        if num_cells > config.max_cells {
            return Err(FluidsError::resource_limit(format!(
                "SPH spatial hash cells {num_cells} exceeds max_cells={}",
                config.max_cells
            )));
        }

        let particle_mass = rho0 * spacing * spacing;
        let eos_b = rho0 * sound_speed * sound_speed / 7.0;
        let mut pos = Vec::with_capacity(count);
        let mut rho = Vec::with_capacity(count);
        let mut pressure = Vec::with_capacity(count);
        for iy in 0..ny {
            let y = block_y_min + (iy as f64 + 0.5) * spacing;
            let depth = (block_y_max - y).max(0.0);
            let p_hyd = if pressure_enabled {
                rho0 * gravity * depth
            } else {
                0.0
            };
            let rho_hyd = if pressure_enabled {
                rho0 * (1.0 + p_hyd / eos_b).powf(1.0 / 7.0)
            } else {
                rho0
            };
            for ix in 0..nx {
                let x = block_x_min + (ix as f64 + 0.5) * spacing;
                pos.push([x, y, 0.0]);
                rho.push(rho_hyd);
                pressure.push(p_hyd);
            }
        }
        validate_particles_in_bounds(&pos, [0.0, 0.0, 0.0], [lx, ly, 0.0])?;

        Ok(Self {
            lx,
            ly,
            spacing,
            smoothing_radius: SUPPORT_RATIO * spacing,
            rho0,
            sound_speed,
            gravity,
            viscosity_alpha: 0.008,
            pressure_enabled,
            time: 0.0,
            pos,
            vel: vec![[0.0; 3]; count],
            rho,
            pressure,
            mass: vec![particle_mass; count],
            ws: SphWorkspace::default(),
        })
    }
}

/// Genuine SPH continuity and volume-conservation diagnostics (`total_mass` is only particle-mass
/// invariance; `mean_rho_ratio`, `effective_volume`, `bbox_area`, and `velocity_divergence_rms`
/// track compressible density drift and volumetric continuity over simulation steps).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphContinuityMetrics {
    pub total_mass: f64,
    pub mean_rho: f64,
    pub mean_rho_ratio: f64,
    pub min_rho_ratio: f64,
    pub max_rho_ratio: f64,
    /// Sum of `m_i / rho_i` across all particles (2D fluid area integral).
    pub effective_volume: f64,
    /// Axis-aligned particle bounding area padded by half-spacing on each side.
    pub bbox_area: f64,
    /// RMS SPH continuity velocity divergence `(1 / rho_i) * sum_j m_j (v_i - v_j) . grad_W_ij` (1/s).
    pub velocity_divergence_rms: f64,
}

impl SphSim {
    pub fn total_mass(&self) -> f64 {
        self.mass.iter().sum()
    }

    /// Computes genuine SPH density, effective fluid volume (`sum m_i / rho_i`),
    /// bounding-box area, and Wendland C2 kernel velocity-divergence RMS.
    pub fn continuity_metrics(&self) -> SphContinuityMetrics {
        let n = self.pos.len();
        if n == 0 {
            return SphContinuityMetrics {
                total_mass: 0.0,
                mean_rho: 0.0,
                mean_rho_ratio: 0.0,
                min_rho_ratio: 0.0,
                max_rho_ratio: 0.0,
                effective_volume: 0.0,
                bbox_area: 0.0,
                velocity_divergence_rms: 0.0,
            };
        }

        let total_mass: f64 = self.mass.iter().sum();
        let mut sum_rho = 0.0f64;
        let mut min_rho = f64::INFINITY;
        let mut max_rho = f64::NEG_INFINITY;
        let mut eff_vol = 0.0f64;
        let mut x_min = f64::INFINITY;
        let mut x_max = f64::NEG_INFINITY;
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;

        for i in 0..n {
            let r = self.rho[i];
            sum_rho += r;
            min_rho = min_rho.min(r);
            max_rho = max_rho.max(r);
            eff_vol += self.mass[i] / r;
            x_min = x_min.min(self.pos[i][0]);
            x_max = x_max.max(self.pos[i][0]);
            y_min = y_min.min(self.pos[i][1]);
            y_max = y_max.max(self.pos[i][1]);
        }

        let mean_rho = sum_rho / (n as f64);
        let bbox_area = (x_max - x_min + self.spacing) * (y_max - y_min + self.spacing);

        let h_supp = self.smoothing_radius;
        let h2 = h_supp * h_supp;
        let inv_h = 1.0 / h_supp;
        let w_scale = (7.0 / (PI * h2)) / WENDLAND_LATTICE_NORM;
        let dw_inv_h = (w_scale * (-20.0 / h_supp)) * inv_h;

        // O(N) spatial hash grid with cell size `h_supp` for exact support-radius lookup.
        let grid_nx = ((self.lx * inv_h).ceil() as usize).max(1);
        let grid_ny = ((self.ly * inv_h).ceil() as usize).max(1);
        let num_cells = grid_nx * grid_ny;
        let max_cx = (grid_nx - 1) as isize;
        let max_cy = (grid_ny - 1) as isize;
        let mut counts = vec![0usize; num_cells];
        let mut p_cell = Vec::with_capacity(n);
        for p in &self.pos {
            let cx = ((p[0] * inv_h).floor() as isize).clamp(0, max_cx) as usize;
            let cy = ((p[1] * inv_h).floor() as isize).clamp(0, max_cy) as usize;
            counts[cx + grid_nx * cy] += 1;
            p_cell.push((cx, cy));
        }
        let mut starts = vec![0usize; num_cells + 1];
        for c in 0..num_cells {
            starts[c + 1] = starts[c] + counts[c];
        }
        let mut offsets = starts[..num_cells].to_vec();
        let mut sorted_idx = vec![0usize; n];
        for (i, &(cx, cy)) in p_cell.iter().enumerate() {
            let cid = cx + grid_nx * cy;
            sorted_idx[offsets[cid]] = i;
            offsets[cid] += 1;
        }

        let mut div_sq_sum = 0.0f64;
        for i in 0..n {
            let xi = self.pos[i][0];
            let yi = self.pos[i][1];
            let vxi = self.vel[i][0];
            let vyi = self.vel[i][1];
            let (cx, cy) = p_cell[i];
            let x_lo = cx.saturating_sub(1);
            let x_hi = (cx + 1).min(grid_nx - 1);
            let y_lo = cy.saturating_sub(1);
            let y_hi = (cy + 1).min(grid_ny - 1);
            let near_bot = yi < h_supp;
            let near_left = xi < h_supp;
            let near_right = self.lx - xi < h_supp;
            let mut drho_dt = 0.0f64;

            for ny_cell in y_lo..=y_hi {
                let row_off = grid_nx * ny_cell;
                let do_bot = near_bot && ny_cell == 0;
                for nx_cell in x_lo..=x_hi {
                    let cid = nx_cell + row_off;
                    for &j in &sorted_idx[starts[cid]..starts[cid + 1]] {
                        let xj = self.pos[j][0];
                        let yj = self.pos[j][1];
                        let vxj = self.vel[j][0];
                        let vyj = self.vel[j][1];
                        let mj = self.mass[j];
                        if i != j {
                            let dx = xi - xj;
                            let dy = yi - yj;
                            let r2 = dx * dx + dy * dy;
                            if r2 < h2 && r2 > 1e-24 {
                                let r = r2.sqrt();
                                let omp = 1.0 - r * inv_h;
                                let grad_factor = dw_inv_h * (omp * omp * omp);
                                drho_dt += mj * grad_factor * ((vxi - vxj) * dx + (vyi - vyj) * dy);
                            }
                        }
                        if do_bot && yj < h_supp {
                            let dx = xi - xj;
                            let dy = yi + yj;
                            let r2 = dx * dx + dy * dy;
                            if r2 < h2 && r2 > 1e-24 {
                                let r = r2.sqrt();
                                let omp = 1.0 - r * inv_h;
                                let grad_factor = dw_inv_h * (omp * omp * omp);
                                drho_dt += mj * grad_factor * ((vxi - vxj) * dx + (vyi + vyj) * dy);
                            }
                        }
                        if near_left && nx_cell == 0 && xj < h_supp {
                            let dx = xi + xj;
                            let dy = yi - yj;
                            let r2 = dx * dx + dy * dy;
                            if r2 < h2 && r2 > 1e-24 {
                                let r = r2.sqrt();
                                let omp = 1.0 - r * inv_h;
                                let grad_factor = dw_inv_h * (omp * omp * omp);
                                drho_dt += mj * grad_factor * ((vxi + vxj) * dx + (vyi - vyj) * dy);
                            }
                        }
                        if near_right && nx_cell + 1 == grid_nx && self.lx - xj < h_supp {
                            let dx = xi - (2.0 * self.lx - xj);
                            let dy = yi - yj;
                            let r2 = dx * dx + dy * dy;
                            if r2 < h2 && r2 > 1e-24 {
                                let r = r2.sqrt();
                                let omp = 1.0 - r * inv_h;
                                let grad_factor = dw_inv_h * (omp * omp * omp);
                                drho_dt += mj * grad_factor * ((vxi + vxj) * dx + (vyi - vyj) * dy);
                            }
                        }
                    }
                }
            }
            let div_i = -drho_dt / self.rho[i];
            div_sq_sum += div_i * div_i;
        }

        SphContinuityMetrics {
            total_mass,
            mean_rho,
            mean_rho_ratio: mean_rho / self.rho0,
            min_rho_ratio: min_rho / self.rho0,
            max_rho_ratio: max_rho / self.rho0,
            effective_volume: eff_vol,
            bbox_area,
            velocity_divergence_rms: (div_sq_sum / (n as f64)).sqrt(),
        }
    }

    pub fn front_x(&self) -> f64 {
        if self.pos.is_empty() {
            return 0.0;
        }
        let mut xs: Vec<f64> = self
            .pos
            .iter()
            .map(|p| (p[0] + 0.5 * self.spacing).min(self.lx))
            .collect();
        xs.sort_by(|a, b| a.total_cmp(b));
        let max_gap = 7.0 * self.spacing;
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
        for (i, p) in self.pos.iter().enumerate() {
            if p[0] >= lo && p[0] < hi {
                area += self.mass[i] / self.rho0;
            }
        }
        area / width
    }

    pub fn to_particle_frame(&self, config: &FluidsConfig) -> Result<ParticleFrame, FluidsError> {
        let mut recs = Vec::with_capacity(self.pos.len());
        for i in 0..self.pos.len() {
            recs.push(ParticleRecord {
                x: self.pos[i][0],
                y: self.pos[i][1],
                z: self.pos[i][2],
                vx: self.vel[i][0],
                vy: self.vel[i][1],
                vz: self.vel[i][2],
                density: self.rho[i],
                mass: self.mass[i],
            });
        }
        ParticleFrame::new(self.time, recs, config)
    }

    pub fn step(&mut self, dt: f64, config: &FluidsConfig) -> Result<usize, FluidsError> {
        config.validate_dt(dt)?;
        let n = self.pos.len();
        if n == 0 {
            return Err(FluidsError::out_of_band(
                "sph_particles",
                "SPH simulation has zero particles",
            ));
        }
        if self.vel.len() != n
            || self.rho.len() != n
            || self.pressure.len() != n
            || self.mass.len() != n
        {
            return Err(FluidsError::incomplete_artifact(
                "SPH particle buffer length mismatch",
            ));
        }
        config.validate_particle_count(n)?;
        validate_particles_in_bounds(&self.pos, [0.0, 0.0, 0.0], [self.lx, self.ly, 0.0])?;
        validate_finite_slice("sph.rho", &self.rho)?;

        let max_speed = self
            .vel
            .iter()
            .map(|v| (v[0] * v[0] + v[1] * v[1]).sqrt())
            .fold(0.0f64, f64::max);
        let max_rho = self.rho.iter().copied().fold(self.rho0, f64::max);
        let c_eos = if self.pressure_enabled {
            self.sound_speed * (max_rho / self.rho0).max(1.0).powi(3)
        } else {
            self.sound_speed
        };
        let cfl_dt = 0.16 * self.smoothing_radius / (c_eos + max_speed).max(1e-6);
        let substeps = ((dt / cfl_dt).ceil() as usize).max(1);
        if substeps > config.max_substeps {
            return Err(FluidsError::resource_limit(format!(
                "SPH required substeps={substeps} exceeds max_substeps={}",
                config.max_substeps
            )));
        }
        let sub_dt = dt / (substeps as f64);

        let h_supp = self.smoothing_radius;
        let h2 = h_supp * h_supp;
        let inv_h = 1.0 / h_supp;
        let grid_nx = ((self.lx * inv_h).ceil() as usize).max(1);
        let grid_ny = ((self.ly * inv_h).ceil() as usize).max(1);
        let num_cells = grid_nx
            .checked_mul(grid_ny)
            .ok_or_else(|| FluidsError::resource_limit("SPH spatial hash cell count overflow"))?;
        if num_cells > config.max_cells {
            return Err(FluidsError::resource_limit(format!(
                "SPH spatial hash cells {num_cells} exceeds max_cells={}",
                config.max_cells
            )));
        }
        let gamma = 7.0f64;
        let eos_b = self.rho0 * self.sound_speed * self.sound_speed / gamma;
        let w_scale = (7.0 / (PI * h2)) / WENDLAND_LATTICE_NORM;
        let dw_scale = w_scale * (-20.0 / h_supp);
        let dw_inv_h = dw_scale * inv_h;

        let sc = StepConstants {
            n,
            lx: self.lx,
            ly: self.ly,
            half_dx: 0.5 * self.spacing,
            h_supp,
            h2,
            inv_h,
            grid_nx,
            grid_ny,
            num_cells,
            rho0: self.rho0,
            eos_b,
            dw_inv_h,
            delta_sph: 0.03 * h_supp * self.sound_speed,
            eps_r2: 0.01 * h2,
            c_s: self.sound_speed,
            visc_alpha: self.viscosity_alpha,
            gravity: self.gravity,
            mass_const: self.mass[0],
            pressure_enabled: self.pressure_enabled,
        };

        let mut ws = std::mem::take(&mut self.ws);
        ws.bufs.particles.resize(n, FastParticle::default());
        ws.bufs.particles_sorted.resize(n, FastParticle::default());
        ws.bufs.cell_coords.resize(n, (0, 0));
        ws.bufs.cell_coords_sorted.resize(n, (0, 0));
        ws.bufs.cell_counts.resize(num_cells, 0);
        ws.bufs.cell_starts.resize(num_cells + 1, 0);
        ws.bufs.cell_offsets.resize(num_cells, 0);
        ws.rhs_buf.resize(n, [0.0; 3]);
        ws.cand_pos.resize(n, [0.0; 3]);
        ws.cand_vel.resize(n, [0.0; 3]);
        ws.cand_rho.resize(n, 0.0);
        ws.cand_p.resize(n, 0.0);

        for i in 0..n {
            let rho = self.rho[i];
            let inv_rho = 1.0 / rho;
            ws.bufs.particles[i] = FastParticle {
                x: self.pos[i][0],
                y: self.pos[i][1],
                vx: self.vel[i][0],
                vy: self.vel[i][1],
                rho,
                inv_rho,
                p_over_r2: self.pressure[i] * (inv_rho * inv_rho),
            };
        }

        let workers = config.max_workers.min(n).max(1);
        let mut bufs = std::mem::take(&mut ws.bufs);
        let mut rhs_buf = std::mem::take(&mut ws.rhs_buf);
        let mut verlets = std::mem::take(&mut ws.verlets);
        let skin_h = 1.25 * h_supp;
        let skin2 = skin_h * skin_h;
        let max_disp_limit = 0.12 * h_supp;

        if verlets.len() < workers {
            let chunk_est = n.div_ceil(workers);
            verlets.resize_with(workers, || WorkerVerlet::new(chunk_est));
        }

        let res_workers: Result<(SubstepBuffers, Vec<[f64; 3]>), FluidsError> = if workers == 1 {
            let verlet = &mut verlets[0];
            let mut accum_disp = max_disp_limit + 1.0;
            for step_i in 0..substeps {
                if accum_disp >= max_disp_limit {
                    prepare_step(&mut bufs, &sc);
                    build_verlet_chunk(&bufs, &sc, 0, n, skin_h, skin2, verlet);
                    accum_disp = 0.0;
                } else {
                    update_pressure_only(&mut bufs.particles, &sc);
                }
                compute_chunk_verlet(&bufs.particles, &sc, 0, verlet, &mut rhs_buf);
                let max_v = integrate_range(&mut bufs.particles, &rhs_buf, &sc, sub_dt);
                if step_i + 1 < substeps {
                    accum_disp += max_v * sub_dt;
                }
            }
            Ok((bufs, rhs_buf))
        } else {
            let mut ranges = Vec::with_capacity(workers);
            let base = n / workers;
            let rem = n % workers;
            let mut offset = 0usize;
            for w in 0..workers {
                let len = base + usize::from(w < rem);
                ranges.push((offset, len));
                offset += len;
            }
            // Shared tuple: (bufs, need_rebuild, accum_disp).
            // Each worker writes directly into its own disjoint slice of `rhs_buf` with zero copies
            // and zero write-lock contention.
            let shared = RwLock::new((bufs, true, 0.0f64));
            let barrier = Barrier::new(workers);
            let mut rhs_slots: Vec<Mutex<&mut [[f64; 3]]>> = Vec::with_capacity(workers);
            {
                let mut rem_rhs = rhs_buf.as_mut_slice();
                for &(_, len) in &ranges {
                    let (head, tail) = rem_rhs.split_at_mut(len);
                    rem_rhs = tail;
                    rhs_slots.push(Mutex::new(head));
                }
            }

            let scope_res = std::thread::scope(|scope| {
                let shared_ref = &shared;
                let barrier_ref = &barrier;
                let sc_ref = &sc;
                let ranges_ref = &ranges;
                let rhs_slots_ref = &rhs_slots;
                let mut handles = Vec::with_capacity(workers);
                for (w_id, (&(chunk_off, chunk_len), verlet)) in
                    ranges.iter().zip(verlets.iter_mut()).enumerate()
                {
                    handles.push(scope.spawn(move || {
                        if w_id == 0 {
                            let mut guard = shared_ref.write().unwrap();
                            prepare_step(&mut guard.0, sc_ref);
                            guard.1 = true;
                            guard.2 = 0.0;
                        }
                        barrier_ref.wait();
                        for step_i in 0..substeps {
                            {
                                let guard = shared_ref.read().unwrap();
                                if guard.1 {
                                    build_verlet_chunk(
                                        &guard.0, sc_ref, chunk_off, chunk_len, skin_h, skin2,
                                        verlet,
                                    );
                                }
                                let mut out_guard = rhs_slots_ref[w_id].lock().unwrap();
                                compute_chunk_verlet(
                                    &guard.0.particles,
                                    sc_ref,
                                    chunk_off,
                                    verlet,
                                    &mut out_guard,
                                );
                            }
                            barrier_ref.wait();
                            if w_id == 0 {
                                let mut guard = shared_ref.write().unwrap();
                                let (ref mut bufs_g, ref mut need_rebuild, ref mut accum) = *guard;
                                let mut max_v = 0.0f64;
                                for (k, &(off, len)) in ranges_ref.iter().enumerate() {
                                    let rhs_k = rhs_slots_ref[k].lock().unwrap();
                                    let v_k = integrate_range(
                                        &mut bufs_g.particles[off..off + len],
                                        &rhs_k,
                                        sc_ref,
                                        sub_dt,
                                    );
                                    if v_k > max_v {
                                        max_v = v_k;
                                    }
                                }
                                if step_i + 1 < substeps {
                                    *accum += max_v * sub_dt;
                                    if *accum >= max_disp_limit {
                                        prepare_step(bufs_g, sc_ref);
                                        *need_rebuild = true;
                                        *accum = 0.0;
                                    } else {
                                        update_pressure_only(&mut bufs_g.particles, sc_ref);
                                        *need_rebuild = false;
                                    }
                                }
                            }
                            if step_i + 1 < substeps {
                                barrier_ref.wait();
                            }
                        }
                    }));
                }
                for h in handles {
                    if h.join().is_err() {
                        return Err(FluidsError::worker_failure("SPH scoped worker panicked"));
                    }
                }
                Ok(())
            });
            drop(rhs_slots);
            match scope_res {
                Ok(()) => {
                    let (b, _, _) = shared.into_inner().unwrap();
                    Ok((b, rhs_buf))
                }
                Err(e) => Err(e),
            }
        };
        ws.verlets = verlets;
        let (out_bufs, out_rhs) = match res_workers {
            Ok(pair) => pair,
            Err(e) => {
                self.ws = ws;
                return Err(e);
            }
        };

        for (i, p) in out_bufs.particles.iter().enumerate() {
            ws.cand_pos[i] = [p.x, p.y, 0.0];
            ws.cand_vel[i] = [p.vx, p.vy, 0.0];
            ws.cand_rho[i] = p.rho;
            ws.cand_p[i] = if self.pressure_enabled {
                let ratio = (p.rho / self.rho0).max(1.0);
                eos_b * (ratio.powi(7) - 1.0)
            } else {
                0.0
            };
        }
        ws.bufs = out_bufs;
        ws.rhs_buf = out_rhs;

        // Validate candidate state atomically before mutating self (fail-closed, no silent clamping)
        let validation = (|| -> Result<f64, FluidsError> {
            validate_particles_in_bounds(&ws.cand_pos, [0.0, 0.0, 0.0], [self.lx, self.ly, 0.0])?;
            validate_finite_slice("sph.rho", &ws.cand_rho)?;
            for (idx, &r) in ws.cand_rho.iter().enumerate() {
                if r <= 0.0 || r > config.density_max {
                    return Err(FluidsError::out_of_band(
                        "sph.rho",
                        format!("particle[{idx}] density {r} outside (0, {}]", config.density_max),
                    ));
                }
            }
            validate_finite_slice("sph.pressure", &ws.cand_p)?;
            for (idx, v) in ws.cand_vel.iter().enumerate() {
                if !v[0].is_finite() || !v[1].is_finite() {
                    return Err(FluidsError::non_finite(format!(
                        "sph.vel[{idx}] became non-finite"
                    )));
                }
                if v[0].abs() > config.velocity_abs_max || v[1].abs() > config.velocity_abs_max {
                    return Err(FluidsError::out_of_band(
                        "sph.velocity",
                        format!(
                            "particle[{idx}] speed ({}, {}) exceeds velocity_abs_max={}",
                            v[0], v[1], config.velocity_abs_max
                        ),
                    ));
                }
            }
            let next_time = self.time + dt;
            if !next_time.is_finite() {
                return Err(FluidsError::non_finite("sph.time became non-finite"));
            }
            Ok(next_time)
        })();
        let next_time = match validation {
            Ok(t) => t,
            Err(e) => {
                self.ws = ws;
                return Err(e);
            }
        };

        std::mem::swap(&mut self.pos, &mut ws.cand_pos);
        std::mem::swap(&mut self.vel, &mut ws.cand_vel);
        std::mem::swap(&mut self.rho, &mut ws.cand_rho);
        std::mem::swap(&mut self.pressure, &mut ws.cand_p);
        self.ws = ws;
        self.time = next_time;

        Ok(substeps)
    }
}

fn prepare_step(b: &mut SubstepBuffers, sc: &StepConstants) {
    b.cell_counts.fill(0);
    let max_cx = (sc.grid_nx - 1) as isize;
    let max_cy = (sc.grid_ny - 1) as isize;
    let inv_rho0 = 1.0 / sc.rho0;
    for (p, cc) in b.particles.iter_mut().zip(b.cell_coords.iter_mut()) {
        let cx = ((p.x * sc.inv_h).floor() as isize).clamp(0, max_cx) as usize;
        let cy = ((p.y * sc.inv_h).floor() as isize).clamp(0, max_cy) as usize;
        *cc = (cx as u32, cy as u32);
        p.p_over_r2 = if sc.pressure_enabled {
            let ratio = (p.rho * inv_rho0).max(1.0);
            let r2 = ratio * ratio;
            let r4 = r2 * r2;
            let r7 = r4 * r2 * ratio;
            (sc.eos_b * (r7 - 1.0)) * (p.inv_rho * p.inv_rho)
        } else {
            0.0
        };
        b.cell_counts[cx + sc.grid_nx * cy] += 1;
    }
    b.cell_starts[0] = 0;
    for c in 0..sc.num_cells {
        b.cell_starts[c + 1] = b.cell_starts[c] + b.cell_counts[c];
        b.cell_offsets[c] = b.cell_starts[c];
    }
    for i in 0..sc.n {
        let (cx, cy) = b.cell_coords[i];
        let cid = cx as usize + sc.grid_nx * cy as usize;
        let dst = b.cell_offsets[cid];
        b.particles_sorted[dst] = b.particles[i];
        b.cell_coords_sorted[dst] = (cx, cy);
        b.cell_offsets[cid] = dst + 1;
    }
    std::mem::swap(&mut b.particles, &mut b.particles_sorted);
    std::mem::swap(&mut b.cell_coords, &mut b.cell_coords_sorted);
}

fn update_pressure_only(particles: &mut [FastParticle], sc: &StepConstants) {
    if sc.pressure_enabled {
        let inv_rho0 = 1.0 / sc.rho0;
        for p in particles {
            let ratio = (p.rho * inv_rho0).max(1.0);
            let r2 = ratio * ratio;
            let r4 = r2 * r2;
            let r7 = r4 * r2 * ratio;
            p.p_over_r2 = (sc.eos_b * (r7 - 1.0)) * (p.inv_rho * p.inv_rho);
        }
    }
}

#[derive(Debug, Clone, Default)]
struct WorkerVerlet {
    real_starts: Vec<usize>,
    real_nbs: Vec<u32>,
    bot_starts: Vec<usize>,
    bot_nbs: Vec<u32>,
    lr_starts: Vec<usize>,
    lr_nbs: Vec<(u32, u8)>,
}

impl WorkerVerlet {
    fn new(chunk_len: usize) -> Self {
        Self {
            real_starts: Vec::with_capacity(chunk_len + 1),
            real_nbs: Vec::with_capacity(chunk_len * 28),
            bot_starts: Vec::with_capacity(chunk_len + 1),
            bot_nbs: Vec::with_capacity(chunk_len * 6),
            lr_starts: Vec::with_capacity(chunk_len + 1),
            lr_nbs: Vec::new(),
        }
    }
}

fn build_verlet_chunk(
    b: &SubstepBuffers,
    sc: &StepConstants,
    offset: usize,
    chunk_len: usize,
    skin_h: f64,
    skin2: f64,
    v: &mut WorkerVerlet,
) {
    let particles = &b.particles;
    let cell_coords = &b.cell_coords;
    let starts = &b.cell_starts;
    let lx = sc.lx;
    v.real_starts.clear();
    v.real_nbs.clear();
    v.bot_starts.clear();
    v.bot_nbs.clear();
    v.lr_starts.clear();
    v.lr_nbs.clear();

    v.real_starts.push(0);
    v.bot_starts.push(0);
    v.lr_starts.push(0);

    let extra_h = (skin_h - sc.h_supp).max(0.0);
    for local_i in 0..chunk_len {
        let i = offset + local_i;
        let pi = particles[i];
        let (cx_u32, cy_u32) = cell_coords[i];
        let cell_x = cx_u32 as usize;
        let cell_y = cy_u32 as usize;
        let xi = pi.x;
        let yi = pi.y;
        let x_lo = if (xi - (cell_x as f64) * sc.h_supp) < extra_h {
            cell_x.saturating_sub(2)
        } else {
            cell_x.saturating_sub(1)
        };
        let x_hi = if (((cell_x + 1) as f64) * sc.h_supp - xi) < extra_h {
            (cell_x + 2).min(sc.grid_nx - 1)
        } else {
            (cell_x + 1).min(sc.grid_nx - 1)
        };
        let y_lo = if (yi - (cell_y as f64) * sc.h_supp) < extra_h {
            cell_y.saturating_sub(2)
        } else {
            cell_y.saturating_sub(1)
        };
        let y_hi = if (((cell_y + 1) as f64) * sc.h_supp - yi) < extra_h {
            (cell_y + 2).min(sc.grid_ny - 1)
        } else {
            (cell_y + 1).min(sc.grid_ny - 1)
        };

        let near_bot = yi < skin_h;
        let near_left = xi < skin_h;
        let near_right = lx - xi < skin_h;

        if !near_bot && !near_left && !near_right {
            for ny_cell in y_lo..=y_hi {
                let row_off = sc.grid_nx * ny_cell;
                for nx_cell in x_lo..=x_hi {
                    let cid = nx_cell + row_off;
                    let s = starts[cid];
                    let e = starts[cid + 1];
                    for (j_rel, &pj) in particles[s..e].iter().enumerate() {
                        let j = s + j_rel;
                        if j != i {
                            let dx = xi - pj.x;
                            let dy = yi - pj.y;
                            if dx * dx + dy * dy < skin2 {
                                v.real_nbs.push(j as u32);
                            }
                        }
                    }
                }
            }
        } else {
            let y_mir_lim = skin_h - yi;
            let x_mir_lim = skin_h - xi;
            let xr_mir_lim = skin_h - (lx - xi);

            for ny_cell in y_lo..=y_hi {
                let row_off = sc.grid_nx * ny_cell;
                let do_bot = near_bot && ny_cell <= 1;
                for nx_cell in x_lo..=x_hi {
                    let cid = nx_cell + row_off;
                    let s = starts[cid];
                    let e = starts[cid + 1];
                    for (j_rel, &pj) in particles[s..e].iter().enumerate() {
                        let j = s + j_rel;
                        if j != i {
                            let dx = xi - pj.x;
                            let dy = yi - pj.y;
                            if dx * dx + dy * dy < skin2 {
                                v.real_nbs.push(j as u32);
                            }
                        }
                        if do_bot && pj.y < y_mir_lim {
                            let dx = xi - pj.x;
                            let dy = yi + pj.y;
                            if dx * dx + dy * dy < skin2 {
                                v.bot_nbs.push(j as u32);
                            }
                        }
                        if near_left && nx_cell <= 1 && pj.x < x_mir_lim {
                            let dx = xi + pj.x;
                            let dy = yi - pj.y;
                            if dx * dx + dy * dy < skin2 {
                                v.lr_nbs.push((j as u32, 1));
                            }
                            if do_bot && pj.y < y_mir_lim {
                                let dy_c = yi + pj.y;
                                if dx * dx + dy_c * dy_c < skin2 {
                                    v.lr_nbs.push((j as u32, 2));
                                }
                            }
                        }
                        if near_right && nx_cell + 2 >= sc.grid_nx && lx - pj.x < xr_mir_lim {
                            let dx = xi - (2.0 * lx - pj.x);
                            let dy = yi - pj.y;
                            if dx * dx + dy * dy < skin2 {
                                v.lr_nbs.push((j as u32, 4));
                            }
                        }
                    }
                }
            }
        }
        v.real_starts.push(v.real_nbs.len());
        v.bot_starts.push(v.bot_nbs.len());
        v.lr_starts.push(v.lr_nbs.len());
    }
}

fn compute_chunk_verlet(
    particles: &[FastParticle],
    sc: &StepConstants,
    offset: usize,
    v: &WorkerVerlet,
    out_chunk: &mut [[f64; 3]],
) {
    let mj = sc.mass_const;
    let h_supp = sc.h_supp;
    let h2 = sc.h2;
    let inv_h = sc.inv_h;
    let mj_dw_inv_h = mj * sc.dw_inv_h;
    let delta_sph_2 = 2.0 * sc.delta_sph;
    let eps_r2 = sc.eps_r2;
    let neg_visc_cs_h = -(sc.visc_alpha * sc.c_s * h_supp);
    let lx = sc.lx;

    for (local_i, out_slot) in out_chunk.iter_mut().enumerate() {
        let pi = particles[offset + local_i];
        let xi = pi.x;
        let yi = pi.y;
        let vxi = pi.vx;
        let vyi = pi.vy;
        let rho_i = pi.rho;
        let p_i_r2 = pi.p_over_r2;

        let mut ax = 0.0f64;
        let mut ay = -sc.gravity;
        let mut drho = 0.0f64;

        let rs = v.real_starts[local_i];
        let re = v.real_starts[local_i + 1];
        for &j_u32 in &v.real_nbs[rs..re] {
            let pj = particles[j_u32 as usize];
            let dx = xi - pj.x;
            let dy = yi - pj.y;
            let r2 = dx * dx + dy * dy;
            if r2 < h2 && r2 > 1e-24 {
                let r = r2.sqrt();
                let omp = 1.0 - r * inv_h;
                let mj_gf = mj_dw_inv_h * (omp * omp * omp);
                let inv_r2 = 1.0 / (r2 + eps_r2);
                let v_dot_r = (vxi - pj.vx) * dx + (vyi - pj.vy) * dy;
                let visc = if v_dot_r < 0.0 {
                    neg_visc_cs_h * v_dot_r * inv_r2 / (rho_i + pj.rho)
                } else {
                    0.0
                };
                let f = -(p_i_r2 + pj.p_over_r2 + visc) * mj_gf;
                ax += f * dx;
                ay += f * dy;
                drho += mj_gf
                    * (v_dot_r - delta_sph_2 * (pj.rho - rho_i) * inv_r2 * r2 * pj.inv_rho);
            }
        }

        let bs = v.bot_starts[local_i];
        let be = v.bot_starts[local_i + 1];
        for &j_u32 in &v.bot_nbs[bs..be] {
            let pj = particles[j_u32 as usize];
            let dx = xi - pj.x;
            let dy = yi + pj.y;
            let r2 = dx * dx + dy * dy;
            if r2 < h2 && r2 > 1e-24 {
                let r = r2.sqrt();
                let omp = 1.0 - r * inv_h;
                let mj_gf = mj_dw_inv_h * (omp * omp * omp);
                let v_dot_r = (vxi - pj.vx) * dx + (vyi + pj.vy) * dy;
                let f = -(p_i_r2 + pj.p_over_r2) * mj_gf;
                ax += f * dx;
                ay += f * dy;
                drho += mj_gf * v_dot_r;
            }
        }

        let lrs = v.lr_starts[local_i];
        let lre = v.lr_starts[local_i + 1];
        for &(j_u32, kind) in &v.lr_nbs[lrs..lre] {
            let pj = particles[j_u32 as usize];
            let (dx, dy, v_dot_r) = match kind {
                1 => {
                    let dx = xi + pj.x;
                    let dy = yi - pj.y;
                    (dx, dy, (vxi + pj.vx) * dx + (vyi - pj.vy) * dy)
                }
                2 => {
                    let dx = xi + pj.x;
                    let dy = yi + pj.y;
                    (dx, dy, (vxi + pj.vx) * dx + (vyi + pj.vy) * dy)
                }
                _ => {
                    let dx = xi - (2.0 * lx - pj.x);
                    let dy = yi - pj.y;
                    (dx, dy, (vxi + pj.vx) * dx + (vyi - pj.vy) * dy)
                }
            };
            let r2 = dx * dx + dy * dy;
            if r2 < h2 && r2 > 1e-24 {
                let r = r2.sqrt();
                let omp = 1.0 - r * inv_h;
                let mj_gf = mj_dw_inv_h * (omp * omp * omp);
                let f = -(p_i_r2 + pj.p_over_r2) * mj_gf;
                ax += f * dx;
                ay += f * dy;
                drho += mj_gf * v_dot_r;
            }
        }

        *out_slot = [ax, ay, drho];
    }
}

fn integrate_range(
    particles: &mut [FastParticle],
    rhs: &[[f64; 3]],
    sc: &StepConstants,
    sub_dt: f64,
) -> f64 {
    let x_hi = sc.lx - sc.half_dx;
    let y_hi = sc.ly - sc.half_dx;
    let mut max_l1_v = 0.0f64;
    for (p, &[ax, ay, drho]) in particles.iter_mut().zip(rhs.iter()) {
        p.rho += sub_dt * drho;
        p.inv_rho = 1.0 / p.rho;
        let vx = p.vx + sub_dt * ax;
        let vy = p.vy + sub_dt * ay;
        let mut x = p.x + sub_dt * vx;
        let mut y = p.y + sub_dt * vy;
        let mut nvx = vx;
        let mut nvy = vy;

        if x < sc.half_dx {
            x = sc.half_dx;
            if nvx < 0.0 {
                nvx = 0.0;
            }
        } else if x > x_hi {
            x = x_hi;
            if nvx > 0.0 {
                nvx = 0.0;
            }
        }
        if y < sc.half_dx {
            y = sc.half_dx;
            if nvy < 0.0 {
                nvy = 0.0;
            }
        } else if y > y_hi {
            y = y_hi;
            if nvy > 0.0 {
                nvy = 0.0;
            }
        }

        p.vx = nvx;
        p.vy = nvy;
        p.x = x;
        p.y = y;
        let l2 = nvx * nvx + nvy * nvy;
        if l2 > max_l1_v {
            max_l1_v = l2;
        }
    }
    max_l1_v.sqrt()
}
